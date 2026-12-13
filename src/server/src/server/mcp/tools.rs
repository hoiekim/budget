//! The connector's tools. All of them read: none changes anything. Each
//! reads through the repositories the web app's routes use, so it sees what
//! the user sees in the app: their own data and that of the people sharing
//! data with them.

use std::collections::HashMap;

use chrono::{Duration, NaiveDate, Utc};
use serde_json::{json, Map, Value};

use crate::js::{Json, JsDate};
use crate::server::postgres::models::MaskedUser;
use crate::server::postgres::repositories::accounts::get_accounts;
use crate::server::postgres::repositories::budgets::{get_categories, get_sections, search_budgets};
use crate::server::postgres::repositories::holdings::get_holdings;
use crate::server::postgres::repositories::institutions::search_institutions_by_id;
use crate::server::postgres::repositories::securities::get_securities_for_user;
use crate::server::postgres::repositories::split_transactions::search_split_transactions_by_transaction_ids;
use crate::server::postgres::repositories::transactions::{
    search_transactions_by_account_id, SearchTransactionsByAccountIdOptions, TransactionDateRange,
};
use crate::server::postgres::repositories::transfers::confirmed_transfer_transaction_ids;

const DEFAULT_DAYS: i64 = 30;
/// The longest range `list_transactions` reads at once, in days.
const MAX_DAYS: i64 = 366;
const DEFAULT_LIMIT: u64 = 50;
const MAX_LIMIT: u64 = 200;
const MAX_QUERY_CHARS: usize = 200;

fn read_only() -> Value {
    json!({ "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false })
}

/// What `tools/list` answers.
pub fn definitions() -> Value {
    json!([
        {
            "name": "list_accounts",
            "title": "List accounts",
            "description": "The user's bank, card, loan and investment accounts with their institution, type and balances. \
                Hidden accounts are ones the user hid in the app; archived ones are closed.",
            "inputSchema": { "type": "object", "properties": {} },
            "annotations": read_only(),
        },
        {
            "name": "list_transactions",
            "title": "List transactions",
            "description": format!(
                "Bank and card transactions in a date range, newest first. A positive amount is money leaving the \
                account (spending), a negative one money coming in. A transaction split in the app lists its splits: \
                each carries its own amount and category, and the transaction's own category covers the rest. A \
                confirmed transfer between the user's accounts is marked is_transfer; budgets leave those out. \
                Returns total and next_offset while there are more. Investment trades are not included."
            ),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "start_date": { "type": "string", "format": "date", "description": format!("First day, YYYY-MM-DD (default {DEFAULT_DAYS} days before end_date).") },
                    "end_date": { "type": "string", "format": "date", "description": format!("Last day, YYYY-MM-DD (default today, UTC). At most {MAX_DAYS} days after start_date.") },
                    "account_id": { "type": "string", "description": "Only this account's, as list_accounts gives it." },
                    "query": { "type": "string", "description": "Only those whose name, merchant or memo contains this text, ignoring case." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": MAX_LIMIT, "description": format!("At most this many (default {DEFAULT_LIMIT}).") },
                    "offset": { "type": "integer", "minimum": 0, "description": "Skip this many: next_offset of the previous page." },
                },
            },
            "annotations": read_only(),
        },
        {
            "name": "list_budgets",
            "title": "List budgets",
            "description": "The user's budgets, each with its sections and their categories. capacities are the planned \
                amounts per month, each in effect from active_from (or always, without one) until the next: a negative \
                one is income, and 3.402823567e38 (or its negative) means no limit. A capacity marked synced is the sum of its \
                children's instead of its own amount. roll_over carries what is left of a month into the next.",
            "inputSchema": { "type": "object", "properties": {} },
            "annotations": read_only(),
        },
        {
            "name": "list_holdings",
            "title": "List investment holdings",
            "description": "The securities held in the user's investment accounts: quantity, price, value and cost basis, \
                as the institution last reported them.",
            "inputSchema": { "type": "object", "properties": {} },
            "annotations": read_only(),
        },
    ])
}

/// A tool's answer: the value as JSON text, and as structured content.
fn success(value: Value) -> Value {
    let text = serde_json::to_string_pretty(&value).unwrap_or_default();
    json!({ "content": [{ "type": "text", "text": text }], "structuredContent": value, "isError": false })
}

/// A tool's refusal, which the model reads and can correct.
fn failure(message: &str) -> Value {
    json!({ "content": [{ "type": "text", "text": message }], "isError": true })
}

/// Runs the tool `name`; `None` when there is no such tool.
pub async fn call(user: &MaskedUser, name: &str, arguments: &Value) -> anyhow::Result<Option<Value>> {
    let empty = Map::new();
    let arguments = match arguments {
        Value::Object(arguments) => arguments,
        Value::Null => &empty,
        _ => return Ok(Some(failure("arguments must be an object."))),
    };
    let result = match name {
        "list_accounts" => list_accounts(user).await,
        "list_transactions" => match TransactionsQuery::parse(arguments, today()) {
            Ok(query) => list_transactions(user, &query).await,
            Err(message) => Ok(Err(message)),
        },
        "list_budgets" => list_budgets(user).await,
        "list_holdings" => list_holdings(user).await,
        _ => return Ok(None),
    };
    Ok(Some(match result? {
        Ok(value) => success(value),
        Err(message) => failure(&message),
    }))
}

type ToolResult = anyhow::Result<Result<Value, String>>;

fn today() -> NaiveDate {
    Utc::now().date_naive()
}

fn string_argument(arguments: &Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match arguments.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(format!("{key} must be a string.")),
    }
}

fn integer_argument(arguments: &Map<String, Value>, key: &str, default: u64, min: u64, max: u64) -> Result<u64, String> {
    match arguments.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(value) => value
            .as_u64()
            .filter(|n| (min..=max).contains(n))
            .ok_or_else(|| format!("{key} must be an integer from {min} to {max}.")),
    }
}

fn date_argument(arguments: &Map<String, Value>, key: &str) -> Result<Option<NaiveDate>, String> {
    let invalid = || format!("{key} must be a date as YYYY-MM-DD.");
    let Some(text) = string_argument(arguments, key)? else { return Ok(None) };
    // `%Y` reads more than four digits and `%m` one: only the exact form is a date here.
    let well_formed = text.len() == 10 && text.bytes().enumerate().all(|(i, b)| if i == 4 || i == 7 { b == b'-' } else { b.is_ascii_digit() });
    if !well_formed {
        return Err(invalid());
    }
    NaiveDate::parse_from_str(&text, "%Y-%m-%d").map(Some).map_err(|_| invalid())
}

/// `list_transactions`' arguments, checked.
#[derive(Debug, Clone, PartialEq)]
struct TransactionsQuery {
    start: NaiveDate,
    end: NaiveDate,
    account_id: Option<String>,
    /// Lower-cased.
    text: Option<String>,
    limit: u64,
    offset: u64,
}

impl TransactionsQuery {
    fn parse(arguments: &Map<String, Value>, today: NaiveDate) -> Result<TransactionsQuery, String> {
        let end = date_argument(arguments, "end_date")?.unwrap_or(today);
        let start = date_argument(arguments, "start_date")?.unwrap_or(end - Duration::days(DEFAULT_DAYS));
        if start > end {
            return Err("start_date must not be after end_date.".into());
        }
        if (end - start).num_days() > MAX_DAYS {
            return Err(format!("The range can be at most {MAX_DAYS} days: ask for a year at a time."));
        }
        let account_id = string_argument(arguments, "account_id")?.filter(|id| !id.is_empty());
        let text = string_argument(arguments, "query")?.map(|text| text.trim().to_lowercase()).filter(|text| !text.is_empty());
        if text.as_ref().is_some_and(|text| text.chars().count() > MAX_QUERY_CHARS) {
            return Err(format!("query can be at most {MAX_QUERY_CHARS} characters."));
        }
        let limit = integer_argument(arguments, "limit", DEFAULT_LIMIT, 1, MAX_LIMIT)?;
        let offset = integer_argument(arguments, "offset", 0, 0, u64::from(u32::MAX))?;
        Ok(TransactionsQuery { start, end, account_id, text, limit, offset })
    }
}

fn str_field<'a>(value: &'a Json, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Json::as_str)
}

/// The name an account shows under in the app: the user's own, when they gave one.
fn account_name(account: &Json) -> Json {
    match str_field(account, "custom_name").filter(|name| !name.trim().is_empty()) {
        Some(name) => json!(name),
        None => account.get("name").cloned().unwrap_or(Json::Null),
    }
}

/// The value of `key`, or `null` when it is absent.
fn field(value: &Json, key: &str) -> Json {
    value.get(key).cloned().unwrap_or(Json::Null)
}

fn is_true(value: &Json, key: &str) -> bool {
    value.get(key).and_then(Json::as_bool).unwrap_or(false)
}

async fn list_accounts(user: &MaskedUser) -> ToolResult {
    let accounts = get_accounts(user).await?;
    let mut institution_ids: Vec<String> = Vec::new();
    for id in accounts.iter().filter_map(|account| str_field(account, "institution_id")) {
        if !institution_ids.iter().any(|known| known == id) {
            institution_ids.push(id.to_string());
        }
    }
    let institutions: HashMap<String, Json> = search_institutions_by_id(&institution_ids)
        .await?
        .into_iter()
        .filter_map(|institution| Some((str_field(&institution, "institution_id")?.to_string(), field(&institution, "name"))))
        .collect();
    let accounts: Vec<Json> = accounts
        .iter()
        .map(|account| {
            let balances = field(account, "balances");
            json!({
                "account_id": field(account, "account_id"),
                "name": account_name(account),
                "official_name": field(account, "official_name"),
                "institution": str_field(account, "institution_id").and_then(|id| institutions.get(id)).cloned().unwrap_or(Json::Null),
                "type": field(account, "type"),
                "subtype": field(account, "subtype"),
                "mask": field(account, "mask"),
                "balances": {
                    "current": field(&balances, "current"),
                    "available": field(&balances, "available"),
                    "limit": field(&balances, "limit"),
                    "iso_currency_code": field(&balances, "iso_currency_code"),
                },
                "hidden": is_true(account, "hide"),
                "archived": is_true(account, "archived"),
            })
        })
        .collect();
    Ok(Ok(json!({ "accounts": accounts })))
}

/// Whether a transaction's name, merchant or memo contains `text`, which is lower-cased.
fn matches_text(transaction: &Json, text: &str) -> bool {
    let memo = transaction.get("label").and_then(|label| str_field(label, "memo"));
    [str_field(transaction, "name"), str_field(transaction, "merchant_name"), memo]
        .into_iter()
        .flatten()
        .any(|value| value.to_lowercase().contains(text))
}

/// A UTC midnight, as the repository takes a range's bound.
fn day_bound(date: NaiveDate) -> JsDate {
    JsDate::from_ms(date.and_hms_opt(0, 0, 0).map(|midnight| midnight.and_utc().timestamp_millis() as f64).unwrap_or(f64::NAN))
}

async fn list_transactions(user: &MaskedUser, query: &TransactionsQuery) -> ToolResult {
    let accounts = get_accounts(user).await?;
    let account_names: HashMap<String, Json> = accounts
        .iter()
        .filter_map(|account| Some((str_field(account, "account_id")?.to_string(), account_name(account))))
        .collect();
    let account_ids: Vec<String> = match &query.account_id {
        Some(id) if account_names.contains_key(id) => vec![id.clone()],
        Some(_) => return Ok(Err("account_id is not one of the user's accounts: list_accounts gives them.".into())),
        None => account_names.keys().cloned().collect(),
    };
    let range = TransactionDateRange { start: Some(day_bound(query.start)), end: Some(day_bound(query.end)) };
    let found = search_transactions_by_account_id(user, &account_ids, &range, &SearchTransactionsByAccountIdOptions::default()).await?;
    let mut matching: Vec<&Json> =
        found.transactions.iter().filter(|transaction| query.text.as_deref().is_none_or(|text| matches_text(transaction, text))).collect();
    // Newest first, and the same order on every page.
    matching.sort_by(|a, b| {
        let key = |t: &Json| (str_field(t, "date").unwrap_or_default().to_string(), str_field(t, "transaction_id").unwrap_or_default().to_string());
        key(b).cmp(&key(a))
    });
    let total = matching.len() as u64;
    let page: Vec<&Json> = matching.into_iter().skip(query.offset as usize).take(query.limit as usize).collect();
    let page_ids: Vec<String> = page.iter().filter_map(|t| str_field(t, "transaction_id").map(str::to_string)).collect();

    let (splits, transfers, categories) = futures::join!(
        search_split_transactions_by_transaction_ids(user, &page_ids),
        confirmed_transfer_transaction_ids(user, &page_ids),
        get_categories(user, None),
    );
    let (splits, transfers, categories) = (splits?, transfers?, categories?);
    let category_names: HashMap<String, Json> = categories
        .iter()
        .filter_map(|category| Some((str_field(category, "category_id")?.to_string(), field(category, "name"))))
        .collect();
    let category_of = |label: &Json| {
        str_field(label, "category_id").and_then(|id| category_names.get(id)).cloned().unwrap_or(Json::Null)
    };
    let mut splits_by_transaction: HashMap<String, Vec<Json>> = HashMap::new();
    for split in &splits {
        let label = field(split, "label");
        splits_by_transaction.entry(str_field(split, "transaction_id").unwrap_or_default().to_string()).or_default().push(json!({
            "split_transaction_id": field(split, "split_transaction_id"),
            "name": field(split, "custom_name"),
            "amount": field(split, "amount"),
            "category": category_of(&label),
            "memo": field(&label, "memo"),
        }));
    }

    let transactions: Vec<Json> = page
        .iter()
        .map(|transaction| {
            let id = str_field(transaction, "transaction_id").unwrap_or_default();
            let label = field(transaction, "label");
            json!({
                "transaction_id": id,
                "date": field(transaction, "date"),
                "name": field(transaction, "name"),
                "merchant_name": field(transaction, "merchant_name"),
                "amount": field(transaction, "amount"),
                "iso_currency_code": field(transaction, "iso_currency_code"),
                "pending": is_true(transaction, "pending"),
                "account_id": field(transaction, "account_id"),
                "account_name": str_field(transaction, "account_id").and_then(|id| account_names.get(id)).cloned().unwrap_or(Json::Null),
                "category": category_of(&label),
                "memo": field(&label, "memo"),
                "is_transfer": transfers.contains(id),
                "splits": splits_by_transaction.remove(id).unwrap_or_default(),
            })
        })
        .collect();
    let next_offset = query.offset + transactions.len() as u64;
    Ok(Ok(json!({
        "start_date": query.start.to_string(),
        "end_date": query.end.to_string(),
        "total": total,
        "transactions": transactions,
        "next_offset": if next_offset < total { json!(next_offset) } else { Json::Null },
    })))
}

/// A capacity as the tool gives it.
fn capacities_of(family: &Json) -> Json {
    let capacities = family.get("capacities").and_then(Json::as_array).cloned().unwrap_or_default();
    Json::Array(
        capacities
            .iter()
            .map(|capacity| {
                json!({
                    "month": field(capacity, "month"),
                    "active_from": field(capacity, "active_from"),
                    "synced": is_true(capacity, "is_synced"),
                })
            })
            .collect(),
    )
}

async fn list_budgets(user: &MaskedUser) -> ToolResult {
    let (budgets, sections, categories) = futures::join!(search_budgets(user, None), get_sections(user, None), get_categories(user, None));
    let (budgets, sections, categories) = (budgets?, sections?, categories?);
    let children_of = |rows: &[Json], parent_key: &str, parent_id: &str| -> Vec<Json> {
        rows.iter().filter(|row| str_field(row, parent_key) == Some(parent_id)).cloned().collect()
    };
    let budgets: Vec<Json> = budgets
        .iter()
        .map(|budget| {
            let sections: Vec<Json> = children_of(&sections, "budget_id", str_field(budget, "budget_id").unwrap_or_default())
                .iter()
                .map(|section| {
                    let categories: Vec<Json> =
                        children_of(&categories, "section_id", str_field(section, "section_id").unwrap_or_default())
                            .iter()
                            .map(|category| {
                                json!({
                                    "category_id": field(category, "category_id"),
                                    "name": field(category, "name"),
                                    "roll_over": is_true(category, "roll_over"),
                                    "capacities": capacities_of(category),
                                })
                            })
                            .collect();
                    json!({
                        "section_id": field(section, "section_id"),
                        "name": field(section, "name"),
                        "roll_over": is_true(section, "roll_over"),
                        "capacities": capacities_of(section),
                        "categories": categories,
                    })
                })
                .collect();
            json!({
                "budget_id": field(budget, "budget_id"),
                "name": field(budget, "name"),
                "iso_currency_code": field(budget, "iso_currency_code"),
                "roll_over": is_true(budget, "roll_over"),
                "capacities": capacities_of(budget),
                "sections": sections,
            })
        })
        .collect();
    Ok(Ok(json!({ "budgets": budgets })))
}

async fn list_holdings(user: &MaskedUser) -> ToolResult {
    let (holdings, securities, accounts) = futures::join!(get_holdings(user), get_securities_for_user(user), get_accounts(user));
    let (holdings, securities, accounts) = (holdings?, securities?, accounts?);
    let securities: HashMap<String, &Json> =
        securities.iter().filter_map(|security| Some((str_field(security, "security_id")?.to_string(), security))).collect();
    let account_names: HashMap<String, Json> = accounts
        .iter()
        .filter_map(|account| Some((str_field(account, "account_id")?.to_string(), account_name(account))))
        .collect();
    let holdings: Vec<Json> = holdings
        .iter()
        .map(|holding| {
            let security = str_field(holding, "security_id").and_then(|id| securities.get(id)).copied().unwrap_or(&Json::Null);
            json!({
                "account_id": field(holding, "account_id"),
                "account_name": str_field(holding, "account_id").and_then(|id| account_names.get(id)).cloned().unwrap_or(Json::Null),
                "security_id": field(holding, "security_id"),
                "ticker": field(security, "ticker_symbol"),
                "security_name": field(security, "name"),
                "security_type": field(security, "type"),
                "quantity": field(holding, "quantity"),
                "price": field(holding, "institution_price"),
                "price_as_of": field(holding, "institution_price_as_of"),
                "value": field(holding, "institution_value"),
                "cost_basis": field(holding, "cost_basis"),
                "iso_currency_code": field(holding, "iso_currency_code"),
            })
        })
        .collect();
    Ok(Ok(json!({ "holdings": holdings })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    fn day(text: &str) -> NaiveDate {
        NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn every_tool_only_reads() {
        let definitions = definitions();
        let names: Vec<&str> = definitions.as_array().unwrap().iter().map(|tool| tool["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["list_accounts", "list_transactions", "list_budgets", "list_holdings"]);
        for tool in definitions.as_array().unwrap() {
            assert_eq!(tool["annotations"], read_only(), "{}", tool["name"]);
            assert_eq!(tool["inputSchema"]["type"], "object");
        }
    }

    #[test]
    fn a_transaction_query_defaults_to_the_last_thirty_days() {
        assert_eq!(
            TransactionsQuery::parse(&Map::new(), day("2026-03-31")),
            Ok(TransactionsQuery { start: day("2026-03-01"), end: day("2026-03-31"), account_id: None, text: None, limit: 50, offset: 0 })
        );
        assert_eq!(
            TransactionsQuery::parse(&args(json!({ "end_date": "2026-02-10", "account_id": "", "query": "  Coffee ", "limit": 200, "offset": 7 })), day("2026-03-31")),
            Ok(TransactionsQuery {
                start: day("2026-01-11"),
                end: day("2026-02-10"),
                account_id: None,
                text: Some("coffee".into()),
                limit: 200,
                offset: 7
            })
        );
    }

    #[test]
    fn a_range_is_at_most_a_leap_year() {
        let today = day("2026-03-31");
        assert!(TransactionsQuery::parse(&args(json!({ "start_date": "2024-01-01", "end_date": "2025-01-01" })), today).is_ok());
        assert_eq!(
            TransactionsQuery::parse(&args(json!({ "start_date": "2024-01-01", "end_date": "2025-01-02" })), today),
            Err("The range can be at most 366 days: ask for a year at a time.".into())
        );
        assert_eq!(
            TransactionsQuery::parse(&args(json!({ "start_date": "2026-03-02", "end_date": "2026-03-01" })), today),
            Err("start_date must not be after end_date.".into())
        );
        assert!(TransactionsQuery::parse(&args(json!({ "start_date": "2026-03-01", "end_date": "2026-03-01" })), today).is_ok());
    }

    #[test]
    fn bad_arguments_are_answers_the_model_can_correct() {
        let today = day("2026-03-31");
        for (arguments, message) in [
            (json!({ "start_date": "2026-3-1" }), "start_date must be a date as YYYY-MM-DD."),
            (json!({ "start_date": "02026-03-01" }), "start_date must be a date as YYYY-MM-DD."),
            (json!({ "end_date": "2026-02-30" }), "end_date must be a date as YYYY-MM-DD."),
            (json!({ "end_date": 20260301 }), "end_date must be a string."),
            (json!({ "account_id": 5 }), "account_id must be a string."),
            (json!({ "limit": 0 }), "limit must be an integer from 1 to 200."),
            (json!({ "limit": 201 }), "limit must be an integer from 1 to 200."),
            (json!({ "limit": 1.5 }), "limit must be an integer from 1 to 200."),
            (json!({ "offset": -1 }), "offset must be an integer from 0 to 4294967295."),
        ] {
            assert_eq!(TransactionsQuery::parse(&args(arguments.clone()), today), Err(message.to_string()), "{arguments}");
        }
        let long = "x".repeat(MAX_QUERY_CHARS + 1);
        assert_eq!(TransactionsQuery::parse(&args(json!({ "query": long })), today), Err("query can be at most 200 characters.".into()));
    }

    #[test]
    fn text_matches_name_merchant_or_memo_ignoring_case() {
        let transaction = json!({ "name": "SQ *BLUE BOTTLE", "merchant_name": "Blue Bottle Coffee", "label": { "memo": "Team Offsite" } });
        assert!(matches_text(&transaction, "blue bottle"));
        assert!(matches_text(&transaction, "coffee"));
        assert!(matches_text(&transaction, "offsite"));
        assert!(!matches_text(&transaction, "juice"));
        assert!(!matches_text(&json!({ "name": null, "label": {} }), "x"));
    }

    #[test]
    fn an_account_shows_under_the_users_own_name() {
        assert_eq!(account_name(&json!({ "name": "CHECKING", "custom_name": "Joint" })), json!("Joint"));
        assert_eq!(account_name(&json!({ "name": "CHECKING", "custom_name": " " })), json!("CHECKING"));
        assert_eq!(account_name(&json!({ "name": "CHECKING" })), json!("CHECKING"));
    }

    #[test]
    fn a_day_is_bounded_at_utc_midnight() {
        assert_eq!(day_bound(day("2026-03-01")).to_iso_string().as_deref(), Some("2026-03-01T00:00:00.000Z"));
    }

    #[tokio::test]
    async fn an_unknown_tool_or_bad_arguments_never_reach_the_database() {
        let user = MaskedUser { user_id: "user-1".into(), username: "alice".into() };
        assert_eq!(call(&user, "delete_account", &json!({})).await.unwrap(), None);
        assert_eq!(
            call(&user, "list_accounts", &json!([])).await.unwrap(),
            Some(json!({ "content": [{ "type": "text", "text": "arguments must be an object." }], "isError": true }))
        );
        assert_eq!(
            call(&user, "list_transactions", &json!({ "limit": 0 })).await.unwrap(),
            Some(json!({ "content": [{ "type": "text", "text": "limit must be an integer from 1 to 200." }], "isError": true }))
        );
    }
}
