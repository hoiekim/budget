//! `get_monthly_balances`, `get_holdings_value` and
//! `get_investment_performance`: the figures the app's account chart, holdings
//! table and performance widget show, worked out on the server by the Rust
//! port of the app's calculations (`crate::calculation`) from the cached
//! inputs (`crate::server::calculation_inputs`).

use regex::Regex;
use serde_json::{json, Map, Value};
use std::sync::LazyLock;

use super::tools::{only_arguments, read_only, string_argument, ToolResult};
use crate::calculation::benchmark::{performance, Divergent, Performance, Rate, Window, BENCHMARK_HISTORY};
use crate::calculation::holdings::{earnings_for_period, HoldingsValueData};
use crate::calculation::portfolio::PortfolioInputs;
use crate::calculation::view_date::{Interval, ViewDate};
use crate::common::constants::BENCHMARK_TICKER;
use crate::common::date::{get_year_month_string, local_date};
use crate::js::JsDate;
use crate::server::calculation_inputs::{portfolio_inputs, PortfolioFigures};
use crate::server::database::models::MaskedUser;

static MONTH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\d{4})-(0[1-9]|1[0-2])$").unwrap());

/// How many months `get_monthly_balances` gives without a start.
const DEFAULT_MONTHS: u32 = 12;

pub fn definitions() -> Vec<Value> {
    let month = |what: &str| json!({ "type": "string", "pattern": "^\\d{4}-\\d{2}$", "description": what });
    let account_id = json!({ "type": "string", "description": "Only this account, as list_accounts gives it." });
    vec![
        json!({
            "name": "get_monthly_balances",
            "title": "Get monthly balances",
            "description": "Each account's balance at the end of each month, as the app's account chart works it out: \
                from the balances the account recorded, its holdings' value, or its transactions counted back from \
                today's balance, as the account's chart settings say. The current month's is today's balance. A \
                month the app has no balance for is left out.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "start_month": month(&format!("First month, YYYY-MM (default {} months before end_month).", DEFAULT_MONTHS - 1)),
                    "end_month": month("Last month, YYYY-MM (default this month)."),
                    "account_id": account_id,
                },
                "additionalProperties": false,
            },
            "annotations": read_only(),
        }),
        json!({
            "name": "get_holdings_value",
            "title": "Get holdings value",
            "description": "What each investment holding was worth at the end of a month, as the app's holdings table \
                shows it: quantity, price, value and cost basis from the month's latest holding record, priced from \
                the month's security prices where the record has none, and positions worked out from trades for \
                accounts that record trades. cost_basis_estimated is true where the app estimated the cost from \
                trades because none was recorded; unrealized_gain is value minus cost basis. With since, each \
                holding also has its value at the end of that month and the change from then. Totals are null when \
                a holding has no cost basis.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "month": month("A month, YYYY-MM (default this month)."),
                    "since": month("An earlier month, YYYY-MM, to compare with."),
                    "account_id": account_id,
                },
                "additionalProperties": false,
            },
            "annotations": read_only(),
        }),
        json!({
            "name": "get_investment_performance",
            "title": "Get investment performance",
            "description": format!("How investment accounts' holdings did over the last year, three years or all \
                their history, against the same money put in {BENCHMARK_TICKER}, as the app's performance widget \
                shows it. Cash is left out. Rates are fractions (0.05 is 5%): cumulative over the window and \
                annualized (null where the window is under six months). money_weighted counts when money went in \
                and out, and gain is its dollars; time_weighted leaves the timing out. benchmark is what \
                {BENCHMARK_TICKER} did with the same deposits and withdrawals, and difference is money_weighted \
                minus it. window_start is later than asked when the accounts' data starts later. \
                excluded_holdings are shares the holding records show but no trade explains, valued at the window's \
                end and left out of the return; unexplained_trades are shares the trades show but the holdings \
                don't. Answers null when the accounts have no investment data in the window."),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "window": { "type": "string", "enum": ["1Y", "3Y", "All"], "description": "The last year (default), three years, or all of it." },
                    "month": month("The window ends at the end of this month, YYYY-MM, or today if sooner (default this month)."),
                    "account_id": { "type": "string", "description": "Only this account, as list_accounts gives it (default every account together)." },
                },
                "additionalProperties": false,
            },
            "annotations": read_only(),
        }),
    ]
}

/// A `YYYY-MM` argument, from 1900.
fn month_argument(arguments: &Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match string_argument(arguments, key)? {
        Some(month) if !MONTH.is_match(&month) || month.as_str() < "1900" => Err(format!("{key} must be YYYY-MM, a year from 1900.")),
        month => Ok(month),
    }
}

fn account_argument(arguments: &Map<String, Value>) -> Result<Option<String>, String> {
    Ok(string_argument(arguments, "account_id")?.filter(|id| !id.is_empty()))
}

/// The month `months` before `month`, both `YYYY-MM`.
fn months_before(month: &str, months: u32) -> String {
    let year: i64 = month[..4].parse().unwrap_or(0);
    let index = year * 12 + month[5..].parse::<i64>().unwrap_or(1) - 1 - i64::from(months);
    format!("{:04}-{:02}", index.div_euclid(12).max(0), index.rem_euclid(12) + 1)
}

/// The last moment of `month`, `YYYY-MM`, in the server's time zone.
fn end_of(month: &str) -> JsDate {
    ViewDate::new(Interval::Month, local_date(&format!("{month}-01"))).end_date()
}

/// What `get_monthly_balances` was asked for.
#[derive(Clone, Debug, PartialEq)]
pub struct MonthlyBalancesQuery {
    pub start_month: String,
    pub end_month: String,
    pub account_id: Option<String>,
}

impl MonthlyBalancesQuery {
    /// `this_month` is `YYYY-MM`, for the defaults.
    pub fn parse(arguments: &Map<String, Value>, this_month: &str) -> Result<MonthlyBalancesQuery, String> {
        only_arguments(arguments, "get_monthly_balances", &["start_month", "end_month", "account_id"])?;
        let end_month = month_argument(arguments, "end_month")?.unwrap_or_else(|| this_month.to_string());
        let start_month = month_argument(arguments, "start_month")?.unwrap_or_else(|| months_before(&end_month, DEFAULT_MONTHS - 1));
        if end_month < start_month {
            return Err("start_month must not be after end_month.".to_string());
        }
        Ok(MonthlyBalancesQuery { start_month, end_month, account_id: account_argument(arguments)? })
    }
}

/// What `get_holdings_value` was asked for.
#[derive(Clone, Debug, PartialEq)]
pub struct HoldingsQuery {
    pub month: String,
    pub since: Option<String>,
    pub account_id: Option<String>,
}

impl HoldingsQuery {
    pub fn parse(arguments: &Map<String, Value>, this_month: &str) -> Result<HoldingsQuery, String> {
        only_arguments(arguments, "get_holdings_value", &["month", "since", "account_id"])?;
        let month = month_argument(arguments, "month")?.unwrap_or_else(|| this_month.to_string());
        let since = month_argument(arguments, "since")?;
        if since.as_ref().is_some_and(|since| *since >= month) {
            return Err("since must be before month.".to_string());
        }
        Ok(HoldingsQuery { month, since, account_id: account_argument(arguments)? })
    }
}

/// What `get_investment_performance` was asked for.
#[derive(Clone, Debug, PartialEq)]
pub struct PerformanceQuery {
    pub window: Window,
    pub month: String,
    pub account_id: Option<String>,
}

impl PerformanceQuery {
    pub fn parse(arguments: &Map<String, Value>, this_month: &str) -> Result<PerformanceQuery, String> {
        only_arguments(arguments, "get_investment_performance", &["window", "month", "account_id"])?;
        let window = match string_argument(arguments, "window")? {
            None => Window::OneYear,
            Some(text) => Window::parse(&text).ok_or("window must be 1Y, 3Y or All.")?,
        };
        let month = month_argument(arguments, "month")?.unwrap_or_else(|| this_month.to_string());
        Ok(PerformanceQuery { window, month, account_id: account_argument(arguments)? })
    }
}

/// Round to cents, so sums of floats read as the app shows them.
fn amount(value: f64) -> Value {
    number((value * 100.0).round() / 100.0)
}

fn optional_amount(value: Option<f64>) -> Value {
    value.map_or(Value::Null, amount)
}

/// A rate to four decimal places: 0.1234 is 12.34%, as the app rounds it.
fn rate(value: Option<f64>) -> Value {
    value.map_or(Value::Null, |value| number((value * 10_000.0).round() / 10_000.0))
}

/// `value` as JSON, a whole number without a fraction, as JavaScript writes it.
fn number(value: f64) -> Value {
    if !value.is_finite() {
        Value::Null
    } else if value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
        json!(value as i64)
    } else {
        json!(value)
    }
}

/// A quantity of shares, which may have more than two decimal places.
fn shares(value: Option<f64>) -> Value {
    value.map_or(Value::Null, |value| number((value * 1e8).round() / 1e8))
}

/// The refusal for an account the inputs don't have.
fn unknown_account(inputs: &PortfolioInputs, account_id: &Option<String>) -> Option<String> {
    let id = account_id.as_ref()?;
    (!inputs.accounts.contains_key(id)).then(|| format!("No account {id}: use an id from list_accounts."))
}

/// Runs `answer` on the user's figures, off the async workers: the first call
/// after a write works out every holding's history.
async fn with_figures<F>(user: &MaskedUser, account_id: &Option<String>, answer: F) -> ToolResult
where
    F: FnOnce(&PortfolioInputs, &PortfolioFigures, JsDate) -> Value + Send + 'static,
{
    let cached = portfolio_inputs(user).await?;
    if let Some(message) = unknown_account(&cached.inputs, account_id) {
        return Ok(Err(message));
    }
    let value = tokio::task::spawn_blocking(move || -> anyhow::Result<Value> {
        let now = JsDate::now();
        let figures = cached.figures(now)?;
        Ok(answer(&cached.inputs, &figures, now))
    })
    .await??;
    Ok(Ok(value))
}

pub async fn get_monthly_balances(user: &MaskedUser, query: MonthlyBalancesQuery) -> ToolResult {
    let account_id = query.account_id.clone();
    with_figures(user, &account_id, move |inputs, figures, _| balances(inputs, figures, &query)).await
}

pub async fn get_holdings_value(user: &MaskedUser, query: HoldingsQuery) -> ToolResult {
    let account_id = query.account_id.clone();
    with_figures(user, &account_id, move |inputs, figures, _| holdings(inputs, &figures.holdings, &query)).await
}

pub async fn get_investment_performance(user: &MaskedUser, query: PerformanceQuery) -> ToolResult {
    let account_id = query.account_id.clone();
    with_figures(user, &account_id, move |inputs, figures, now| investment_performance(inputs, figures, &query, now)).await
}

fn account_name(inputs: &PortfolioInputs, account_id: &str) -> Value {
    inputs.accounts.get(account_id).and_then(|account| account.name.clone()).map_or(Value::Null, Value::String)
}

fn balances(inputs: &PortfolioInputs, figures: &PortfolioFigures, query: &MonthlyBalancesQuery) -> Value {
    let accounts: Vec<Value> = inputs
        .accounts
        .keys()
        .filter(|id| query.account_id.as_ref().is_none_or(|wanted| wanted == *id))
        .map(|id| {
            let mut months: Vec<(&String, f64)> = figures
                .balances
                .get(id)
                .map(|history| history.entries().filter(|(month, _)| **month >= query.start_month && **month <= query.end_month).collect())
                .unwrap_or_default();
            months.sort_by(|a, b| a.0.cmp(b.0));
            let months: Vec<Value> = months.into_iter().map(|(month, balance)| json!({ "month": month, "balance": amount(balance) })).collect();
            json!({ "account_id": id, "name": account_name(inputs, id), "months": months })
        })
        .collect();
    json!({ "start_month": query.start_month, "end_month": query.end_month, "accounts": accounts })
}

fn holdings(inputs: &PortfolioInputs, data: &HoldingsValueData, query: &HoldingsQuery) -> Value {
    // Only the asked-for account's holdings, so the totals are its own.
    let data = match &query.account_id {
        None => data.clone(),
        Some(account_id) => HoldingsValueData {
            holdings: data
                .holdings
                .iter()
                .filter(|(_, months)| months.values().next().is_some_and(|value| value.account_id == *account_id))
                .map(|(id, months)| (id.clone(), months.clone()))
                .collect(),
        },
    };
    let end = end_of(&query.month);
    let start = query.since.as_deref().map_or(end, end_of);
    let earnings = earnings_for_period(&data, start, end);
    let compared = query.since.is_some();
    let lines: Vec<Value> = earnings
        .holdings
        .iter()
        .map(|line| {
            let now = data.get(&line.holding_id, end);
            let security = inputs.securities.get(&line.security_id);
            let mut item = Map::new();
            item.insert("account_id".to_string(), json!(line.account_id));
            item.insert("account_name".to_string(), account_name(inputs, &line.account_id));
            item.insert("security_id".to_string(), json!(line.security_id));
            item.insert("ticker".to_string(), json!(security.and_then(|security| security.ticker_symbol.clone())));
            item.insert("security_name".to_string(), json!(security.and_then(|security| security.name.clone())));
            // A holding gone by `month` is still cash if it was at `since`.
            let is_cash = now.or_else(|| data.get(&line.holding_id, start)).is_some_and(|value| value.is_cash);
            item.insert("is_cash".to_string(), json!(is_cash));
            item.insert("quantity".to_string(), shares(now.and_then(|value| value.quantity)));
            item.insert("price".to_string(), now.map_or(Value::Null, |value| number(value.price)));
            item.insert("value".to_string(), amount(line.end_value));
            item.insert("cost_basis".to_string(), optional_amount(line.cost_basis));
            item.insert("cost_basis_estimated".to_string(), json!(line.cost_basis_inferred));
            item.insert("unrealized_gain".to_string(), optional_amount(line.unrealized_gain));
            if compared {
                item.insert("value_at_since".to_string(), amount(line.start_value));
                item.insert("change".to_string(), amount(line.period_return));
            }
            Value::Object(item)
        })
        .collect();
    let mut totals = Map::new();
    totals.insert("value".to_string(), amount(earnings.total_end_value));
    totals.insert("cost_basis".to_string(), optional_amount(earnings.total_cost_basis));
    totals.insert("unrealized_gain".to_string(), optional_amount(earnings.total_unrealized_gain));
    if compared {
        totals.insert("value_at_since".to_string(), amount(earnings.total_start_value));
        totals.insert("change".to_string(), amount(earnings.total_period_return));
    }
    let mut answer = Map::new();
    answer.insert("month".to_string(), json!(query.month));
    if let Some(since) = &query.since {
        answer.insert("since".to_string(), json!(since));
    }
    answer.insert("holdings".to_string(), Value::Array(lines));
    answer.insert("totals".to_string(), Value::Object(totals));
    Value::Object(answer)
}

fn investment_performance(inputs: &PortfolioInputs, figures: &PortfolioFigures, query: &PerformanceQuery, now: JsDate) -> Value {
    let account_ids: Vec<String> = match &query.account_id {
        Some(id) => vec![id.clone()],
        None => inputs.accounts.keys().cloned().collect(),
    };
    let found = performance(
        inputs,
        &figures.holding_snapshots,
        &account_ids,
        query.window,
        end_of(&query.month),
        now,
        Some(&BENCHMARK_HISTORY),
    );
    let window = match query.window {
        Window::OneYear => "1Y",
        Window::ThreeYears => "3Y",
        Window::All => "All",
    };
    let performance = found.map_or(Value::Null, |found| performance_figures(inputs, &found));
    json!({ "window": window, "month": query.month, "account_id": query.account_id, "performance": performance })
}

fn performance_figures(inputs: &PortfolioInputs, found: &Performance) -> Value {
    // The widget hides the yearly figures for a window under six months.
    let yearly = |value: Option<f64>| if found.suppress_annualized { Value::Null } else { rate(value) };
    let rates = |rate_of: &Rate| {
        if rate_of.ok {
            json!({ "cumulative": rate(rate_of.cumulative), "annualized": yearly(rate_of.annualized) })
        } else {
            Value::Null
        }
    };
    let mut money_weighted = rates(&found.money_weighted);
    if let Value::Object(item) = &mut money_weighted {
        item.insert("gain".to_string(), optional_amount(found.money_weighted_gain));
    }
    let benchmark = found.benchmark.map_or(Value::Null, |(cumulative, annualized)| {
        json!({
            "ticker": BENCHMARK_TICKER,
            "cumulative": rate(Some(cumulative)),
            "annualized": yearly(Some(annualized)),
            "gain": optional_amount(found.benchmark_gain),
        })
    });
    let difference = if found.gap.is_some() || found.gap_dollars.is_some() {
        json!({ "cumulative": rate(found.gap), "annualized": yearly(found.gap_annualized), "dollars": optional_amount(found.gap_dollars) })
    } else {
        Value::Null
    };
    let securities = |entries: &[Divergent]| -> Vec<Value> {
        entries
            .iter()
            .map(|entry| {
                let security = inputs.securities.get(&entry.security_id);
                json!({
                    "security_id": entry.security_id,
                    "ticker": security.and_then(|security| security.ticker_symbol.clone()),
                    "quantity": shares(Some(entry.delta_quantity)),
                    "value": amount(entry.delta_value),
                })
            })
            .collect()
    };
    json!({
        "window_start": found.window_start,
        "window_end": found.window_end,
        "window_shortened": found.is_clamped,
        "start_value": amount(found.start_value),
        "end_value": amount(found.end_value),
        "money_weighted": money_weighted,
        "time_weighted": rates(&found.time_weighted),
        "benchmark": benchmark,
        "difference": difference,
        "excluded_holdings": {
            "value": amount(found.divergence.excluded_value),
            "securities": securities(&found.divergence.holding_excess),
        },
        "unexplained_trades": {
            "value": amount(found.divergence.transaction_excess_value),
            "securities": securities(&found.divergence.transaction_excess),
        },
    })
}

/// This month as `YYYY-MM` in the server's time zone, the one the calculations use.
pub fn this_month() -> String {
    get_year_month_string(JsDate::now())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calculation::portfolio::PortfolioRows;
    use crate::server::calculation_inputs::CachedPortfolio;

    fn args(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    /// A brokerage account that bought 10 shares of x at $5 on 2025-01-02 and
    /// recorded them at $5.50 in December and $6 in January, and a savings account.
    fn portfolio() -> CachedPortfolio {
        let rows = PortfolioRows {
            accounts: vec![
                json!({ "account_id": "a", "name": "Brokerage", "custom_name": " ", "balances": { "current": 60 },
                    "graphOptions": { "useSnapshots": false, "useTransactions": false } }),
                json!({ "account_id": "b", "name": "Bank", "custom_name": "Savings", "balances": { "current": 500 } }),
            ],
            transactions: vec![json!({ "transaction_id": "t", "account_id": "b", "date": "2026-02-03", "amount": -100 })],
            investment_transactions: vec![json!({ "investment_transaction_id": "i", "account_id": "a", "security_id": "x",
                "type": "buy", "subtype": "buy", "date": "2025-01-02", "quantity": 10, "price": 5, "amount": 50 })],
            snapshots: vec![
                json!({ "snapshot": { "snapshot_id": "g", "date": "2025-12-20" },
                    "holding": { "account_id": "a", "security_id": "x", "quantity": 10, "institution_price": 5.5 } }),
                json!({ "snapshot": { "snapshot_id": "h", "date": "2026-01-20" },
                    "holding": { "account_id": "a", "security_id": "x", "quantity": 10, "institution_price": 6 } }),
            ],
            securities: vec![json!({ "security_id": "x", "name": "Example Fund", "ticker_symbol": "EXF", "type": "etf" })],
        };
        CachedPortfolio::new(PortfolioInputs::from_rows(&rows))
    }

    fn now() -> JsDate {
        JsDate::from_local_ymd(2026, 2, 10)
    }

    #[test]
    fn parses_the_months_and_window() {
        let balances = MonthlyBalancesQuery::parse(&args(json!({})), "2026-03").unwrap();
        assert_eq!((balances.start_month.as_str(), balances.end_month.as_str()), ("2025-04", "2026-03"));
        let balances = MonthlyBalancesQuery::parse(&args(json!({ "end_month": "2026-01", "account_id": "" })), "2026-03").unwrap();
        assert_eq!((balances.start_month.as_str(), balances.account_id), ("2025-02", None));
        assert!(MonthlyBalancesQuery::parse(&args(json!({ "start_month": "2026-04" })), "2026-03").is_err());
        assert!(MonthlyBalancesQuery::parse(&args(json!({ "end_month": "2026-3" })), "2026-03").is_err());
        assert!(HoldingsQuery::parse(&args(json!({ "since": "2026-03" })), "2026-03").is_err());
        assert_eq!(HoldingsQuery::parse(&args(json!({ "since": "2025-12" })), "2026-03").unwrap().since.as_deref(), Some("2025-12"));
        let performance = PerformanceQuery::parse(&args(json!({})), "2026-03").unwrap();
        assert_eq!((performance.window, performance.month.as_str()), (Window::OneYear, "2026-03"));
        assert_eq!(PerformanceQuery::parse(&args(json!({ "window": "All" })), "2026-03").unwrap().window, Window::All);
        assert_eq!(
            PerformanceQuery::parse(&args(json!({ "window": "5Y" })), "2026-03"),
            Err("window must be 1Y, 3Y or All.".to_string())
        );
        assert_eq!(
            PerformanceQuery::parse(&args(json!({ "months": "2026-03" })), "2026-03"),
            Err("Unknown argument: months. get_investment_performance takes window, month and account_id.".to_string())
        );
        assert_eq!(months_before("2026-01", 1), "2025-12");
        assert_eq!(months_before("2026-12", 11), "2026-01");
    }

    #[test]
    fn an_unknown_account_is_refused() {
        let cached = portfolio();
        assert_eq!(unknown_account(&cached.inputs, &Some("a".to_string())), None);
        assert_eq!(unknown_account(&cached.inputs, &None), None);
        assert_eq!(
            unknown_account(&cached.inputs, &Some("z".to_string())),
            Some("No account z: use an id from list_accounts.".to_string())
        );
    }

    #[test]
    fn balances_count_back_from_today_by_month() {
        let cached = portfolio();
        let figures = cached.figures(now()).unwrap();
        let query = MonthlyBalancesQuery::parse(&args(json!({ "start_month": "2026-01", "account_id": "b" })), "2026-02").unwrap();
        let answer = balances(&cached.inputs, &figures, &query);
        let savings = &answer["accounts"][0];
        assert_eq!(answer["accounts"].as_array().unwrap().len(), 1);
        assert_eq!(savings["name"], "Savings");
        // $100 came in on Feb 3, so January ended $100 lower than today.
        assert_eq!(savings["months"], json!([{ "month": "2026-01", "balance": 400 }, { "month": "2026-02", "balance": 500 }]));
    }

    #[test]
    fn holdings_are_valued_with_their_estimated_cost() {
        let cached = portfolio();
        let figures = cached.figures(now()).unwrap();
        let query = HoldingsQuery::parse(&args(json!({ "month": "2026-01", "since": "2025-12" })), "2026-02").unwrap();
        let answer = holdings(&cached.inputs, &figures.holdings, &query);
        let holding = &answer["holdings"][0];
        assert_eq!(answer["holdings"].as_array().unwrap().len(), 1);
        assert_eq!((holding["account_name"].clone(), holding["ticker"].clone()), (json!("Brokerage"), json!("EXF")));
        assert_eq!((holding["quantity"].clone(), holding["price"].clone(), holding["value"].clone()), (json!(10), json!(6), json!(60)));
        assert_eq!((holding["cost_basis"].clone(), holding["cost_basis_estimated"].clone()), (json!(50), json!(true)));
        assert_eq!(holding["unrealized_gain"], json!(10));
        assert_eq!((holding["value_at_since"].clone(), holding["change"].clone()), (json!(55), json!(5)));
        assert_eq!(answer["totals"], json!({ "value": 60, "cost_basis": 50, "unrealized_gain": 10, "value_at_since": 55, "change": 5 }));

        let other = HoldingsQuery::parse(&args(json!({ "month": "2026-01", "account_id": "b" })), "2026-02").unwrap();
        let answer = holdings(&cached.inputs, &figures.holdings, &other);
        assert_eq!(answer["holdings"], json!([]));
        assert!(answer.get("since").is_none() && answer["totals"].get("change").is_none());
    }

    #[test]
    fn cash_sold_off_before_the_month_is_still_cash() {
        let rows = PortfolioRows {
            accounts: vec![json!({ "account_id": "a", "name": "Brokerage", "balances": { "current": 0 } })],
            snapshots: vec![json!({ "snapshot": { "snapshot_id": "g", "date": "2025-12-20" },
                "holding": { "account_id": "a", "security_id": "c", "quantity": 500, "institution_price": 1 } })],
            securities: vec![json!({ "security_id": "c", "name": "Cash", "ticker_symbol": "CUR:USD", "type": "cash" })],
            ..Default::default()
        };
        let cached = CachedPortfolio::new(PortfolioInputs::from_rows(&rows));
        let figures = cached.figures(now()).unwrap();
        let query = HoldingsQuery::parse(&args(json!({ "month": "2026-01", "since": "2025-12" })), "2026-02").unwrap();
        let answer = holdings(&cached.inputs, &figures.holdings, &query);
        assert_eq!(
            answer["holdings"],
            json!([{ "account_id": "a", "account_name": "Brokerage", "security_id": "c", "ticker": "CUR:USD", "security_name": "Cash",
                "is_cash": true, "quantity": null, "price": null, "value": 0, "cost_basis": 500, "cost_basis_estimated": false,
                "unrealized_gain": -500, "value_at_since": 500, "change": -500 }])
        );
    }

    #[test]
    fn performance_is_measured_against_the_benchmark() {
        let cached = portfolio();
        let figures = cached.figures(now()).unwrap();
        let query = PerformanceQuery::parse(&args(json!({ "month": "2025-12" })), "2026-02").unwrap();
        let answer = investment_performance(&cached.inputs, &figures, &query, now());
        let found = &answer["performance"];
        assert_eq!((answer["window"].clone(), found["window_end"].clone()), (json!("1Y"), json!("2025-12-31")));
        // The year asked for starts before the first trade.
        assert_eq!(found["window_shortened"], true);
        assert_eq!(found["benchmark"]["ticker"], BENCHMARK_TICKER);
        assert!(found["money_weighted"]["cumulative"].is_number());
        assert!(found["excluded_holdings"]["securities"].is_array());

        let before = PerformanceQuery::parse(&args(json!({ "month": "2024-06", "account_id": "a" })), "2026-02").unwrap();
        assert_eq!(investment_performance(&cached.inputs, &figures, &before, now())["performance"], Value::Null);
    }
}
