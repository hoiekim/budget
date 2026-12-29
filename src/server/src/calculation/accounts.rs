//! `getBalanceData` (`src/client/lib/hooks/calculation/accounts.ts`): each
//! account's balance by month, from account snapshots, then holding
//! snapshots, then transactions, as the account graphs show it.

use std::collections::HashSet;

use indexmap::IndexMap;

use super::holdings::fold_cost_basis;
use super::portfolio::{or_zero, Account, AccountSnapshot, HoldingSnapshot, InvestmentTransaction, PortfolioInputs};
use super::view_date::{Interval, ViewDate};
use crate::common::date::{get_year_month_string, local_date};
use crate::js::JsDate;

/// `Math.max(a, b)`: NaN wins, and +0 beats -0.
pub fn js_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == b {
        if a.is_sign_positive() { a } else { b }
    } else if a > b {
        a
    } else {
        b
    }
}

/// `BalanceHistory`: amounts by `YYYY-MM`, in the order first set, and the
/// earliest and latest dates set.
#[derive(Clone, Debug, Default)]
pub struct BalanceHistory {
    data: IndexMap<String, f64>,
    range: Option<(JsDate, JsDate)>,
}

impl BalanceHistory {
    pub fn set(&mut self, date: JsDate, amount: f64) {
        match &mut self.range {
            None => self.range = Some((date, date)),
            Some(range) => {
                if range.1.get_time() < date.get_time() {
                    range.1 = date;
                } else if date.get_time() < range.0.get_time() {
                    range.0 = date;
                }
            }
        }
        self.data.insert(get_year_month_string(date), amount);
    }

    pub fn get(&self, date: JsDate) -> Option<f64> {
        self.data.get(&get_year_month_string(date)).copied()
    }

    fn add(&mut self, date: JsDate, amount: f64) {
        let existing = or_zero(self.get(date));
        self.set(date, existing + amount);
    }

    /// The earliest and latest dates set.
    pub fn range(&self) -> Option<(JsDate, JsDate)> {
        self.range
    }

    pub fn start_date(&self) -> Option<ViewDate> {
        self.range.map(|(start, _)| ViewDate::new(Interval::Month, start))
    }

    pub fn end_date(&self) -> Option<ViewDate> {
        self.range.map(|(_, end)| ViewDate::new(Interval::Month, end))
    }

    /// Each month's amount, by `YYYY-MM`, in the order first set.
    pub fn entries(&self) -> impl Iterator<Item = (&String, f64)> {
        self.data.iter().map(|(key, amount)| (key, *amount))
    }
}

/// `BalanceData`: each account's history, by account id.
#[derive(Clone, Debug, Default)]
pub struct BalanceData {
    data: IndexMap<String, BalanceHistory>,
}

impl BalanceData {
    /// `get(accountId)`, which makes an empty history the first time.
    pub fn history(&mut self, account_id: &str) -> &mut BalanceHistory {
        self.data.entry(account_id.to_string()).or_default()
    }

    pub fn get(&self, account_id: &str) -> Option<&BalanceHistory> {
        self.data.get(account_id)
    }

    fn set(&mut self, account_id: &str, date: JsDate, amount: f64) {
        self.history(account_id).set(date, amount);
    }

    fn value(&mut self, account_id: &str, date: JsDate) -> Option<f64> {
        self.history(account_id).get(date)
    }

    pub fn entries(&self) -> impl Iterator<Item = (&String, &BalanceHistory)> {
        self.data.iter()
    }
}

fn from_transactions(inputs: &PortfolioInputs, today: JsDate) -> BalanceData {
    let accounts = &inputs.accounts;
    let mut data = BalanceData::default();
    for account in accounts.values() {
        data.set(&account.account_id, today, account.balance());
    }

    for transaction in inputs.transactions.values() {
        let Some(account_id) = transaction.account_id.as_deref() else { continue };
        let Some(account) = accounts.get(account_id) else { continue };
        let date = transaction.date;
        if today.get_time() < date.get_time() {
            continue;
        }
        let mut month = ViewDate::new(Interval::Month, date);
        month.step_back();
        let delta = if account.is_liability() { -transaction.amount } else { transaction.amount };
        data.history(account_id).add(month.end_date(), delta);
    }

    for account_id in accounts.keys() {
        let history = data.history(account_id);
        let (Some(start), Some(mut end)) = (history.start_date(), history.end_date()) else { continue };
        while start.end_date().get_time() <= end.end_date().get_time() {
            let amount = or_zero(history.get(end.end_date()));
            let mut later = end;
            later.step_forward();
            let later_amount = or_zero(history.get(later.end_date()));
            history.set(end.end_date(), later_amount + amount);
            end.step_back();
        }
    }

    add_investment_cost_basis(&mut data, inputs, today);
    data
}

/// Subtypes whose rows move cash in a known direction.
const CASH_ARRIVING_SUBTYPES: [&str; 15] = [
    "contribution",
    "deposit",
    "dividend",
    "dividend reinvestment",
    "interest",
    "interest receivable",
    "interest reinvestment",
    "long-term capital gain",
    "long-term capital gain reinvestment",
    "non-qualified dividend",
    "pending credit",
    "qualified dividend",
    "return of principal",
    "short-term capital gain",
    "short-term capital gain reinvestment",
];

const CASH_LEAVING_SUBTYPES: [&str; 15] = [
    "account fee",
    "fund fee",
    "legal fee",
    "loan payment",
    "management fee",
    "margin expense",
    "miscellaneous fee",
    "non-resident tax",
    "pending debit",
    "send",
    "tax",
    "tax withheld",
    "transfer fee",
    "trust fee",
    "withdrawal",
];

/// `cashDirection`: +1 when a no-share row's money arrives, -1 when it
/// leaves, 0 to fall back to the sign of its amount.
fn cash_direction(transaction: &InvestmentTransaction) -> f64 {
    if transaction.is("cancel") {
        return 0.0;
    }
    let subtype = transaction.subtype.as_deref().unwrap_or_default();
    if transaction.subtype.is_some() && CASH_ARRIVING_SUBTYPES.contains(&subtype) {
        1.0
    } else if transaction.subtype.is_some() && CASH_LEAVING_SUBTYPES.contains(&subtype) {
        -1.0
    } else {
        0.0
    }
}

/// Investment transactions sorted by day, as `sort((a, b) => new LocalDate(a.date) - new LocalDate(b.date))`
/// leaves them: a stable sort, dates that don't parse kept where they were among their equals.
pub fn sort_by_day(transactions: &mut [&InvestmentTransaction]) {
    transactions.sort_by(|a, b| {
        let (a, b) = (local_date(&a.date).get_time(), local_date(&b.date).get_time());
        a.partial_cmp(&b).unwrap_or(std::cmp::Ordering::Equal)
    });
}

/// `addInvestmentCostBasis`: each investment account's running cost basis
/// and cash, by month.
fn add_investment_cost_basis(data: &mut BalanceData, inputs: &PortfolioInputs, today: JsDate) {
    let mut by_account: IndexMap<&str, Vec<&InvestmentTransaction>> = IndexMap::new();
    for transaction in inputs.investment_transactions.values() {
        let Some(account_id) = transaction.account_id.as_deref().filter(|id| inputs.accounts.contains_key(*id)) else { continue };
        if today.get_time() < local_date(&transaction.date).get_time() {
            continue;
        }
        by_account.entry(account_id).or_default().push(transaction);
    }

    for (account_id, mut transactions) in by_account {
        sort_by_day(&mut transactions);
        let mut positions: IndexMap<&str, (f64, f64)> = IndexMap::new();
        let mut cash = 0.0;
        let mut monthly_totals: IndexMap<u64, f64> = IndexMap::new();

        for transaction in transactions {
            let amount = transaction.amount.unwrap_or(0.0);
            if transaction.is_trade() {
                let security_id = transaction.security_id.as_deref().unwrap_or("");
                let position = positions.get(security_id).copied().unwrap_or((0.0, 0.0));
                positions.insert(security_id, fold_cost_basis(position, transaction));
                cash = if transaction.share_movement_direction()
                    == Some(crate::common::investment_transaction_shape::ShareMovementDirection::Buy)
                {
                    js_max(0.0, cash - js_max(0.0, amount))
                } else {
                    cash + amount.abs()
                };
            } else {
                let direction = cash_direction(transaction);
                cash = if direction == 0.0 { js_max(0.0, cash - amount) } else { js_max(0.0, cash + direction * amount.abs()) };
            }

            let invested = positions.values().fold(0.0, |sum, (cost, _)| sum + cost);
            let month_end = ViewDate::new(Interval::Month, local_date(&transaction.date)).end_date().get_time();
            monthly_totals.insert(month_key(month_end), js_max(0.0, invested + cash));
        }

        for (month, total) in monthly_totals {
            let date = JsDate::from_ms(f64::from_bits(month));
            if get_year_month_string(date) == get_year_month_string(today) {
                continue;
            }
            data.set(account_id, date, total);
        }
    }
}

/// A `Map` key for a time: NaN is one key, as `SameValueZero` has it.
fn month_key(time: f64) -> u64 {
    if time.is_nan() { f64::NAN.to_bits() } else { time.to_bits() }
}

fn from_account_snapshots(inputs: &PortfolioInputs, today: JsDate) -> BalanceData {
    let today_month = get_year_month_string(today);
    let mut history: IndexMap<String, IndexMap<&str, &AccountSnapshot>> = IndexMap::new();
    for snapshot in inputs.account_snapshots.values() {
        if snapshot.current.is_none() {
            continue;
        }
        let month = get_year_month_string(local_date(&snapshot.date));
        if month > today_month {
            continue;
        }
        let bucket = history.entry(month).or_default();
        match bucket.get(snapshot.account_id.as_str()) {
            Some(existing) if existing.date >= snapshot.date => {}
            _ => {
                bucket.insert(&snapshot.account_id, snapshot);
            }
        }
    }

    let mut data = BalanceData::default();
    for bucket in history.values() {
        for account_id in inputs.accounts.keys() {
            if let Some(snapshot) = bucket.get(account_id.as_str()) {
                data.set(account_id, local_date(&snapshot.date), or_zero(snapshot.current));
            }
        }
    }
    for account in inputs.accounts.values() {
        if account.current.is_some() {
            data.set(&account.account_id, today, account.balance());
        }
    }
    data
}

fn from_holding_snapshots<'a>(
    inputs: &PortfolioInputs,
    holding_snapshots: impl Iterator<Item = &'a HoldingSnapshot>,
    today: JsDate,
) -> BalanceData {
    type ValuedHoldings<'b> = IndexMap<&'b str, (&'b str, f64)>;
    let today_month = get_year_month_string(today);
    let mut history: IndexMap<String, IndexMap<&str, ValuedHoldings<'_>>> = IndexMap::new();
    let mut unvalued: IndexMap<String, IndexMap<&str, HashSet<&str>>> = IndexMap::new();
    for snapshot in holding_snapshots {
        if !inputs.accounts.contains_key(&snapshot.account_id) {
            continue;
        }
        let month = get_year_month_string(local_date(&snapshot.date));
        if month > today_month {
            continue;
        }
        let Some(value) = snapshot.institution_value.filter(|value| !value.is_nan()) else {
            unvalued
                .entry(month)
                .or_default()
                .entry(snapshot.account_id.as_str())
                .or_default()
                .insert(snapshot.holding_id.as_str());
            continue;
        };
        let holdings = history.entry(month).or_default().entry(snapshot.account_id.as_str()).or_default();
        match holdings.get(snapshot.holding_id.as_str()) {
            Some((existing_date, _)) if *existing_date >= snapshot.date.as_str() => {}
            _ => {
                holdings.insert(snapshot.holding_id.as_str(), (snapshot.date.as_str(), value));
            }
        }
    }

    let mut months: Vec<&String> = history.keys().collect();
    months.sort();

    let mut latest_by_account: IndexMap<&str, IndexMap<&str, f64>> = IndexMap::new();
    let mut data = BalanceData::default();
    for month in months {
        let month_date = local_date(&format!("{month}-15"));
        let accounts = &history[month];
        for (account_id, holdings) in accounts {
            let latest = latest_by_account.entry(*account_id).or_default();
            for (holding_id, (_, value)) in holdings {
                latest.insert(*holding_id, *value);
            }
            let has_unvalued_without_prior = unvalued
                .get(month)
                .and_then(|by_account| by_account.get(account_id))
                .is_some_and(|ids| ids.iter().any(|id| !latest.contains_key(id)));
            if has_unvalued_without_prior {
                continue;
            }
            let total: f64 = latest.values().sum();
            data.set(account_id, month_date, total);
        }
    }
    data
}

/// `getBalanceData`: each account's balance by month, from its account
/// snapshots, else its holding snapshots, else its transactions, else the
/// month before, each where the account's graph options allow it.
pub fn balance_data<'a>(
    inputs: &PortfolioInputs,
    holding_snapshots: impl Iterator<Item = &'a HoldingSnapshot>,
    today: JsDate,
) -> BalanceData {
    let mut from_transactions = from_transactions(inputs, today);
    let mut from_snapshots = from_account_snapshots(inputs, today);
    let mut from_holdings = from_holding_snapshots(inputs, holding_snapshots, today);

    let mut merged = BalanceData::default();
    for Account { account_id: id, use_snapshots, use_holding_snapshots, use_transactions, .. } in inputs.accounts.values() {
        let histories = [from_transactions.history(id).clone(), from_snapshots.history(id).clone(), from_holdings.history(id).clone()];
        let starts: Vec<ViewDate> = histories.iter().filter_map(BalanceHistory::start_date).collect();
        let Some(first) = starts.first() else { continue };
        let mut start = starts.iter().skip(1).fold(*first, |earliest, current| {
            if current.end_date().get_time() < earliest.end_date().get_time() { *current } else { earliest }
        });
        let ends: Vec<ViewDate> = histories.iter().filter_map(BalanceHistory::end_date).collect();
        let end = ends.iter().skip(1).fold(ends[0], |latest, current| {
            if current.end_date().get_time() > latest.end_date().get_time() { *current } else { latest }
        });

        let mut previous = 0.0;
        while start.end_date().get_time() <= end.end_date().get_time() {
            let date = start.end_date();
            let from_transaction = from_transactions.value(id, date);
            let from_snapshot = from_snapshots.value(id, date);
            let from_holding = from_holdings.value(id, date);
            let balance = match (from_snapshot, from_holding, from_transaction) {
                (Some(balance), _, _) if *use_snapshots => balance,
                (_, Some(balance), _) if *use_holding_snapshots => balance,
                (_, _, Some(balance)) if *use_transactions => balance,
                _ => previous,
            };
            merged.set(id, date, balance);
            previous = balance;
            start.step_forward();
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::calculation::portfolio::PortfolioRows;

    fn months(data: &BalanceData, id: &str) -> Vec<(String, f64)> {
        data.get(id).map(|history| history.entries().map(|(key, amount)| (key.clone(), amount)).collect()).unwrap_or_default()
    }

    #[test]
    fn transactions_walk_back_from_the_live_balance() {
        let rows = PortfolioRows {
            accounts: vec![json!({ "account_id": "a", "balances": { "current": 100 } })],
            transactions: vec![
                json!({ "transaction_id": "t1", "account_id": "a", "date": "2026-03-10", "amount": 30 }),
                json!({ "transaction_id": "t2", "account_id": "a", "date": "2026-02-10", "amount": -5 }),
            ],
            ..PortfolioRows::default()
        };
        let inputs = PortfolioInputs::from_rows(&rows);
        let data = balance_data(&inputs, inputs.holding_snapshots.values(), local_date("2026-03-20"));
        assert_eq!(months(&data, "a"), vec![("2026-01".into(), 125.0), ("2026-02".into(), 130.0), ("2026-03".into(), 100.0)]);
    }

    #[test]
    fn an_account_snapshot_wins_over_the_other_tiers() {
        let rows = PortfolioRows {
            accounts: vec![json!({ "account_id": "a", "balances": { "current": 100 } })],
            snapshots: vec![json!({ "snapshot": { "snapshot_id": "s", "date": "2026-01-31" }, "account": { "account_id": "a", "balances": { "current": 70 } } })],
            ..PortfolioRows::default()
        };
        let inputs = PortfolioInputs::from_rows(&rows);
        let data = balance_data(&inputs, inputs.holding_snapshots.values(), local_date("2026-03-20"));
        assert_eq!(months(&data, "a"), vec![("2026-01".into(), 70.0), ("2026-02".into(), 70.0), ("2026-03".into(), 100.0)]);
    }

    #[test]
    fn math_max_keeps_nan_and_positive_zero() {
        assert!(js_max(0.0, f64::NAN).is_nan());
        assert!(js_max(-0.0, 0.0).is_sign_positive());
        assert!(js_max(0.0, -0.0).is_sign_positive());
    }

    #[test]
    fn holding_snapshots_carry_unsnapshotted_holdings_forward_across_months() {
        let rows = PortfolioRows {
            accounts: vec![json!({ "account_id": "a", "type": "investment", "balances": { "current": null } })],
            snapshots: vec![
                // Inserted out of chronological order.
                json!({ "snapshot": { "snapshot_id": "s4", "date": "2025-06-15" }, "holding": { "account_id": "a", "security_id": "sec2", "institution_value": 450 } }),
                json!({ "snapshot": { "snapshot_id": "s3", "date": "2025-02-15" }, "holding": { "account_id": "a", "security_id": "sec1", "institution_value": 650 } }),
                json!({ "snapshot": { "snapshot_id": "s1", "date": "2025-01-15" }, "holding": { "account_id": "a", "security_id": "sec1", "institution_value": 600 } }),
                json!({ "snapshot": { "snapshot_id": "s2", "date": "2025-01-15" }, "holding": { "account_id": "a", "security_id": "sec2", "institution_value": 400 } }),
            ],
            ..PortfolioRows::default()
        };
        let inputs = PortfolioInputs::from_rows(&rows);
        let data = balance_data(&inputs, inputs.holding_snapshots.values(), local_date("2025-06-20"));
        assert_eq!(
            months(&data, "a"),
            vec![
                ("2025-01".into(), 1000.0),
                ("2025-02".into(), 1050.0),
                ("2025-03".into(), 1050.0),
                ("2025-04".into(), 1050.0),
                ("2025-05".into(), 1050.0),
                ("2025-06".into(), 1100.0),
            ]
        );
    }

    #[test]
    fn holding_snapshots_defer_unvalued_months_and_honor_explicit_zero() {
        let rows = PortfolioRows {
            accounts: vec![json!({ "account_id": "a", "type": "investment", "balances": { "current": null } })],
            snapshots: vec![
                json!({ "snapshot": { "snapshot_id": "a1", "date": "2025-01-15" }, "account": { "account_id": "a", "balances": { "current": 1000 } } }),
                json!({ "snapshot": { "snapshot_id": "h1", "date": "2025-02-15" }, "holding": { "account_id": "a", "security_id": "sec1", "institution_value": 300 } }),
                json!({ "snapshot": { "snapshot_id": "h2", "date": "2025-02-15" }, "holding": { "account_id": "a", "security_id": "sec2", "institution_value": null } }),
                json!({ "snapshot": { "snapshot_id": "h3", "date": "2025-03-15" }, "holding": { "account_id": "a", "security_id": "sec2", "institution_value": 750 } }),
                json!({ "snapshot": { "snapshot_id": "h4", "date": "2025-04-05" }, "holding": { "account_id": "a", "security_id": "sec1", "institution_value": 400 } }),
                json!({ "snapshot": { "snapshot_id": "h5", "date": "2025-04-20" }, "holding": { "account_id": "a", "security_id": "sec1", "institution_value": null } }),
                json!({ "snapshot": { "snapshot_id": "h6", "date": "2025-05-15" }, "holding": { "account_id": "a", "security_id": "sec1", "institution_value": 0 } }),
            ],
            ..PortfolioRows::default()
        };
        let inputs = PortfolioInputs::from_rows(&rows);
        let data = balance_data(&inputs, inputs.holding_snapshots.values(), local_date("2025-05-20"));
        assert_eq!(
            months(&data, "a"),
            vec![
                ("2025-01".into(), 1000.0),
                ("2025-02".into(), 1000.0),
                ("2025-03".into(), 1050.0),
                ("2025-04".into(), 1150.0),
                ("2025-05".into(), 750.0),
            ]
        );
    }
}
