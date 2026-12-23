//! What the account, holding and performance calculations read, built from
//! the rows the API gives the client: accounts, transactions, investment
//! transactions, snapshots (account, holding and security, in one list as
//! `/api/snapshots` sends them) and securities. Each is read the way the
//! client's model constructors and `readSnapshots` (`src/client/lib/models/read-snapshots.ts`)
//! read it, keyed and ordered as the client's dictionaries are.

use std::sync::Arc;

use indexmap::IndexMap;

use super::inputs::Transaction;
use crate::common::date::local_date;
use crate::js::{to_js_string, truthy, Json, JsDate};

/// A number field as the models keep it: the default when the row has no
/// such field, `None` when it is `null` (JavaScript arithmetic reads that as 0).
fn number_or(value: Option<&Json>, default: Option<f64>) -> Option<f64> {
    match value {
        None => default,
        Some(Json::Number(number)) => number.as_f64(),
        Some(_) => None,
    }
}

/// A string field as a template literal prints it: `null` reads as "null".
fn text_or(value: Option<&Json>, default: &str) -> String {
    match value {
        None => default.to_string(),
        Some(Json::String(text)) => text.clone(),
        Some(other) => to_js_string(other),
    }
}

fn string_of(value: Option<&Json>) -> Option<String> {
    match value {
        Some(Json::String(text)) => Some(text.clone()),
        _ => None,
    }
}

/// `x || 0` for a number that may be absent.
pub fn or_zero(value: Option<f64>) -> f64 {
    match value {
        Some(number) if number != 0.0 && !number.is_nan() => number,
        _ => 0.0,
    }
}

/// `balances.current` of an account row: `None` when absent or `null`.
fn current_of(balances: Option<&Json>) -> Option<f64> {
    match balances {
        // The model's default balances.
        None => Some(0.0),
        Some(balances) => balances.get("current").and_then(Json::as_f64),
    }
}

#[derive(Clone, Debug)]
pub struct Account {
    pub account_id: String,
    /// `custom_name`, or `name` when that is blank: what the app calls it.
    pub name: Option<String>,
    /// Plaid account type (`depository`, `credit`, `loan`, `investment`, ...).
    pub account_type: Option<String>,
    /// `balances.current`, `None` when the account has no live balance.
    pub current: Option<f64>,
    pub use_snapshots: bool,
    pub use_holding_snapshots: bool,
    pub use_transactions: bool,
    /// The row's `balances`, which an account snapshot without its own inherits.
    balances: Option<Json>,
}

impl Account {
    pub fn from_json(value: &Json) -> Account {
        let balances = value.get("balances").cloned();
        // `const { useTransactions = true, … } = graphOptions`: a missing
        // option is on, any other value counts by its truthiness.
        let option = |key: &str| match value.get("graphOptions") {
            Some(Json::Object(options)) => options.get(key).is_none_or(truthy),
            _ => true,
        };
        Account {
            account_id: text_or(value.get("account_id"), ""),
            name: string_of(value.get("custom_name"))
                .filter(|name| !name.trim().is_empty())
                .or_else(|| string_of(value.get("name"))),
            account_type: string_of(value.get("type")),
            current: current_of(balances.as_ref()),
            use_snapshots: option("useSnapshots"),
            use_holding_snapshots: option("useHoldingSnapshots"),
            use_transactions: option("useTransactions"),
            balances,
        }
    }

    /// `getAccountBalance`: `current`, or 0.
    pub fn balance(&self) -> f64 {
        or_zero(self.current)
    }

    /// `isLiabilityAccount`: credit and loan balances are owed amounts that
    /// Plaid reports as positive numbers.
    pub fn is_liability(&self) -> bool {
        matches!(self.account_type.as_deref(), Some("credit" | "loan"))
    }
}

#[derive(Clone, Debug)]
pub struct InvestmentTransaction {
    pub investment_transaction_id: String,
    /// `None` when the row's is `null`.
    pub account_id: Option<String>,
    pub security_id: Option<String>,
    pub date: String,
    pub quantity: Option<f64>,
    pub amount: Option<f64>,
    pub price: Option<f64>,
    pub fees: Option<f64>,
    pub kind: Option<String>,
    pub subtype: Option<String>,
}

impl InvestmentTransaction {
    pub fn from_json(value: &Json) -> InvestmentTransaction {
        let field = |key: &str| value.get(key);
        let optional_text = |key: &str, default: &str| match field(key) {
            None => Some(default.to_string()),
            Some(Json::String(text)) => Some(text.clone()),
            Some(_) => None,
        };
        InvestmentTransaction {
            investment_transaction_id: text_or(field("investment_transaction_id"), ""),
            account_id: optional_text("account_id", ""),
            security_id: string_of(field("security_id")),
            date: text_or(field("date"), ""),
            quantity: number_or(field("quantity"), Some(0.0)),
            amount: number_or(field("amount"), Some(0.0)),
            price: number_or(field("price"), Some(0.0)),
            fees: number_or(field("fees"), None),
            kind: optional_text("type", "buy"),
            subtype: optional_text("subtype", "buy"),
        }
    }

    pub fn is(&self, kind: &str) -> bool {
        self.kind.as_deref() == Some(kind)
    }

    pub fn share_movement_direction(&self) -> Option<crate::common::investment_transaction_shape::ShareMovementDirection> {
        crate::common::investment_transaction_shape::share_movement_direction(self.kind.as_deref(), self.quantity)
    }

    pub fn is_trade(&self) -> bool {
        self.is("buy") || self.is("sell")
    }

    /// `t.date.slice(0, 10)`.
    pub fn day(&self) -> String {
        first_ten(&self.date)
    }

    /// The fields `derivePositions` reads, as the model holds them.
    pub fn movement(&self) -> Json {
        let number = |value: Option<f64>| value.map(crate::js::num).unwrap_or(Json::Null);
        let text = |value: &Option<String>| value.clone().map(Json::String).unwrap_or(Json::Null);
        serde_json::json!({
            "investment_transaction_id": self.investment_transaction_id,
            "date": self.date,
            "type": text(&self.kind),
            "subtype": text(&self.subtype),
            "quantity": number(self.quantity),
            "amount": number(self.amount),
            "price": number(self.price),
            "security_id": text(&self.security_id),
        })
    }
}

/// `text.slice(0, 10)`.
pub fn first_ten(text: &str) -> String {
    crate::js::js_slice_start(text, 10)
}

#[derive(Clone, Debug)]
pub struct AccountSnapshot {
    pub snapshot_id: String,
    pub date: String,
    pub account_id: String,
    /// The snapshot's `balances.current`.
    pub current: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct HoldingSnapshot {
    pub snapshot_id: String,
    pub date: String,
    pub account_id: String,
    pub security_id: String,
    pub holding_id: String,
    pub quantity: Option<f64>,
    pub cost_basis: Option<f64>,
    pub institution_price: Option<f64>,
    pub institution_value: Option<f64>,
}

impl HoldingSnapshot {
    fn from_json(snapshot_id: String, date: String, holding: &Json) -> HoldingSnapshot {
        let field = |key: &str| holding.get(key);
        let account_id = text_or(field("account_id"), "");
        let security_id = text_or(field("security_id"), "");
        let holding_id = match field("holding_id") {
            Some(id) if truthy(id) => to_js_string(id),
            _ => format!("{account_id}_{security_id}"),
        };
        HoldingSnapshot {
            snapshot_id,
            date,
            account_id,
            security_id,
            holding_id,
            quantity: number_or(field("quantity"), Some(0.0)),
            cost_basis: number_or(field("cost_basis"), None),
            institution_price: number_or(field("institution_price"), Some(0.0)),
            institution_value: number_or(field("institution_value"), Some(0.0)),
        }
    }
}

#[derive(Clone, Debug)]
pub struct SecuritySnapshot {
    pub snapshot_id: String,
    pub date: String,
    pub security_id: String,
    pub close_price: Option<f64>,
    pub ticker_symbol: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Security {
    pub security_id: String,
    pub name: Option<String>,
    pub ticker_symbol: Option<String>,
    /// `Security.isCash`.
    pub is_cash: bool,
}

impl Security {
    pub fn from_json(value: &Json) -> Security {
        let ticker_symbol = string_of(value.get("ticker_symbol"));
        let is_cash = value.get("type").and_then(Json::as_str) == Some("cash")
            || value.get("is_cash_equivalent").is_some_and(truthy)
            || ticker_symbol.as_deref().is_some_and(|ticker| ticker.starts_with("CUR:"));
        Security {
            security_id: text_or(value.get("security_id"), ""),
            name: string_of(value.get("name")),
            ticker_symbol,
            is_cash,
        }
    }
}

/// The rows, as the API sends them.
#[derive(Clone, Debug, Default)]
pub struct PortfolioRows {
    pub accounts: Vec<Json>,
    pub transactions: Vec<Json>,
    pub investment_transactions: Vec<Json>,
    /// `/api/snapshots`: account, holding and security snapshots in one list.
    pub snapshots: Vec<Json>,
    pub securities: Vec<Json>,
}

/// Everything the account, holding and performance calculations read.
#[derive(Clone, Debug, Default)]
pub struct PortfolioInputs {
    pub accounts: IndexMap<String, Account>,
    pub transactions: IndexMap<String, Transaction>,
    pub investment_transactions: IndexMap<String, InvestmentTransaction>,
    pub account_snapshots: IndexMap<String, AccountSnapshot>,
    /// As stored, without the positions derived from transactions.
    pub holding_snapshots: IndexMap<String, HoldingSnapshot>,
    /// Shared: they belong to no user, so every user's inputs can hold the same.
    pub security_snapshots: Arc<IndexMap<String, SecuritySnapshot>>,
    pub securities: IndexMap<String, Security>,
}

impl PortfolioInputs {
    pub fn from_rows(rows: &PortfolioRows) -> PortfolioInputs {
        let mut inputs = PortfolioInputs::default();
        for row in &rows.accounts {
            let account = Account::from_json(row);
            inputs.accounts.insert(account.account_id.clone(), account);
        }
        for row in &rows.transactions {
            let transaction = Transaction::from_json(row);
            inputs.transactions.insert(transaction.transaction_id.clone(), transaction);
        }
        for row in &rows.investment_transactions {
            let transaction = InvestmentTransaction::from_json(row);
            inputs.investment_transactions.insert(transaction.investment_transaction_id.clone(), transaction);
        }
        for row in &rows.securities {
            // `fetchSecurities` keeps only rows with an id.
            if !row.get("security_id").is_some_and(truthy) {
                continue;
            }
            let security = Security::from_json(row);
            inputs.securities.insert(security.security_id.clone(), security);
        }
        for row in &rows.snapshots {
            inputs.read_snapshot(row);
        }
        inputs
    }

    /// `rows`' security snapshots, read as [`PortfolioInputs::from_rows`] reads them.
    pub fn read_security_snapshots(rows: &[Json]) -> IndexMap<String, SecuritySnapshot> {
        let mut inputs = PortfolioInputs::default();
        for row in rows {
            inputs.read_snapshot(row);
        }
        Arc::unwrap_or_clone(inputs.security_snapshots)
    }

    /// These inputs with `security_snapshots` in place of their own.
    pub fn with_security_snapshots(self, security_snapshots: Arc<IndexMap<String, SecuritySnapshot>>) -> PortfolioInputs {
        PortfolioInputs { security_snapshots, ..self }
    }

    /// One row of `/api/snapshots`, as `readSnapshots` reads it.
    fn read_snapshot(&mut self, row: &Json) {
        let Some(snapshot) = row.get("snapshot") else { return };
        if snapshot.get("is_deleted").is_some_and(truthy) {
            return;
        }
        let snapshot_id = text_or(snapshot.get("snapshot_id"), "");
        let date = text_or(snapshot.get("date"), "");
        if let Some(account) = row.get("account") {
            let account_id = text_or(account.get("account_id"), "");
            // `{ ...accounts.get(id), ...snapshot.account }`: balances the
            // snapshot leaves out come from the account.
            let current = match account.get("balances") {
                Some(balances) => current_of(Some(balances)),
                None => match self.accounts.get(&account_id) {
                    Some(known) => current_of(known.balances.as_ref()),
                    None => Some(0.0),
                },
            };
            self.account_snapshots.insert(snapshot_id.clone(), AccountSnapshot { snapshot_id, date, account_id, current });
        } else if let Some(holding) = row.get("holding") {
            self.holding_snapshots.insert(snapshot_id.clone(), HoldingSnapshot::from_json(snapshot_id, date, holding));
        } else if let Some(security) = row.get("security") {
            let security_snapshot = SecuritySnapshot {
                snapshot_id: snapshot_id.clone(),
                date,
                security_id: text_or(security.get("security_id"), ""),
                close_price: number_or(security.get("close_price"), None),
                ticker_symbol: string_of(security.get("ticker_symbol")),
            };
            Arc::make_mut(&mut self.security_snapshots).insert(snapshot_id, security_snapshot);
        }
    }
}

/// `new LocalDate(text)`.
pub fn day_of(text: &str) -> JsDate {
    local_date(text)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn an_account_reads_its_balance_and_graph_options_as_the_model_does() {
        let account = Account::from_json(&json!({ "account_id": "a", "graphOptions": { "useSnapshots": null, "useTransactions": 0 } }));
        assert_eq!(account.current, Some(0.0));
        assert!(!account.use_snapshots);
        assert!(account.use_holding_snapshots);
        assert!(!account.use_transactions);
        let without = Account::from_json(&json!({ "account_id": "b", "balances": { "available": 3 } }));
        assert_eq!(without.current, None);
        assert_eq!(without.balance(), 0.0);
    }

    #[test]
    fn snapshots_split_by_kind_and_inherit_the_account_balance() {
        let rows = PortfolioRows {
            accounts: vec![json!({ "account_id": "a", "balances": { "current": 5 } })],
            snapshots: vec![
                json!({ "snapshot": { "snapshot_id": "s1", "date": "2026-01-02" }, "account": { "account_id": "a" } }),
                json!({ "snapshot": { "snapshot_id": "s2", "date": "2026-01-02", "is_deleted": true }, "account": { "account_id": "a" } }),
                json!({ "snapshot": { "snapshot_id": "s3", "date": "2026-01-02" }, "holding": { "account_id": "a", "security_id": "x" } }),
                json!({ "snapshot": { "snapshot_id": "s4", "date": "2026-01-02" }, "security": { "security_id": "x", "close_price": 2 } }),
            ],
            ..PortfolioRows::default()
        };
        let inputs = PortfolioInputs::from_rows(&rows);
        assert_eq!(inputs.account_snapshots["s1"].current, Some(5.0));
        assert!(!inputs.account_snapshots.contains_key("s2"));
        assert_eq!(inputs.holding_snapshots["s3"].holding_id, "a_x");
        assert_eq!(inputs.security_snapshots["s4"].close_price, Some(2.0));
    }
}
