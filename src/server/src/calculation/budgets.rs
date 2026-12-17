//! `getBudgetData` and `getCapacityData`
//! (`src/client/lib/hooks/calculation/budgets.ts`), with the parts of
//! `BudgetFamily`, `Capacity`, `BudgetHistory` and `BudgetData`
//! (`src/client/lib/models/`) they and the budget bars read.

use indexmap::IndexMap;

use super::inputs::{BudgetInputs, Capacity, Family, Label, MAX_FLOAT};
use super::view_date::{Interval, ViewDate};
use crate::common::date::{get_date_time_string_of, get_year_month_string, local_date};
use crate::js::JsDate;

/// The sentinel kept as it is, with the sign it came with.
fn limitless(amount: f64) -> f64 {
    if amount > 0.0 {
        MAX_FLOAT
    } else {
        -MAX_FLOAT
    }
}

/// `getActiveCapacity(date)`: the latest capacity in effect at `date`, or
/// else the earliest one.
pub fn active_capacity(family: &Family, date: JsDate) -> &Capacity {
    let order = &family.capacities_latest_first;
    let found = order.iter().find(|&&index| {
        let from = family.capacities[index].active_from.map(|from| from.get_time()).unwrap_or(0.0);
        from <= date.get_time()
    });
    let index = found.or(order.last()).copied().unwrap_or(0);
    &family.capacities[index]
}

/// `capacity.getActiveAmount(date, interval, children)`: the stored amount,
/// or for a synced capacity with children the sum of theirs.
fn capacity_amount(inputs: &BudgetInputs, capacity: &Capacity, date: JsDate, year: bool, children: &[&Family]) -> f64 {
    if !capacity.is_synced || children.is_empty() {
        return capacity.stored_amount(year);
    }
    let mut total = 0.0;
    for child in children {
        let amount = capacity_amount(inputs, active_capacity(child, date), date, year, &inputs.children(child));
        if amount.is_nan() {
            continue;
        }
        if amount.abs() == MAX_FLOAT {
            return limitless(amount);
        }
        total += amount;
    }
    total
}

/// `getActiveAmount(date, interval)`: what the budget-like plans for the
/// month or the year holding `date`.
pub fn active_amount(inputs: &BudgetInputs, family: &Family, date: JsDate, interval: Interval) -> f64 {
    let children = inputs.children(family);
    match interval {
        Interval::Month => capacity_amount(inputs, active_capacity(family, date), date, false, &children),
        Interval::Year => {
            // Each month's own capacity, not the year-end one times twelve.
            let year = date.get_full_year();
            let mut total = 0.0;
            for month in 0..12 {
                let month_end = ViewDate::new(Interval::Month, JsDate::from_local_ymd(year, month, 1)).end_date();
                let amount = capacity_amount(inputs, active_capacity(family, month_end), month_end, false, &children);
                if amount.is_nan() {
                    continue;
                }
                if amount.abs() == MAX_FLOAT {
                    return limitless(amount);
                }
                total += amount;
            }
            total
        }
    }
}

/// `BudgetSummary`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BudgetSummary {
    pub sorted_amount: f64,
    pub unsorted_amount: f64,
    pub number_of_unsorted_items: f64,
    pub rolled_over_amount: f64,
}

/// `BudgetHistory`: a budget-like's summaries by `YYYY-MM`, in the order the
/// months were first touched (reading one adds it, as `get` does).
#[derive(Clone, Debug, Default)]
pub struct BudgetHistory {
    pub data: IndexMap<String, BudgetSummary>,
}

impl BudgetHistory {
    /// `get(date)`.
    pub fn get(&mut self, date: JsDate) -> &mut BudgetSummary {
        self.data.entry(get_year_month_string(date)).or_default()
    }

    /// `aggregateYear(year)`: the months' amounts added up in order, and the
    /// rollover into January.
    pub fn aggregate_year(&self, year: i64) -> BudgetSummary {
        let mut result = BudgetSummary::default();
        let january = format!("{year}-01");
        let mut has_january = false;
        for (key, value) in &self.data {
            let key_year = key.split('-').next().and_then(|text| text.parse::<i64>().ok());
            if key_year != Some(year) {
                continue;
            }
            result.sorted_amount += value.sorted_amount;
            result.unsorted_amount += value.unsorted_amount;
            result.number_of_unsorted_items += value.number_of_unsorted_items;
            if *key == january {
                result.rolled_over_amount = value.rolled_over_amount;
                has_january = true;
            }
        }
        if !has_january {
            result.rolled_over_amount = 0.0;
        }
        result
    }
}

/// `BudgetData`: each budget-like's history, by id.
#[derive(Clone, Debug, Default)]
pub struct BudgetData {
    pub histories: IndexMap<String, BudgetHistory>,
}

impl BudgetData {
    /// `get(id)`.
    pub fn history(&mut self, id: &str) -> &mut BudgetHistory {
        self.histories.entry(id.to_string()).or_default()
    }

    /// `get(id).get(date)` read without adding the month, as reading it
    /// would add an empty one (which changes no figure), so a computed
    /// `BudgetData` can be shared between readers.
    fn month(&self, id: &str, date: JsDate) -> BudgetSummary {
        self.histories
            .get(id)
            .and_then(|history| history.data.get(&get_year_month_string(date)))
            .copied()
            .unwrap_or_default()
    }

    /// `getRolledOver(budgetLike, date)`: the carry into the month of `date`.
    /// Through next month it is the stored one; beyond, it is projected from
    /// next month's, less each month's capacity once the rollover has begun.
    pub fn rolled_over(&self, inputs: &BudgetInputs, family: &Family, date: JsDate, now: JsDate) -> f64 {
        let current = ViewDate::new(Interval::Month, now);
        let target = ViewDate::new(Interval::Month, date);
        if target.end_date().get_time() <= current.end_date().get_time() {
            return self.month(&family.id, target.end_date()).rolled_over_amount;
        }
        let start_month_end = family.roll_over_start_date.map(|start| ViewDate::new(Interval::Month, start).end_date());
        let mut one_ahead = current;
        one_ahead.step_forward();
        let mut rolled = self.month(&family.id, one_ahead.end_date()).rolled_over_amount;
        let mut cursor = one_ahead;
        while cursor.end_date().get_time() < target.end_date().get_time() {
            let open = match start_month_end {
                None => true,
                Some(start) => cursor.end_date().get_time() >= start.get_time(),
            };
            if open {
                rolled -= active_amount(inputs, family, cursor.end_date(), Interval::Month);
            }
            cursor.step_forward();
        }
        rolled
    }

    /// `getSummary(budgetLike, viewDate)`: the figures a budget bar shows for
    /// the period, the rollover only where the budget-like rolls over.
    pub fn summary(&self, inputs: &BudgetInputs, family: &Family, view: &ViewDate, now: JsDate) -> BudgetSummary {
        let date = view.end_date();
        let base = match view.interval() {
            Interval::Year => {
                self.histories.get(&family.id).map(|history| history.aggregate_year(date.get_full_year())).unwrap_or_default()
            }
            Interval::Month => self.month(&family.id, date),
        };
        let mut result = BudgetSummary {
            sorted_amount: base.sorted_amount,
            unsorted_amount: base.unsorted_amount,
            number_of_unsorted_items: base.number_of_unsorted_items,
            rolled_over_amount: 0.0,
        };
        if family.roll_over {
            let rolled_over_date = match view.interval() {
                Interval::Year => {
                    ViewDate::new(Interval::Month, JsDate::from_local_ymd(date.get_full_year(), 0, 15)).end_date()
                }
                Interval::Month => date,
            };
            result.rolled_over_amount = self.rolled_over(inputs, family, rolled_over_date, now);
        }
        result
    }
}

/// A transaction as the budget pass reads it: a real one, or a split as
/// `SplitTransaction.toTransaction()` makes it (the parent's date and
/// account, the split's id, amount and label).
struct Entry<'a> {
    id: &'a str,
    date: JsDate,
    account_id: Option<&'a str>,
    amount: f64,
    is_manual: bool,
    label: &'a Label,
}

/// `getBudgetData(…)` outside a cold sync: each budget, section and
/// category's sorted and unsorted amounts and rollover by month, `now`
/// deciding the current month.
pub fn budget_data(inputs: &BudgetInputs, now: JsDate) -> BudgetData {
    let mut data = BudgetData::default();

    // TransactionFamilies: each parent's splits, by split id.
    let mut families: IndexMap<&str, IndexMap<&str, f64>> = IndexMap::new();
    for split in inputs.split_transactions.values() {
        if !inputs.transactions.contains_key(&split.transaction_id) {
            continue;
        }
        if inputs.is_confirmed_transfer(&split.transaction_id) {
            continue;
        }
        families.entry(split.transaction_id.as_str()).or_default().insert(split.split_transaction_id.as_str(), split.amount);
    }

    let mut process = |entry: Entry| {
        if inputs.is_confirmed_transfer(entry.id) {
            return;
        }
        let Some(account) = entry.account_id.and_then(|id| inputs.accounts.get(id)) else { return };
        if account.hide {
            return;
        }
        let children_total = families.get(entry.id).map(|children| children.values().fold(0.0, |total, amount| total + amount));
        let amount = entry.amount - children_total.unwrap_or(0.0);
        let date = entry.date;
        let mut next_month = ViewDate::new(Interval::Month, date);
        next_month.step_forward();
        let next_month = next_month.end_date();
        let rolls_over = |family: &Family| {
            family.roll_over
                && family.roll_over_start_date.is_some_and(|start| start.get_time() <= date.get_time())
        };
        let mut add = |family: &Family, unsorted: bool| {
            let history = data.history(&family.id);
            let summary = history.get(date);
            if unsorted {
                summary.unsorted_amount += amount;
                summary.number_of_unsorted_items += if (entry.amount != 0.0 && !entry.amount.is_nan()) || entry.is_manual { 1.0 } else { 0.0 };
            } else {
                summary.sorted_amount += amount;
            }
            if rolls_over(family) {
                history.get(next_month).rolled_over_amount += amount;
            }
        };

        if !entry.label.is_confirmed() {
            let budget_id = entry.label.budget_id.as_deref().filter(|id| !id.is_empty()).or(account.budget_id.as_deref());
            let Some(budget) = budget_id.filter(|id| !id.is_empty()).and_then(|id| inputs.budgets.get(id)) else { return };
            add(budget, true);
            return;
        }
        let Some(category) = entry.label.category_id.as_deref().and_then(|id| inputs.categories.get(id)) else { return };
        add(category, false);
        let Some(section) = inputs.sections.get(&category.parent_id) else { return };
        add(section, false);
        let Some(budget) = inputs.budgets.get(&section.parent_id) else { return };
        add(budget, false);
    };

    for transaction in inputs.transactions.values() {
        process(Entry {
            id: &transaction.transaction_id,
            date: transaction.date,
            account_id: transaction.account_id.as_deref(),
            amount: transaction.amount,
            is_manual: transaction.is_manual,
            label: &transaction.label,
        });
    }
    for split in inputs.split_transactions.values() {
        if inputs.is_confirmed_transfer(&split.transaction_id) {
            continue;
        }
        // A split whose transaction is gone has a default transaction's
        // account, `Unknown`, and date, today.
        let parent = inputs.transactions.get(&split.transaction_id);
        process(Entry {
            id: &split.split_transaction_id,
            date: parent.map_or_else(|| local_date(&get_date_time_string_of(now)), |parent| parent.date),
            account_id: parent.map_or(Some("Unknown"), |parent| parent.account_id.as_deref()),
            amount: split.amount,
            is_manual: parent.is_some_and(|parent| parent.is_manual),
            label: &split.label,
        });
    }

    // The carry each month into the next, for every budget-like that rolls
    // over, through the month after this one.
    let mut accrual_end = ViewDate::new(Interval::Month, now);
    accrual_end.step_forward();
    let families = inputs.budgets.values().chain(inputs.sections.values()).chain(inputs.categories.values());
    for family in families {
        let Some(start) = family.roll_over_start_date.filter(|_| family.roll_over) else { continue };
        let history = data.history(&family.id);
        let mut month = ViewDate::new(Interval::Month, start);
        month.step_forward();
        while month.end_date().get_time() <= accrual_end.end_date().get_time() {
            let mut previous = month;
            previous.step_back();
            let previous_rolled = history.get(previous.end_date()).rolled_over_amount;
            let previous_amount = active_amount(inputs, family, previous.end_date(), Interval::Month);
            history.get(month.end_date()).rolled_over_amount += previous_rolled - previous_amount;
            month.step_forward();
        }
    }

    data
}

/// `CapacitySummary`: what a capacity's children plan at its `active_from`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CapacitySummary {
    pub children_total: f64,
    pub grand_children_total: f64,
}

/// `getCapacityData(…)`: each budget and section capacity's children's sum,
/// by capacity id.
pub fn capacity_data(inputs: &BudgetInputs) -> IndexMap<String, CapacitySummary> {
    let mut data: IndexMap<String, CapacitySummary> = IndexMap::new();
    let sum_active_at = |children: &[&Family], date: JsDate| -> f64 {
        let mut total = 0.0;
        for child in children {
            let amount = active_amount(inputs, child, date, Interval::Month);
            if amount.abs() == MAX_FLOAT {
                return limitless(amount);
            }
            total += amount;
        }
        total
    };
    for budget in inputs.budgets.values() {
        let sections = inputs.children(budget);
        let categories: Vec<&Family> = sections.iter().flat_map(|section| inputs.children(section)).collect();
        for capacity in &budget.capacities {
            let date = capacity.active_from.unwrap_or(JsDate(0.0));
            let summary = data.entry(capacity.capacity_id.clone()).or_default();
            summary.children_total = sum_active_at(&sections, date);
            summary.grand_children_total = sum_active_at(&categories, date);
        }
    }
    for section in inputs.sections.values() {
        let categories = inputs.children(section);
        for capacity in &section.capacities {
            let date = capacity.active_from.unwrap_or(JsDate(0.0));
            data.entry(capacity.capacity_id.clone()).or_default().children_total = sum_active_at(&categories, date);
        }
    }
    data
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::super::inputs::InputRows;
    use super::*;
    use crate::common::date::local_date;

    fn inputs(rows: Value) -> BudgetInputs {
        let list = |key: &str| rows.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
        BudgetInputs::new(&InputRows {
            transactions: list("transactions"),
            split_transactions: list("split_transactions"),
            accounts: list("accounts"),
            budgets: list("budgets"),
            sections: list("sections"),
            categories: list("categories"),
            transfers: list("transfers"),
        })
    }

    fn transaction(id: &str, date: &str, amount: f64, label: Value) -> Value {
        json!({ "transaction_id": id, "account_id": "acc", "date": date, "amount": amount, "label": label })
    }

    fn household() -> Value {
        json!({
            "accounts": [{ "account_id": "acc", "hide": false, "label": { "budget_id": "b" } }],
            "budgets": [{ "budget_id": "b", "name": "Household", "capacities": [{ "capacity_id": "bc", "month": 1000 }] }],
            "sections": [{ "section_id": "s", "budget_id": "b", "capacities": [{ "capacity_id": "sc", "month": 600 }] }],
            "categories": [
                { "category_id": "c1", "section_id": "s", "capacities": [{ "capacity_id": "c1c", "month": 400 }] },
                { "category_id": "c2", "section_id": "s", "capacities": [{ "capacity_id": "c2c", "month": 200 }] },
            ],
        })
    }

    fn with(mut base: Value, key: &str, rows: Value) -> Value {
        base[key] = rows;
        base
    }

    const CONFIRMED_C1: fn() -> Value = || json!({ "category_id": "c1", "category_confidence": 1 });

    #[test]
    fn confirmed_spending_counts_up_the_tree_and_the_rest_is_unsorted() {
        let inputs = inputs(with(
            household(),
            "transactions",
            json!([
                transaction("t1", "2026-03-05", 50.0, CONFIRMED_C1()),
                transaction("t2", "2026-03-06", 20.0, json!({ "category_id": "c2", "category_confidence": 0.8 })),
                transaction("t3", "2026-03-07", 0.0, json!({})),
            ]),
        ));
        let mut data = budget_data(&inputs, local_date("2026-03-20"));
        let march = local_date("2026-03-15");
        assert_eq!(data.history("c1").get(march).sorted_amount, 50.0);
        assert_eq!(data.history("s").get(march).sorted_amount, 50.0);
        let budget = *data.history("b").get(march);
        assert_eq!((budget.sorted_amount, budget.unsorted_amount, budget.number_of_unsorted_items), (50.0, 20.0, 1.0));
    }

    #[test]
    fn splits_take_their_amount_from_the_parent_and_transfers_drop_out() {
        let inputs = inputs(with(
            with(
                with(
                    household(),
                    "transactions",
                    json!([
                        transaction("t1", "2026-03-05", 100.0, CONFIRMED_C1()),
                        transaction("t2", "2026-03-05", 70.0, CONFIRMED_C1()),
                    ]),
                ),
                "split_transactions",
                json!([{ "split_transaction_id": "s1", "transaction_id": "t1", "amount": 30, "label": { "category_id": "c2", "category_confidence": 1 } }]),
            ),
            "transfers",
            json!([{ "pair_id": "p", "status": "confirmed", "transactions": [{ "transaction_id": "t2" }, { "transaction_id": "x" }] }]),
        ));
        let mut data = budget_data(&inputs, local_date("2026-03-20"));
        let march = local_date("2026-03-15");
        assert_eq!(data.history("c1").get(march).sorted_amount, 70.0);
        assert_eq!(data.history("c2").get(march).sorted_amount, 30.0);
        assert_eq!(data.history("b").get(march).sorted_amount, 100.0);
    }

    #[test]
    fn what_is_left_rolls_into_the_next_month_and_projects_forward() {
        let mut rows = household();
        rows["budgets"][0]["roll_over"] = json!(true);
        rows["budgets"][0]["roll_over_start_date"] = json!("2026-01-01");
        let inputs = inputs(with(rows, "transactions", json!([transaction("t1", "2026-01-10", 300.0, CONFIRMED_C1())])));
        let now = local_date("2026-02-10");
        let data = budget_data(&inputs, now);
        let budget = inputs.budgets.get("b").unwrap();
        // January spent 300 of 1000: 700 carries into February (negative is money left).
        let february = ViewDate::new(Interval::Month, local_date("2026-02-01"));
        assert_eq!(data.summary(&inputs, budget, &february, now).rolled_over_amount, -700.0);
        // February spends nothing: April gets March's carry plus another two months' capacity.
        let april = ViewDate::new(Interval::Month, local_date("2026-04-01"));
        assert_eq!(data.summary(&inputs, budget, &april, now).rolled_over_amount, -2700.0);
    }

    #[test]
    fn a_synced_capacity_sums_its_children_and_a_limitless_child_poisons_it() {
        let mut rows = household();
        rows["sections"][0]["capacities"][0]["is_synced"] = json!(true);
        let inputs_synced = inputs(rows.clone());
        let section = inputs_synced.sections.get("s").unwrap();
        let date = local_date("2026-03-15");
        assert_eq!(active_amount(&inputs_synced, section, date, Interval::Month), 600.0);
        rows["categories"][1]["capacities"][0]["month"] = json!(MAX_FLOAT);
        let inputs_limitless = inputs(rows);
        let section = inputs_limitless.sections.get("s").unwrap();
        assert_eq!(active_amount(&inputs_limitless, section, date, Interval::Month), MAX_FLOAT);
    }

    #[test]
    fn a_year_adds_each_months_own_capacity() {
        let mut rows = household();
        rows["budgets"][0]["capacities"] =
            json!([{ "capacity_id": "a", "month": 4000 }, { "capacity_id": "b", "month": 3000, "active_from": "2026-02-01" }]);
        let inputs = inputs(rows);
        let budget = inputs.budgets.get("b").unwrap();
        assert_eq!(active_amount(&inputs, budget, local_date("2026-06-01"), Interval::Year), 4000.0 + 11.0 * 3000.0);
    }

    #[test]
    fn capacity_data_sums_children_at_each_capacitys_start() {
        let inputs = inputs(household());
        let data = capacity_data(&inputs);
        assert_eq!(data["bc"], CapacitySummary { children_total: 600.0, grand_children_total: 600.0 });
        assert_eq!(data["sc"].children_total, 600.0);
    }
}
