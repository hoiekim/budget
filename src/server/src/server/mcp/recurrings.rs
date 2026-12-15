//! The connector's tools for recurring charges and deposits, as the app's
//! recurring routes (`GET`, `POST` and `DELETE /recurrings`) work on them:
//! through the same repository functions, on the recurrings of the user and
//! of their sharing group. A change to one another member of the group owns
//! is carried out as its owner, as the routes do.

use std::collections::HashMap;

use serde_json::{json, Map, Value};

use super::budget_edits::is_id;
use super::tools::{overwrites, read_only, string_argument, unknown_label_ids, ToolResult, MAX_TRANSACTION_ID_CHARS};
use super::transaction_splits::{split_label_ids, SplitInput, MAX_SPLITS};
use crate::filters;
use crate::js::Json;
use crate::server::logger;
use crate::server::postgres::database::{shared_with, SearchFilters};
use crate::server::postgres::models::{recurring, MaskedUser};
use crate::server::postgres::repositories::recurrings::{
    add_to_recurring, confirm_recurring, dismiss_recurring, get_recurrings, remove_from_recurring, rename_recurring,
    set_recurring_splits, GetRecurringsOptions, RecurringConfirmResult, RecurringResult,
};
use crate::server::postgres::repositories::sharing::get_row_owner;
use crate::server::realtime::{mutation_emit_domain, mutation_side_effect_domains, spawn_emit_to_sharing_group};

/// The most transactions one call adds.
const MAX_TRANSACTION_IDS: usize = 200;
const MAX_NAME_CHARS: usize = 255;

const NOT_FOUND: &str = "No recurring has that id: use a recurring_id from list_recurrings.";

fn recurring_id_property() -> Value {
    json!({ "type": "string", "description": "The recurring, as list_recurrings gives it." })
}

/// What `tools/list` lists of the tool that reads.
pub fn list_definition() -> Value {
    json!({
        "name": "list_recurrings",
        "title": "List recurrings",
        "description": "The recurring charges and deposits (rent, subscriptions, pay) of the user and of the people \
            sharing data with them, as the app groups them, leaving out ones the user dismissed. status is \
            suggested (found by the app, waiting for the user) or confirmed. While a recurring is confirmed its \
            transactions take its default label (budget_id and category_id, ids from list_budgets), and a charge \
            that joins it dated on or after splits_since is split by its default splits: each takes its amount \
            of the charge, with its own category and budget, and the charge keeps the rest. is_income tells \
            deposits from charges. transaction_count is how many transactions it holds and first_date and \
            last_date the dates of the earliest and latest; give recurring_id to list them.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "recurring_id": { "type": "string", "description": "Only this recurring, with its transactions." },
            },
            "additionalProperties": false,
        },
        "annotations": read_only(),
    })
}

/// What `tools/list` lists of the tools that write.
pub fn write_definitions() -> Vec<Value> {
    let only_recurring_id = json!({
        "type": "object",
        "properties": { "recurring_id": recurring_id_property() },
        "required": ["recurring_id"],
        "additionalProperties": false,
    });
    vec![
        json!({
            "name": "add_to_recurring",
            "title": "Add transactions to a recurring",
            "description": "Puts transactions in a recurring, as the app's \"add to recurring\" does. Make only \
                changes the user asked for. The transactions must be the recurring's owner's, settled, and run its \
                way (a charge into a charge's recurring, a deposit into income's); one in another recurring the user \
                has not dismissed refuses the whole call, and one already in this recurring is left as it is. While \
                the recurring is confirmed the transactions added take its default label and splits as charges \
                joining it in the app do (see list_recurrings). It answers with the \
                transaction_ids it was given and the recurring as list_recurrings gives it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "recurring_id": recurring_id_property(),
                    "transaction_ids": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": MAX_TRANSACTION_IDS,
                        "items": { "type": "string" },
                        "description": "The transactions, as list_transactions gives them.",
                    },
                },
                "required": ["recurring_id", "transaction_ids"],
                "additionalProperties": false,
            },
            "annotations": overwrites(),
        }),
        json!({
            "name": "remove_from_recurring",
            "title": "Take a transaction out of a recurring",
            "description": "Takes one transaction out of a recurring, as the app's \"Mark as Non-Recurring\" does: \
                the rest stay in it. Make only changes the user asked for. The transaction keeps its label and \
                splits, and the app does not put it back in on its own. When it was the recurring's last \
                transaction, the recurring is dismissed and the answer's recurring is null; otherwise it is the \
                recurring as list_recurrings gives it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "recurring_id": recurring_id_property(),
                    "transaction_id": { "type": "string", "description": "The transaction, one of the recurring's." },
                },
                "required": ["recurring_id", "transaction_id"],
                "additionalProperties": false,
            },
            "annotations": overwrites(),
        }),
        json!({
            "name": "set_recurring_splits",
            "title": "Set a recurring's default splits",
            "description": "Sets the splits each charge that joins a recurring takes, replacing the ones it had, as \
                the app's recurring page does. Make only changes the user asked for. They apply from today: \
                splits_since becomes today, and transactions dated earlier, ones it already holds included, keep \
                their own splits (set_transaction_splits changes those). A charge is split only when it is larger \
                than the splits together. An empty list stops splitting new charges. It answers with the recurring \
                as list_recurrings gives it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "recurring_id": recurring_id_property(),
                    "splits": SplitInput::schema("The splits, at most 20: each a positive amount, taken from the charge whichever way it runs."),
                },
                "required": ["recurring_id", "splits"],
                "additionalProperties": false,
            },
            "annotations": overwrites(),
        }),
        json!({
            "name": "rename_recurring",
            "title": "Rename a recurring",
            "description": "Changes the name a recurring shows under in the app; what it groups stays the same. \
                Make only changes the user asked for. It answers with the recurring as list_recurrings gives it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "recurring_id": recurring_id_property(),
                    "name": { "type": "string", "maxLength": MAX_NAME_CHARS, "description": "The new name." },
                },
                "required": ["recurring_id", "name"],
                "additionalProperties": false,
            },
            "annotations": overwrites(),
        }),
        json!({
            "name": "confirm_recurring",
            "title": "Confirm a recurring",
            "description": "Confirms a recurring the app suggested, as the app's confirm does. Make only changes the \
                user asked for. Its transactions then take its default label (one taken from them when it has \
                none), and the app adds matching charges to it as they come. It answers with the recurring as \
                list_recurrings gives it.",
            "inputSchema": only_recurring_id.clone(),
            "annotations": overwrites(),
        }),
        json!({
            "name": "dismiss_recurring",
            "title": "Dismiss a recurring",
            "description": "Dismisses a recurring, as the app's \"this isn't right\" does: it leaves the list and \
                the app does not suggest that merchant again. Make only changes the user asked for. Its \
                transactions keep their labels and splits. It answers with the recurring_id dismissed.",
            "inputSchema": only_recurring_id,
            "annotations": overwrites(),
        }),
    ]
}

fn refuse_unknown(arguments: &Map<String, Value>, tool: &str, own: &[&str]) -> Result<(), String> {
    let Some(unknown) = arguments.keys().find(|key| !own.contains(&key.as_str())) else { return Ok(()) };
    let takes = match own {
        [rest @ .., last] if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => own.join(""),
    };
    Err(format!("Unknown argument: {unknown}. {tool} takes {takes}."))
}

fn required_string(arguments: &Map<String, Value>, key: &str) -> Result<String, String> {
    match string_argument(arguments, key)?.map(|value| value.trim().to_string()) {
        Some(value) if !value.is_empty() => Ok(value),
        _ => Err(format!("{key} is required.")),
    }
}

/// A recurring tool's arguments, checked.
#[derive(Clone, Debug, PartialEq)]
pub enum RecurringCall {
    /// All the recurrings, or the one named with its transactions.
    List { recurring_id: Option<String> },
    Change { recurring_id: String, change: RecurringChange },
}

/// What a tool that writes changes in its recurring.
#[derive(Clone, Debug, PartialEq)]
pub enum RecurringChange {
    Add(Vec<String>),
    Remove(String),
    SetSplits(Vec<SplitInput>),
    Rename(String),
    Confirm,
    Dismiss,
}

impl RecurringCall {
    /// `None` when `name` is none of these tools.
    pub fn parse(name: &str, arguments: &Map<String, Value>) -> Option<Result<RecurringCall, String>> {
        let own: &[&str] = match name {
            "list_recurrings" => return Some(Self::list(arguments)),
            "add_to_recurring" => &["recurring_id", "transaction_ids"],
            "remove_from_recurring" => &["recurring_id", "transaction_id"],
            "set_recurring_splits" => &["recurring_id", "splits"],
            "rename_recurring" => &["recurring_id", "name"],
            "confirm_recurring" | "dismiss_recurring" => &["recurring_id"],
            _ => return None,
        };
        let parsed = refuse_unknown(arguments, name, own).and_then(|()| {
            let recurring_id = required_string(arguments, "recurring_id")?;
            let change = match name {
                "add_to_recurring" => RecurringChange::Add(transaction_ids(arguments)?),
                "remove_from_recurring" => RecurringChange::Remove(required_string(arguments, "transaction_id")?),
                "set_recurring_splits" => RecurringChange::SetSplits(SplitInput::parse_list(arguments.get("splits"), MAX_SPLITS)?),
                "rename_recurring" => RecurringChange::Rename(new_name(arguments)?),
                "confirm_recurring" => RecurringChange::Confirm,
                _ => RecurringChange::Dismiss,
            };
            Ok(RecurringCall::Change { recurring_id, change })
        });
        Some(parsed)
    }

    fn list(arguments: &Map<String, Value>) -> Result<RecurringCall, String> {
        refuse_unknown(arguments, "list_recurrings", &["recurring_id"])?;
        let recurring_id = string_argument(arguments, "recurring_id")?.map(|id| id.trim().to_string()).filter(|id| !id.is_empty());
        Ok(RecurringCall::List { recurring_id })
    }
}

fn transaction_ids(arguments: &Map<String, Value>) -> Result<Vec<String>, String> {
    let invalid = || "transaction_ids must be a list of transaction ids from list_transactions.".to_string();
    let Some(Value::Array(ids)) = arguments.get("transaction_ids") else { return Err(invalid()) };
    if ids.is_empty() {
        return Err("transaction_ids must name at least one transaction.".into());
    }
    if ids.len() > MAX_TRANSACTION_IDS {
        return Err(format!("transaction_ids can hold at most {MAX_TRANSACTION_IDS}: add the rest in another call."));
    }
    ids.iter()
        .map(|id| match id {
            Value::String(id) if !id.trim().is_empty() && id.trim().chars().count() <= MAX_TRANSACTION_ID_CHARS => Ok(id.trim().to_string()),
            _ => Err(invalid()),
        })
        .collect()
}

fn new_name(arguments: &Map<String, Value>) -> Result<String, String> {
    let name = match arguments.get("name") {
        Some(Value::String(name)) if !name.trim().is_empty() => name.trim().to_string(),
        Some(Value::String(_)) => return Err("name must not be empty.".into()),
        None | Some(Value::Null) => return Err("name is required.".into()),
        Some(_) => return Err("name must be a string.".into()),
    };
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(format!("name can be at most {MAX_NAME_CHARS} characters."));
    }
    Ok(name)
}

/// The value of `key`, or `null` when it is absent.
fn field(value: &Json, key: &str) -> Json {
    value.get(key).cloned().unwrap_or(Json::Null)
}

/// A stored default split, `{ amount, label: { budget_id, category_id } }`,
/// as the tools take one.
fn split_of(split: &Json) -> Json {
    let label = field(split, "label");
    json!({ "amount": field(split, "amount"), "category_id": field(&label, "category_id"), "budget_id": field(&label, "budget_id") })
}

/// A recurring as `get_recurrings` gives it, as the tools give it: its
/// transactions counted and dated, and listed when `with_transactions`.
fn summary(recurring: &Json, splits_since: Json, with_transactions: bool) -> Json {
    let mut members: Vec<&Json> = recurring.get("transactions").and_then(Json::as_array).map(|list| list.iter().collect()).unwrap_or_default();
    let date = |transaction: &&Json| transaction.get("date").and_then(Json::as_str).unwrap_or_default().to_string();
    members.sort_by_key(|transaction| (date(transaction), transaction.get("transaction_id").and_then(Json::as_str).unwrap_or_default().to_string()));
    let splits: Vec<Json> = recurring.get("splits").and_then(Json::as_array).map(|splits| splits.iter().map(split_of).collect()).unwrap_or_default();
    let label = field(recurring, "label");
    let mut summary = json!({
        "recurring_id": field(recurring, "recurring_id"),
        "name": field(recurring, "merchant_name"),
        "merchant_key": field(recurring, "merchant_key"),
        "status": field(recurring, "status"),
        "cadence": field(recurring, "cadence"),
        "is_income": field(recurring, "is_income"),
        "label": { "budget_id": field(&label, "budget_id"), "category_id": field(&label, "category_id") },
        "splits": splits,
        "splits_since": splits_since,
        "transaction_count": members.len(),
        "first_date": members.first().map(|transaction| field(transaction, "date")).unwrap_or(Json::Null),
        "last_date": members.last().map(|transaction| field(transaction, "date")).unwrap_or(Json::Null),
    });
    if with_transactions {
        let transactions: Vec<Json> = members
            .iter()
            .map(|transaction| {
                json!({
                    "transaction_id": field(transaction, "transaction_id"),
                    "date": field(transaction, "date"),
                    "name": field(transaction, "name"),
                    "merchant_name": field(transaction, "merchant_name"),
                    "amount": field(transaction, "amount"),
                    "account_id": field(transaction, "account_id"),
                })
            })
            .collect();
        summary["transactions"] = Json::Array(transactions);
    }
    summary
}

/// The recurrings `user` sees, as the tools give them: all of them, or the
/// one `recurring_id` names with its transactions.
async fn summaries(user: &MaskedUser, recurring_id: Option<&str>) -> anyhow::Result<Vec<Json>> {
    let only = recurring_id.map(|id| vec![id.to_string()]);
    let recurrings = get_recurrings(user, GetRecurringsOptions { recurring_ids: only, ..Default::default() }).await?;
    if recurrings.is_empty() {
        return Ok(Vec::new());
    }
    // `get_recurrings` gives the app what it shows, which is not when the splits start.
    let ids: Vec<Json> = recurrings.iter().map(|recurring| field(recurring, "recurring_id")).collect();
    let rows = recurring::TABLE
        .query(
            filters! { "user_id" => shared_with(user) },
            SearchFilters { in_filters: vec![("recurring_id".to_string(), ids)], ..Default::default() },
            None,
        )
        .await?;
    let since: HashMap<String, Json> = rows
        .iter()
        .filter_map(|row| Some((row.get("recurring_id")?.as_str()?.to_string(), row.get("splits_since").cloned().unwrap_or(Json::Null))))
        .collect();
    Ok(recurrings
        .iter()
        .map(|recurring| {
            let splits_since = recurring.get("recurring_id").and_then(Json::as_str).and_then(|id| since.get(id)).cloned().unwrap_or(Json::Null);
            summary(recurring, splits_since, recurring_id.is_some())
        })
        .collect())
}

/// The recurring as the tools give it after a change, or `null` when it is no
/// longer listed.
async fn read_back(user: &MaskedUser, recurring_id: &str) -> anyhow::Result<Json> {
    Ok(summaries(user, Some(recurring_id)).await?.into_iter().next().map(without_transactions).unwrap_or(Json::Null))
}

fn without_transactions(mut summary: Json) -> Json {
    if let Json::Object(fields) = &mut summary {
        fields.remove("transactions");
    }
    summary
}

/// Tells the open tabs what the app's own recurring routes tell them, and logs the change.
fn changed(user: &MaskedUser, recurring_id: &str, message: &str) {
    let domains = mutation_emit_domain("POST", "/recurrings").into_iter().chain(mutation_side_effect_domains("POST", "/recurrings").iter().copied());
    for domain in domains {
        spawn_emit_to_sharing_group(&user.user_id, domain, None);
    }
    logger::info(message, Some(&crate::ctx! { "userId": user.user_id, "recurringId": recurring_id }));
}

/// Who a change to the recurring `recurring_id` is carried out as: its owner,
/// when the user can see it.
async fn owner_of(user: &MaskedUser, recurring_id: &str) -> anyhow::Result<Option<MaskedUser>> {
    if !is_id(recurring_id) {
        return Ok(None);
    }
    get_row_owner(user, &recurring::TABLE, recurring_id).await
}

/// The refusal a repository answered, if it refused.
fn refusal_of(result: RecurringConfirmResult) -> Option<String> {
    match result {
        RecurringConfirmResult::Ok => None,
        RecurringConfirmResult::Failed { error } => Some(error),
    }
}

pub async fn call(user: &MaskedUser, call: &RecurringCall) -> ToolResult {
    match call {
        RecurringCall::List { recurring_id: None } => Ok(Ok(json!({ "recurrings": summaries(user, None).await? }))),
        RecurringCall::List { recurring_id: Some(id) } => {
            let found = if is_id(id) { summaries(user, Some(id)).await?.into_iter().next() } else { None };
            Ok(found.map(|recurring| json!({ "recurrings": [recurring] })).ok_or_else(|| NOT_FOUND.to_string()))
        }
        RecurringCall::Change { recurring_id, change } => match owner_of(user, recurring_id).await? {
            Some(owner) => apply(user, &owner, recurring_id, change).await,
            None => Ok(Err(NOT_FOUND.into())),
        },
    }
}

/// Makes `change` as `owner`, the recurring's owner, for `user`.
async fn apply(user: &MaskedUser, owner: &MaskedUser, recurring_id: &str, change: &RecurringChange) -> ToolResult {
    let refusal = match change {
        RecurringChange::Add(transaction_ids) => match add_to_recurring(owner, recurring_id, transaction_ids).await? {
            RecurringResult::Ok { .. } => None,
            RecurringResult::Failed { error } => Some(error),
        },
        RecurringChange::Remove(transaction_id) => refusal_of(remove_from_recurring(owner, recurring_id, transaction_id).await?),
        RecurringChange::SetSplits(splits) => {
            let (category_ids, budget_ids) = split_label_ids(splits);
            match unknown_label_ids(user, &category_ids, &budget_ids).await? {
                Some(refusal) => Some(refusal),
                None => {
                    let stored: Vec<Json> = splits.iter().map(SplitInput::stored).collect();
                    refusal_of(set_recurring_splits(owner, recurring_id, &stored).await?)
                }
            }
        }
        RecurringChange::Rename(name) => refusal_of(rename_recurring(owner, recurring_id, name).await?),
        RecurringChange::Confirm => refusal_of(confirm_recurring(owner, recurring_id).await?),
        RecurringChange::Dismiss => refusal_of(dismiss_recurring(owner, recurring_id).await?),
    };
    if let Some(refusal) = refusal {
        return Ok(Err(refusal));
    }
    let message = match change {
        RecurringChange::Add(_) => "Connector added transactions to a recurring",
        RecurringChange::Remove(_) => "Connector took a transaction out of a recurring",
        RecurringChange::SetSplits(_) => "Connector set a recurring's splits",
        RecurringChange::Rename(_) => "Connector renamed a recurring",
        RecurringChange::Confirm => "Connector confirmed a recurring",
        RecurringChange::Dismiss => "Connector dismissed a recurring",
    };
    changed(user, recurring_id, message);
    Ok(Ok(match change {
        RecurringChange::Dismiss => json!({ "dismissed": recurring_id }),
        RecurringChange::Add(transaction_ids) => json!({ "added": transaction_ids, "recurring": read_back(owner, recurring_id).await? }),
        RecurringChange::Remove(transaction_id) => json!({ "removed": transaction_id, "recurring": read_back(owner, recurring_id).await? }),
        RecurringChange::SetSplits(_) | RecurringChange::Rename(_) | RecurringChange::Confirm => {
            json!({ "recurring": read_back(owner, recurring_id).await? })
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    fn parse(name: &str, value: Value) -> Result<RecurringCall, String> {
        RecurringCall::parse(name, &args(value)).unwrap()
    }

    fn change(recurring_id: &str, change: RecurringChange) -> Result<RecurringCall, String> {
        Ok(RecurringCall::Change { recurring_id: recurring_id.into(), change })
    }

    #[test]
    fn only_its_own_tools_are_parsed_here() {
        assert_eq!(RecurringCall::parse("update_transaction", &Map::new()), None);
        assert_eq!(RecurringCall::parse("delete_recurring", &Map::new()), None);
    }

    #[test]
    fn each_tool_takes_its_recurring_and_what_it_changes() {
        assert_eq!(parse("list_recurrings", json!({})), Ok(RecurringCall::List { recurring_id: None }));
        assert_eq!(parse("list_recurrings", json!({ "recurring_id": " r-1 " })), Ok(RecurringCall::List { recurring_id: Some("r-1".into()) }));
        assert_eq!(parse("list_recurrings", json!({ "recurring_id": "" })), Ok(RecurringCall::List { recurring_id: None }));
        assert_eq!(
            parse("add_to_recurring", json!({ "recurring_id": "r-1", "transaction_ids": ["t-1", " t-2 "] })),
            change("r-1", RecurringChange::Add(vec!["t-1".into(), "t-2".into()]))
        );
        assert_eq!(
            parse("remove_from_recurring", json!({ "recurring_id": "r-1", "transaction_id": "t-1" })),
            change("r-1", RecurringChange::Remove("t-1".into()))
        );
        assert_eq!(
            parse("set_recurring_splits", json!({ "recurring_id": "r-1", "splits": [{ "amount": 12.345, "category_id": "c-1" }] })),
            change("r-1", RecurringChange::SetSplits(vec![SplitInput { amount: 12.35, category_id: Some("c-1".into()), budget_id: None }]))
        );
        assert_eq!(parse("set_recurring_splits", json!({ "recurring_id": "r-1", "splits": [] })), change("r-1", RecurringChange::SetSplits(vec![])));
        assert_eq!(parse("rename_recurring", json!({ "recurring_id": "r-1", "name": " Rent " })), change("r-1", RecurringChange::Rename("Rent".into())));
        assert_eq!(parse("confirm_recurring", json!({ "recurring_id": "r-1" })), change("r-1", RecurringChange::Confirm));
        assert_eq!(parse("dismiss_recurring", json!({ "recurring_id": "r-1" })), change("r-1", RecurringChange::Dismiss));
    }

    #[test]
    fn bad_arguments_are_answers_the_model_can_correct() {
        let too_many: Vec<String> = (0..=MAX_TRANSACTION_IDS).map(|n| format!("t-{n}")).collect();
        for (tool, arguments, message) in [
            ("list_recurrings", json!({ "recurring_id": 5 }), "recurring_id must be a string."),
            ("list_recurrings", json!({ "status": "confirmed" }), "Unknown argument: status. list_recurrings takes recurring_id."),
            ("confirm_recurring", json!({}), "recurring_id is required."),
            ("dismiss_recurring", json!({ "recurring_id": " " }), "recurring_id is required."),
            ("add_to_recurring", json!({ "recurring_id": "r-1" }), "transaction_ids must be a list of transaction ids from list_transactions."),
            ("add_to_recurring", json!({ "recurring_id": "r-1", "transaction_ids": "t-1" }), "transaction_ids must be a list of transaction ids from list_transactions."),
            ("add_to_recurring", json!({ "recurring_id": "r-1", "transaction_ids": ["t-1", 2] }), "transaction_ids must be a list of transaction ids from list_transactions."),
            ("add_to_recurring", json!({ "recurring_id": "r-1", "transaction_ids": ["x".repeat(256)] }), "transaction_ids must be a list of transaction ids from list_transactions."),
            ("add_to_recurring", json!({ "recurring_id": "r-1", "transaction_ids": [] }), "transaction_ids must name at least one transaction."),
            ("add_to_recurring", json!({ "recurring_id": "r-1", "transaction_ids": too_many }), "transaction_ids can hold at most 200: add the rest in another call."),
            (
                "add_to_recurring",
                json!({ "recurring_id": "r-1", "transaction_id": "t-1" }),
                "Unknown argument: transaction_id. add_to_recurring takes recurring_id and transaction_ids.",
            ),
            ("remove_from_recurring", json!({ "recurring_id": "r-1" }), "transaction_id is required."),
            ("set_recurring_splits", json!({ "recurring_id": "r-1" }), "splits must be a list: give [] for none."),
            ("rename_recurring", json!({ "recurring_id": "r-1" }), "name is required."),
            ("rename_recurring", json!({ "recurring_id": "r-1", "name": "  " }), "name must not be empty."),
            ("rename_recurring", json!({ "recurring_id": "r-1", "name": 3 }), "name must be a string."),
            ("rename_recurring", json!({ "recurring_id": "r-1", "name": "é".repeat(MAX_NAME_CHARS + 1) }), "name can be at most 255 characters."),
        ] {
            assert_eq!(parse(tool, arguments.clone()), Err(message.to_string()), "{tool} {arguments}");
        }
        assert!(parse("rename_recurring", json!({ "recurring_id": "r-1", "name": "é".repeat(MAX_NAME_CHARS) })).is_ok());
        assert!(parse("add_to_recurring", json!({ "recurring_id": "r-1", "transaction_ids": vec!["t"; MAX_TRANSACTION_IDS] })).is_ok());
    }

    #[test]
    fn a_recurring_is_given_with_its_transactions_counted_dated_and_listed_on_request() {
        let recurring = json!({
            "recurring_id": "r-1",
            "merchant_key": "acme rent",
            "merchant_name": "Acme Rent",
            "cadence": "monthly",
            "is_income": false,
            "status": "confirmed",
            "transactions": [
                { "transaction_id": "t-2", "date": "2026-02-01", "name": "ACME RENT", "merchant_name": null, "amount": 1000, "account_id": "a-1", "label": {} },
                { "transaction_id": "t-1", "date": "2026-01-01", "name": "ACME RENT", "merchant_name": "Acme", "amount": 1000, "account_id": "a-1", "label": {} },
            ],
            "label": { "budget_id": "b-1", "category_id": null },
            "splits": [{ "amount": 50, "label": { "budget_id": null, "category_id": "c-1" } }],
            "updated": "2026-02-01T00:00:00.000Z",
        });
        let expected = json!({
            "recurring_id": "r-1",
            "name": "Acme Rent",
            "merchant_key": "acme rent",
            "status": "confirmed",
            "cadence": "monthly",
            "is_income": false,
            "label": { "budget_id": "b-1", "category_id": null },
            "splits": [{ "amount": 50, "category_id": "c-1", "budget_id": null }],
            "splits_since": "2026-01-15",
            "transaction_count": 2,
            "first_date": "2026-01-01",
            "last_date": "2026-02-01",
        });
        assert_eq!(summary(&recurring, json!("2026-01-15"), false), expected);
        let mut listed = expected;
        listed["transactions"] = json!([
            { "transaction_id": "t-1", "date": "2026-01-01", "name": "ACME RENT", "merchant_name": "Acme", "amount": 1000, "account_id": "a-1" },
            { "transaction_id": "t-2", "date": "2026-02-01", "name": "ACME RENT", "merchant_name": null, "amount": 1000, "account_id": "a-1" },
        ]);
        assert_eq!(summary(&recurring, json!("2026-01-15"), true), listed);
    }

    #[test]
    fn a_recurring_with_nothing_stored_is_given_empty() {
        assert_eq!(
            summary(&json!({ "recurring_id": "r-1", "splits": null }), Json::Null, false),
            json!({
                "recurring_id": "r-1",
                "name": null,
                "merchant_key": null,
                "status": null,
                "cadence": null,
                "is_income": null,
                "label": { "budget_id": null, "category_id": null },
                "splits": [],
                "splits_since": null,
                "transaction_count": 0,
                "first_date": null,
                "last_date": null,
            })
        );
    }

    #[tokio::test]
    async fn an_id_that_is_not_a_uuid_is_not_found_before_the_database_is_asked() {
        let user = MaskedUser { user_id: "user-1".into(), username: "alice".into() };
        assert_eq!(owner_of(&user, "no-such-recurring").await.unwrap(), None);
        let listed = call(&user, &RecurringCall::List { recurring_id: Some("no-such-recurring".into()) }).await.unwrap();
        assert_eq!(listed, Err(NOT_FOUND.to_string()));
        let confirmed = call(&user, &RecurringCall::Change { recurring_id: "no-such-recurring".into(), change: RecurringChange::Confirm }).await.unwrap();
        assert_eq!(confirmed, Err(NOT_FOUND.to_string()));
    }
}
