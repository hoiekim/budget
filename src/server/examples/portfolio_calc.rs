//! The Rust side of the portfolio conformance check
//! (`scripts/portfolio-conformance.test.ts`): reads cases as JSON on stdin,
//! runs the account, holding and performance calculations on each, and
//! prints what the TypeScript side prints for the same cases, as JSON.
//!
//! A case is `{ now, rows: { accounts, transactions, investment_transactions,
//! snapshots, securities }, periods: [[start, end]], views: [{ accountIds,
//! window, viewEnd, benchmark }] }`, times in milliseconds. Dates are local
//! to `TZ`.

use std::io::Read;

use budget_server::calculation::accounts::balance_data;
use budget_server::calculation::benchmark::{performance, Divergent, Rate, Window, BENCHMARK_HISTORY};
use budget_server::calculation::holdings::{earnings_for_period, holdings_value_data, with_derived_holding_snapshots};
use budget_server::calculation::portfolio::{PortfolioInputs, PortfolioRows};
use budget_server::js::JsDate;
use serde_json::{json, Value};

fn rows_of(rows: &Value) -> PortfolioRows {
    let list = |key: &str| rows.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
    PortfolioRows {
        accounts: list("accounts"),
        transactions: list("transactions"),
        investment_transactions: list("investment_transactions"),
        snapshots: list("snapshots"),
        securities: list("securities"),
    }
}

fn time(value: &Value) -> JsDate {
    JsDate::from_ms(value.as_f64().unwrap_or(f64::NAN))
}

fn rate(rate: &Rate) -> Value {
    json!([rate.ok, rate.annualized, rate.cumulative])
}

fn divergent(list: &[Divergent]) -> Value {
    Value::Array(list.iter().map(|d| json!([d.security_id, d.delta_quantity, d.delta_value])).collect())
}

fn run(case: &Value) -> Value {
    let today = time(&case["now"]);
    let inputs = PortfolioInputs::from_rows(&rows_of(&case["rows"]));
    let holding_snapshots = with_derived_holding_snapshots(&inputs, today).expect("derived positions");

    let holding_list: Vec<Value> = holding_snapshots
        .values()
        .map(|h| {
            json!([
                h.snapshot_id,
                h.date,
                h.account_id,
                h.security_id,
                h.holding_id,
                h.quantity,
                h.cost_basis,
                h.institution_price,
                h.institution_value
            ])
        })
        .collect();

    let balances: Vec<Value> = balance_data(&inputs, holding_snapshots.values(), today)
        .entries()
        .map(|(id, history)| {
            let months: Vec<Value> = history.entries().map(|(month, amount)| json!([month, amount])).collect();
            let range = history.range().map(|(start, end)| json!([start.get_time(), end.get_time()]));
            json!([id, months, range])
        })
        .collect();

    let value_data = holdings_value_data(&inputs, &holding_snapshots);
    let holdings: Vec<Value> = value_data
        .holdings
        .iter()
        .map(|(id, months)| {
            let months: Vec<Value> = months
                .iter()
                .map(|(month, s)| {
                    json!([month, s.value, s.cost_basis, s.quantity, s.price, s.security_id, s.account_id, s.cost_basis_inferred, s.is_cash])
                })
                .collect();
            json!([id, months])
        })
        .collect();

    let earnings: Vec<Value> = case["periods"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|period| {
            let e = earnings_for_period(&value_data, time(&period[0]), time(&period[1]));
            let lines: Vec<Value> = e
                .holdings
                .iter()
                .map(|h| {
                    json!([
                        h.holding_id,
                        h.security_id,
                        h.account_id,
                        h.start_value,
                        h.end_value,
                        h.cost_basis,
                        h.cost_basis_inferred,
                        h.unrealized_gain,
                        h.period_return
                    ])
                })
                .collect();
            json!([lines, e.total_start_value, e.total_end_value, e.total_cost_basis, e.total_unrealized_gain, e.total_period_return])
        })
        .collect();

    let views: Vec<Value> = case["views"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|view| {
            let ids: Vec<String> = view["accountIds"]
                .as_array()
                .map(|ids| ids.iter().filter_map(|id| id.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            let window = Window::parse(view["window"].as_str().unwrap_or_default()).unwrap_or(Window::All);
            let history = view["benchmark"].as_bool().unwrap_or(false).then_some(BENCHMARK_HISTORY.as_slice());
            let Some(p) = performance(&inputs, &holding_snapshots, &ids, window, time(&view["viewEnd"]), today, history) else {
                return Value::Null;
            };
            let d = &p.divergence;
            json!([
                p.window_start,
                p.window_end,
                p.start_value,
                p.end_value,
                p.flow_count,
                p.years_in_window,
                rate(&p.money_weighted),
                p.money_weighted_gain,
                rate(&p.time_weighted),
                p.benchmark.map(|(cumulative, annualized)| json!([cumulative, annualized])),
                p.benchmark_gain,
                p.gap,
                p.gap_annualized,
                p.gap_dollars,
                p.suppress_annualized,
                p.is_clamped,
                [json!(d.holding_excess.len()), json!(d.excluded_value), divergent(&d.holding_excess)],
                [json!(d.transaction_excess.len()), json!(d.transaction_excess_value), divergent(&d.transaction_excess)]
            ])
        })
        .collect();

    json!({ "holdingSnapshots": holding_list, "balances": balances, "holdings": holdings, "earnings": earnings, "performance": views })
}

fn main() {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).expect("cases on stdin");
    let cases: Value = serde_json::from_str(&input).expect("cases as JSON");
    let results: Vec<Value> = cases.as_array().map(|cases| cases.iter().map(run).collect()).unwrap_or_default();
    println!("{}", Value::Array(results));
}
