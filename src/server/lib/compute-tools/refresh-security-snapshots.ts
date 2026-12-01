import { getDateString, getSquashedDateString, JSONSecurity, JSONSecuritySnapshot } from "common";
import {
  pool,
  polygon,
  upsertSnapshots,
  upsertSecurities,
  searchSecurities,
  searchSecuritiesById,
  marketData,
  logger,
  CLOSE_PRICE,
  SECURITY_ID,
  SNAPSHOT_DATE,
  SNAPSHOT_TYPE,
  UPDATED,
} from "server";
import {
  BENCHMARK_HISTORY_THROUGH,
  BENCHMARK_TICKER,
  HOLDINGS,
  SNAPSHOTS,
} from "common/constants";


export interface RefreshSecuritySnapshotsResult {
  /** Securities for which a fresh snapshot was written this run. */
  refreshed: number;
  /** Securities skipped because a non-stale snapshot already exists. */
  fresh: number;
  /** Securities skipped because they are cash-equivalents. */
  cash: number;
  /** Polygon returned `no_data` (untracked / delisted / out-of-plan window). */
  empty: number;
  /** Polygon API or upsert errors. */
  errors: number;
  /** Fetched closes rejected by the write-time sanity gate. */
  anomalous: number;
}

/**
 * Skip-window for the per-security cadence gate. If any security_snapshot
 * for a given security has been written or updated within this window,
 * the polygon refresh is skipped this cycle. The window is wider than
 * the hourly cron cadence so most cycles skip without burning an API
 * call, but narrow enough that a missed mid-day update only delays a
 * fresh price by ~one day.
 */
const REFRESH_SKIP_WINDOW_HOURS = 22;

/** The id of the benchmark's security row when no provider has written one. */
export const BENCHMARK_SECURITY_ID = `benchmark-${BENCHMARK_TICKER}`;

const isCash = (security: Pick<JSONSecurity, "ticker_symbol" | "type">) =>
  security.type === "cash" || !!security.ticker_symbol?.startsWith("CUR:");

/**
 * The benchmark's security row: the latest one with its ticker, or one
 * written for it when there is none, so its prices sync to every user
 * whether or not anyone holds it.
 */
const getBenchmarkSecurityId = async (): Promise<string | null> => {
  const existing = (await searchSecurities({ ticker_symbol: BENCHMARK_TICKER })).find((s) => !isCash(s));
  if (existing) return existing.security_id;
  const [written] = await upsertSecurities([
    {
      security_id: BENCHMARK_SECURITY_ID,
      ticker_symbol: BENCHMARK_TICKER,
      name: "Vanguard S&P 500 ETF",
      iso_currency_code: "USD",
      type: "etf",
      close_price: null,
      close_price_as_of: null,
      isin: null,
      cusip: null,
      sedol: null,
      institution_security_id: null,
      institution_id: null,
      proxy_security_id: null,
      is_cash_equivalent: null,
      update_datetime: null,
      unofficial_currency_code: null,
      market_identifier_code: null,
      sector: null,
      industry: null,
      option_contract: null,
      fixed_income: null,
    },
  ]);
  return written && written.status < 400 ? BENCHMARK_SECURITY_ID : null;
};

interface Close {
  price: number;
  tradingDate: string;
}

const securitySnapshotOf = (security: JSONSecurity, { price, tradingDate }: Close): JSONSecuritySnapshot => {
  const tradingDateObj = new Date(`${tradingDate}T12:00:00Z`);
  return {
    snapshot: {
      snapshot_id: `${security.security_id}-${getSquashedDateString(tradingDateObj)}`,
      date: tradingDateObj.toISOString(),
    },
    security: {
      security_id: security.security_id,
      ticker_symbol: security.ticker_symbol,
      close_price: price,
      close_price_as_of: getDateString(tradingDateObj),
      // The rest of JSONSecurity is left null — the snapshot row only
      // carries security_id + close_price; the canonical securities row
      // is untouched.
      name: null,
      iso_currency_code: null,
      isin: null,
      cusip: null,
      sedol: null,
      institution_security_id: null,
      institution_id: null,
      proxy_security_id: null,
      is_cash_equivalent: null,
      type: null,
      update_datetime: null,
      unofficial_currency_code: null,
      market_identifier_code: null,
      sector: null,
      industry: null,
      option_contract: null,
      fixed_income: null,
    },
  };
};

const shiftDay = (date: string, days: number) => {
  const shifted = new Date(`${date}T12:00:00Z`);
  shifted.setUTCDate(shifted.getUTCDate() + days);
  return shifted.toISOString().slice(0, 10);
};

/** The date of a security's latest live price snapshot, YYYY-MM-DD. */
const getLatestSnapshotDate = async (security_id: string): Promise<string | null> => {
  const latest = await pool.query<{ date: string | null }>(
    `SELECT to_char(MAX(snapshot_date) AT TIME ZONE 'UTC', 'YYYY-MM-DD') AS date
     FROM ${SNAPSHOTS}
     WHERE ${SECURITY_ID} = $1
       AND ${SNAPSHOT_TYPE} = 'security'
       AND (is_deleted IS NULL OR is_deleted = FALSE)`,
    [security_id],
  );
  return latest.rows[0]?.date ?? null;
};

/**
 * Maximum single-step close-price move the write-time sanity gate accepts,
 * as a ratio against the previous close. Generous on purpose: real
 * volatility and thin instruments never trip a 20x bound. Stored closes are
 * not split-adjusted, so a large reverse split can trip it; the seed-age
 * bound below is what lets the gate recover from that.
 */
export const MAX_SINGLE_STEP_RATIO = 20;

/**
 * How many days before today a stored close may be and still seed the gate.
 * An older close, or a wrong one that keeps every fetched close rejected,
 * ages out of the window and the next fetched close re-seeds the chain, so a
 * security is never frozen for longer than this. The window is counted from
 * today, not from the first fetched date: the benchmark's range starts the
 * day after its latest stored close, so a window counted from there would
 * never let that close age out.
 */
export const MAX_SEED_AGE_DAYS = 5;

/**
 * Whether a fetched close is implausible: zero or less on its own, or more
 * than `MAX_SINGLE_STEP_RATIO` away from a positive previous close in
 * either direction. A previous close of zero or less carries no ratio
 * information, so no positive close is anomalous against it.
 */
export const isAnomalousClose = (fetched: number, previous: number | null): boolean => {
  if (!(fetched > 0)) return true;
  if (previous == null || !(previous > 0)) return false;
  return fetched < previous / MAX_SINGLE_STEP_RATIO || fetched > previous * MAX_SINGLE_STEP_RATIO;
};

/**
 * The most recent stored close for a security dated on or after `since`
 * (YYYY-MM-DD), or null when it has none in that window.
 */
const getRecentStoredClose = async (security_id: string, since: string): Promise<number | null> => {
  const latest = await pool.query<{ close_price: number | null }>(
    `SELECT ${CLOSE_PRICE}
     FROM ${SNAPSHOTS}
     WHERE ${SECURITY_ID} = $1
       AND ${SNAPSHOT_TYPE} = 'security'
       AND ${CLOSE_PRICE} IS NOT NULL
       AND ${SNAPSHOT_DATE} >= $2::date
       AND (is_deleted IS NULL OR is_deleted = FALSE)
     ORDER BY ${SNAPSHOT_DATE} DESC
     LIMIT 1`,
    [security_id, since],
  );
  return latest.rows[0]?.close_price ?? null;
};

/**
 * The stored close the gate judges a new close for `security_id` against:
 * the newest one dated no more than `MAX_SEED_AGE_DAYS` before `today`, or
 * null when there is none.
 */
export const getSeedClose = (security_id: string, today: Date): Promise<number | null> =>
  getRecentStoredClose(security_id, shiftDay(getDateString(today), -MAX_SEED_AGE_DAYS));

/**
 * {@link getSeedClose} for many securities in one query: each id that has a
 * seed, mapped to it.
 */
export const getSeedCloses = async (security_ids: string[], today: Date): Promise<Map<string, number>> => {
  const seeds = new Map<string, number>();
  if (security_ids.length === 0) return seeds;
  const latest = await pool.query<{ security_id: string; close_price: number }>(
    `SELECT DISTINCT ON (${SECURITY_ID}) ${SECURITY_ID}, ${CLOSE_PRICE}
     FROM ${SNAPSHOTS}
     WHERE ${SECURITY_ID} = ANY($1::text[])
       AND ${SNAPSHOT_TYPE} = 'security'
       AND ${CLOSE_PRICE} IS NOT NULL
       AND ${SNAPSHOT_DATE} >= $2::date
       AND (is_deleted IS NULL OR is_deleted = FALSE)
     ORDER BY ${SECURITY_ID}, ${SNAPSHOT_DATE} DESC`,
    [security_ids, shiftDay(getDateString(today), -MAX_SEED_AGE_DAYS)],
  );
  for (const row of latest.rows) seeds.set(row.security_id, row.close_price);
  return seeds;
};

/**
 * The closes to write for a security: the latest trading day's. The
 * benchmark also gets every settled trading day since its last snapshot, or
 * since the static history's last row when it has none, so a window can
 * start on any day. Those come from one range request ending yesterday,
 * since Polygon refuses a range that lies wholly in its current day. A range
 * reaching back past the plan's history comes back with the bars the plan
 * covers. When there is nothing to fill, the range is empty (a weekend), or
 * Polygon refuses it for the plan (the server's date running ahead of
 * Polygon's), only the latest close is written. A failure that may pass (a
 * server or network error) writes nothing, so the next pass asks for the
 * whole range again.
 */
const getClosesToWrite = async (
  security: JSONSecurity,
  benchmark: string | null,
  today: Date,
): Promise<polygon.PolygonResult<Close[]>> => {
  const ticker = security.ticker_symbol!;
  const latest = async (): Promise<polygon.PolygonResult<Close[]>> => {
    const fetched = await marketData.getLatestClosePriceOnOrBeforeWithFallback(ticker, today, {
      securityType: security.type,
    });
    return fetched.success ? { success: true, data: [fetched.data] } : fetched;
  };
  if (security.security_id !== benchmark) return latest();
  const from = shiftDay((await getLatestSnapshotDate(security.security_id)) ?? BENCHMARK_HISTORY_THROUGH, 1);
  const to = shiftDay(getDateString(today), -1);
  if (from > to) return latest();
  const range = await polygon.getDailyCloses(ticker, from, to, { securityType: security.type });
  const settled = range.success || range.error === "no_data" || range.error === "plan_limit";
  return range.success || !settled ? range : latest();
};

/**
 * For every security currently referenced by a non-deleted holding row,
 * and for the benchmark (`BENCHMARK_TICKER`), ensure a `security_snapshot`
 * exists for the latest trading day that polygon can serve. Designed to
 * ride the existing hourly `scheduledSync` loop.
 *
 * Per-security cadence is enforced by one batched pre-flight SELECT
 * against `snapshots.updated`, run once for the whole pass over
 * exactly the securities the loop would gate — if any security_snapshot
 * for a security was touched within the last
 * `REFRESH_SKIP_WINDOW_HOURS`, the polygon call is skipped. This keeps
 * steady-state runs at one SELECT total (no polygon calls) and bounds
 * the polygon load to roughly one call per security per day in the
 * limit, instead of paying one round trip per security to decide
 * nothing needs doing. A pass that writes nothing for a security (no
 * data, an error, or every close rejected by the sanity gate) leaves its
 * `updated` where it was, so that security is asked again every hour
 * until a close is written. A ratio rejection ends once the stored seed
 * is more than `MAX_SEED_AGE_DAYS` old; a ticker that keeps pricing at
 * zero or less is asked every hour for as long as it is held.
 *
 * Provider-synced securities go through `upsertSecuritiesWithSnapshots`
 * during sync, which writes a snapshot with `updated = CURRENT_TIMESTAMP`
 * (Plaid's dated by `close_price_as_of`, in this job's id format) — those
 * rows are early-outed here by the same cadence gate.
 *
 * Cash-equivalents (`type='cash'` or `ticker_symbol` starting with
 * `CUR:`) are skipped — polygon does not price them.
 */
export const refreshActiveSecuritySnapshots = async (now = new Date()): Promise<RefreshSecuritySnapshotsResult> => {
  const result: RefreshSecuritySnapshotsResult = {
    refreshed: 0,
    fresh: 0,
    cash: 0,
    empty: 0,
    errors: 0,
    anomalous: 0,
  };

  const rows = await pool.query<{ security_id: string }>(
    `SELECT DISTINCT ${SECURITY_ID}
     FROM ${HOLDINGS}
     WHERE (is_deleted IS NULL OR is_deleted = FALSE)
       AND ${SECURITY_ID} IS NOT NULL`,
  );
  const benchmark = await getBenchmarkSecurityId();
  const security_ids = [...new Set([...rows.rows.map((r) => r.security_id), benchmark])].filter(
    (id): id is string => !!id,
  );
  if (security_ids.length === 0) return result;

  const securities = await searchSecuritiesById(security_ids);
  const today = now;

  // One batched cadence gate for the whole pass, over exactly the
  // securities the loop would gate: cash and tickerless rows `continue`
  // before the gate, so including their ids would pay for rows the loop
  // never checks. When no security is gate-eligible the query is skipped
  // entirely, so a pass with nothing to gate costs no round trip here.
  const gateIds = securities
    .filter((s) => s.ticker_symbol && !isCash(s))
    .map((s) => s.security_id);
  const fresh = new Set<string>();
  if (gateIds.length > 0) {
    const recent = await pool.query<{ security_id: string }>(
      `SELECT DISTINCT ${SECURITY_ID} FROM ${SNAPSHOTS}
       WHERE ${SECURITY_ID} = ANY($1::text[])
         AND ${SNAPSHOT_TYPE} = 'security'
         AND ${UPDATED} > NOW() - INTERVAL '${REFRESH_SKIP_WINDOW_HOURS} hours'`,
      [gateIds],
    );
    for (const row of recent.rows) fresh.add(row.security_id);
  }

  for (const security of securities) {
    const { security_id, ticker_symbol } = security;
    if (!ticker_symbol) continue;
    if (isCash(security)) {
      result.cash++;
      continue;
    }

    // Batched cadence gate (one query for the whole pass, above). If any
    // security_snapshot for this security was touched in the last
    // `REFRESH_SKIP_WINDOW_HOURS`, skip the polygon call. The gate
    // also rate-limits the "soft-deleted snapshot" loop — a
    // soft-delete sets `updated` to NOW(), so the gate skips it until
    // the window expires.
    if (fresh.has(security_id)) {
      result.fresh++;
      continue;
    }

    const closes = await getClosesToWrite(security, benchmark, today);
    if (!closes.success) {
      if (closes.error === "no_data") result.empty++;
      else result.errors++;
      continue;
    }

    const firstTradingDate = closes.data[0]?.tradingDate;
    let previous = firstTradingDate
      ? await getSeedClose(security_id, today)
      : null;
    const kept: Close[] = [];
    for (const close of closes.data) {
      if (isAnomalousClose(close.price, previous)) {
        result.anomalous++;
        logger.warn("refreshActiveSecuritySnapshots: anomalous close rejected", {
          security_id,
          polygon_ticker: polygon.toPolygonTicker(ticker_symbol, security.type),
          tradingDate: close.tradingDate,
          fetchedClose: close.price,
          previousClose: previous,
        });
        continue;
      }
      kept.push(close);
      previous = close.price;
    }
    if (kept.length === 0) continue;

    // `upsertSnapshots` catches per-snapshot errors internally and
    // returns one `UpsertResult { status }` per row instead of throwing.
    // A 4xx / 5xx status means the row didn't land.
    const upserted = await upsertSnapshots(kept.map((close) => securitySnapshotOf(security, close)));
    const failed = upserted.filter((r) => !r || r.status >= 400);
    if (failed.length > 0 || upserted.length === 0) {
      logger.error("refreshActiveSecuritySnapshots: upsert failed", {
        security_id,
        tradingDates: kept.map((c) => c.tradingDate),
        statuses: failed.map((r) => r?.status),
      });
      result.errors++;
    } else {
      result.refreshed++;
    }
  }

  return result;
};
