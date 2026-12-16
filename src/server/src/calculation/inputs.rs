//! What the calculations read, built from the rows the API gives the client:
//! the fields of `Transaction`, `SplitTransaction`, `Account`, `Budget`,
//! `Section`, `Category`, `Capacity` and `TransferPair` that a figure
//! depends on, read the way the client's model constructors read them.

use std::collections::HashMap;

use indexmap::IndexMap;

use crate::common::date::local_date;
use crate::js::{to_js_string, truthy, truthy_opt, Json, JsDate};

/// `MAX_FLOAT`: a capacity of this size (or its negative) has no limit.
pub const MAX_FLOAT: f64 = 3.402823567e38;

fn string_of(value: Option<&Json>) -> Option<String> {
    match value {
        Some(Json::String(text)) => Some(text.clone()),
        _ => None,
    }
}

/// A number field; `null` and a missing field add up as 0, as they do in JavaScript arithmetic.
fn number_of(value: Option<&Json>) -> f64 {
    value.and_then(Json::as_f64).unwrap_or(0.0)
}

/// `new LocalDate(value)` for a date field the models convert only when it is a string.
fn date_of(value: Option<&Json>) -> Option<JsDate> {
    match value {
        None | Some(Json::Null) => None,
        Some(Json::String(text)) => Some(local_date(text)),
        Some(other) if truthy(other) => Some(JsDate::from_json(other)),
        Some(_) => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Budget,
    Section,
    Category,
}

#[derive(Clone, Debug)]
pub struct Capacity {
    pub capacity_id: String,
    pub month: f64,
    pub active_from: Option<JsDate>,
    pub is_synced: bool,
}

impl Capacity {
    /// `new Capacity(init)`: an id is made up when the row has none.
    pub fn from_json(value: &Json) -> Capacity {
        let field = |key: &str| value.get(key);
        let capacity_id = match field("capacity_id") {
            Some(id) if truthy(id) => to_js_string(id),
            _ => uuid::Uuid::new_v4().to_string(),
        };
        Capacity {
            capacity_id,
            month: number_of(field("month")),
            active_from: date_of(field("active_from")),
            is_synced: truthy_opt(field("is_synced")),
        }
    }

    fn new_default() -> Capacity {
        Capacity::from_json(&Json::Null)
    }

    pub fn is_infinite(&self) -> bool {
        self.month.abs() == MAX_FLOAT
    }

    /// `month`, or `year`: twelve months, or the limitless sentinel kept as it is.
    pub fn stored_amount(&self, year: bool) -> f64 {
        if !year {
            self.month
        } else if self.is_infinite() {
            if self.month > 0.0 {
                MAX_FLOAT
            } else {
                -MAX_FLOAT
            }
        } else {
            self.month * 12.0
        }
    }
}

/// A budget, section or category: `BudgetFamily`.
#[derive(Clone, Debug)]
pub struct Family {
    pub kind: Kind,
    pub id: String,
    /// The section's `budget_id`, the category's `section_id`; empty for a budget.
    pub parent_id: String,
    pub name: String,
    pub capacities: Vec<Capacity>,
    /// `capacities` by `active_from`, latest first, as `sortCapacities("desc")` orders them.
    pub capacities_latest_first: Vec<usize>,
    pub roll_over: bool,
    pub roll_over_start_date: Option<JsDate>,
}

impl Family {
    pub fn from_json(kind: Kind, value: &Json) -> Family {
        let field = |key: &str| value.get(key);
        let (id_key, parent_key) = match kind {
            Kind::Budget => ("budget_id", None),
            Kind::Section => ("section_id", Some("budget_id")),
            Kind::Category => ("category_id", Some("section_id")),
        };
        let mut capacities: Vec<Capacity> = match field("capacities") {
            Some(Json::Array(list)) => list.iter().map(Capacity::from_json).collect(),
            _ => Vec::new(),
        };
        if capacities.is_empty() {
            capacities.push(Capacity::new_default());
        }
        let capacities_latest_first = latest_first(&capacities);
        Family {
            kind,
            id: string_of(field(id_key)).unwrap_or_default(),
            parent_id: parent_key.and_then(|key| string_of(field(key))).unwrap_or_default(),
            name: string_of(field("name")).unwrap_or_default(),
            capacities,
            capacities_latest_first,
            roll_over: truthy_opt(field("roll_over")),
            roll_over_start_date: date_of(field("roll_over_start_date")),
        }
    }
}

/// The order `[...capacities].sort(sortCapacities.desc)` leaves: a stable
/// sort, latest `active_from` first, one without it last. A comparison that
/// gives NaN (two without a date, or an invalid date) counts as equal.
fn latest_first(capacities: &[Capacity]) -> Vec<usize> {
    let factor = |index: usize| capacities[index].active_from.map(|date| date.get_time()).unwrap_or(f64::NEG_INFINITY);
    let mut order: Vec<usize> = Vec::with_capacity(capacities.len());
    // Insertion sort: stable, and never upset by a comparison that is not a total order.
    for index in 0..capacities.len() {
        let mut at = order.len();
        while at > 0 && -(factor(index) - factor(order[at - 1])) < 0.0 {
            at -= 1;
        }
        order.insert(at, index);
    }
    order
}

/// `TransactionLabel`.
#[derive(Clone, Debug, Default)]
pub struct Label {
    pub budget_id: Option<String>,
    pub category_id: Option<String>,
    pub category_confidence: Option<f64>,
}

impl Label {
    fn from_json(value: Option<&Json>) -> Label {
        let Some(value) = value.filter(|value| value.is_object()) else { return Label::default() };
        Label {
            budget_id: string_of(value.get("budget_id")),
            category_id: string_of(value.get("category_id")),
            category_confidence: value.get("category_confidence").and_then(Json::as_f64),
        }
    }

    /// `isConfirmed()`: the user confirmed the category, and there is one.
    pub fn is_confirmed(&self) -> bool {
        self.category_confidence == Some(1.0) && self.category_id.as_deref().is_some_and(|id| !id.is_empty())
    }
}

#[derive(Clone, Debug)]
pub struct Transaction {
    pub transaction_id: String,
    /// `new LocalDate(authorized_date || date)`.
    pub date: JsDate,
    /// `None` when the row names no account (`null`).
    pub account_id: Option<String>,
    pub amount: f64,
    pub is_manual: bool,
    pub label: Label,
}

impl Transaction {
    pub fn from_json(value: &Json) -> Transaction {
        let field = |key: &str| value.get(key);
        let date = match (field("authorized_date"), field("date")) {
            (Some(Json::String(authorized)), _) if !authorized.is_empty() => local_date(authorized),
            (_, Some(Json::String(date))) => local_date(date),
            (_, Some(other)) if !other.is_null() => JsDate::from_json(other),
            // `new LocalDate(null)` is the epoch.
            _ => JsDate(0.0),
        };
        let account_id = match field("account_id") {
            None => Some("Unknown".to_string()),
            Some(Json::String(id)) => Some(id.clone()),
            Some(_) => None,
        };
        Transaction {
            transaction_id: string_of(field("transaction_id")).unwrap_or_default(),
            date,
            account_id,
            amount: number_of(field("amount")),
            is_manual: field("source").and_then(Json::as_str) == Some("manual"),
            label: Label::from_json(field("label")),
        }
    }
}

#[derive(Clone, Debug)]
pub struct SplitTransaction {
    pub split_transaction_id: String,
    /// The transaction it is split from.
    pub transaction_id: String,
    pub amount: f64,
    pub label: Label,
}

impl SplitTransaction {
    pub fn from_json(value: &Json) -> SplitTransaction {
        SplitTransaction {
            split_transaction_id: string_of(value.get("split_transaction_id")).unwrap_or_default(),
            transaction_id: string_of(value.get("transaction_id")).unwrap_or_default(),
            amount: number_of(value.get("amount")),
            label: Label::from_json(value.get("label")),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Account {
    pub account_id: String,
    pub hide: bool,
    /// `label.budget_id`: the budget its transactions count toward when they name none.
    pub budget_id: Option<String>,
}

impl Account {
    pub fn from_json(value: &Json) -> Account {
        Account {
            account_id: string_of(value.get("account_id")).unwrap_or_default(),
            hide: truthy_opt(value.get("hide")),
            budget_id: value.get("label").and_then(|label| string_of(label.get("budget_id"))),
        }
    }
}

/// Everything the budget calculations read, keyed and ordered as the
/// client's dictionaries are: by id, in the order the rows came.
#[derive(Clone, Debug, Default)]
pub struct BudgetInputs {
    pub transactions: IndexMap<String, Transaction>,
    pub split_transactions: IndexMap<String, SplitTransaction>,
    pub accounts: IndexMap<String, Account>,
    pub budgets: IndexMap<String, Family>,
    pub sections: IndexMap<String, Family>,
    pub categories: IndexMap<String, Family>,
    /// `TransferDictionary`'s pivot: each transaction's pair's status.
    pub transfer_status: HashMap<String, String>,
    /// `getChildren()`: a budget's sections and a section's categories, each in dictionary order.
    sections_of_budget: HashMap<String, Vec<String>>,
    categories_of_section: HashMap<String, Vec<String>>,
}

/// The rows as the API gives them.
#[derive(Clone, Debug, Default)]
pub struct InputRows {
    pub transactions: Vec<Json>,
    pub split_transactions: Vec<Json>,
    pub accounts: Vec<Json>,
    pub budgets: Vec<Json>,
    pub sections: Vec<Json>,
    pub categories: Vec<Json>,
    /// `{ pair_id, status, transactions: [{ transaction_id }, …] }`.
    pub transfers: Vec<Json>,
}

impl BudgetInputs {
    pub fn new(rows: &InputRows) -> BudgetInputs {
        let keyed = |list: &[Json], make: &dyn Fn(&Json) -> (String, Family)| -> IndexMap<String, Family> {
            list.iter().map(make).collect()
        };
        let family = |kind: Kind| move |value: &Json| {
            let family = Family::from_json(kind, value);
            (family.id.clone(), family)
        };
        let budgets = keyed(&rows.budgets, &family(Kind::Budget));
        let sections = keyed(&rows.sections, &family(Kind::Section));
        let categories = keyed(&rows.categories, &family(Kind::Category));

        let mut pairs: IndexMap<String, &Json> = IndexMap::new();
        for pair in &rows.transfers {
            pairs.insert(string_of(pair.get("pair_id")).unwrap_or_default(), pair);
        }
        let mut transfer_status = HashMap::new();
        for pair in pairs.values() {
            let status = string_of(pair.get("status")).unwrap_or_default();
            if let Some(Json::Array(halves)) = pair.get("transactions") {
                for half in halves {
                    if let Some(id) = string_of(half.get("transaction_id")) {
                        transfer_status.insert(id, status.clone());
                    }
                }
            }
        }

        let mut sections_of_budget: HashMap<String, Vec<String>> = HashMap::new();
        for section in sections.values() {
            sections_of_budget.entry(section.parent_id.clone()).or_default().push(section.id.clone());
        }
        let mut categories_of_section: HashMap<String, Vec<String>> = HashMap::new();
        for category in categories.values() {
            categories_of_section.entry(category.parent_id.clone()).or_default().push(category.id.clone());
        }

        BudgetInputs {
            transactions: rows.transactions.iter().map(Transaction::from_json).map(|t| (t.transaction_id.clone(), t)).collect(),
            split_transactions: rows
                .split_transactions
                .iter()
                .map(SplitTransaction::from_json)
                .map(|s| (s.split_transaction_id.clone(), s))
                .collect(),
            accounts: rows.accounts.iter().map(Account::from_json).map(|a| (a.account_id.clone(), a)).collect(),
            budgets,
            sections,
            categories,
            transfer_status,
            sections_of_budget,
            categories_of_section,
        }
    }

    /// `transfers.byTransactionId.hasConfirmed(id)`.
    pub fn is_confirmed_transfer(&self, transaction_id: &str) -> bool {
        self.transfer_status.get(transaction_id).is_some_and(|status| status == "confirmed")
    }

    /// `getChildren()`.
    pub fn children(&self, family: &Family) -> Vec<&Family> {
        let (ids, pool) = match family.kind {
            Kind::Budget => (self.sections_of_budget.get(&family.id), &self.sections),
            Kind::Section => (self.categories_of_section.get(&family.id), &self.categories),
            Kind::Category => (None, &self.categories),
        };
        ids.map(|ids| ids.iter().filter_map(|id| pool.get(id)).collect()).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn capacities_sort_latest_first_with_undated_ones_last_and_stable() {
        let family = Family::from_json(
            Kind::Budget,
            &json!({ "budget_id": "b", "capacities": [
                { "capacity_id": "none-1", "month": 1 },
                { "capacity_id": "jan", "month": 2, "active_from": "2026-01-01" },
                { "capacity_id": "none-2", "month": 3 },
                { "capacity_id": "mar", "month": 4, "active_from": "2026-03-01" },
            ] }),
        );
        let ids: Vec<&str> = family.capacities_latest_first.iter().map(|&i| family.capacities[i].capacity_id.as_str()).collect();
        assert_eq!(ids, ["mar", "jan", "none-1", "none-2"]);
    }

    #[test]
    fn a_family_without_capacities_gets_a_default_one() {
        let family = Family::from_json(Kind::Section, &json!({ "section_id": "s", "budget_id": "b", "capacities": null }));
        assert_eq!(family.capacities.len(), 1);
        assert_eq!(family.capacities[0].month, 0.0);
        assert_eq!(family.parent_id, "b");
    }

    #[test]
    fn a_later_pair_claims_a_transaction_from_an_earlier_one() {
        let inputs = BudgetInputs::new(&InputRows {
            transfers: vec![
                json!({ "pair_id": "p1", "status": "confirmed", "transactions": [{ "transaction_id": "a" }, { "transaction_id": "b" }] }),
                json!({ "pair_id": "p2", "status": "suggested", "transactions": [{ "transaction_id": "a" }, { "transaction_id": "c" }] }),
            ],
            ..Default::default()
        });
        assert!(!inputs.is_confirmed_transfer("a"));
        assert!(inputs.is_confirmed_transfer("b"));
        assert!(!inputs.is_confirmed_transfer("c"));
    }

    #[test]
    fn only_a_confirmed_label_with_a_category_is_confirmed() {
        let label = |value: Json| Label::from_json(Some(&value)).is_confirmed();
        assert!(label(json!({ "category_id": "c", "category_confidence": 1 })));
        assert!(!label(json!({ "category_id": "c", "category_confidence": 0.9 })));
        assert!(!label(json!({ "category_id": null, "category_confidence": 1 })));
        assert!(!label(json!({ "category_id": "", "category_confidence": 1 })));
    }
}
