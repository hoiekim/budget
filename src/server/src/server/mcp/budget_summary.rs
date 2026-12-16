//! `get_budget_summary`: the figures the app's budget bars show for a month
//! or a year, worked out on the server by the Rust port of the app's
//! calculations (`crate::calculation`) from the cached inputs
//! (`crate::server::calculation_inputs`).

use regex::Regex;
use serde_json::{json, Map, Value};
use std::sync::LazyLock;

use super::tools::{only_arguments, read_only, string_argument, ToolResult};
use crate::calculation::budgets::{active_amount, BudgetData};
use crate::calculation::inputs::{BudgetInputs, Family, MAX_FLOAT};
use crate::calculation::view_date::{Interval, ViewDate};
use crate::common::date::{get_year_month_string, local_date};
use crate::js::JsDate;
use crate::server::calculation_inputs::budget_inputs;
use crate::server::postgres::models::MaskedUser;

static MONTH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\d{4})-(0[1-9]|1[0-2])$").unwrap());
static YEAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d{4}$").unwrap());

pub fn definitions() -> Vec<Value> {
    vec![json!({
        "name": "get_budget_summary",
        "title": "Get budget summary",
        "description": "What each budget, section and category has spent against its plan for a month or a year, as \
            the app's budget bars show it. capacity is the planned amount for the period (negative for income, null \
            when it has no limit); sorted is what transactions with a confirmed category in it add up to, and left \
            is capacity minus everything counted, in capacity's sign (null without a limit). over is true where the \
            app shows the item over its plan: spending past a positive capacity, or income past a negative one. \
            A budget's unsorted is what its transactions with no confirmed category add up to, unsorted_count how \
            many there are. Amounts add up transaction amounts as list_transactions gives them (positive is \
            spending for plaid and manual accounts), and leave out confirmed transfers and hidden accounts. Where \
            an item with a limit rolls over, carried_in is what earlier periods left it, in the same sign as left \
            (for spending, negative is an overspend carried in), and is not counted in left.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "month": { "type": "string", "pattern": "^\\d{4}-\\d{2}$", "description": "A month, YYYY-MM (default this month), up to 10 years ahead." },
                "year": { "type": "string", "pattern": "^\\d{4}$", "description": "A whole year, YYYY, instead of a month, up to 10 years ahead." },
                "budget_id": { "type": "string", "description": "Only this budget, as list_budgets gives it." },
            },
            "additionalProperties": false,
        },
        "annotations": read_only(),
    })]
}

/// What `get_budget_summary` was asked for.
#[derive(Clone, Debug, PartialEq)]
pub struct SummaryQuery {
    pub interval: Interval,
    /// `YYYY-MM-DD` of a day in the period.
    pub date: String,
    /// The period as the answer names it: `YYYY-MM` or `YYYY`.
    pub period: String,
    pub budget_id: Option<String>,
}

/// How many years past this one a period can be.
const MAX_YEARS_AHEAD: u32 = 10;

impl SummaryQuery {
    /// `today` is `YYYY-MM-DD`, for the default month.
    pub fn parse(arguments: &Map<String, Value>, today: &str) -> Result<SummaryQuery, String> {
        only_arguments(arguments, "get_budget_summary", &["month", "year", "budget_id"])?;
        let month = string_argument(arguments, "month")?;
        let year = string_argument(arguments, "year")?;
        let budget_id = string_argument(arguments, "budget_id")?.filter(|id| !id.is_empty());
        // The rollover is worked out a month at a time up to the period, so
        // a far-off one would cost the server seconds of work.
        let latest = today[..4].parse::<u32>().unwrap_or(0) + MAX_YEARS_AHEAD;
        let too_late = |period: &str| period[..4].parse::<u32>().map_or(true, |year| year > latest);
        let (interval, date, period) = match (month, year) {
            (Some(_), Some(_)) => return Err("Give month or year, not both.".to_string()),
            (Some(month), None) => {
                if !MONTH.is_match(&month) || month.as_str() < "1900" {
                    return Err("month must be YYYY-MM, a year from 1900.".to_string());
                }
                if too_late(&month) {
                    return Err(format!("month must be no later than {latest}-12."));
                }
                (Interval::Month, format!("{month}-01"), month)
            }
            (None, Some(year)) => {
                if !YEAR.is_match(&year) || year.as_str() < "1900" {
                    return Err("year must be YYYY, from 1900.".to_string());
                }
                if too_late(&year) {
                    return Err(format!("year must be no later than {latest}."));
                }
                (Interval::Year, format!("{year}-01-01"), year)
            }
            (None, None) => (Interval::Month, today.to_string(), today[..7].to_string()),
        };
        Ok(SummaryQuery { interval, date, period, budget_id })
    }
}

/// Round to cents, so sums of floats read as the app shows them.
fn amount(value: f64) -> Value {
    number((value * 100.0).round() / 100.0)
}

/// `value` as JSON, a whole number without a fraction (`5000`, not `5000.0`),
/// as JavaScript writes it.
fn number(value: f64) -> Value {
    if !value.is_finite() {
        Value::Null
    } else if value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
        json!(value as i64)
    } else {
        json!(value)
    }
}

struct Figures<'a> {
    inputs: &'a BudgetInputs,
    data: &'a BudgetData,
    view: ViewDate,
    interval: Interval,
    now: JsDate,
}

impl Figures<'_> {
    /// One item's figures, `with_unsorted` for a budget.
    fn of(&self, family: &Family, id_key: &str, with_unsorted: bool) -> Map<String, Value> {
        let capacity = active_amount(self.inputs, family, self.view.end_date(), self.interval);
        let summary = self.data.summary(self.inputs, family, &self.view, self.now);
        let limitless = capacity.abs() == MAX_FLOAT;
        let counted = summary.sorted_amount + summary.unsorted_amount;
        let mut item = Map::new();
        item.insert(id_key.to_string(), json!(family.id));
        item.insert("name".to_string(), json!(family.name));
        item.insert("capacity".to_string(), if limitless { Value::Null } else { amount(capacity) });
        item.insert("sorted".to_string(), amount(summary.sorted_amount));
        if with_unsorted {
            item.insert("unsorted".to_string(), amount(summary.unsorted_amount));
            item.insert("unsorted_count".to_string(), number(summary.number_of_unsorted_items));
        }
        let left = capacity - counted;
        item.insert("left".to_string(), if limitless { Value::Null } else { amount(left) });
        // LabeledBar: "left" while 0 <= leftover, its sign turned for income.
        let over = if capacity < 0.0 { -left < 0.0 } else { left < 0.0 };
        item.insert("over".to_string(), json!(!limitless && over));
        // Shown where the app shows it: the item has a limit and rolls over,
        // and the rollover began before the period ends.
        let rolling = !limitless
            && family.roll_over
            && family.roll_over_start_date.is_some_and(|start| start.get_time() < self.view.end_date().get_time());
        if rolling {
            item.insert("carried_in".to_string(), amount(-summary.rolled_over_amount));
        }
        item
    }
}

pub async fn get_budget_summary(user: &MaskedUser, query: &SummaryQuery) -> ToolResult {
    let cached = budget_inputs(user).await?;
    if let Some(budget_id) = &query.budget_id {
        if !cached.inputs.budgets.contains_key(budget_id) {
            return Ok(Err(format!("No budget {budget_id}: use an id from list_budgets.")));
        }
    }
    let query = query.clone();
    // Off the async workers: the first call after a write works out every
    // month since the oldest rollover began.
    let answer = tokio::task::spawn_blocking(move || {
        let now = JsDate::now();
        summarize_with(&cached.inputs, &cached.budget_data(now), &query, now)
    })
    .await?;
    Ok(Ok(answer))
}

/// The answer for `query` from `inputs`, `now` deciding the current month.
#[cfg(test)]
fn summarize(inputs: &BudgetInputs, query: &SummaryQuery, now: JsDate) -> Value {
    summarize_with(inputs, &crate::calculation::budgets::budget_data(inputs, now), query, now)
}

/// [`summarize`] with `data`, `budget_data(inputs, now)` worked out already.
fn summarize_with(inputs: &BudgetInputs, data: &BudgetData, query: &SummaryQuery, now: JsDate) -> Value {
    let view = ViewDate::new(query.interval, local_date(&query.date));
    let figures = Figures { inputs, data, view, interval: query.interval, now };
    let budgets: Vec<Value> = inputs
        .budgets
        .values()
        .filter(|budget| query.budget_id.as_ref().is_none_or(|id| *id == budget.id))
        .map(|budget| {
            let mut item = figures.of(budget, "budget_id", true);
            let sections: Vec<Value> = inputs
                .children(budget)
                .into_iter()
                .map(|section| {
                    let mut item = figures.of(section, "section_id", false);
                    let categories: Vec<Value> = inputs
                        .children(section)
                        .into_iter()
                        .map(|category| Value::Object(figures.of(category, "category_id", false)))
                        .collect();
                    item.insert("categories".to_string(), Value::Array(categories));
                    Value::Object(item)
                })
                .collect();
            item.insert("sections".to_string(), Value::Array(sections));
            Value::Object(item)
        })
        .collect();
    let interval = match query.interval {
        Interval::Month => "month",
        Interval::Year => "year",
    };
    json!({ interval: query.period, "budgets": budgets })
}

/// Today as `YYYY-MM-DD` in the server's time zone, the one the calculations use.
pub fn local_today() -> String {
    let now = JsDate::now();
    format!("{}-{:02}", get_year_month_string(now), now.get_date())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calculation::inputs::InputRows;

    fn args(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    #[test]
    fn parses_a_month_a_year_or_the_default() {
        let month = SummaryQuery::parse(&args(json!({ "month": "2026-03" })), "2026-12-16").unwrap();
        assert_eq!((month.interval, month.date.as_str(), month.period.as_str()), (Interval::Month, "2026-03-01", "2026-03"));
        let year = SummaryQuery::parse(&args(json!({ "year": "2025" })), "2026-12-16").unwrap();
        assert_eq!((year.interval, year.period.as_str()), (Interval::Year, "2025"));
        let default = SummaryQuery::parse(&args(json!({})), "2026-12-16").unwrap();
        assert_eq!((default.date.as_str(), default.period.as_str()), ("2026-12-16", "2026-12"));
        assert!(SummaryQuery::parse(&args(json!({ "month": "2026-13" })), "2026-12-16").is_err());
        assert!(SummaryQuery::parse(&args(json!({ "month": "2026-01", "year": "2026" })), "2026-12-16").is_err());
        assert!(SummaryQuery::parse(&args(json!({ "year": 2026 })), "2026-12-16").is_err());
        assert!(SummaryQuery::parse(&args(json!({ "month": "2036-12" })), "2026-12-16").is_ok());
        assert_eq!(
            SummaryQuery::parse(&args(json!({ "month": "2037-01" })), "2026-12-16").map(|_| ()),
            Err("month must be no later than 2036-12.".to_string())
        );
        assert_eq!(
            SummaryQuery::parse(&args(json!({ "year": "9999" })), "2026-12-16").map(|_| ()),
            Err("year must be no later than 2036.".to_string())
        );
        assert_eq!(
            SummaryQuery::parse(&args(json!({ "months": "2026-03" })), "2026-12-16"),
            Err("Unknown argument: months. get_budget_summary takes month, year and budget_id.".to_string())
        );
    }

    #[test]
    fn income_is_left_until_past_its_plan_and_a_limitless_rollover_carries_nothing() {
        let rows = InputRows {
            budgets: vec![
                json!({ "budget_id": "pay", "name": "Pay", "capacities": [{ "capacity_id": "p", "month": -5000 }] }),
                json!({ "budget_id": "fun", "name": "Fun", "capacities": [{ "capacity_id": "f", "month": 3.402823567e38 }],
                    "roll_over": true, "roll_over_start_date": "2026-01-01" }),
            ],
            accounts: vec![json!({ "account_id": "a", "label": { "budget_id": "pay" } })],
            transactions: vec![json!({ "transaction_id": "t", "account_id": "a", "date": "2026-03-01", "amount": -3000, "label": {} })],
            ..Default::default()
        };
        let inputs = BudgetInputs::new(&rows);
        let query = SummaryQuery::parse(&args(json!({ "month": "2026-03" })), "2026-12-16").unwrap();
        let answer = summarize(&inputs, &query, local_date("2026-12-16"));
        let pay = &answer["budgets"][0];
        // The app's bar reads "2,000 left" until the pay passes its plan.
        assert_eq!((pay["left"].clone(), pay["over"].clone()), (json!(-2000), json!(false)));
        let more = InputRows {
            transactions: vec![json!({ "transaction_id": "t", "account_id": "a", "date": "2026-03-01", "amount": -6000, "label": {} })],
            ..rows.clone()
        };
        let answer = summarize(&BudgetInputs::new(&more), &query, local_date("2026-12-16"));
        assert_eq!((answer["budgets"][0]["left"].clone(), answer["budgets"][0]["over"].clone()), (json!(1000), json!(true)));
        let fun = &answer["budgets"][1];
        assert_eq!((fun["capacity"].clone(), fun["left"].clone(), fun["over"].clone()), (Value::Null, Value::Null, json!(false)));
        assert!(fun.get("carried_in").is_none());
    }

    #[test]
    fn carried_in_shows_once_the_rollover_has_begun() {
        let rows = |start: &str| InputRows {
            budgets: vec![json!({ "budget_id": "b", "name": "Home", "capacities": [{ "capacity_id": "c", "month": 100 }],
                "roll_over": true, "roll_over_start_date": start })],
            ..Default::default()
        };
        let query = SummaryQuery::parse(&args(json!({ "month": "2026-03" })), "2026-12-16").unwrap();
        let carried = |start: &str| {
            summarize(&BudgetInputs::new(&rows(start)), &query, local_date("2026-12-16"))["budgets"][0].get("carried_in").cloned()
        };
        // Two months unspent are carried into March; the app shows no rolled line
        // for a rollover that starts after the month.
        assert_eq!(carried("2026-01-01"), Some(json!(200)));
        assert_eq!(carried("2026-06-01"), None);
    }

    #[test]
    fn sums_a_months_spending_into_its_budget_section_and_category() {
        let rows = InputRows {
            budgets: vec![json!({ "budget_id": "b", "name": "Home", "capacities": [{ "capacity_id": "cb", "month": 1000 }] })],
            sections: vec![json!({ "section_id": "s", "budget_id": "b", "name": "Food", "capacities": [{ "capacity_id": "cs", "month": 400 }] })],
            categories: vec![json!({
                "category_id": "c", "section_id": "s", "name": "Groceries",
                "capacities": [{ "capacity_id": "cc", "month": 3.402823567e38 }],
            })],
            accounts: vec![json!({ "account_id": "a", "label": { "budget_id": "b" } })],
            transactions: vec![
                json!({ "transaction_id": "t1", "account_id": "a", "date": "2026-03-04", "amount": 30.1,
                    "label": { "category_id": "c", "category_confidence": 1 } }),
                json!({ "transaction_id": "t2", "account_id": "a", "date": "2026-03-05", "amount": 20.2, "label": {} }),
            ],
            ..Default::default()
        };
        let inputs = BudgetInputs::new(&rows);
        let query = SummaryQuery::parse(&args(json!({ "month": "2026-03" })), "2026-12-16").unwrap();
        let answer = summarize(&inputs, &query, local_date("2026-12-16"));
        let budget = &answer["budgets"][0];
        assert_eq!(answer["month"], "2026-03");
        assert_eq!((budget["capacity"].clone(), budget["sorted"].clone()), (json!(1000), json!(30.1)));
        assert_eq!((budget["unsorted"].clone(), budget["unsorted_count"].clone()), (json!(20.2), json!(1)));
        assert_eq!((budget["left"].clone(), budget["over"].clone()), (json!(949.7), json!(false)));
        let section = &budget["sections"][0];
        assert_eq!((section["sorted"].clone(), section["left"].clone()), (json!(30.1), json!(369.9)));
        let category = &section["categories"][0];
        assert_eq!((category["capacity"].clone(), category["left"].clone()), (Value::Null, Value::Null));
        assert!(category.get("unsorted").is_none());
    }
}
