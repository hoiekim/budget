//! The budget bar's figures for one budget, section or category: the port of
//! `getBarFigures` (`src/client/lib/hooks/calculation/bar.ts`), which the
//! app's `LabeledBar` shows.

use super::budgets::{active_amount, BudgetSummary};
use super::inputs::{BudgetInputs, Family, MAX_FLOAT};
use super::view_date::ViewDate;

/// What a budget bar shows. See `BarFigures` in `bar.ts`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BarFigures {
    /// The limit for the period: negative for income, ±`MAX_FLOAT` for none.
    pub capacity: f64,
    /// No limit: the bar shows only the total.
    pub is_infinite: bool,
    pub is_income: bool,
    /// Sorted plus unsorted.
    pub total: f64,
    /// The limit minus the total.
    pub leftover: f64,
    /// "over" rather than "left".
    pub is_over: bool,
    /// The rolled-over amount on the "rolled" line, where the bar has one.
    pub rolled: Option<f64>,
}

/// The bar's figures for `family` in `view`, from its `summary` there.
pub fn bar_figures(inputs: &BudgetInputs, family: &Family, view: &ViewDate, summary: &BudgetSummary) -> BarFigures {
    let end = view.end_date();
    let capacity = active_amount(inputs, family, end, view.interval());
    let is_infinite = capacity == MAX_FLOAT || capacity == -MAX_FLOAT;
    let is_income = capacity < 0.0;
    let total = summary.sorted_amount + summary.unsorted_amount;
    let leftover = capacity - total;
    // TypeScript's `!(0 <= x)`: a NaN leftover reads as over.
    let signed = if is_income { -leftover } else { leftover };
    let is_over = signed.is_nan() || signed < 0.0;
    // An invalid date compares false, as in JavaScript.
    let shows_rolled = !is_infinite
        && family.roll_over
        && family.roll_over_start_date.is_some_and(|start| start.get_time() < end.get_time());
    BarFigures {
        capacity,
        is_infinite,
        is_income,
        total,
        leftover,
        is_over,
        rolled: shows_rolled.then_some(summary.rolled_over_amount),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calculation::inputs::InputRows;
    use crate::calculation::view_date::Interval;
    use crate::common::date::local_date;
    use serde_json::json;

    fn figures(budget: serde_json::Value, summary: BudgetSummary) -> BarFigures {
        let inputs = BudgetInputs::new(&InputRows { budgets: vec![budget], ..Default::default() });
        let family = inputs.budgets.values().next().unwrap();
        bar_figures(&inputs, family, &ViewDate::new(Interval::Month, local_date("2026-03-15")), &summary)
    }

    fn spent(sorted_amount: f64, rolled_over_amount: f64) -> BudgetSummary {
        BudgetSummary { sorted_amount, rolled_over_amount, ..Default::default() }
    }

    #[test]
    fn spending_and_income_are_over_once_past_their_plan() {
        let budget = |month: f64| json!({ "budget_id": "b", "capacities": [{ "capacity_id": "c", "month": month }] });
        let home = figures(budget(100.0), spent(120.0, 0.0));
        assert_eq!((home.total, home.leftover, home.is_over, home.is_income), (120.0, -20.0, true, false));
        assert!(!figures(budget(100.0), spent(100.0, 0.0)).is_over);
        // Income: -500 planned; -300 gained leaves 200 to go, -600 is past it.
        assert!(!figures(budget(-500.0), spent(-300.0, 0.0)).is_over);
        assert!(figures(budget(-500.0), spent(-600.0, 0.0)).is_over);
        // As in TypeScript, a NaN leftover reads as over.
        assert!(figures(budget(100.0), spent(f64::NAN, 0.0)).is_over);
    }

    #[test]
    fn the_rolled_line_needs_a_limit_a_rollover_and_its_start_before_the_period_ends() {
        let budget = |month: f64, roll_over: bool, start: &str| {
            json!({ "budget_id": "b", "capacities": [{ "capacity_id": "c", "month": month }],
                "roll_over": roll_over, "roll_over_start_date": start })
        };
        assert_eq!(figures(budget(100.0, true, "2026-01-01"), spent(0.0, -200.0)).rolled, Some(-200.0));
        assert_eq!(figures(budget(100.0, true, "2026-04-01"), spent(0.0, -200.0)).rolled, None);
        assert_eq!(figures(budget(100.0, false, "2026-01-01"), spent(0.0, -200.0)).rolled, None);
        let limitless = figures(budget(MAX_FLOAT, true, "2026-01-01"), spent(0.0, -200.0));
        assert!(limitless.is_infinite);
        assert_eq!(limitless.rolled, None);
    }
}
