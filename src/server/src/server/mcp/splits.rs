//! The connector's tools that split a transaction, as the app's transaction
//! page does (`GET /new-split-transaction`, `POST /split-transaction`,
//! `DELETE /split-transaction`): a split takes part of a transaction's amount
//! into a category of its own, and the transaction's own category covers the
//! rest.

use serde_json::{json, Map, Value};

use super::tools::{
    check_label_ids, clearable_argument, label_categories, only_arguments, overwrites, required_id, str_field, ToolResult,
};
use crate::js::{math_round, num, Json};
use crate::server::infer_label_confidence::infer_label_confidence;
use crate::server::logger;
use crate::server::postgres::models::{transaction, MaskedUser};
use crate::server::postgres::repositories::sharing::get_row_owner;
use crate::server::postgres::repositories::split_transactions::{
    create_split_transaction, delete_split_transactions, get_split_transaction, search_split_transactions_by_transaction_ids,
    update_split_transactions, CreateSplitTransactionInput,
};
use crate::server::postgres::repositories::transactions::get_transaction;
use crate::server::realtime::spawn_emit_to_sharing_group;
use crate::server::validation::{is_uuid_str, DECIMAL_15_2_MAX};

/// The domain the app's open tabs re-sync on a change to a split.
const DOMAIN: &str = "split_transactions";

fn creates() -> Value {
    json!({ "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false })
}

fn deletes() -> Value {
    json!({ "readOnlyHint": false, "destructiveHint": true, "idempotentHint": true, "openWorldHint": false })
}

fn label_properties() -> Map<String, Value> {
    let properties = json!({
        "category_id": {
            "type": ["string", "null"],
            "description": "A category's id from list_budgets, which the split's amount counts toward; null clears it.",
        },
        "budget_id": {
            "type": ["string", "null"],
            "description": "A budget's id from list_budgets: the budget of a split with no category; null clears it.",
        },
    });
    properties.as_object().cloned().unwrap_or_default()
}

fn amount_property() -> Value {
    json!({
        "type": "number",
        "exclusiveMinimum": 0,
        "description": "How much of the transaction the split takes, as a positive amount in its currency, rounded to cents. \
            It takes the sign of the transaction's own amount.",
    })
}

/// What `tools/list` lists of these tools.
pub fn definitions() -> Vec<Value> {
    let mut create = Map::new();
    create.insert("transaction_id".into(), json!({ "type": "string", "description": "The transaction to split, as list_transactions gives it." }));
    create.insert("amount".into(), amount_property());
    create.extend(label_properties());
    let mut update = Map::new();
    update.insert("split_transaction_id".into(), json!({ "type": "string", "description": "The split, as list_transactions gives it under the transaction's splits." }));
    update.insert("amount".into(), amount_property());
    update.extend(label_properties());
    vec![
        json!({
            "name": "create_split",
            "title": "Split a transaction",
            "description": "Splits part of a transaction off into a category of its own, as the user can in the app: the \
                split counts toward its category and the transaction's own category covers the rest. Make only splits \
                the user asked for. Without category_id or budget_id the split starts with the transaction's confirmed \
                category and its budget, as in the app. A transaction's splits together can take at most its whole \
                amount. It answers with the new split and what is left of the transaction.",
            "inputSchema": { "type": "object", "properties": create, "required": ["transaction_id", "amount"], "additionalProperties": false },
            "annotations": creates(),
        }),
        json!({
            "name": "update_split",
            "title": "Change a split",
            "description": "Changes a split's amount, category or budget, as the user can in the app. Make only changes the \
                user asked for. Fields left out stay as they are. It answers with what it set and what is left of the \
                transaction.",
            "inputSchema": { "type": "object", "properties": update, "required": ["split_transaction_id"], "additionalProperties": false },
            "annotations": overwrites(),
        }),
        json!({
            "name": "delete_split",
            "title": "Remove a split",
            "description": "Removes a split from its transaction, as setting its amount to zero does in the app: the \
                transaction's own category covers that amount again. Remove only a split the user asked to remove.",
            "inputSchema": {
                "type": "object",
                "properties": { "split_transaction_id": { "type": "string", "description": "The split, as list_transactions gives it under the transaction's splits." } },
                "required": ["split_transaction_id"],
                "additionalProperties": false,
            },
            "annotations": deletes(),
        }),
    ]
}

/// A split's amount argument: positive, rounded to cents, within the column.
pub(super) fn amount_argument(arguments: &Map<String, Value>) -> Result<Option<f64>, String> {
    let invalid = || "amount must be a positive number of at most 13 digits before the point.".to_string();
    match arguments.get("amount") {
        None => Ok(None),
        Some(value) => {
            let amount = value.as_f64().ok_or_else(invalid)?;
            let cents = math_round(amount * 100.0) / 100.0;
            if !cents.is_finite() || cents <= 0.0 || cents > DECIMAL_15_2_MAX {
                return Err(invalid());
            }
            Ok(Some(cents))
        }
    }
}

/// `create_split`'s arguments, checked.
#[derive(Debug, Clone, PartialEq)]
pub struct SplitCreation {
    transaction_id: String,
    amount: f64,
    category_id: Option<Option<String>>,
    budget_id: Option<Option<String>>,
}

impl SplitCreation {
    pub fn parse(arguments: &Map<String, Value>) -> Result<SplitCreation, String> {
        only_arguments(arguments, "create_split", &["transaction_id", "amount", "category_id", "budget_id"])?;
        let transaction_id = required_id(arguments, "transaction_id")?;
        let Some(amount) = amount_argument(arguments)? else { return Err("amount is required.".into()) };
        Ok(SplitCreation {
            transaction_id,
            amount,
            category_id: clearable_argument(arguments, "category_id")?,
            budget_id: clearable_argument(arguments, "budget_id")?,
        })
    }
}

/// `update_split`'s arguments, checked.
#[derive(Debug, Clone, PartialEq)]
pub struct SplitChange {
    split_transaction_id: String,
    amount: Option<f64>,
    category_id: Option<Option<String>>,
    budget_id: Option<Option<String>>,
}

impl SplitChange {
    pub fn parse(arguments: &Map<String, Value>) -> Result<SplitChange, String> {
        only_arguments(arguments, "update_split", &["split_transaction_id", "amount", "category_id", "budget_id"])?;
        let split_transaction_id = required_id(arguments, "split_transaction_id")?;
        let change = SplitChange {
            split_transaction_id,
            amount: amount_argument(arguments)?,
            category_id: clearable_argument(arguments, "category_id")?,
            budget_id: clearable_argument(arguments, "budget_id")?,
        };
        if change.amount.is_none() && change.category_id.is_none() && change.budget_id.is_none() {
            return Err("Nothing to change: give amount, category_id or budget_id.".into());
        }
        Ok(change)
    }
}

/// `delete_split`'s argument, checked.
pub fn parse_deletion(arguments: &Map<String, Value>) -> Result<String, String> {
    only_arguments(arguments, "delete_split", &["split_transaction_id"])?;
    required_id(arguments, "split_transaction_id")
}

const NO_SPLIT: &str = "No split has that id: use a split_transaction_id from list_transactions.";
const NO_TRANSACTION: &str = "No transaction has that id: use a transaction_id from list_transactions.";

fn amount_of(value: &Json) -> f64 {
    value.get("amount").and_then(Json::as_f64).unwrap_or(0.0)
}

/// A transaction's amount as a magnitude and its sign: a split takes the sign.
fn sign_of(transaction: &Json) -> f64 {
    if amount_of(transaction) < 0.0 {
        -1.0
    } else {
        1.0
    }
}

/// `value` rounded to cents; never `-0`.
fn cents(value: f64) -> f64 {
    math_round(value * 100.0) / 100.0 + 0.0
}

/// What is left of `transaction` once its live splits but `except` take
/// their part, as a magnitude.
async fn unsplit(user: &MaskedUser, transaction: &Json, except: Option<&str>) -> anyhow::Result<f64> {
    let transaction_id = str_field(transaction, "transaction_id").unwrap_or_default().to_string();
    let splits = search_split_transactions_by_transaction_ids(user, &[transaction_id]).await?;
    let taken: f64 = splits
        .iter()
        .filter(|split| except.is_none() || str_field(split, "split_transaction_id") != except)
        .map(|split| amount_of(split).abs())
        .sum();
    Ok(cents(amount_of(transaction).abs() - taken))
}

/// The label fields a write sets, as `POST /split-transaction` takes them.
fn label(category_id: &Option<Option<String>>, budget_id: &Option<Option<String>>) -> Map<String, Value> {
    let mut label = Map::new();
    for (key, value) in [("category_id", category_id), ("budget_id", budget_id)] {
        if let Some(value) = value {
            label.insert(key.into(), value.clone().map(Value::String).unwrap_or(Value::Null));
        }
    }
    label
}

/// Writes `body` to the split it names. False when no live split took it.
async fn write(user: &MaskedUser, body: Map<String, Value>) -> anyhow::Result<bool> {
    let split = infer_label_confidence(&body)?;
    let result = update_split_transactions(user, std::slice::from_ref(&split)).await;
    match result.first().map(|result| result.status) {
        Some(200) => Ok(true),
        Some(304) => Ok(false),
        status => anyhow::bail!("The split update answered {status:?}."),
    }
}

fn too_much(left: f64) -> String {
    format!("That is more than is left of the transaction to split: {left:.2}.")
}

pub async fn create_split(user: &MaskedUser, creation: &SplitCreation) -> ToolResult {
    let Some(parent) = get_transaction(user, &creation.transaction_id).await? else { return Ok(Err(NO_TRANSACTION.into())) };
    if let Err(message) = check_label_ids(user, &creation.category_id, &creation.budget_id).await? {
        return Ok(Err(message));
    }
    let left = unsplit(user, &parent, None).await?;
    if creation.amount > left {
        return Ok(Err(too_much(left)));
    }
    // A split belongs to whoever owns its transaction, as the app mints it.
    let Some(owner) = get_row_owner(user, &transaction::TABLE, &creation.transaction_id).await? else {
        return Ok(Err(NO_TRANSACTION.into()));
    };
    let account_id = str_field(&parent, "account_id").unwrap_or_default().to_string();
    let created = create_split_transaction(&owner, &CreateSplitTransactionInput { transaction_id: creation.transaction_id.clone(), account_id }).await?;
    let Some(split_transaction_id) = str_field(&created, "split_transaction_id").map(str::to_string) else {
        anyhow::bail!("A new split has no id.");
    };

    // Like the app, a split starts with its transaction's label, unless the
    // user gave one: its confirmed category and its budget. What the
    // transaction lacks is left unset rather than cleared, so the split's
    // category stays open to suggestions.
    let (category_id, budget_id) = if creation.category_id.is_none() && creation.budget_id.is_none() {
        let parent_label = parent.get("label").cloned().unwrap_or(Json::Null);
        let budget = str_field(&parent_label, "budget_id").filter(|id| !id.is_empty()).map(|id| Some(id.to_string()));
        (label_categories(&parent_label).0.map(|id| Some(id.to_string())), budget)
    } else {
        (creation.category_id.clone(), creation.budget_id.clone())
    };
    let amount = creation.amount * sign_of(&parent);
    let mut body = Map::new();
    body.insert("split_transaction_id".into(), json!(split_transaction_id));
    body.insert("amount".into(), num(amount));
    if let Some(date) = parent.get("date").filter(|date| date.is_string()) {
        body.insert("date".into(), json!(date.as_str().unwrap_or_default().chars().take(10).collect::<String>()));
    }
    let set = label(&category_id, &budget_id);
    body.insert("label".into(), Value::Object(set.clone()));
    let written = write(user, body).await;
    if !matches!(written, Ok(true)) {
        // A split the write did not reach would stand at zero: take it back.
        delete_split_transactions(user, std::slice::from_ref(&split_transaction_id), None).await?;
        written?;
        anyhow::bail!("The new split {split_transaction_id} could not be written.");
    }
    spawn_emit_to_sharing_group(&user.user_id, DOMAIN, None);
    logger::info(
        "Connector split a transaction",
        Some(&crate::ctx! { "userId": user.user_id, "transactionId": creation.transaction_id, "splitTransactionId": split_transaction_id }),
    );
    let mut answer = Map::new();
    answer.insert("split_transaction_id".into(), json!(split_transaction_id));
    answer.insert("transaction_id".into(), json!(creation.transaction_id));
    answer.insert("amount".into(), num(amount));
    answer.extend(set);
    answer.insert("left_unsplit".into(), num(cents(left - creation.amount)));
    Ok(Ok(Value::Object(answer)))
}

pub async fn update_split(user: &MaskedUser, change: &SplitChange) -> ToolResult {
    if !is_uuid_str(&change.split_transaction_id) {
        return Ok(Err(NO_SPLIT.into()));
    }
    let Some(split) = get_split_transaction(user, &change.split_transaction_id).await? else { return Ok(Err(NO_SPLIT.into())) };
    let transaction_id = str_field(&split, "transaction_id").unwrap_or_default().to_string();
    let Some(parent) = get_transaction(user, &transaction_id).await? else {
        return Ok(Err("That split's transaction is gone: list_transactions no longer gives it.".into()));
    };
    if let Err(message) = check_label_ids(user, &change.category_id, &change.budget_id).await? {
        return Ok(Err(message));
    }
    let left = unsplit(user, &parent, Some(&change.split_transaction_id)).await?;
    let amount = change.amount.unwrap_or_else(|| amount_of(&split).abs());
    if change.amount.is_some() && amount > left {
        return Ok(Err(too_much(left)));
    }
    let mut body = Map::new();
    body.insert("split_transaction_id".into(), json!(change.split_transaction_id));
    let mut answer = Map::new();
    answer.insert("split_transaction_id".into(), json!(change.split_transaction_id));
    answer.insert("transaction_id".into(), json!(transaction_id));
    if change.amount.is_some() {
        let signed = amount * sign_of(&parent);
        body.insert("amount".into(), num(signed));
        answer.insert("amount".into(), num(signed));
    }
    let set = label(&change.category_id, &change.budget_id);
    if !set.is_empty() {
        body.insert("label".into(), Value::Object(set.clone()));
    }
    if !write(user, body).await? {
        return Ok(Err(NO_SPLIT.into()));
    }
    spawn_emit_to_sharing_group(&user.user_id, DOMAIN, None);
    logger::info(
        "Connector updated a split",
        Some(&crate::ctx! { "userId": user.user_id, "splitTransactionId": change.split_transaction_id }),
    );
    answer.extend(set);
    answer.insert("left_unsplit".into(), num(cents(left - amount)));
    Ok(Ok(Value::Object(answer)))
}

pub async fn delete_split(user: &MaskedUser, split_transaction_id: &str) -> ToolResult {
    // The delete counts a split already deleted as deleted: look it up first.
    if !is_uuid_str(split_transaction_id) || get_split_transaction(user, split_transaction_id).await?.is_none() {
        return Ok(Err(NO_SPLIT.into()));
    }
    let deleted = delete_split_transactions(user, &[split_transaction_id.to_string()], None).await?;
    if deleted.deleted == 0 {
        return Ok(Err(NO_SPLIT.into()));
    }
    spawn_emit_to_sharing_group(&user.user_id, DOMAIN, None);
    logger::info("Connector removed a split", Some(&crate::ctx! { "userId": user.user_id, "splitTransactionId": split_transaction_id }));
    Ok(Ok(json!({ "split_transaction_id": split_transaction_id, "deleted": true })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn a_split_takes_a_positive_amount_rounded_to_cents() {
        let creation = SplitCreation::parse(&args(json!({ "transaction_id": "t-1", "amount": 12.345, "category_id": "c-1" }))).unwrap();
        assert_eq!(
            creation,
            SplitCreation { transaction_id: "t-1".into(), amount: 12.35, category_id: Some(Some("c-1".into())), budget_id: None }
        );
        let refused = |value: Value| SplitCreation::parse(&args(value)).unwrap_err();
        let invalid = "amount must be a positive number of at most 13 digits before the point.";
        assert_eq!(refused(json!({ "transaction_id": "t-1" })), "amount is required.");
        assert_eq!(refused(json!({ "amount": 3 })), "transaction_id is required.");
        for amount in [json!(0), json!(-5), json!(0.004), json!("5"), json!(null), json!(1e14)] {
            assert_eq!(refused(json!({ "transaction_id": "t-1", "amount": amount })), invalid, "{amount}");
        }
        assert_eq!(
            refused(json!({ "transaction_id": "t-1", "amount": 1, "memo": "x" })),
            "Unknown argument: memo. create_split takes transaction_id, amount, category_id and budget_id."
        );
    }

    #[test]
    fn a_split_change_sets_only_what_it_names() {
        let change = SplitChange::parse(&args(json!({ "split_transaction_id": "s-1", "category_id": null }))).unwrap();
        assert_eq!(change, SplitChange { split_transaction_id: "s-1".into(), amount: None, category_id: Some(None), budget_id: None });
        assert_eq!(Value::Object(label(&change.category_id, &change.budget_id)), json!({ "category_id": null }));
        assert_eq!(
            SplitChange::parse(&args(json!({ "split_transaction_id": "s-1" }))).unwrap_err(),
            "Nothing to change: give amount, category_id or budget_id."
        );
        assert_eq!(parse_deletion(&args(json!({}))).unwrap_err(), "split_transaction_id is required.");
        assert_eq!(parse_deletion(&args(json!({ "split_transaction_id": "s-1" }))), Ok("s-1".to_string()));
    }

    #[test]
    fn a_split_takes_its_transactions_sign() {
        assert_eq!(sign_of(&json!({ "amount": 12.5 })), 1.0);
        assert_eq!(sign_of(&json!({ "amount": -12.5 })), -1.0);
        assert_eq!(sign_of(&json!({ "amount": 0 })), 1.0);
    }
}
