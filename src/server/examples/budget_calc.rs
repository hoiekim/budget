//! The Rust side of the calculation conformance check
//! (`scripts/calculation-conformance.test.ts`): reads cases as JSON on
//! stdin, runs the budget calculations on each, and prints what the
//! TypeScript side prints for the same cases, as JSON.
//!
//! A case is `{ now, rows: { transactions, split_transactions, accounts,
//! budgets, sections, categories, transfers }, views: [{ interval, date }] }`,
//! `now` in milliseconds. Dates are local to `TZ`.

use std::io::Read;

use budget_server::calculation::bar::bar_figures;
use budget_server::calculation::budgets::{active_amount, budget_data, capacity_data, CapacitySummary};
use budget_server::calculation::inputs::{BudgetInputs, InputRows};
use budget_server::calculation::view_date::{Interval, ViewDate};
use budget_server::common::date::local_date;
use budget_server::js::JsDate;
use serde_json::{json, Value};

fn rows_of(rows: &Value) -> InputRows {
    let list = |key: &str| rows.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
    InputRows {
        transactions: list("transactions"),
        split_transactions: list("split_transactions"),
        accounts: list("accounts"),
        budgets: list("budgets"),
        sections: list("sections"),
        categories: list("categories"),
        transfers: list("transfers"),
    }
}

fn run(case: &Value) -> Value {
    let now = JsDate::from_ms(case["now"].as_f64().unwrap_or(f64::NAN));
    let inputs = BudgetInputs::new(&rows_of(&case["rows"]));
    let data = budget_data(&inputs, now);

    let histories: Vec<Value> = data
        .histories
        .iter()
        .map(|(id, history)| {
            let months: Vec<Value> = history
                .data
                .iter()
                .map(|(key, s)| json!([key, s.sorted_amount, s.unsorted_amount, s.number_of_unsorted_items, s.rolled_over_amount]))
                .collect();
            json!([id, months])
        })
        .collect();

    let capacities = capacity_data(&inputs);
    let totals = |family: &budget_server::calculation::inputs::Family| -> Value {
        let list: Vec<Value> = family
            .capacities
            .iter()
            .map(|capacity| {
                let summary = capacities.get(&capacity.capacity_id).copied().unwrap_or(CapacitySummary::default());
                json!([summary.children_total, summary.grand_children_total])
            })
            .collect();
        json!([family.id, list])
    };
    let capacity_totals: Vec<Value> = inputs.budgets.values().chain(inputs.sections.values()).map(totals).collect();

    let families: Vec<_> = inputs.budgets.values().chain(inputs.sections.values()).chain(inputs.categories.values()).collect();
    let views: Vec<Value> = case["views"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|view| {
            let interval_name = view["interval"].as_str().unwrap_or("month");
            let date_text = view["date"].as_str().unwrap_or_default();
            let interval = Interval::parse(interval_name).unwrap_or(Interval::Month);
            let view_date = ViewDate::new(interval, local_date(date_text));
            let figures: Vec<Value> = families
                .iter()
                .map(|family| {
                    let capacity = active_amount(&inputs, family, view_date.end_date(), interval);
                    let s = data.summary(&inputs, family, &view_date, now);
                    let bar = bar_figures(&inputs, family, &view_date, &s);
                    let bar = json!([bar.capacity, bar.is_infinite, bar.is_income, bar.total, bar.leftover, bar.is_over, bar.rolled]);
                    json!([family.id, capacity, s.sorted_amount, s.unsorted_amount, s.number_of_unsorted_items, s.rolled_over_amount, bar])
                })
                .collect();
            json!([interval_name, date_text, figures])
        })
        .collect();

    json!({ "histories": histories, "capacities": capacity_totals, "views": views })
}

fn main() {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).expect("cases on stdin");
    let cases: Value = serde_json::from_str(&input).expect("cases as JSON");
    let results: Vec<Value> = cases.as_array().map(|cases| cases.iter().map(run).collect()).unwrap_or_default();
    println!("{}", Value::Array(results));
}
