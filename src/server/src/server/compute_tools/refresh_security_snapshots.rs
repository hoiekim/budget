//! Keeps a current price snapshot for every held security and every benchmark.

use std::collections::HashSet;

use hoie_database_client::{self as hoie, col, val, KeyRange, Query};
use serde_json::json;

use crate::common::constants::{BENCHMARK_HISTORY_THROUGH, BENCHMARK_TICKERS};
use crate::common::date::{get_date_string, get_squashed_date_string};
use crate::js::{truthy, Json, JsDate, Obj};
use crate::server::logger;
use crate::server::market_data::get_latest_close_price_on_or_before_with_fallback;
use crate::server::polygon::{self, Close, LookupOptions, PolygonErrorKind, PolygonResult};
use crate::server::postgres::client::{pool, Executor};
use crate::server::postgres::database::live;
use crate::server::postgres::models::holding;
use crate::server::postgres::models::snapshot::{self, SnapshotType};
use crate::server::postgres::repositories::securities::{
    search_securities, search_securities_by_id, upsert_securities, SearchSecuritiesOptions,
};
use crate::server::postgres::repositories::snapshots::upsert_snapshots;

/// What one run did, in the order the scheduler logs it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RefreshSecuritySnapshotsResult {
    /// Securities for which a fresh snapshot was written this run.
    pub refreshed: i64,
    /// Securities skipped because a non-stale snapshot already exists.
    pub fresh: i64,
    /// Securities skipped because they are cash-equivalents.
    pub cash: i64,
    /// Polygon returned `no_data` (untracked / delisted / out-of-plan window).
    pub empty: i64,
    /// Polygon API or upsert errors.
    pub errors: i64,
    /// Fetched closes rejected by the write-time sanity gate.
    pub anomalous: i64,
}

impl RefreshSecuritySnapshotsResult {
    pub fn to_obj(&self) -> Obj {
        crate::ctx! {
            "refreshed": self.refreshed,
            "fresh": self.fresh,
            "cash": self.cash,
            "empty": self.empty,
            "errors": self.errors,
            "anomalous": self.anomalous,
        }
    }
}

/// Skip-window for the per-security cadence gate: if any security snapshot
/// of a security was written or updated within it, the price refresh is
/// skipped this cycle. Wider than the hourly cadence so most cycles skip
/// without spending a call, narrow enough that a missed update only delays a
/// fresh price by about a day.
const REFRESH_SKIP_WINDOW_HOURS: i64 = 22;

/// The id of a benchmark's security row when no provider has written one.
pub fn benchmark_security_id(ticker: &str) -> String {
    format!("benchmark-{ticker}")
}

/// The name a benchmark's security row is written with when no provider has written one.
fn benchmark_name(ticker: &str) -> &'static str {
    match ticker {
        "VOO" => "Vanguard S&P 500 ETF",
        "SPY" => "SPDR S&P 500 ETF Trust",
        "QQQ" => "Invesco QQQ Trust",
        "VTI" => "Vanguard Total Stock Market ETF",
        "AGG" => "iShares Core U.S. Aggregate Bond ETF",
        _ => "Benchmark index fund",
    }
}

fn text<'a>(security: &'a Json, key: &str) -> Option<&'a str> {
    security.get(key).and_then(|value| value.as_str())
}

fn is_cash(security: &Json) -> bool {
    text(security, "type") == Some("cash") || text(security, "ticker_symbol").map(|t| t.starts_with("CUR:")).unwrap_or(false)
}

/// Each benchmark's security row, in `BENCHMARK_TICKERS` order: the latest
/// one with its ticker, or one written for it when there is none, so its
/// prices sync to every user whether or not anyone holds it. A row that can't
/// be written is left out.
async fn get_benchmark_security_ids() -> anyhow::Result<Vec<String>> {
    let mut ids: Vec<Option<String>> = Vec::new();
    let mut missing = Vec::new();
    for ticker in BENCHMARK_TICKERS {
        let existing = search_securities(SearchSecuritiesOptions { ticker_symbol: Some(ticker.to_string()), ..Default::default() }).await?;
        let id = existing.iter().find(|security| !is_cash(security)).and_then(|security| text(security, "security_id")).map(str::to_string);
        if id.is_none() {
            missing.push(ticker);
        }
        ids.push(id);
    }
    if missing.is_empty() {
        return Ok(ids.into_iter().flatten().collect());
    }
    let rows: Vec<Obj> = missing
        .iter()
        .map(|ticker| {
            json!({
                "security_id": benchmark_security_id(ticker),
                "ticker_symbol": ticker,
                "name": benchmark_name(ticker),
                "iso_currency_code": "USD",
                "type": "etf",
                "close_price": null,
                "close_price_as_of": null,
                "isin": null,
                "cusip": null,
                "sedol": null,
                "institution_security_id": null,
                "institution_id": null,
                "proxy_security_id": null,
                "is_cash_equivalent": null,
                "update_datetime": null,
                "unofficial_currency_code": null,
                "market_identifier_code": null,
                "sector": null,
                "industry": null,
                "option_contract": null,
                "fixed_income": null,
            })
            .as_object()
            .cloned()
            .unwrap_or_default()
        })
        .collect();
    let written = upsert_securities(&rows).await;
    for (ticker, result) in missing.iter().zip(written.iter()) {
        if result.status < 400 {
            if let Some(slot) = BENCHMARK_TICKERS.iter().position(|t| t == ticker) {
                ids[slot] = Some(benchmark_security_id(ticker));
            }
        }
    }
    Ok(ids.into_iter().flatten().collect())
}

/// Noon UTC of a trading day, the instant its snapshot is dated by.
fn noon_utc(trading_date: &str) -> JsDate {
    JsDate::parse(&format!("{trading_date}T12:00:00Z"))
}

fn iso(date: JsDate) -> anyhow::Result<String> {
    date.to_iso_string().ok_or_else(|| anyhow::anyhow!("Invalid Date"))
}

fn security_snapshot_of(security: &Json, close: &Close) -> anyhow::Result<Obj> {
    let trading_date = noon_utc(&close.trading_date);
    let snapshot = json!({
        "snapshot": {
            "snapshot_id": format!("{}-{}", text(security, "security_id").unwrap_or(""), get_squashed_date_string(trading_date)),
            "date": iso(trading_date)?,
        },
        "security": {
            "security_id": security.get("security_id").cloned().unwrap_or(Json::Null),
            "ticker_symbol": security.get("ticker_symbol").cloned().unwrap_or(Json::Null),
            "close_price": crate::js::num(close.price),
            "close_price_as_of": get_date_string(trading_date),
            // The rest is left null: the snapshot row only carries
            // security_id and close_price; the securities row is untouched.
            "name": null,
            "iso_currency_code": null,
            "isin": null,
            "cusip": null,
            "sedol": null,
            "institution_security_id": null,
            "institution_id": null,
            "proxy_security_id": null,
            "is_cash_equivalent": null,
            "type": null,
            "update_datetime": null,
            "unofficial_currency_code": null,
            "market_identifier_code": null,
            "sector": null,
            "industry": null,
            "option_contract": null,
            "fixed_income": null,
        },
    });
    Ok(snapshot.as_object().cloned().unwrap_or_default())
}

fn shift_day(date: &str, days: i64) -> anyhow::Result<String> {
    let shifted = noon_utc(date).plus_ms(days as f64 * 86_400_000.0);
    Ok(iso(shifted)?.chars().take(10).collect())
}

/// Maximum single-step close-price move the write-time sanity gate accepts,
/// as a ratio against the previous close. Generous on purpose: real
/// volatility and thin instruments never trip a 20x bound. Stored closes are
/// not split-adjusted, so a large reverse split can trip it; the seed-age
/// bound below is what lets the gate recover from that.
pub const MAX_SINGLE_STEP_RATIO: f64 = 20.0;

/// How many days before today a stored close may be and still seed the gate.
/// An older close, or a wrong one that keeps every fetched close rejected,
/// ages out of the window and the next fetched close re-seeds the chain, so a
/// security is never frozen for longer than this. The window is counted from
/// today, not from the first fetched date: the benchmark's range starts the
/// day after its latest stored close, so a window counted from there would
/// never let that close age out.
pub const MAX_SEED_AGE_DAYS: i64 = 5;

/// Whether a fetched close is implausible: zero or less on its own, or more
/// than `MAX_SINGLE_STEP_RATIO` away from a positive previous close in either
/// direction. A previous close of zero or less carries no ratio information,
/// so no positive close is anomalous against it.
pub fn is_anomalous_close(fetched: f64, previous: Option<f64>) -> bool {
    // NaN is not positive either, as `!(fetched > 0)` reads in JS.
    if fetched.is_nan() || fetched <= 0.0 {
        return true;
    }
    let Some(previous) = previous.filter(|previous| *previous > 0.0) else {
        return false;
    };
    fetched < previous / MAX_SINGLE_STEP_RATIO || fetched > previous * MAX_SINGLE_STEP_RATIO
}

/// The `snapshots` index every read here goes through. Named: for these
/// filters the planner would take the `snapshot_type` index, defined first,
/// and read every security's prices.
const SNAPSHOTS_BY_SECURITY: &str = "idx_snapshots_security_id";

/// The security snapshots (deleted ones too) of these securities, through
/// their ranges of the `security_id` index, each security read once.
fn security_snapshots(security_ids: &[Json]) -> anyhow::Result<Query> {
    let mut seen: Vec<&Json> = Vec::new();
    let mut ranges = Vec::new();
    for id in security_ids {
        if !seen.contains(&id) {
            seen.push(id);
            ranges.push(KeyRange::eq([val(
                snapshot::TABLE.value("security_id", id)?
            )]));
        }
    }
    Ok(Query::table(snapshot::TABLE.name)
        .index_ranges(SNAPSHOTS_BY_SECURITY, ranges)
        .filter(col("snapshot_type").eq(SnapshotType::Security.as_str())))
}

/// The live, priced security snapshots of these securities dated on or
/// after `since` (`YYYY-MM-DD`, read as that day's first instant in UTC, as
/// Postgres read `$2::date` against the timestamp).
fn stored_closes_since(security_ids: &[Json], since: &str) -> anyhow::Result<Query> {
    let since = snapshot::TABLE.value("snapshot_date", &json!(since))?;
    Ok(security_snapshots(security_ids)?
        .filter(col("close_price").is_not_null())
        .filter(col("snapshot_date").ge(val(since)))
        .filter(live()))
}

/// The most recent stored close for a security dated on or after `since`
/// (`YYYY-MM-DD`), or `None` when it has none in that window.
async fn get_recent_stored_close(security_id: &str, since: &str) -> anyhow::Result<Option<f64>> {
    let query = stored_closes_since(&[json!(security_id)], since)?
        .order_by(col("snapshot_date").desc())
        .limit(1)
        .columns(["close_price"]);
    let latest = pool().query(query).await?;
    Ok(latest
        .rows
        .first()
        .and_then(|row| row.get("close_price"))
        .and_then(Json::as_f64))
}

/// The stored close the gate judges a new close for `security_id` against:
/// the newest one dated no more than `MAX_SEED_AGE_DAYS` before `today`, or
/// `None` when there is none.
pub async fn get_seed_close(security_id: &str, today: JsDate) -> anyhow::Result<Option<f64>> {
    get_recent_stored_close(security_id, &shift_day(&get_date_string(today), -MAX_SEED_AGE_DAYS)?).await
}

/// [`get_seed_close`] for many securities in one query: each id that has a
/// seed, mapped to it.
pub async fn get_seed_closes(security_ids: &[String], today: JsDate) -> anyhow::Result<std::collections::HashMap<String, f64>> {
    let mut seeds = std::collections::HashMap::new();
    if security_ids.is_empty() {
        return Ok(seeds);
    }
    let ids: Vec<Json> = security_ids.iter().map(|id| json!(id)).collect();
    let since = shift_day(&get_date_string(today), -MAX_SEED_AGE_DAYS)?;
    // `DISTINCT ON (security_id) … ORDER BY security_id, snapshot_date DESC`
    // has no word here: the window's closes come newest first and the first
    // of each security is kept. The window is a few days, so a few rows each.
    let query = stored_closes_since(&ids, &since)?
        .order_by(col("snapshot_date").desc())
        .columns(["security_id", "close_price"]);
    let latest = pool().query(query).await?;
    for row in &latest.rows {
        if let (Some(id), Some(close)) = (
            row.get("security_id").and_then(Json::as_str),
            row.get("close_price").and_then(Json::as_f64),
        ) {
            seeds.entry(id.to_string()).or_insert(close);
        }
    }
    Ok(seeds)
}

/// The date of a security's latest live price snapshot, `YYYY-MM-DD`.
async fn get_latest_snapshot_date(security_id: &str) -> anyhow::Result<Option<String>> {
    let query = security_snapshots(&[json!(security_id)])?
        .filter(live())
        .select("latest", hoie::max(col("snapshot_date")));
    let latest = pool().query(query).await?;
    // `to_char(MAX(snapshot_date) AT TIME ZONE 'UTC', 'YYYY-MM-DD')`: the
    // instant reads back as an ISO string in UTC, which starts with that day.
    // With no snapshot the one row holds `null`.
    Ok(latest
        .rows
        .first()
        .and_then(|row| row.get("latest"))
        .and_then(Json::as_str)
        .map(|latest| latest.chars().take(10).collect()))
}

/// Every security a live holding of any user references, each once.
async fn get_held_security_ids() -> anyhow::Result<Vec<Json>> {
    let query = Query::table(holding::TABLE.name)
        .whole()
        .filter(live())
        .filter(col("security_id").is_not_null())
        .select("security_id", col("security_id"))
        .distinct();
    let rows = pool().query(query).await?.rows;
    Ok(rows
        .into_iter()
        .map(|row| row.get("security_id").cloned().unwrap_or(Json::Null))
        .collect())
}

/// Of these securities, the ones with a security snapshot written or
/// updated within `REFRESH_SKIP_WINDOW_HOURS` by the database's clock,
/// soft-deleted snapshots included.
async fn get_recently_refreshed(security_ids: &[Json]) -> anyhow::Result<HashSet<String>> {
    let mut fresh = HashSet::new();
    if security_ids.is_empty() {
        return Ok(fresh);
    }
    let query = security_snapshots(security_ids)?
        .filter(col("updated").gt(hoie::now() - hoie::hours(REFRESH_SKIP_WINDOW_HOURS)))
        .select("security_id", col("security_id"))
        .distinct();
    for row in pool().query(query).await?.rows {
        if let Some(id) = row.get("security_id").and_then(|id| id.as_str()) {
            fresh.insert(id.to_string());
        }
    }
    Ok(fresh)
}

/// The closes to write for a security: the latest trading day's. The
/// benchmark also gets every settled trading day since its last snapshot, or
/// since the static history's last row when it has none, from one range
/// request ending yesterday. When there is nothing to fill, the range is
/// empty, or Polygon refuses it for the plan, only the latest close is
/// written. A failure that may pass writes nothing, so the next pass asks for
/// the whole range again.
async fn get_closes_to_write(security: &Json, benchmarks: &HashSet<String>, today: JsDate) -> anyhow::Result<PolygonResult<Vec<Close>>> {
    let ticker = text(security, "ticker_symbol").unwrap_or("");
    let options = LookupOptions { security_type: text(security, "type").map(str::to_string), ..Default::default() };
    let latest = || async {
        let fetched = get_latest_close_price_on_or_before_with_fallback(ticker, today, &options).await?;
        anyhow::Ok(fetched.map(|close| vec![close]))
    };
    let Some(security_id) = text(security, "security_id").filter(|id| benchmarks.contains(*id)) else {
        return latest().await;
    };
    let since = get_latest_snapshot_date(security_id).await?.unwrap_or_else(|| BENCHMARK_HISTORY_THROUGH.to_string());
    let from = shift_day(&since, 1)?;
    let to = shift_day(&get_date_string(today), -1)?;
    if from > to {
        return latest().await;
    }
    let range = polygon::get_daily_closes(ticker, &from, &to, &options).await;
    let settled = match &range {
        Ok(_) => true,
        Err(failure) => matches!(failure.error, PolygonErrorKind::NoData | PolygonErrorKind::PlanLimit),
    };
    if range.is_ok() || !settled {
        return Ok(range);
    }
    latest().await
}

/// For every security a live holding references, and for the benchmark,
/// makes sure a security snapshot exists for the latest trading day the
/// market data can serve. Rides the hourly scheduled sync.
///
/// One batched pre-flight read of `snapshots.updated` gates the whole pass:
/// a security whose snapshot was touched within `REFRESH_SKIP_WINDOW_HOURS`
/// is skipped, so a steady-state run costs one query and no price call.
/// A pass that writes nothing for a security (no data, an error, or every
/// close rejected by the sanity gate) leaves its `updated` where it was, so
/// that security is asked again every hour until a close is written. A ratio
/// rejection ends once the stored seed is more than `MAX_SEED_AGE_DAYS` old;
/// a ticker that keeps pricing at zero or less is asked every hour for as
/// long as it is held.
/// Cash-equivalents (`type = 'cash'` or a `CUR:` ticker) are skipped.
pub async fn refresh_active_security_snapshots_at(now: JsDate) -> anyhow::Result<RefreshSecuritySnapshotsResult> {
    let mut result = RefreshSecuritySnapshotsResult::default();

    let held = get_held_security_ids().await?;
    let benchmark_ids = get_benchmark_security_ids().await?;
    let benchmarks: HashSet<String> = benchmark_ids.iter().cloned().collect();
    let mut seen = HashSet::new();
    let security_ids: Vec<String> = held
        .into_iter()
        .chain(benchmark_ids.iter().cloned().map(Json::String))
        .filter(truthy)
        .filter_map(|id| id.as_str().map(str::to_string))
        .filter(|id| seen.insert(id.clone()))
        .collect();
    if security_ids.is_empty() {
        return Ok(result);
    }

    let securities = search_securities_by_id(&security_ids).await?;
    let today = now;

    // One batched cadence gate for the pass, over exactly the securities the
    // loop would gate: cash and tickerless rows are skipped before it.
    let gate_ids: Vec<Json> = securities
        .iter()
        .filter(|s| text(s, "ticker_symbol").map(|t| !t.is_empty()).unwrap_or(false) && !is_cash(s))
        .map(|s| s.get("security_id").cloned().unwrap_or(Json::Null))
        .collect();
    let fresh = get_recently_refreshed(&gate_ids).await?;

    for security in &securities {
        let security_id = text(security, "security_id").unwrap_or("").to_string();
        if !text(security, "ticker_symbol").map(|t| !t.is_empty()).unwrap_or(false) {
            continue;
        }
        if is_cash(security) {
            result.cash += 1;
            continue;
        }
        // A snapshot touched within the window, or soft-deleted within it
        // (which stamps `updated`), skips the price call.
        if fresh.contains(&security_id) {
            result.fresh += 1;
            continue;
        }

        let closes = match get_closes_to_write(security, &benchmarks, today).await? {
            Ok(closes) => closes,
            Err(failure) => {
                if failure.error == PolygonErrorKind::NoData {
                    result.empty += 1;
                } else {
                    result.errors += 1;
                }
                continue;
            }
        };

        let mut previous = match closes.first().map(|close| close.trading_date.as_str()).filter(|date| !date.is_empty()) {
            Some(_) => get_seed_close(&security_id, today).await?,
            None => None,
        };
        let mut kept: Vec<&Close> = Vec::new();
        for close in &closes {
            if is_anomalous_close(close.price, previous) {
                result.anomalous += 1;
                let ticker_symbol = text(security, "ticker_symbol").unwrap_or("");
                logger::warn(
                    "refreshActiveSecuritySnapshots: anomalous close rejected",
                    Some(&crate::ctx! {
                        "security_id": security_id,
                        "polygon_ticker": polygon::to_polygon_ticker(ticker_symbol, text(security, "type")),
                        "tradingDate": close.trading_date,
                        "fetchedClose": crate::js::num(close.price),
                        "previousClose": previous.map(crate::js::num).unwrap_or(Json::Null),
                    }),
                    None,
                );
                continue;
            }
            kept.push(close);
            previous = Some(close.price);
        }
        if kept.is_empty() {
            continue;
        }

        // `upsert_snapshots` reports each row's status instead of failing;
        // a 4xx / 5xx status means the row didn't land.
        let snapshots: Vec<Obj> = kept.iter().map(|close| security_snapshot_of(security, close)).collect::<anyhow::Result<_>>()?;
        let upserted = upsert_snapshots(&snapshots).await;
        let failed: Vec<u16> = upserted.iter().filter(|r| r.status >= 400).map(|r| r.status).collect();
        if !failed.is_empty() || upserted.is_empty() {
            logger::error(
                "refreshActiveSecuritySnapshots: upsert failed",
                Some(&crate::ctx! {
                    "security_id": security_id,
                    "tradingDates": kept.iter().map(|c| c.trading_date.clone()).collect::<Vec<_>>(),
                    "statuses": failed,
                }),
                None,
            );
            result.errors += 1;
        } else {
            result.refreshed += 1;
        }
    }

    Ok(result)
}

/// The scheduler's entry point: a run as of now, as the counts it logs.
pub async fn refresh_active_security_snapshots() -> anyhow::Result<Obj> {
    Ok(refresh_active_security_snapshots_at(JsDate::now()).await?.to_obj())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::server::postgres::client::test_database;
    use crate::server::postgres::models::user;

    #[test]
    fn cash_is_a_cash_type_or_a_currency_ticker() {
        assert!(is_cash(&json!({ "type": "cash", "ticker_symbol": "X" })));
        assert!(is_cash(&json!({ "type": "equity", "ticker_symbol": "CUR:USD" })));
        assert!(!is_cash(&json!({ "type": "etf", "ticker_symbol": "VOO" })));
        assert!(!is_cash(&json!({ "type": null, "ticker_symbol": null })));
    }

    #[test]
    fn a_close_more_than_twenty_times_away_from_the_previous_one_is_anomalous() {
        // A 2,000x single-step drop.
        assert!(is_anomalous_close(27.0, Some(67_890.0)));
        // Exactly 20x either way is kept; just beyond is not.
        assert!(!is_anomalous_close(2_000.0, Some(100.0)));
        assert!(!is_anomalous_close(5.0, Some(100.0)));
        assert!(is_anomalous_close(2_000.01, Some(100.0)));
        assert!(is_anomalous_close(4.99, Some(100.0)));
        assert!(!is_anomalous_close(101.0, Some(100.0)));
    }

    #[test]
    fn a_close_of_zero_or_less_is_anomalous_on_its_own_and_no_baseline_judges_nothing() {
        for fetched in [0.0, -0.0, -5.0, f64::NAN] {
            assert!(is_anomalous_close(fetched, None), "{fetched}");
            assert!(is_anomalous_close(fetched, Some(100.0)), "{fetched}");
        }
        assert!(!is_anomalous_close(1_000_000.0, None));
        assert!(!is_anomalous_close(1_000_000.0, Some(0.0)));
        assert!(!is_anomalous_close(1_000_000.0, Some(-3.0)));
    }

    #[test]
    fn days_shift_across_month_and_year_ends() {
        assert_eq!(shift_day("2026-10-13", 1).unwrap(), "2026-10-14");
        assert_eq!(shift_day("2026-12-31", 1).unwrap(), "2027-01-01");
        assert_eq!(shift_day("2026-03-01", -1).unwrap(), "2026-02-28");
        assert!(shift_day("not a date", 1).is_err());
    }

    // The reads, against the database (see `client::test_database`;
    // skipped, passing, without `TEST_DATABASE_URL`). Every test writes ids
    // of its own.

    fn obj(value: Json) -> Obj {
        match value {
            Json::Object(map) => map,
            other => panic!("not an object: {other}"),
        }
    }

    /// A prefix for a test's ids.
    fn tag() -> String {
        uuid::Uuid::new_v4().simple().to_string()
    }

    async fn put(row: Json) {
        snapshot::TABLE
            .upsert(&obj(row), None, None, None)
            .await
            .unwrap();
    }

    #[test]
    fn the_seed_is_the_newest_live_priced_close_dated_within_the_window() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let t = tag();
            let security = |name: &str| format!("{t}-{name}");
            let (a, b, c, d, e) = (
                security("a"),
                security("b"),
                security("c"),
                security("d"),
                security("e"),
            );
            // (security, type, date, close, deleted)
            let rows = [
                (&a, "security", "2026-03-04T23:59:59Z", json!(1), false),
                (&a, "security", "2026-03-07T00:00:00Z", json!(3), false),
                (&a, "security", "2026-03-06T00:00:00Z", json!(2), false),
                // Newer than the seed: without a close, deleted, or no price.
                (&a, "security", "2026-03-08T00:00:00Z", Json::Null, false),
                (&a, "security", "2026-03-09T00:00:00Z", json!(9), true),
                (&a, "holding", "2026-03-09T12:00:00Z", json!(8), false),
                // Before the window.
                (&b, "security", "2026-03-04T12:00:00Z", json!(4), false),
                // The window's first instant.
                (&d, "security", "2026-03-05T00:00:00Z", json!(6), false),
                // 2026-03-09 in UTC.
                (&e, "security", "2026-03-08T23:30:00-05:00", json!(7), false),
            ];
            for (n, (security_id, kind, date, close, deleted)) in rows.into_iter().enumerate() {
                put(json!({
                    "snapshot_id": format!("{t}-{n}"), "snapshot_type": kind, "security_id": security_id, "snapshot_date": date,
                    "close_price": close, "is_deleted": deleted,
                }))
                .await;
            }
            // The window is the five days before 2026-03-10: from 2026-03-05.
            let today = JsDate::parse("2026-03-10T12:00:00Z");
            let seeds = [&a, &b, &c, &d];
            let mut each = Vec::new();
            for security_id in seeds {
                each.push(get_seed_close(security_id, today).await.unwrap());
            }
            assert_eq!(each, [Some(3.0), None, None, Some(6.0)]);
            let asked = [a.clone(), b.clone(), c.clone(), d.clone(), a.clone()];
            assert_eq!(
                get_seed_closes(&asked, today).await.unwrap(),
                HashMap::from([(a.clone(), 3.0), (d.clone(), 6.0)])
            );
            assert!(get_seed_closes(&[], today).await.unwrap().is_empty());

            // The UTC day of the latest live price snapshot, with a close or not.
            assert_eq!(
                get_latest_snapshot_date(&a).await.unwrap().as_deref(),
                Some("2026-03-08")
            );
            assert_eq!(
                get_latest_snapshot_date(&e).await.unwrap().as_deref(),
                Some("2026-03-09")
            );
            assert_eq!(get_latest_snapshot_date(&c).await.unwrap(), None);
        })
    }

    #[test]
    fn a_security_is_fresh_when_a_price_snapshot_of_it_was_written_within_the_window_deleted_or_not(
    ) {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let t = tag();
            let security = |name: &str| format!("{t}-{name}");
            let hours_ago = |hours: f64| {
                JsDate::now()
                    .plus_ms(-hours * 3_600_000.0)
                    .to_iso_string()
                    .unwrap()
            };
            // (security, type, updated, deleted)
            let rows = [
                ("now", "security", None, false),
                ("deleted", "security", None, true),
                ("21h", "security", Some(hours_ago(21.0)), false),
                ("23h", "security", Some(hours_ago(23.0)), false),
                ("holding", "holding", None, false),
            ];
            for (n, (name, kind, updated, deleted)) in rows.into_iter().enumerate() {
                let mut row = obj(json!({
                    "snapshot_id": format!("{t}-{n}"), "snapshot_type": kind, "security_id": security(name),
                    "snapshot_date": "2026-03-05", "close_price": 1, "is_deleted": deleted,
                }));
                if let Some(updated) = updated {
                    row.insert("updated".into(), json!(updated));
                }
                snapshot::TABLE
                    .upsert(&row, None, None, None)
                    .await
                    .unwrap();
            }
            let asked: Vec<Json> = ["now", "deleted", "21h", "23h", "holding", "none", "now"]
                .iter()
                .map(|name| json!(security(name)))
                .collect();
            let expected: HashSet<String> = ["now", "deleted", "21h"]
                .iter()
                .map(|name| security(name))
                .collect();
            assert_eq!(get_recently_refreshed(&asked).await.unwrap(), expected);
            assert!(get_recently_refreshed(&[]).await.unwrap().is_empty());
        })
    }

    #[test]
    fn every_security_a_live_holding_references_is_listed_once() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let t = tag();
            let username = format!("held-{t}");
            let owner = user::TABLE
                .insert(
                    &obj(json!({ "username": username })),
                    Some(&["user_id"]),
                    false,
                )
                .await
                .unwrap()
                .unwrap();
            // (holding, security, deleted)
            for (holding_id, security_id, deleted) in [
                ("1", "x", false),
                ("2", "x", false),
                ("3", "y", true),
                ("4", "z", false),
            ] {
                let row = json!({
                    "holding_id": format!("{t}-{holding_id}"), "user_id": owner["user_id"], "account_id": format!("{t}-acc"),
                    "security_id": format!("{t}-{security_id}"), "is_deleted": deleted,
                });
                holding::TABLE.insert(&obj(row), None, false).await.unwrap();
            }
            let held = get_held_security_ids().await.unwrap();
            let mut mine: Vec<&str> = held
                .iter()
                .filter_map(Json::as_str)
                .filter(|id| id.starts_with(&t))
                .collect();
            mine.sort();
            assert_eq!(mine, [format!("{t}-x"), format!("{t}-z")]);
        })
    }
}
