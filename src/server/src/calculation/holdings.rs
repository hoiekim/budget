//! `getHoldingsValueData`, `getEarningsForPeriod` (`src/client/lib/hooks/calculation/holdings.ts`)
//! and `withDerivedHoldingSnapshots` (`derived-holdings.ts`): each holding's
//! value, price and cost basis by month, the positions derived from
//! transactions, and what holdings earned between two months.

use indexmap::{IndexMap, IndexSet};

use super::accounts::{js_max, sort_by_day};
use super::portfolio::{first_ten, HoldingSnapshot, InvestmentTransaction, PortfolioInputs};
use crate::common::constants::DERIVED_HOLDING_SNAPSHOT_PREFIX;
use crate::common::date::{get_year_month_string, local_date};
use crate::common::holding_positions::{derive_positions, is_derived_position_transaction_id, DerivePositionsInput};
use crate::common::investment_transaction_shape::ShareMovementDirection;
use crate::js::{Json, JsDate};

/// `foldCostBasis`: one transaction folded into a running `(totalCost, totalQuantity)`.
pub fn fold_cost_basis((mut total_cost, mut total_quantity): (f64, f64), transaction: &InvestmentTransaction) -> (f64, f64) {
    let quantity = transaction.quantity.unwrap_or(0.0);
    let direction = transaction.share_movement_direction();
    if direction == Some(ShareMovementDirection::Buy) {
        total_cost += transaction.price.unwrap_or(0.0) * quantity + super::portfolio::or_zero(transaction.fees);
        total_quantity += quantity;
    } else if direction == Some(ShareMovementDirection::Sell) && total_quantity > 0.0 {
        let sold = quantity.abs();
        total_cost -= (total_cost / total_quantity) * sold;
        total_quantity -= sold;
    }
    (js_max(0.0, total_cost), js_max(0.0, total_quantity))
}

/// A security's latest close in a month, and the day it was recorded.
#[derive(Clone, Debug)]
struct PriceEntry {
    price: f64,
    source_date: String,
}

/// `buildSecurityPriceIndex`: security id → `YYYY-MM` → the month's latest close.
fn security_price_index(inputs: &PortfolioInputs) -> IndexMap<String, IndexMap<String, PriceEntry>> {
    let mut index: IndexMap<String, IndexMap<String, PriceEntry>> = IndexMap::new();
    for snapshot in inputs.security_snapshots.values() {
        let Some(price) = snapshot.close_price else { continue };
        if snapshot.security_id.is_empty() || snapshot.date.is_empty() {
            continue;
        }
        let month = get_year_month_string(local_date(&snapshot.date));
        let months = index.entry(snapshot.security_id.clone()).or_default();
        match months.get(&month) {
            Some(existing) if snapshot.date <= existing.source_date => {}
            _ => {
                months.insert(month, PriceEntry { price, source_date: snapshot.date.clone() });
            }
        }
    }
    index
}

/// `getPriceForHolding`: the later of the security's close (on or before the
/// month) and the broker's price, else the value over the quantity.
fn price_for_holding(holding: &HoldingSnapshot, index: &IndexMap<String, IndexMap<String, PriceEntry>>, date: JsDate) -> Option<f64> {
    let target = get_year_month_string(date);
    let security_entry = if holding.security_id.is_empty() {
        None
    } else {
        index.get(&holding.security_id).and_then(|months| {
            let mut latest: Option<(&String, &PriceEntry)> = None;
            for (month, entry) in months {
                if *month <= target && latest.is_none_or(|(latest_month, _)| month > latest_month) {
                    latest = Some((month, entry));
                }
            }
            latest.map(|(_, entry)| entry).filter(|entry| entry.price > 0.0)
        })
    };
    let institution = holding.institution_price.filter(|price| *price > 0.0);

    match (security_entry, institution) {
        (Some(entry), Some(price)) => Some(if entry.source_date >= holding.date { entry.price } else { price }),
        (Some(entry), None) => Some(entry.price),
        (None, Some(price)) => Some(price),
        (None, None) => match (holding.quantity, holding.institution_value) {
            (Some(quantity), Some(value)) if quantity != 0.0 => Some(value / quantity).filter(|price| *price > 0.0),
            _ => None,
        },
    }
}

/// `inferCostBasis`: the average cost of a holding's trades through `as_of`, `None` with no shares left.
fn infer_cost_basis(inputs: &PortfolioInputs, account_id: &str, security_id: &str, as_of: JsDate) -> Option<f64> {
    let mut transactions: Vec<&InvestmentTransaction> = inputs
        .investment_transactions
        .values()
        .filter(|t| t.account_id.as_deref() == Some(account_id) && t.security_id.as_deref() == Some(security_id))
        // `!(date > asOf)`, which keeps a trade whose date doesn't read.
        .filter(|t| local_date(&t.date).get_time().partial_cmp(&as_of.get_time()) != Some(std::cmp::Ordering::Greater))
        .collect();
    sort_by_day(&mut transactions);
    let (cost, quantity) = transactions.into_iter().fold((0.0, 0.0), fold_cost_basis);
    (quantity > 0.0).then_some(cost)
}

/// `HoldingValueSummary`.
#[derive(Clone, Debug, PartialEq)]
pub struct HoldingValue {
    pub value: f64,
    pub cost_basis: Option<f64>,
    pub quantity: Option<f64>,
    pub price: f64,
    pub security_id: String,
    pub account_id: String,
    pub cost_basis_inferred: bool,
    pub is_cash: bool,
}

impl HoldingValue {
    pub fn unrealized_gain(&self) -> Option<f64> {
        self.cost_basis.map(|cost| self.value - cost)
    }
}

/// `HoldingsValueData`: holding id (`account_security`) → `YYYY-MM` → value.
#[derive(Clone, Debug, Default)]
pub struct HoldingsValueData {
    pub holdings: IndexMap<String, IndexMap<String, HoldingValue>>,
}

impl HoldingsValueData {
    pub fn get(&self, holding_id: &str, date: JsDate) -> Option<&HoldingValue> {
        self.holdings.get(holding_id).and_then(|months| months.get(&get_year_month_string(date)))
    }
}

/// `getHoldingsValueData`.
pub fn holdings_value_data(inputs: &PortfolioInputs, holding_snapshots: &IndexMap<String, HoldingSnapshot>) -> HoldingsValueData {
    let index = security_price_index(inputs);
    let mut by_holding: IndexMap<String, IndexMap<String, &HoldingSnapshot>> = IndexMap::new();
    for snapshot in holding_snapshots.values() {
        let holding_id = format!("{}_{}", snapshot.account_id, snapshot.security_id);
        let month = get_year_month_string(local_date(&snapshot.date));
        let months = by_holding.entry(holding_id).or_default();
        match months.get(&month) {
            Some(existing) if snapshot.date <= existing.date => {}
            _ => {
                months.insert(month, snapshot);
            }
        }
    }

    let mut data = HoldingsValueData::default();
    for (holding_id, months) in &by_holding {
        for (month, snapshot) in months {
            let date = local_date(&format!("{month}-15"));
            let Some(price) = price_for_holding(snapshot, &index, date) else { continue };
            let value = price * snapshot.quantity.unwrap_or(0.0);
            let is_cash = snapshot.institution_price == Some(1.0)
                || inputs.securities.get(&snapshot.security_id).is_some_and(|security| security.is_cash);
            let mut cost_basis = if is_cash { Some(value) } else { snapshot.cost_basis };
            let mut cost_basis_inferred = false;
            let is_derived = snapshot.snapshot_id.starts_with(DERIVED_HOLDING_SNAPSHOT_PREFIX);
            if !is_cash && !is_derived && matches!(snapshot.cost_basis, None | Some(0.0)) && snapshot.quantity != Some(0.0) {
                if let Some(inferred) = infer_cost_basis(inputs, &snapshot.account_id, &snapshot.security_id, date).filter(|cost| *cost > 0.0) {
                    cost_basis = Some(inferred);
                    cost_basis_inferred = true;
                }
            }
            let summary = HoldingValue {
                value,
                cost_basis,
                quantity: snapshot.quantity,
                price,
                security_id: snapshot.security_id.clone(),
                account_id: snapshot.account_id.clone(),
                cost_basis_inferred,
                is_cash,
            };
            data.holdings.entry(holding_id.clone()).or_default().insert(get_year_month_string(date), summary);
        }
    }
    data
}

/// One holding's line in [`earnings_for_period`].
#[derive(Clone, Debug, PartialEq)]
pub struct HoldingEarnings {
    pub holding_id: String,
    pub security_id: String,
    pub account_id: String,
    pub start_value: f64,
    pub end_value: f64,
    pub cost_basis: Option<f64>,
    pub cost_basis_inferred: bool,
    pub unrealized_gain: Option<f64>,
    pub period_return: f64,
}

/// `EarningsResult`.
#[derive(Clone, Debug, PartialEq)]
pub struct Earnings {
    pub holdings: Vec<HoldingEarnings>,
    pub total_start_value: f64,
    pub total_end_value: f64,
    pub total_cost_basis: Option<f64>,
    pub total_unrealized_gain: Option<f64>,
    pub total_period_return: f64,
}

/// `getEarningsForPeriod`: each holding's value at the start and end months, its gain, and the totals.
pub fn earnings_for_period(data: &HoldingsValueData, start: JsDate, end: JsDate) -> Earnings {
    let mut holdings = Vec::new();
    let (mut total_start, mut total_end) = (0.0, 0.0);
    let (mut total_cost, mut total_gain) = (Some(0.0), Some(0.0));
    for holding_id in data.holdings.keys() {
        let start_summary = data.get(holding_id, start);
        let end_summary = data.get(holding_id, end);
        let Some(reference) = end_summary.or(start_summary) else { continue };
        let start_value = start_summary.map_or(0.0, |summary| summary.value);
        let end_value = end_summary.map_or(0.0, |summary| summary.value);
        let unrealized_gain = reference.cost_basis.map(|cost| end_value - cost);
        holdings.push(HoldingEarnings {
            holding_id: holding_id.clone(),
            security_id: reference.security_id.clone(),
            account_id: reference.account_id.clone(),
            start_value,
            end_value,
            cost_basis: reference.cost_basis,
            cost_basis_inferred: reference.cost_basis_inferred,
            unrealized_gain,
            period_return: end_value - start_value,
        });
        total_start += start_value;
        total_end += end_value;
        total_cost = total_cost.and_then(|total| reference.cost_basis.map(|cost| total + cost));
        total_gain = total_gain.and_then(|total| unrealized_gain.map(|gain| total + gain));
    }
    Earnings {
        holdings,
        total_start_value: total_start,
        total_end_value: total_end,
        total_cost_basis: total_cost,
        total_unrealized_gain: total_gain,
        total_period_return: total_end - total_start,
    }
}

/// `withDerivedHoldingSnapshots`: the stored holding snapshots, plus one for
/// each day a holding with imported rows has a movement and the 1st of each
/// later month through `today`'s, where no snapshot was entered that day.
pub fn with_derived_holding_snapshots(inputs: &PortfolioInputs, today: JsDate) -> anyhow::Result<IndexMap<String, HoldingSnapshot>> {
    let through_month = get_year_month_string(today);
    let mut movements: IndexMap<String, Vec<Json>> = IndexMap::new();
    let mut derived: IndexSet<String> = IndexSet::new();
    let text = |value: &Option<String>| value.clone().unwrap_or_else(|| "null".to_string());
    for transaction in inputs.investment_transactions.values() {
        let Some(security_id) = transaction.security_id.as_deref().filter(|id| !id.is_empty()) else { continue };
        let key = format!("{}\0{security_id}", text(&transaction.account_id));
        movements.entry(key.clone()).or_default().push(transaction.movement());
        if is_derived_position_transaction_id(&transaction.investment_transaction_id) {
            derived.insert(key);
        }
    }
    let mut result = inputs.holding_snapshots.clone();
    if derived.is_empty() {
        return Ok(result);
    }

    let number = |value: Option<f64>| value.map(crate::js::num).unwrap_or(Json::Null);
    let mut entered: IndexMap<String, Vec<Json>> = IndexMap::new();
    for snapshot in inputs.holding_snapshots.values() {
        let key = format!("{}\0{}", snapshot.account_id, snapshot.security_id);
        if !derived.contains(&key) {
            continue;
        }
        entered.entry(key).or_default().push(serde_json::json!({
            "snapshot_id": snapshot.snapshot_id,
            "date": first_ten(&snapshot.date),
            "quantity": number(snapshot.quantity),
            "cost_basis": number(snapshot.cost_basis),
            "institution_price": number(snapshot.institution_price),
        }));
    }

    let no_entries = Vec::new();
    for key in &derived {
        let (account_id, security_id) = key.split_once('\0').unwrap_or((key.as_str(), ""));
        let entered = entered.get(key).unwrap_or(&no_entries);
        let entered_dates: IndexSet<&str> = entered.iter().filter_map(|entry| entry["date"].as_str()).collect();
        let positions = derive_positions(&DerivePositionsInput {
            movements: movements.get(key).map(Vec::as_slice).unwrap_or_default(),
            entered,
            through_month: &through_month,
            replace: false,
        })?
        .positions;
        for dated in positions {
            let date = dated["date"].as_str().unwrap_or_default().to_string();
            if entered_dates.contains(date.as_str()) {
                continue;
            }
            let position = &dated["position"];
            let read = |key: &str| position.get(key).and_then(Json::as_f64);
            let (quantity, price) = (read("quantity"), read("price"));
            let snapshot_id = format!("{DERIVED_HOLDING_SNAPSHOT_PREFIX}{account_id}-{security_id}-{}", date.replace('-', ""));
            let snapshot = HoldingSnapshot {
                snapshot_id: snapshot_id.clone(),
                date: format!("{date}T12:00:00.000Z"),
                account_id: account_id.to_string(),
                security_id: security_id.to_string(),
                holding_id: format!("{account_id}_{security_id}"),
                quantity,
                cost_basis: read("costBasis"),
                institution_price: price,
                institution_value: Some(quantity.unwrap_or(0.0) * price.unwrap_or(0.0)),
            };
            result.insert(snapshot_id, snapshot);
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::calculation::portfolio::PortfolioRows;

    fn trade(id: &str, kind: &str, date: &str, quantity: f64, price: f64) -> Json {
        json!({ "investment_transaction_id": id, "account_id": "a", "security_id": "x", "type": kind, "date": date, "quantity": quantity, "price": price, "amount": quantity * price })
    }

    #[test]
    fn a_sale_takes_out_basis_by_shares() {
        let buy = InvestmentTransaction::from_json(&trade("1", "buy", "2026-01-02", 10.0, 5.0));
        let sell = InvestmentTransaction::from_json(&trade("2", "sell", "2026-01-03", -5.0, 20.0));
        assert_eq!(fold_cost_basis(fold_cost_basis((0.0, 0.0), &buy), &sell), (25.0, 5.0));
    }

    #[test]
    fn a_buy_with_negative_quantity_is_folded_as_a_sale() {
        let buy = InvestmentTransaction::from_json(&trade("1", "buy", "2026-01-02", 10.0, 5.0));
        let legacy_sale = InvestmentTransaction::from_json(&trade("2", "buy", "2026-01-03", -5.0, 20.0));
        assert_eq!(fold_cost_basis(fold_cost_basis((0.0, 0.0), &buy), &legacy_sale), (25.0, 5.0));
    }

    #[test]
    fn a_holding_without_cost_infers_it_from_its_trades() {
        let rows = PortfolioRows {
            accounts: vec![json!({ "account_id": "a" })],
            investment_transactions: vec![trade("1", "buy", "2026-01-02", 10.0, 5.0)],
            snapshots: vec![json!({ "snapshot": { "snapshot_id": "h", "date": "2026-01-20" }, "holding": { "account_id": "a", "security_id": "x", "quantity": 10, "institution_price": 6 } })],
            ..PortfolioRows::default()
        };
        let inputs = PortfolioInputs::from_rows(&rows);
        let data = holdings_value_data(&inputs, &inputs.holding_snapshots);
        let value = data.get("a_x", local_date("2026-01-15")).unwrap();
        assert_eq!((value.value, value.cost_basis, value.cost_basis_inferred), (60.0, Some(50.0), true));
        let earnings = earnings_for_period(&data, local_date("2025-12-15"), local_date("2026-01-15"));
        assert_eq!(earnings.total_period_return, 60.0);
        assert_eq!(earnings.total_unrealized_gain, Some(10.0));
    }
}
