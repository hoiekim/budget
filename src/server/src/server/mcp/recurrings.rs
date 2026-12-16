//! The connector's tools for recurring charges and income, as the app's
//! recurrings view has them (`GET /recurrings`, `POST /recurrings`,
//! `DELETE /recurrings`): the app groups a merchant's repeated transactions
//! into a recurring, suggests the ones it finds, and, once the user confirms
//! one, gives its transactions (and the charges that join it later) its
//! category and budget.

use serde_json::{json, Map, Value};

use super::splits::amount_argument;
use super::tools::{
    check_label_ids, clearable_argument, field, integer_argument, only_arguments, overwrites, read_only, required_id, str_field,
    string_argument, LabelNames, ToolResult, DEFAULT_LIMIT, MAX_LIMIT,
};
use crate::js::{num, Json, Obj};
use crate::routes::recurrings::post_recurring::create_from_transactions;
use crate::server::logger;
use crate::server::postgres::models::{recurring, transaction, MaskedUser};
use crate::server::postgres::repositories::recurrings::{
    add_to_recurring, confirm_recurring, dismiss_recurring, get_recurrings, remove_from_recurring, rename_recurring,
    set_recurring_label, set_recurring_splits, GetRecurringsOptions, RecurringConfirmResult, RecurringResult,
};
use crate::server::postgres::repositories::sharing::get_row_owner;
use crate::server::realtime::spawn_emit_to_sharing_group;
use crate::server::validation::is_uuid_str;

/// The domain the app's open tabs re-sync on a change to a recurring, and
/// the ones a change to one also rewrites (its transactions' labels and
/// splits).
const DOMAINS: [&str; 3] = ["recurrings", "transactions", "split_transactions"];
/// The most transactions `list_recurrings` lists of one recurring.
const LATEST: usize = 12;
/// The most transactions one call puts in a recurring.
const MAX_TRANSACTIONS: usize = 100;
/// The longest name `update_recurring` sets.
const MAX_NAME_CHARS: usize = 200;
/// The longest transaction id there is.
const MAX_ID_CHARS: usize = 255;
/// The most splits a recurring has, as the app takes them.
const MAX_SPLITS: usize = 20;

const NO_RECURRING: &str = "No recurring has that id: use a recurring_id from list_recurrings.";

/// The app's refusal of transactions it cannot put in the recurring: they
/// are not all the recurring owner's, or one is pending, zero or deleted.
const NOT_THEIRS: &str = "A recurring takes settled transactions from list_transactions, all of one person's accounts: \
    one of those ids is not one, is pending or has no amount.";

fn recurring_id_property() -> Value {
    json!({ "type": "string", "description": "The recurring's recurring_id from list_recurrings." })
}

fn transaction_ids_property(description: &str) -> Value {
    json!({
        "type": "array",
        "items": { "type": "string" },
        "minItems": 1,
        "maxItems": MAX_TRANSACTIONS,
        "description": description,
    })
}

/// A tool that adds what it is given, so a second call changes nothing more.
fn adds() -> Value {
    json!({ "readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false })
}

/// What `tools/list` lists of these tools.
pub fn definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "list_recurrings",
            "title": "List recurring charges",
            "description": "Recurring charges and income the app found in the user's transactions, by merchant: \
                subscriptions, bills, pay. status confirmed is one the user confirmed: its transactions, and the ones \
                that join it later, take its category and budget, and its splits split each new one. suggested is one \
                the app found and the user has not confirmed; dismissed ones are not listed. cadence is how often it \
                comes (weekly, biweekly, monthly, quarterly, semiannual or annual); is_income marks money coming in. \
                Each lists how many transactions it has, its latest one, and its latest transactions, newest first, \
                with amounts in the sign of their account's feed as list_transactions gives them.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "status": { "type": "string", "enum": ["suggested", "confirmed"], "description": "Only those with this status." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": MAX_LIMIT, "description": format!("At most this many (default {DEFAULT_LIMIT}).") },
                    "offset": { "type": "integer", "minimum": 0, "description": "Skip this many: next_offset of the previous page." },
                },
                "additionalProperties": false,
            },
            "annotations": read_only(),
        }),
        json!({
            "name": "create_recurring",
            "title": "Create a recurring",
            "description": "Marks transactions as one recurring charge or income, as the user can in the app, and \
                confirms it: they must be the same merchant, all money leaving or all coming in, and settled. The app \
                works out how often it comes from their dates, and later charges from the merchant join it. If the \
                user dismissed a recurring for this merchant, it comes back. A transaction can be in one recurring at \
                a time. Make only recurrings the user asked for. It answers with the recurring as list_recurrings \
                gives it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "transaction_ids": transaction_ids_property("Its transactions, as list_transactions gives them."),
                    "name": { "type": "string", "maxLength": MAX_NAME_CHARS, "description": "Its name (default: its transactions' most common merchant name)." },
                },
                "required": ["transaction_ids"],
                "additionalProperties": false,
            },
            "annotations": adds(),
        }),
        json!({
            "name": "confirm_recurring",
            "title": "Confirm a recurring",
            "description": "Confirms a recurring list_recurrings suggests, as the user can in the app: its transactions \
                take its category and budget (with none set, the one most of them have), and later charges from the \
                merchant join it. Confirm only one the user asked to confirm. It answers with the recurring.",
            "inputSchema": {
                "type": "object",
                "properties": { "recurring_id": recurring_id_property() },
                "required": ["recurring_id"],
                "additionalProperties": false,
            },
            "annotations": overwrites(),
        }),
        json!({
            "name": "update_recurring",
            "title": "Update a recurring",
            "description": "Renames a recurring, or sets the category and budget its transactions take, as the user can \
                in the app. Make only changes the user asked for; fields left out stay as they are. category_id is a \
                category's id from list_budgets and budget_id a budget's; null clears it. While the recurring is \
                confirmed, its transactions follow a new category or budget, except ones the user labeled \
                differently, and so do charges that join it later. It answers with the recurring.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "recurring_id": recurring_id_property(),
                    "name": { "type": "string", "maxLength": MAX_NAME_CHARS, "description": "Its new name." },
                    "category_id": { "type": ["string", "null"], "description": "A category's id from list_budgets, or null to clear it." },
                    "budget_id": { "type": ["string", "null"], "description": "A budget's id from list_budgets, or null to clear it." },
                },
                "required": ["recurring_id"],
                "additionalProperties": false,
            },
            "annotations": overwrites(),
        }),
        json!({
            "name": "set_recurring_splits",
            "title": "Set a recurring's splits",
            "description": "Sets how a recurring's charges are split, as the user can in the app: each charge that \
                joins it from today on is split into these parts, each counting toward its own category or budget, \
                and what is left of the charge keeps the recurring's category. Charges dated earlier keep the splits \
                they have: change those with create_split, update_split and delete_split. An empty list stops \
                splitting new charges. Make only changes the user asked for.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "recurring_id": recurring_id_property(),
                    "splits": {
                        "type": "array",
                        "maxItems": MAX_SPLITS,
                        "description": "Every split the recurring's new charges take, replacing the ones it has.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "amount": {
                                    "type": "number",
                                    "exclusiveMinimum": 0,
                                    "description": "How much of each charge the split takes, as a positive amount, rounded to cents.",
                                },
                                "category_id": { "type": ["string", "null"], "description": "A category's id from list_budgets." },
                                "budget_id": { "type": ["string", "null"], "description": "A budget's id from list_budgets: the budget of a split with no category." },
                            },
                            "required": ["amount"],
                            "additionalProperties": false,
                        },
                    },
                },
                "required": ["recurring_id", "splits"],
                "additionalProperties": false,
            },
            "annotations": overwrites(),
        }),
        json!({
            "name": "add_to_recurring",
            "title": "Add transactions to a recurring",
            "description": "Puts transactions in a recurring, as the user can in the app: the same merchant's, money \
                going the same way. A confirmed recurring gives them its category and budget, and its splits. A \
                transaction can be in one recurring at a time. It answers with the recurring.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "recurring_id": recurring_id_property(),
                    "transaction_ids": transaction_ids_property("The transactions, as list_transactions gives them."),
                },
                "required": ["recurring_id", "transaction_ids"],
                "additionalProperties": false,
            },
            "annotations": adds(),
        }),
        json!({
            "name": "remove_from_recurring",
            "title": "Take a transaction out of a recurring",
            "description": "Takes one transaction out of a recurring, as the user can in the app (Mark as Non-Recurring): \
                the rest stays in it, the transaction keeps its own category and budget, and the app does not put it \
                back. Taking out the last one dismisses the recurring. It answers with the recurring, or dismissed.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "recurring_id": recurring_id_property(),
                    "transaction_id": { "type": "string", "description": "One of its transactions, as list_recurrings lists them." },
                },
                "required": ["recurring_id", "transaction_id"],
                "additionalProperties": false,
            },
            "annotations": overwrites(),
        }),
        json!({
            "name": "dismiss_recurring",
            "title": "Dismiss a recurring",
            "description": "Says a suggested or confirmed recurring is not one, as the user can in the app: it leaves \
                the list, the app stops suggesting it, and new charges from the merchant no longer join it. Its \
                transactions keep their categories and budgets. create_recurring with its transactions brings it \
                back. Dismiss only one the user asked to dismiss.",
            "inputSchema": {
                "type": "object",
                "properties": { "recurring_id": recurring_id_property() },
                "required": ["recurring_id"],
                "additionalProperties": false,
            },
            "annotations": overwrites(),
        }),
    ]
}

/// `list_recurrings`' arguments, checked.
#[derive(Debug, Clone, PartialEq)]
pub struct RecurringsQuery {
    status: Option<String>,
    limit: u64,
    offset: u64,
}

impl RecurringsQuery {
    pub fn parse(arguments: &Map<String, Value>) -> Result<RecurringsQuery, String> {
        only_arguments(arguments, "list_recurrings", &["status", "limit", "offset"])?;
        let status = match string_argument(arguments, "status")?.as_deref() {
            None => None,
            Some(status @ ("suggested" | "confirmed")) => Some(status.to_string()),
            Some(_) => return Err("status must be suggested or confirmed.".into()),
        };
        let limit = integer_argument(arguments, "limit", DEFAULT_LIMIT, 1, MAX_LIMIT)?;
        let offset = integer_argument(arguments, "offset", 0, 0, u64::from(u32::MAX))?;
        Ok(RecurringsQuery { status, limit, offset })
    }
}

/// A list of transaction ids, checked: each once, in the order given.
fn transaction_ids_argument(arguments: &Map<String, Value>) -> Result<Vec<String>, String> {
    let Some(Value::Array(items)) = arguments.get("transaction_ids") else {
        return Err("transaction_ids must be a list of transaction ids.".into());
    };
    let mut ids: Vec<String> = Vec::new();
    for item in items {
        let Some(id) = item.as_str().filter(|id| !id.is_empty()) else {
            return Err("transaction_ids must be a list of transaction ids.".into());
        };
        if id.chars().count() > MAX_ID_CHARS {
            return Err("No transaction has one of those ids: use transaction_ids from list_transactions.".into());
        }
        if !ids.iter().any(|known| known == id) {
            ids.push(id.to_string());
        }
    }
    if ids.is_empty() {
        return Err("transaction_ids needs at least one transaction.".into());
    }
    if ids.len() > MAX_TRANSACTIONS {
        return Err(format!("transaction_ids can have at most {MAX_TRANSACTIONS} transactions."));
    }
    Ok(ids)
}

/// A name argument, trimmed; an empty one is refused.
fn name_argument(arguments: &Map<String, Value>) -> Result<Option<String>, String> {
    let Some(name) = string_argument(arguments, "name")? else { return Ok(None) };
    let name = name.trim();
    if name.is_empty() {
        return Err("name can't be empty.".into());
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(format!("name can be at most {MAX_NAME_CHARS} characters."));
    }
    Ok(Some(name.to_string()))
}

/// `create_recurring`'s arguments, checked.
#[derive(Debug, Clone, PartialEq)]
pub struct RecurringCreation {
    transaction_ids: Vec<String>,
    name: Option<String>,
}

impl RecurringCreation {
    pub fn parse(arguments: &Map<String, Value>) -> Result<RecurringCreation, String> {
        only_arguments(arguments, "create_recurring", &["transaction_ids", "name"])?;
        Ok(RecurringCreation { transaction_ids: transaction_ids_argument(arguments)?, name: name_argument(arguments)? })
    }
}

/// `update_recurring`'s arguments, checked.
#[derive(Debug, Clone, PartialEq)]
pub struct RecurringChange {
    recurring_id: String,
    name: Option<String>,
    category_id: Option<Option<String>>,
    budget_id: Option<Option<String>>,
}

impl RecurringChange {
    pub fn parse(arguments: &Map<String, Value>) -> Result<RecurringChange, String> {
        only_arguments(arguments, "update_recurring", &["recurring_id", "name", "category_id", "budget_id"])?;
        let change = RecurringChange {
            recurring_id: required_id(arguments, "recurring_id")?,
            name: name_argument(arguments)?,
            category_id: clearable_argument(arguments, "category_id")?,
            budget_id: clearable_argument(arguments, "budget_id")?,
        };
        if change.name.is_none() && change.category_id.is_none() && change.budget_id.is_none() {
            return Err("Nothing to change: give name, category_id or budget_id.".into());
        }
        Ok(change)
    }
}

/// `set_recurring_splits`' arguments, checked: each split as the app keeps
/// it, `{ amount, label: { budget_id, category_id } }`.
#[derive(Debug, Clone, PartialEq)]
pub struct RecurringSplits {
    recurring_id: String,
    splits: Vec<Json>,
}

impl RecurringSplits {
    pub fn parse(arguments: &Map<String, Value>) -> Result<RecurringSplits, String> {
        only_arguments(arguments, "set_recurring_splits", &["recurring_id", "splits"])?;
        let recurring_id = required_id(arguments, "recurring_id")?;
        let Some(Value::Array(items)) = arguments.get("splits") else {
            return Err("splits must be a list of splits: [] to stop splitting.".into());
        };
        if items.len() > MAX_SPLITS {
            return Err(format!("A recurring can have at most {MAX_SPLITS} splits."));
        }
        let mut splits = Vec::new();
        for item in items {
            let Some(split) = item.as_object() else { return Err("Each split must be an object with an amount.".into()) };
            if let Some(key) = split.keys().find(|key| !["amount", "category_id", "budget_id"].contains(&key.as_str())) {
                return Err(format!("Unknown split field: {key}. A split takes amount, category_id and budget_id."));
            }
            let Some(amount) = amount_argument(split)? else { return Err("Each split needs an amount.".into()) };
            let mut label = Obj::new();
            for key in ["budget_id", "category_id"] {
                label.insert(key.into(), clearable_argument(split, key)?.flatten().map(Json::String).unwrap_or(Json::Null));
            }
            splits.push(json!({ "amount": num(amount), "label": label }));
        }
        Ok(RecurringSplits { recurring_id, splits })
    }

    /// The category and budget ids the splits name.
    fn label_ids(&self) -> impl Iterator<Item = (Option<Option<String>>, Option<Option<String>>)> + '_ {
        self.splits.iter().map(|split| {
            let id = |key: &str| split.get("label").and_then(|label| str_field(label, key)).map(|id| Some(id.to_string()));
            (id("category_id"), id("budget_id"))
        })
    }
}

/// `add_to_recurring`'s arguments, checked.
#[derive(Debug, Clone, PartialEq)]
pub struct RecurringAddition {
    recurring_id: String,
    transaction_ids: Vec<String>,
}

impl RecurringAddition {
    pub fn parse(arguments: &Map<String, Value>) -> Result<RecurringAddition, String> {
        only_arguments(arguments, "add_to_recurring", &["recurring_id", "transaction_ids"])?;
        Ok(RecurringAddition { recurring_id: required_id(arguments, "recurring_id")?, transaction_ids: transaction_ids_argument(arguments)? })
    }
}

/// `remove_from_recurring`'s arguments, checked.
#[derive(Debug, Clone, PartialEq)]
pub struct RecurringRemoval {
    recurring_id: String,
    transaction_id: String,
}

impl RecurringRemoval {
    pub fn parse(arguments: &Map<String, Value>) -> Result<RecurringRemoval, String> {
        only_arguments(arguments, "remove_from_recurring", &["recurring_id", "transaction_id"])?;
        Ok(RecurringRemoval {
            recurring_id: required_id(arguments, "recurring_id")?,
            transaction_id: required_id(arguments, "transaction_id")?,
        })
    }
}

/// The `recurring_id` argument of `confirm_recurring` or `dismiss_recurring`.
pub fn parse_recurring_id(arguments: &Map<String, Value>, tool: &str) -> Result<String, String> {
    only_arguments(arguments, tool, &["recurring_id"])?;
    required_id(arguments, "recurring_id")
}

/// A transaction's day, `YYYY-MM-DD`.
fn day_of(transaction: &Json) -> String {
    str_field(transaction, "date").unwrap_or_default().chars().take(10).collect()
}

/// A recurring as the connector gives it.
fn view(recurring: &Json, names: &LabelNames) -> Json {
    let label = recurring.get("label").cloned().unwrap_or(Json::Null);
    let category_id = str_field(&label, "category_id").filter(|id| !id.is_empty());
    let budget_id = str_field(&label, "budget_id").filter(|id| !id.is_empty());
    let mut transactions: Vec<&Json> = recurring.get("transactions").and_then(Json::as_array).into_iter().flatten().collect();
    transactions.sort_by_key(|transaction| std::cmp::Reverse(day_of(transaction)));
    let latest = transactions.first().copied();
    let splits: Vec<Json> = recurring
        .get("splits")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .map(|split| {
            let label = split.get("label").cloned().unwrap_or(Json::Null);
            let category_id = str_field(&label, "category_id").filter(|id| !id.is_empty());
            let budget_id = str_field(&label, "budget_id").filter(|id| !id.is_empty());
            json!({
                "amount": field(split, "amount"),
                "category_id": category_id,
                "category": names.category(category_id),
                "budget_id": budget_id,
                "budget": names.budget(budget_id),
            })
        })
        .collect();
    json!({
        "recurring_id": field(recurring, "recurring_id"),
        "name": field(recurring, "merchant_name"),
        "status": field(recurring, "status"),
        "cadence": field(recurring, "cadence"),
        "is_income": recurring.get("is_income").and_then(Json::as_bool).unwrap_or(false),
        "category_id": category_id,
        "category": names.category(category_id),
        "budget_id": budget_id,
        "budget": names.budget(budget_id),
        "splits": splits,
        "transaction_count": transactions.len(),
        "latest_date": latest.map(day_of),
        "latest_amount": latest.map(|transaction| field(transaction, "amount")),
        "transactions": transactions.iter().take(LATEST).map(|transaction| json!({
            "transaction_id": field(transaction, "transaction_id"),
            "date": day_of(transaction),
            "name": field(transaction, "name"),
            "amount": field(transaction, "amount"),
            "iso_currency_code": field(transaction, "iso_currency_code"),
            "account_id": field(transaction, "account_id"),
        })).collect::<Vec<Json>>(),
    })
}

/// One recurring of the user's sharing group as `view` gives it, if it is
/// still listed.
async fn read_back(user: &MaskedUser, recurring_id: &str) -> anyhow::Result<Option<Json>> {
    let options = GetRecurringsOptions { recurring_ids: Some(vec![recurring_id.to_string()]), ..Default::default() };
    let (recurrings, names) = futures::join!(get_recurrings(user, options), LabelNames::load(user));
    let (recurrings, names) = (recurrings?, names?);
    Ok(recurrings.iter().find(|recurring| str_field(recurring, "recurring_id") == Some(recurring_id)).map(|recurring| view(recurring, &names)))
}

/// The user a write to the recurring acts as: its owner, who may be
/// someone sharing data with the user. `None` when no visible recurring has
/// the id.
async fn owner_of(user: &MaskedUser, recurring_id: &str) -> anyhow::Result<Option<MaskedUser>> {
    if !is_uuid_str(recurring_id) {
        return Ok(None);
    }
    if read_back(user, recurring_id).await?.is_none() {
        return Ok(None);
    }
    Ok(Some(get_row_owner(user, &recurring::TABLE, recurring_id).await?.unwrap_or_else(|| user.clone())))
}

fn emit(user: &MaskedUser) {
    for domain in DOMAINS {
        spawn_emit_to_sharing_group(&user.user_id, domain, None);
    }
}

/// The answer to a write: the recurring as it now reads.
async fn answer(user: &MaskedUser, owner: &MaskedUser, recurring_id: &str, what: &str) -> ToolResult {
    emit(user);
    logger::info(what, Some(&crate::ctx! { "userId": user.user_id, "recurringId": recurring_id }));
    Ok(Ok(match read_back(owner, recurring_id).await? {
        Some(recurring) => recurring,
        None => json!({ "recurring_id": recurring_id, "status": "dismissed" }),
    }))
}

/// What the model reads for a write the app refused: the app's own words,
/// but where they speak of what the model cannot see, the tool's.
fn refused(error: String) -> ToolResult {
    Ok(Err(match error.as_str() {
        "Recurring not found." | "That recurring no longer exists." => NO_RECURRING.into(),
        "One or more transactions no longer exist (deleted or never belonged to this user)." => NOT_THEIRS.into(),
        _ => error,
    }))
}

pub async fn list_recurrings(user: &MaskedUser, query: &RecurringsQuery) -> ToolResult {
    let (recurrings, names) = futures::join!(get_recurrings(user, GetRecurringsOptions::default()), LabelNames::load(user));
    let (recurrings, names) = (recurrings?, names?);
    let mut views: Vec<Json> = recurrings
        .iter()
        .filter(|recurring| query.status.as_deref().is_none_or(|status| str_field(recurring, "status") == Some(status)))
        .map(|recurring| view(recurring, &names))
        .collect();
    views.sort_by(|a, b| {
        let latest = |view: &Json| str_field(view, "latest_date").unwrap_or_default().to_string();
        latest(b).cmp(&latest(a)).then_with(|| str_field(a, "recurring_id").cmp(&str_field(b, "recurring_id")))
    });
    let (limit, offset) = (query.limit as usize, query.offset as usize);
    let more = views.len() > offset + limit;
    let page: Vec<Json> = views.into_iter().skip(offset).take(limit).collect();
    Ok(Ok(json!({ "recurrings": page, "next_offset": if more { json!(offset + limit) } else { Json::Null } })))
}

pub async fn create_recurring(user: &MaskedUser, creation: &RecurringCreation) -> ToolResult {
    // The recurring belongs to its transactions' owner, as the app's own
    // "mark as recurring" makes it.
    let first = &creation.transaction_ids[0];
    let owner = get_row_owner(user, &transaction::TABLE, first).await?.unwrap_or_else(|| user.clone());
    match create_from_transactions(&owner, creation.transaction_ids.clone(), creation.name.clone()).await? {
        RecurringResult::Ok { recurring_id } => answer(user, &owner, &recurring_id, "Connector created a recurring").await,
        RecurringResult::Failed { error } => refused(error),
    }
}

pub async fn confirm(user: &MaskedUser, recurring_id: &str) -> ToolResult {
    let Some(owner) = owner_of(user, recurring_id).await? else { return Ok(Err(NO_RECURRING.into())) };
    match confirm_recurring(&owner, recurring_id).await? {
        RecurringConfirmResult::Ok => answer(user, &owner, recurring_id, "Connector confirmed a recurring").await,
        RecurringConfirmResult::Failed { error } => refused(error),
    }
}

pub async fn update_recurring(user: &MaskedUser, change: &RecurringChange) -> ToolResult {
    let Some(owner) = owner_of(user, &change.recurring_id).await? else { return Ok(Err(NO_RECURRING.into())) };
    if let Err(message) = check_label_ids(user, &change.category_id, &change.budget_id).await? {
        return Ok(Err(message));
    }
    if change.category_id.is_some() || change.budget_id.is_some() {
        // The app sets the label whole: the side left out keeps its value.
        let current = get_recurrings(
            &owner,
            GetRecurringsOptions { recurring_ids: Some(vec![change.recurring_id.clone()]), ..Default::default() },
        )
        .await?
        .into_iter()
        .find(|recurring| str_field(recurring, "recurring_id") == Some(change.recurring_id.as_str()))
        .and_then(|recurring| recurring.get("label").cloned())
        .unwrap_or(Json::Null);
        let mut label = Obj::new();
        for (key, value) in [("budget_id", &change.budget_id), ("category_id", &change.category_id)] {
            let value = match value {
                Some(value) => value.clone().map(Json::String).unwrap_or(Json::Null),
                None => current.get(key).cloned().unwrap_or(Json::Null),
            };
            label.insert(key.into(), value);
        }
        if let RecurringConfirmResult::Failed { error } = set_recurring_label(&owner, &change.recurring_id, &label).await? {
            return refused(error);
        }
    }
    if let Some(name) = &change.name {
        if let RecurringConfirmResult::Failed { error } = rename_recurring(&owner, &change.recurring_id, name).await? {
            return refused(error);
        }
    }
    answer(user, &owner, &change.recurring_id, "Connector updated a recurring").await
}

pub async fn set_splits(user: &MaskedUser, change: &RecurringSplits) -> ToolResult {
    let Some(owner) = owner_of(user, &change.recurring_id).await? else { return Ok(Err(NO_RECURRING.into())) };
    for (category_id, budget_id) in change.label_ids() {
        if let Err(message) = check_label_ids(user, &category_id, &budget_id).await? {
            return Ok(Err(message));
        }
    }
    match set_recurring_splits(&owner, &change.recurring_id, &change.splits).await? {
        RecurringConfirmResult::Ok => answer(user, &owner, &change.recurring_id, "Connector set a recurring's splits").await,
        RecurringConfirmResult::Failed { error } => refused(error),
    }
}

pub async fn add(user: &MaskedUser, addition: &RecurringAddition) -> ToolResult {
    let Some(owner) = owner_of(user, &addition.recurring_id).await? else { return Ok(Err(NO_RECURRING.into())) };
    match add_to_recurring(&owner, &addition.recurring_id, &addition.transaction_ids).await? {
        RecurringResult::Ok { .. } => answer(user, &owner, &addition.recurring_id, "Connector added to a recurring").await,
        RecurringResult::Failed { error } => refused(error),
    }
}

pub async fn remove(user: &MaskedUser, removal: &RecurringRemoval) -> ToolResult {
    let Some(owner) = owner_of(user, &removal.recurring_id).await? else { return Ok(Err(NO_RECURRING.into())) };
    match remove_from_recurring(&owner, &removal.recurring_id, &removal.transaction_id).await? {
        RecurringConfirmResult::Ok => answer(user, &owner, &removal.recurring_id, "Connector took a transaction out of a recurring").await,
        RecurringConfirmResult::Failed { error } => refused(error),
    }
}

pub async fn dismiss(user: &MaskedUser, recurring_id: &str) -> ToolResult {
    let Some(owner) = owner_of(user, recurring_id).await? else { return Ok(Err(NO_RECURRING.into())) };
    match dismiss_recurring(&owner, recurring_id).await? {
        RecurringConfirmResult::Ok => {
            emit(user);
            logger::info("Connector dismissed a recurring", Some(&crate::ctx! { "userId": user.user_id, "recurringId": recurring_id }));
            Ok(Ok(json!({ "recurring_id": recurring_id, "status": "dismissed" })))
        }
        RecurringConfirmResult::Failed { error } => refused(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn transaction_ids_are_a_list_of_ids_each_once() {
        assert_eq!(
            RecurringCreation::parse(&args(json!({ "transaction_ids": ["a", "b", "a"], "name": "  Gym " }))),
            Ok(RecurringCreation { transaction_ids: vec!["a".into(), "b".into()], name: Some("Gym".into()) })
        );
        let not_a_list = Err("transaction_ids must be a list of transaction ids.".to_string());
        assert_eq!(RecurringCreation::parse(&args(json!({}))), not_a_list);
        assert_eq!(RecurringCreation::parse(&args(json!({ "transaction_ids": "a" }))), not_a_list);
        assert_eq!(RecurringCreation::parse(&args(json!({ "transaction_ids": [5] }))), not_a_list);
        assert_eq!(RecurringCreation::parse(&args(json!({ "transaction_ids": [""] }))), not_a_list);
        assert_eq!(
            RecurringCreation::parse(&args(json!({ "transaction_ids": [] }))),
            Err("transaction_ids needs at least one transaction.".into())
        );
        let many: Vec<String> = (0..=MAX_TRANSACTIONS).map(|n| n.to_string()).collect();
        assert_eq!(
            RecurringCreation::parse(&args(json!({ "transaction_ids": many }))),
            Err("transaction_ids can have at most 100 transactions.".into())
        );
        assert_eq!(RecurringCreation::parse(&args(json!({ "transaction_ids": ["a"], "name": " " }))), Err("name can't be empty.".into()));
    }

    #[test]
    fn an_update_changes_something() {
        assert_eq!(
            RecurringChange::parse(&args(json!({ "recurring_id": "r" }))),
            Err("Nothing to change: give name, category_id or budget_id.".into())
        );
        assert_eq!(
            RecurringChange::parse(&args(json!({ "recurring_id": "r", "category_id": null }))),
            Ok(RecurringChange { recurring_id: "r".into(), name: None, category_id: Some(None), budget_id: None })
        );
        assert_eq!(RecurringChange::parse(&args(json!({ "category_id": "c" }))), Err("recurring_id is required.".into()));
        assert_eq!(
            RecurringRemoval::parse(&args(json!({ "recurring_id": "r" }))),
            Err("transaction_id is required.".into())
        );
        assert_eq!(parse_recurring_id(&args(json!({ "recurring_id": "r" })), "dismiss_recurring"), Ok("r".into()));
        assert_eq!(RecurringsQuery::parse(&args(json!({ "status": "dismissed" }))), Err("status must be suggested or confirmed.".into()));
    }

    #[test]
    fn a_recurring_lists_its_latest_transactions_first() {
        let names = LabelNames::empty();
        let recurring = json!({
            "recurring_id": "r",
            "merchant_name": "Gym",
            "status": "confirmed",
            "cadence": "monthly",
            "is_income": false,
            "label": { "budget_id": null, "category_id": null },
            "splits": [],
            "transactions": [
                { "transaction_id": "t1", "date": "2026-01-05", "amount": 30, "name": "GYM" },
                { "transaction_id": "t2", "date": "2026-02-05T00:00:00", "amount": 31, "name": "GYM" },
            ],
        });
        let view = view(&recurring, &names);
        assert_eq!(view["transaction_count"], json!(2));
        assert_eq!(view["latest_date"], json!("2026-02-05"));
        assert_eq!(view["latest_amount"], json!(31));
        assert_eq!(view["transactions"][0]["transaction_id"], json!("t2"));
        assert_eq!(view["category_id"], Json::Null);
    }

    #[test]
    fn splits_are_rounded_to_cents_with_nulls_filled_in() {
        let id = "8d2b8f53-31b8-4fd0-9a0a-0c7a4bd4f2a1";
        let parsed = RecurringSplits::parse(&args(json!({
            "recurring_id": id,
            "splits": [{ "amount": 10.004, "category_id": "c" }, { "amount": 5, "budget_id": "b", "category_id": "" }],
        })))
        .unwrap();
        assert_eq!(parsed.recurring_id, id);
        assert_eq!(
            parsed.splits,
            vec![
                json!({ "amount": 10, "label": { "budget_id": null, "category_id": "c" } }),
                json!({ "amount": 5, "label": { "budget_id": "b", "category_id": null } }),
            ]
        );
        let empty = RecurringSplits::parse(&args(json!({ "recurring_id": id, "splits": [] }))).unwrap();
        assert!(empty.splits.is_empty());
    }

    #[test]
    fn bad_splits_are_refused() {
        let id = "8d2b8f53-31b8-4fd0-9a0a-0c7a4bd4f2a1";
        let refusal = |splits: Value| RecurringSplits::parse(&args(json!({ "recurring_id": id, "splits": splits }))).unwrap_err();
        assert!(refusal(json!(null)).starts_with("splits must be a list"));
        assert!(refusal(json!([{ "amount": 0 }])).starts_with("amount must be a positive number"));
        assert!(refusal(json!([{ "amount": -3 }])).starts_with("amount must be a positive number"));
        assert_eq!(refusal(json!([{}])), "Each split needs an amount.");
        assert_eq!(refusal(json!([3])), "Each split must be an object with an amount.");
        assert!(refusal(json!([{ "amount": 1, "memo": "x" }])).starts_with("Unknown split field: memo."));
        assert_eq!(refusal(json!(vec![json!({ "amount": 1 }); 21])), "A recurring can have at most 20 splits.");
        assert!(RecurringSplits::parse(&args(json!({ "splits": [] }))).is_err());
    }
}
