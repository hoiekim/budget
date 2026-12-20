//! The connector's tools for transfers between the user's accounts, as the
//! app's transfers view has them (`GET /transfers`, `POST /transfers/pair`,
//! `DELETE /transfers`): the app pairs a charge in one account with the
//! deposit it made in another, suggests the pairs it finds, and leaves the
//! confirmed ones out of budgets.

use std::collections::HashMap;

use chrono::NaiveDate;
use serde_json::{json, Map, Value};

use super::tools::{
    account_name, date_range, field, integer_argument, is_true, only_arguments, overwrites, provider_of, providers, read_only,
    required_id, str_field, string_argument, ToolResult, DEFAULT_DAYS, DEFAULT_LIMIT, MAX_DAYS, MAX_LIMIT,
};
use crate::js::Json;
use crate::server::logger;
use crate::server::database::models::MaskedUser;
use crate::server::database::repositories::accounts::get_accounts;
use crate::server::database::repositories::transactions::page_transactions_by_account_id;
use crate::server::database::repositories::transfers::{
    confirm_transfer_pair, get_transfer_pairs_naming, has_transfer_pair, pair_transactions, reject_transfer_pair, ConfirmResult,
    PairResult,
};
use crate::server::realtime::spawn_emit_to_sharing_group;
use crate::server::validation::is_uuid_str;

/// The domain the app's open tabs re-sync on a change to a pair.
const DOMAIN: &str = "transaction_pairs";
/// The longest transaction id the pairs table holds.
const MAX_ID_CHARS: usize = 255;

const NO_PAIR: &str = "No transfer has that pair_id: use one from list_transfers.";

/// What `tools/list` lists of these tools.
pub fn definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "list_transfers",
            "title": "List transfers",
            "description": "Transfers between the user's accounts, newest first: each pairs a transaction leaving one account \
                with the one arriving in another. status confirmed is a transfer the user confirmed (or paired by hand), \
                which the app's budgets leave out; suggested is one the app found and the user has not confirmed. Each \
                lists its two transactions, with amounts in the sign of their account's feed as list_transactions gives \
                them. A transfer is in the range when its later transaction is. next_offset is set while there are more.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "start_date": { "type": "string", "format": "date", "description": format!("First day, YYYY-MM-DD (default {DEFAULT_DAYS} days before end_date).") },
                    "end_date": { "type": "string", "format": "date", "description": format!("Last day, YYYY-MM-DD (default today, UTC). At most {MAX_DAYS} days after start_date.") },
                    "status": { "type": "string", "enum": ["suggested", "confirmed"], "description": "Only those with this status." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": MAX_LIMIT, "description": format!("At most this many (default {DEFAULT_LIMIT}).") },
                    "offset": { "type": "integer", "minimum": 0, "description": "Skip this many: next_offset of the previous page." },
                },
                "additionalProperties": false,
            },
            "annotations": read_only(),
        }),
        json!({
            "name": "confirm_transfer",
            "title": "Confirm a transfer",
            "description": "Marks two of the user's transactions as one transfer between their accounts, as the user can in \
                the app, so budgets leave both out. Give pair_id to confirm a transfer list_transfers suggests, or \
                transaction_id_a and transaction_id_b to pair two transactions the app did not pair. Make only transfers \
                the user asked for. A transaction can be in one confirmed transfer at a time; the app's other \
                suggestions for these transactions are rejected. It answers with the confirmed pair_id.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "pair_id": { "type": "string", "description": "A suggested transfer's pair_id from list_transfers." },
                    "transaction_id_a": { "type": "string", "description": "One transaction, as list_transactions gives it. Not with pair_id." },
                    "transaction_id_b": { "type": "string", "description": "The other transaction. Not with pair_id." },
                },
                "additionalProperties": false,
            },
            "annotations": overwrites(),
        }),
        json!({
            "name": "reject_transfer",
            "title": "Reject a transfer",
            "description": "Says a suggested or confirmed transfer is not one, as the user can in the app: its two \
                transactions count toward budgets again, and the app does not suggest this pair again. Each transaction \
                can still be paired with another. Reject only a transfer the user asked to reject.",
            "inputSchema": {
                "type": "object",
                "properties": { "pair_id": { "type": "string", "description": "The transfer's pair_id from list_transfers." } },
                "required": ["pair_id"],
                "additionalProperties": false,
            },
            "annotations": overwrites(),
        }),
    ]
}

/// `list_transfers`' arguments, checked.
#[derive(Debug, Clone, PartialEq)]
pub struct TransfersQuery {
    start: NaiveDate,
    end: NaiveDate,
    status: Option<String>,
    limit: u64,
    offset: u64,
}

impl TransfersQuery {
    pub fn parse(arguments: &Map<String, Value>, today: NaiveDate) -> Result<TransfersQuery, String> {
        only_arguments(arguments, "list_transfers", &["start_date", "end_date", "status", "limit", "offset"])?;
        let (start, end) = date_range(arguments, today)?;
        let status = match string_argument(arguments, "status")?.as_deref() {
            None => None,
            Some(status @ ("suggested" | "confirmed")) => Some(status.to_string()),
            Some(_) => return Err("status must be suggested or confirmed.".into()),
        };
        let limit = integer_argument(arguments, "limit", DEFAULT_LIMIT, 1, MAX_LIMIT)?;
        let offset = integer_argument(arguments, "offset", 0, 0, u64::from(u32::MAX))?;
        Ok(TransfersQuery { start, end, status, limit, offset })
    }

}

/// `confirm_transfer`'s arguments, checked.
#[derive(Debug, Clone, PartialEq)]
pub enum TransferConfirmation {
    Pair(String),
    Transactions(String, String),
}

impl TransferConfirmation {
    pub fn parse(arguments: &Map<String, Value>) -> Result<TransferConfirmation, String> {
        only_arguments(arguments, "confirm_transfer", &["pair_id", "transaction_id_a", "transaction_id_b"])?;
        let pair_id = string_argument(arguments, "pair_id")?.filter(|id| !id.is_empty());
        let a = string_argument(arguments, "transaction_id_a")?.filter(|id| !id.is_empty());
        let b = string_argument(arguments, "transaction_id_b")?.filter(|id| !id.is_empty());
        match (pair_id, a, b) {
            (Some(pair_id), None, None) => Ok(TransferConfirmation::Pair(pair_id)),
            (None, Some(a), Some(b)) => {
                if a == b {
                    return Err("transaction_id_a and transaction_id_b must be two different transactions.".into());
                }
                if a.chars().count() > MAX_ID_CHARS || b.chars().count() > MAX_ID_CHARS {
                    return Err("No transaction has one of those ids: use transaction_ids from list_transactions.".into());
                }
                Ok(TransferConfirmation::Transactions(a, b))
            }
            _ => Err("Give pair_id alone, or transaction_id_a and transaction_id_b.".into()),
        }
    }
}

/// `reject_transfer`'s argument, checked.
pub fn parse_rejection(arguments: &Map<String, Value>) -> Result<String, String> {
    only_arguments(arguments, "reject_transfer", &["pair_id"])?;
    required_id(arguments, "pair_id")
}

/// A transaction's day, `YYYY-MM-DD`.
fn day_of(transaction: &Json) -> String {
    str_field(transaction, "date").unwrap_or_default().chars().take(10).collect()
}

pub async fn list_transfers(user: &MaskedUser, query: &TransfersQuery) -> ToolResult {
    let (accounts, providers) = futures::join!(get_accounts(user), providers(user));
    let (accounts, providers) = (accounts?, providers?);
    let accounts: HashMap<String, &Json> =
        accounts.iter().filter_map(|account| Some((str_field(account, "account_id")?.to_string(), account))).collect();
    let (start, end) = (query.start.to_string(), query.end.to_string());
    // A pair is listed by its later transaction's day, so every listed pair
    // names a transaction in the range: read only the pairs naming those.
    let account_ids: Vec<String> = accounts.keys().cloned().collect();
    let in_range: Vec<String> = page_transactions_by_account_id(user, &account_ids, &start, &end, None, 0)
        .await?
        .iter()
        .filter_map(|transaction| str_field(transaction, "transaction_id").map(str::to_string))
        .collect();
    let pairs = get_transfer_pairs_naming(user, &in_range).await?;
    let mut found: Vec<(String, &Json)> = pairs
        .iter()
        .filter(|pair| query.status.as_deref().is_none_or(|status| str_field(pair, "status") == Some(status)))
        .filter_map(|pair| {
            let transactions = pair.get("transactions").and_then(Json::as_array)?;
            let latest = transactions.iter().map(day_of).max()?;
            (latest >= start && latest <= end).then_some((latest, pair))
        })
        .collect();
    found.sort_by(|(a_day, a), (b_day, b)| b_day.cmp(a_day).then_with(|| str_field(b, "pair_id").cmp(&str_field(a, "pair_id"))));
    let (limit, offset) = (query.limit as usize, query.offset as usize);
    let more = found.len() > offset + limit;
    let transfers: Vec<Json> = found
        .iter()
        .skip(offset)
        .take(limit)
        .map(|(_, pair)| {
            let mut transactions: Vec<&Json> = pair.get("transactions").and_then(Json::as_array).into_iter().flatten().collect();
            transactions.sort_by_key(|transaction| day_of(transaction));
            let transactions: Vec<Json> = transactions
                .iter()
                .map(|transaction| {
                    let account = str_field(transaction, "account_id").and_then(|id| accounts.get(id)).copied();
                    json!({
                        "transaction_id": field(transaction, "transaction_id"),
                        "date": day_of(transaction),
                        "name": field(transaction, "name"),
                        "amount": field(transaction, "amount"),
                        "iso_currency_code": field(transaction, "iso_currency_code"),
                        "provider": account.map(|account| provider_of(account, &providers)).unwrap_or(Json::Null),
                        "account_id": field(transaction, "account_id"),
                        "account_name": account.map(account_name).unwrap_or(Json::Null),
                        "account_hidden": account.is_some_and(|account| is_true(account, "hide")),
                    })
                })
                .collect();
            json!({ "pair_id": field(pair, "pair_id"), "status": field(pair, "status"), "transactions": transactions })
        })
        .collect();
    Ok(Ok(json!({
        "start_date": start,
        "end_date": end,
        "transfers": transfers,
        "next_offset": if more { json!(offset + limit) } else { Json::Null },
    })))
}

pub async fn confirm_transfer(user: &MaskedUser, confirmation: &TransferConfirmation) -> ToolResult {
    let pair_id = match confirmation {
        TransferConfirmation::Pair(pair_id) => {
            if !is_uuid_str(pair_id) {
                return Ok(Err(NO_PAIR.into()));
            }
            match confirm_transfer_pair(user, pair_id).await? {
                ConfirmResult::Ok => pair_id.clone(),
                ConfirmResult::Failed { error } if error == "Pair not found." => return Ok(Err(NO_PAIR.into())),
                ConfirmResult::Failed { error } => return Ok(Err(error)),
            }
        }
        TransferConfirmation::Transactions(a, b) => match pair_transactions(user, a, b, Some("confirmed")).await? {
            // A pair the app already suggested for these two keeps its
            // status there, so it is confirmed here.
            PairResult::Ok { pair_id } => match confirm_transfer_pair(user, &pair_id).await? {
                ConfirmResult::Ok => pair_id,
                ConfirmResult::Failed { error } => return Ok(Err(error)),
            },
            PairResult::Failed { error } if error.starts_with("One or both transactions no longer exist") => {
                return Ok(Err("No transaction has one of those ids: use transaction_ids from list_transactions.".into()))
            }
            PairResult::Failed { error } => return Ok(Err(error)),
        },
    };
    spawn_emit_to_sharing_group(&user.user_id, DOMAIN, None);
    logger::info("Connector confirmed a transfer", Some(&crate::ctx! { "userId": user.user_id, "pairId": pair_id }));
    Ok(Ok(json!({ "pair_id": pair_id, "status": "confirmed" })))
}

pub async fn reject_transfer(user: &MaskedUser, pair_id: &str) -> ToolResult {
    // The rejection reports nothing of the pair: look it up first, so an id
    // that names none is refused rather than answered as done.
    if !is_uuid_str(pair_id) || !has_transfer_pair(user, pair_id).await? {
        return Ok(Err(NO_PAIR.into()));
    }
    reject_transfer_pair(user, pair_id).await?;
    spawn_emit_to_sharing_group(&user.user_id, DOMAIN, None);
    logger::info("Connector rejected a transfer", Some(&crate::ctx! { "userId": user.user_id, "pairId": pair_id }));
    Ok(Ok(json!({ "pair_id": pair_id, "status": "rejected" })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn a_transfer_is_confirmed_by_its_pair_or_its_two_transactions() {
        assert_eq!(TransferConfirmation::parse(&args(json!({ "pair_id": "p" }))), Ok(TransferConfirmation::Pair("p".into())));
        assert_eq!(
            TransferConfirmation::parse(&args(json!({ "transaction_id_a": "a", "transaction_id_b": "b" }))),
            Ok(TransferConfirmation::Transactions("a".into(), "b".into()))
        );
        let either = Err("Give pair_id alone, or transaction_id_a and transaction_id_b.".to_string());
        assert_eq!(TransferConfirmation::parse(&args(json!({}))), either);
        assert_eq!(TransferConfirmation::parse(&args(json!({ "transaction_id_a": "a" }))), either);
        assert_eq!(TransferConfirmation::parse(&args(json!({ "pair_id": "p", "transaction_id_a": "a", "transaction_id_b": "b" }))), either);
        assert_eq!(
            TransferConfirmation::parse(&args(json!({ "transaction_id_a": "a", "transaction_id_b": "a" }))),
            Err("transaction_id_a and transaction_id_b must be two different transactions.".into())
        );
        assert_eq!(parse_rejection(&args(json!({}))), Err("pair_id is required.".into()));
    }

    #[test]
    fn a_transfer_query_takes_a_status() {
        let today = NaiveDate::from_ymd_opt(2026, 3, 31).unwrap();
        let query = TransfersQuery::parse(&args(json!({ "status": "confirmed" })), today).unwrap();
        assert_eq!(query.status.as_deref(), Some("confirmed"));
        assert_eq!(query.start, NaiveDate::from_ymd_opt(2026, 3, 1).unwrap());
        assert_eq!(
            TransfersQuery::parse(&args(json!({ "status": "rejected" })), today),
            Err("status must be suggested or confirmed.".into())
        );
    }
}
