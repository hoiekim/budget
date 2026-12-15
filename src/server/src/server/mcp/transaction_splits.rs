//! The connector's tool that splits a transaction across categories, as the
//! app's transaction page does (`GET /new-split-transaction`, then
//! `POST /split-transaction` for each split, `DELETE /split-transaction` to
//! drop one), and the split arguments it shares with `set_recurring_splits`.

use serde_json::{json, Map, Value};

use super::tools::{overwrites, string_argument, unknown_label_ids, ToolResult, MAX_TRANSACTION_ID_CHARS};
use crate::js::{math_round, num, Json, Obj};
use crate::server::infer_label_confidence::infer_label_confidence;
use crate::server::logger;
use crate::server::postgres::models::{transaction, MaskedUser};
use crate::server::postgres::repositories::sharing::get_row_owner;
use crate::server::postgres::repositories::split_transactions::{replace_split_transactions, ReplacedSplits};
use crate::server::realtime::{mutation_emit_domain, spawn_emit_to_sharing_group};
use crate::server::validation::DECIMAL_15_2_MAX;

/// The most splits one transaction, or one recurring, takes, as the app's recurring route allows.
pub const MAX_SPLITS: usize = 20;

const NOT_FOUND: &str = "No transaction has that id: use a transaction_id from list_transactions.";

/// One split as the tools take it: a positive amount, in cents, and the
/// category and budget it counts toward.
#[derive(Clone, Debug, PartialEq)]
pub struct SplitInput {
    pub amount: f64,
    pub category_id: Option<String>,
    pub budget_id: Option<String>,
}

impl SplitInput {
    const FIELDS: [&'static str; 3] = ["amount", "category_id", "budget_id"];

    /// The schema of a list of splits.
    pub fn schema(description: &str) -> Value {
        json!({
            "type": "array",
            "maxItems": MAX_SPLITS,
            "description": description,
            "items": {
                "type": "object",
                "properties": {
                    "amount": { "type": "number", "exclusiveMinimum": 0, "description": "Its size, rounded to the cent." },
                    "category_id": { "type": ["string", "null"], "description": "A category's id from list_budgets." },
                    "budget_id": { "type": ["string", "null"], "description": "A budget's id from list_budgets: the budget it counts toward while it has no category." },
                },
                "required": ["amount"],
                "additionalProperties": false,
            },
        })
    }

    pub fn parse_list(value: Option<&Value>, max: usize) -> Result<Vec<SplitInput>, String> {
        let Some(Value::Array(list)) = value else { return Err("splits must be a list: give [] for none.".into()) };
        if list.len() > max {
            return Err(format!("splits can hold at most {max}."));
        }
        list.iter().map(SplitInput::parse).collect()
    }

    fn parse(value: &Value) -> Result<SplitInput, String> {
        let Value::Object(split) = value else { return Err("Each split must be an object.".into()) };
        if let Some(unknown) = split.keys().find(|key| !Self::FIELDS.contains(&key.as_str())) {
            return Err(format!("Unknown split field: {unknown}. A split takes amount, category_id and budget_id."));
        }
        let invalid = || format!("A split's amount must be a number from 0.01 to {DECIMAL_15_2_MAX}.");
        let amount = split.get("amount").and_then(Value::as_f64).ok_or_else(invalid)?;
        let cents = math_round(amount * 100.0) / 100.0;
        if !(0.01..=DECIMAL_15_2_MAX).contains(&cents) {
            return Err(invalid());
        }
        let id = |key: &str| match split.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(id)) if id.trim().is_empty() => Ok(None),
            Some(Value::String(id)) => Ok(Some(id.trim().to_string())),
            Some(_) => Err(format!("A split's {key} must be an id from list_budgets, or null.")),
        };
        Ok(SplitInput { amount: cents, category_id: id("category_id")?, budget_id: id("budget_id")? })
    }

    fn label(&self) -> Json {
        json!({ "budget_id": self.budget_id, "category_id": self.category_id })
    }

    /// As a recurring stores its default splits, a `JSONRecurringSplit`.
    pub fn stored(&self) -> Json {
        json!({ "amount": num(self.amount), "label": self.label() })
    }

    /// As a split transaction is written: a `JSONSplitTransaction`'s amount and
    /// label, the category confirmed as the app's split route confirms it.
    fn partial(&self) -> anyhow::Result<Obj> {
        let mut split = Obj::new();
        split.insert("amount".into(), num(self.amount));
        split.insert("label".into(), self.label());
        infer_label_confidence(&split)
    }
}

/// The category ids and the budget ids `splits` name.
pub fn split_label_ids(splits: &[SplitInput]) -> (Vec<&str>, Vec<&str>) {
    (
        splits.iter().filter_map(|split| split.category_id.as_deref()).collect(),
        splits.iter().filter_map(|split| split.budget_id.as_deref()).collect(),
    )
}

pub fn definition() -> Value {
    json!({
        "name": "set_transaction_splits",
        "title": "Split a transaction",
        "description": "Splits a transaction across categories, replacing the splits it had, as the user can on \
            the transaction's page in the app. Make only changes the user asked for. Each split is a positive \
            amount, which takes the transaction's sign, account and date, with its own category; the \
            transaction's own category covers the rest. Together they can be at most the transaction's amount. \
            An empty list removes its splits. It answers with the splits it now has, amounts signed as \
            list_transactions gives them.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "transaction_id": { "type": "string", "description": "The transaction, as list_transactions gives it." },
                "splits": SplitInput::schema("The splits, at most 20."),
            },
            "required": ["transaction_id", "splits"],
            "additionalProperties": false,
        },
        "annotations": overwrites(),
    })
}

/// `set_transaction_splits`' arguments, checked.
#[derive(Clone, Debug, PartialEq)]
pub struct TransactionSplits {
    transaction_id: String,
    splits: Vec<SplitInput>,
}

impl TransactionSplits {
    pub fn parse(arguments: &Map<String, Value>) -> Result<TransactionSplits, String> {
        if let Some(unknown) = arguments.keys().find(|key| !["transaction_id", "splits"].contains(&key.as_str())) {
            return Err(format!("Unknown argument: {unknown}. set_transaction_splits takes transaction_id and splits."));
        }
        let Some(transaction_id) = string_argument(arguments, "transaction_id")?.map(|id| id.trim().to_string()).filter(|id| !id.is_empty()) else {
            return Err("transaction_id is required.".into());
        };
        let splits = SplitInput::parse_list(arguments.get("splits"), MAX_SPLITS)?;
        Ok(TransactionSplits { transaction_id, splits })
    }
}

/// What the tool answers of a split.
fn answer_of(split: &Json) -> Json {
    let label = split.get("label").cloned().unwrap_or(Json::Null);
    let field = |value: &Json, key: &str| value.get(key).cloned().unwrap_or(Json::Null);
    json!({
        "split_transaction_id": field(split, "split_transaction_id"),
        "amount": field(split, "amount"),
        "category_id": field(&label, "category_id"),
        "budget_id": field(&label, "budget_id"),
    })
}

pub async fn set_transaction_splits(user: &MaskedUser, change: &TransactionSplits) -> ToolResult {
    let transaction_id = change.transaction_id.as_str();
    if transaction_id.chars().count() > MAX_TRANSACTION_ID_CHARS {
        return Ok(Err(NOT_FOUND.into()));
    }
    // The splits of a transaction are its owner's, as the app mints them.
    let Some(owner) = get_row_owner(user, &transaction::TABLE, transaction_id).await? else { return Ok(Err(NOT_FOUND.into())) };
    let (category_ids, budget_ids) = split_label_ids(&change.splits);
    if let Some(refusal) = unknown_label_ids(user, &category_ids, &budget_ids).await? {
        return Ok(Err(refusal));
    }
    let splits = change.splits.iter().map(SplitInput::partial).collect::<anyhow::Result<Vec<_>>>()?;
    let written = match replace_split_transactions(&owner, transaction_id, &splits).await? {
        ReplacedSplits::Replaced(written) => written,
        ReplacedSplits::NotFound => return Ok(Err(NOT_FOUND.into())),
        ReplacedSplits::Exceeds { amount } => {
            return Ok(Err(format!("The splits add up to more than the transaction's amount, {}: make them smaller.", num(amount.abs()))))
        }
    };
    if let Some(domain) = mutation_emit_domain("POST", "/split-transaction") {
        spawn_emit_to_sharing_group(&user.user_id, domain, None);
    }
    logger::info(
        "Connector split a transaction",
        Some(&crate::ctx! { "userId": user.user_id, "transactionId": transaction_id, "splits": written.len() }),
    );
    Ok(Ok(json!({ "transaction_id": transaction_id, "splits": written.iter().map(answer_of).collect::<Vec<_>>() })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    fn splits(value: Value) -> Result<Vec<SplitInput>, String> {
        SplitInput::parse_list(Some(&value), MAX_SPLITS)
    }

    #[test]
    fn a_split_is_a_positive_amount_in_cents_with_a_category_and_a_budget() {
        assert_eq!(
            splits(json!([{ "amount": 12.345, "category_id": " c-1 " }, { "amount": 0.005, "budget_id": "b-1", "category_id": null }, { "amount": 3, "category_id": "" }])),
            Ok(vec![
                SplitInput { amount: 12.35, category_id: Some("c-1".into()), budget_id: None },
                SplitInput { amount: 0.01, category_id: None, budget_id: Some("b-1".into()) },
                SplitInput { amount: 3.0, category_id: None, budget_id: None },
            ])
        );
        assert_eq!(splits(json!([])), Ok(vec![]));
        let twenty: Vec<Value> = (0..MAX_SPLITS).map(|_| json!({ "amount": 1 })).collect();
        assert_eq!(splits(Value::Array(twenty)).map(|list| list.len()), Ok(MAX_SPLITS));
    }

    #[test]
    fn a_split_that_is_not_one_is_refused_saying_why() {
        let amount = "A split's amount must be a number from 0.01 to 9999999999999.99.";
        for (value, message) in [
            (json!({ "amount": 1 }), "splits must be a list: give [] for none."),
            (json!(null), "splits must be a list: give [] for none."),
            (json!([5]), "Each split must be an object."),
            (json!([{}]), amount),
            (json!([{ "amount": "5" }]), amount),
            (json!([{ "amount": 0 }]), amount),
            (json!([{ "amount": 0.004 }]), amount),
            (json!([{ "amount": -1 }]), amount),
            (json!([{ "amount": 1e14 }]), amount),
            (json!([{ "amount": 1, "category_id": 5 }]), "A split's category_id must be an id from list_budgets, or null."),
            (json!([{ "amount": 1, "budget_id": true }]), "A split's budget_id must be an id from list_budgets, or null."),
            (json!([{ "amount": 1, "memo": "x" }]), "Unknown split field: memo. A split takes amount, category_id and budget_id."),
        ] {
            assert_eq!(splits(value.clone()), Err(message.to_string()), "{value}");
        }
        let many: Vec<Value> = (0..=MAX_SPLITS).map(|_| json!({ "amount": 1 })).collect();
        assert_eq!(splits(Value::Array(many)), Err("splits can hold at most 20.".into()));
    }

    #[test]
    fn a_split_is_stored_as_a_recurring_stores_one_and_written_as_the_app_writes_one() {
        let categorized = SplitInput { amount: 12.5, category_id: Some("c-1".into()), budget_id: None };
        let budgeted = SplitInput { amount: 3.0, category_id: None, budget_id: Some("b-1".into()) };
        assert_eq!(categorized.stored(), json!({ "amount": 12.5, "label": { "budget_id": null, "category_id": "c-1" } }));
        assert_eq!(budgeted.stored(), json!({ "amount": 3, "label": { "budget_id": "b-1", "category_id": null } }));
        // A chosen category is confirmed; none is the user's choice too, so the app suggests none.
        assert_eq!(
            Value::Object(categorized.partial().unwrap()),
            json!({ "amount": 12.5, "label": { "budget_id": null, "category_id": "c-1", "category_confidence": 1 } })
        );
        assert_eq!(
            Value::Object(budgeted.partial().unwrap()),
            json!({ "amount": 3, "label": { "budget_id": "b-1", "category_id": null, "category_confidence": 0 } })
        );
        assert_eq!(split_label_ids(&[categorized, budgeted]), (vec!["c-1"], vec!["b-1"]));
    }

    #[test]
    fn the_tool_takes_a_transaction_and_its_splits() {
        assert_eq!(
            TransactionSplits::parse(&args(json!({ "transaction_id": " t-1 ", "splits": [] }))),
            Ok(TransactionSplits { transaction_id: "t-1".into(), splits: vec![] })
        );
        let refused = |value: Value| TransactionSplits::parse(&args(value)).unwrap_err();
        assert_eq!(refused(json!({ "splits": [] })), "transaction_id is required.");
        assert_eq!(refused(json!({ "transaction_id": 4, "splits": [] })), "transaction_id must be a string.");
        assert_eq!(refused(json!({ "transaction_id": "t-1" })), "splits must be a list: give [] for none.");
        assert_eq!(
            refused(json!({ "transaction_id": "t-1", "splits": [], "memo": "x" })),
            "Unknown argument: memo. set_transaction_splits takes transaction_id and splits."
        );
    }

    #[test]
    fn a_split_is_answered_with_its_id_signed_amount_and_label() {
        let written = json!({
            "split_transaction_id": "s-1",
            "transaction_id": "t-1",
            "account_id": "a-1",
            "amount": -12.5,
            "date": "2026-03-04",
            "custom_name": "",
            "label": { "budget_id": null, "category_id": "c-1", "memo": null, "category_confidence": 1 },
        });
        assert_eq!(answer_of(&written), json!({ "split_transaction_id": "s-1", "amount": -12.5, "category_id": "c-1", "budget_id": null }));
    }
}
