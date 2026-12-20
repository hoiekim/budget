//! The connector's tools. Most of them read; the ones in [`WRITE_TOOLS`]
//! change something, and only a connection that may write lists or runs
//! them. Each goes through the repositories the web app's routes use, so it
//! sees and changes what the user can in the app: their own data and that of
//! the people sharing data with them.

use std::collections::HashMap;

use chrono::{Datelike, Duration, NaiveDate, Utc};
use serde_json::{json, Map, Value};

use super::budget_edits::{self, ItemChange, ItemCreation};
use super::budget_summary::{self, SummaryQuery};
use super::portfolio::{self, MonthlyBalancesQuery, HoldingsQuery, PerformanceQuery};
use super::history::{self, BalancesQuery, TradesQuery};
use super::recurrings::{self, RecurringAddition, RecurringChange, RecurringCreation, RecurringRemoval, RecurringSplits, RecurringsQuery};
use super::splits::{self, SplitChange, SplitCreation, SplitsReplacement};
use super::transfers::{self, TransferConfirmation, TransfersQuery};
use crate::js::Json;
use crate::server::database::models::MaskedUser;
use crate::server::database::repositories::accounts::get_accounts;
use crate::server::database::repositories::budgets::{get_categories, get_sections, search_budgets};
use crate::server::database::repositories::holdings::get_holdings;
use crate::server::database::repositories::institutions::search_institutions_by_id;
use crate::server::database::repositories::items::{search_items, SearchItemsOptions};
use crate::server::database::repositories::securities::get_securities_for_user;
use crate::server::database::repositories::split_transactions::search_split_transactions_by_transaction_ids;
use crate::server::database::repositories::transactions::page_transactions_by_account_id;
use crate::server::database::repositories::transfers::confirmed_transfer_transaction_ids;
use crate::server::transaction_label::update_transaction as apply_transaction_update;
use crate::server::logger;
use crate::server::realtime::spawn_emit_to_sharing_group;

pub(super) const DEFAULT_DAYS: i64 = 30;
/// The longest range `list_transactions` reads at once, in days.
pub(super) const MAX_DAYS: i64 = 366;
pub(super) const DEFAULT_LIMIT: u64 = 50;
pub(super) const MAX_LIMIT: u64 = 200;
const MAX_QUERY_CHARS: usize = 200;
/// The years a date argument, and the range it leads to, may fall in.
const YEARS: std::ops::RangeInclusive<i32> = 1900..=9999;
/// The longest memo `update_transaction` sets.
const MAX_MEMO_CHARS: usize = 1000;

/// The tools that change something.
pub const WRITE_TOOLS: [&str; 16] = [
    "update_transaction",
    "create_split",
    "update_split",
    "delete_split",
    "replace_splits",
    "confirm_transfer",
    "reject_transfer",
    "create_recurring",
    "confirm_recurring",
    "update_recurring",
    "set_recurring_splits",
    "add_to_recurring",
    "remove_from_recurring",
    "dismiss_recurring",
    "create_budget_item",
    "update_budget_item",
];

pub(super) fn read_only() -> Value {
    json!({ "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false })
}

/// A tool that overwrites what it changes, the same way each time it is called with the same arguments.
pub(super) fn overwrites() -> Value {
    json!({ "readOnlyHint": false, "destructiveHint": true, "idempotentHint": true, "openWorldHint": false })
}

/// What `tools/list` answers.
pub fn definitions() -> Value {
    let mut definitions = json!([
        {
            "name": "list_accounts",
            "title": "List accounts",
            "description": "The user's bank, card, loan and investment accounts with their institution, type, balances and \
                provider (plaid, simple_fin or manual: the connection the account syncs through). Hidden accounts are \
                ones the user hid in the app, which leaves them out of its budgets; archived ones are closed.",
            "inputSchema": { "type": "object", "properties": {} },
            "annotations": read_only(),
        },
        {
            "name": "list_transactions",
            "title": "List transactions",
            "description": "Bank and card transactions in a date range, newest first, from every account including \
                hidden ones (account_hidden). amount keeps the sign of the account's feed, named by provider: for plaid \
                and manual, positive is money leaving the account (spending) and negative money coming in; for \
                simple_fin it is the other way round. category is the category the user confirmed; suggested_category one the app suggested \
                and the user has not confirmed. A transaction split in the app lists its splits: each carries its own \
                amount and category, and the transaction's own category covers the rest. A confirmed transfer between \
                the user's accounts is marked is_transfer. budget is the budget the transaction counts toward: for a \
                confirmed category, the budget that category is in; otherwise its own, or else its account's. The \
                app's budgets leave out transfers and hidden accounts; a transaction with no confirmed category counts \
                toward its budget as unsorted, not toward any category. next_offset is set while there are more. \
                Investment trades are not included.",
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
                children's instead of its own amount. roll_over carries what is left of a month into the next, counting \
                from roll_over_start_date (null: nothing rolls over yet).",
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
        {
            "name": "update_transaction",
            "title": "Update a transaction",
            "description": "Changes a transaction's category, budget or memo, as the user can in the app. Make only \
                changes the user asked for. Fields left out stay as they are. category_id is a category's id from \
                list_budgets: setting it confirms that category for the transaction; null clears it, and the app then stops \
                suggesting a category for the transaction. budget_id is a budget's id from list_budgets: it decides \
                the budget of a transaction with no confirmed category (a confirmed category counts toward its own \
                budget); null clears it, so the transaction counts toward its account's budget. memo is the user's \
                note; null or an empty string clears it. A split transaction's splits keep their own categories. \
                It answers with what it set.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "transaction_id": { "type": "string", "description": "The transaction, as list_transactions gives it." },
                    "category_id": { "type": ["string", "null"], "description": "A category's id from list_budgets, or null to clear it." },
                    "budget_id": { "type": ["string", "null"], "description": "A budget's id from list_budgets, or null to clear it." },
                    "memo": { "type": ["string", "null"], "maxLength": MAX_MEMO_CHARS, "description": "The note, or null to clear it." },
                },
                "required": ["transaction_id"],
                "additionalProperties": false,
            },
            "annotations": overwrites(),
        },
    ]);
    if let Value::Array(list) = &mut definitions {
        list.extend(history::definitions());
        list.extend(transfers::definitions());
        list.extend(recurrings::definitions());
        list.extend(splits::definitions());
        list.extend(budget_edits::definitions());
        list.extend(budget_summary::definitions());
        list.extend(portfolio::definitions());
        // The reads first, then the writes, each as ORDER lists them.
        let place = |tool: &Value| ORDER.iter().position(|name| tool["name"] == *name).unwrap_or(ORDER.len());
        list.sort_by_key(place);
    }
    definitions
}

/// The order `tools/list` lists the tools in.
const ORDER: [&str; 28] = [
    "list_accounts",
    "list_transactions",
    "list_budgets",
    "get_budget_summary",
    "list_holdings",
    "list_investment_transactions",
    "list_balance_history",
    "get_monthly_balances",
    "get_holdings_value",
    "get_investment_performance",
    "list_transfers",
    "list_recurrings",
    "update_transaction",
    "create_split",
    "update_split",
    "delete_split",
    "replace_splits",
    "confirm_transfer",
    "reject_transfer",
    "create_recurring",
    "confirm_recurring",
    "update_recurring",
    "set_recurring_splits",
    "add_to_recurring",
    "remove_from_recurring",
    "dismiss_recurring",
    "create_budget_item",
    "update_budget_item",
];

/// A tool's answer: the value as JSON text, and as structured content.
pub(super) fn success(value: Value) -> Value {
    let text = serde_json::to_string_pretty(&value).unwrap_or_default();
    json!({ "content": [{ "type": "text", "text": text }], "structuredContent": value, "isError": false })
}

/// A tool's refusal, which the model reads and can correct.
pub fn failure(message: &str) -> Value {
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
        "get_budget_summary" => match SummaryQuery::parse(arguments, &budget_summary::local_today()) {
            Ok(query) => budget_summary::get_budget_summary(user, &query).await,
            Err(message) => Ok(Err(message)),
        },
        "list_holdings" => list_holdings(user).await,
        "get_monthly_balances" => match MonthlyBalancesQuery::parse(arguments, &portfolio::this_month()) {
            Ok(query) => portfolio::get_monthly_balances(user, query).await,
            Err(message) => Ok(Err(message)),
        },
        "get_holdings_value" => match HoldingsQuery::parse(arguments, &portfolio::this_month()) {
            Ok(query) => portfolio::get_holdings_value(user, query).await,
            Err(message) => Ok(Err(message)),
        },
        "get_investment_performance" => match PerformanceQuery::parse(arguments, &portfolio::this_month()) {
            Ok(query) => portfolio::get_investment_performance(user, query).await,
            Err(message) => Ok(Err(message)),
        },
        "update_transaction" => match TransactionChange::parse(arguments) {
            Ok(change) => update_transaction(user, &change).await,
            Err(message) => Ok(Err(message)),
        },
        "list_investment_transactions" => match TradesQuery::parse(arguments, today()) {
            Ok(query) => history::list_investment_transactions(user, &query).await,
            Err(message) => Ok(Err(message)),
        },
        "list_balance_history" => match BalancesQuery::parse(arguments, today()) {
            Ok(query) => history::list_balance_history(user, &query).await,
            Err(message) => Ok(Err(message)),
        },
        "list_transfers" => match TransfersQuery::parse(arguments, today()) {
            Ok(query) => transfers::list_transfers(user, &query).await,
            Err(message) => Ok(Err(message)),
        },
        "list_recurrings" => match RecurringsQuery::parse(arguments) {
            Ok(query) => recurrings::list_recurrings(user, &query).await,
            Err(message) => Ok(Err(message)),
        },
        "create_split" => match SplitCreation::parse(arguments) {
            Ok(creation) => splits::create_split(user, &creation).await,
            Err(message) => Ok(Err(message)),
        },
        "update_split" => match SplitChange::parse(arguments) {
            Ok(change) => splits::update_split(user, &change).await,
            Err(message) => Ok(Err(message)),
        },
        "delete_split" => match splits::parse_deletion(arguments) {
            Ok(split_transaction_id) => splits::delete_split(user, &split_transaction_id).await,
            Err(message) => Ok(Err(message)),
        },
        "replace_splits" => match SplitsReplacement::parse(arguments) {
            Ok(replacement) => splits::replace_splits(user, &replacement).await,
            Err(message) => Ok(Err(message)),
        },
        "confirm_transfer" => match TransferConfirmation::parse(arguments) {
            Ok(confirmation) => transfers::confirm_transfer(user, &confirmation).await,
            Err(message) => Ok(Err(message)),
        },
        "reject_transfer" => match transfers::parse_rejection(arguments) {
            Ok(pair_id) => transfers::reject_transfer(user, &pair_id).await,
            Err(message) => Ok(Err(message)),
        },
        "create_recurring" => match RecurringCreation::parse(arguments) {
            Ok(creation) => recurrings::create_recurring(user, &creation).await,
            Err(message) => Ok(Err(message)),
        },
        "confirm_recurring" => match recurrings::parse_recurring_id(arguments, "confirm_recurring") {
            Ok(recurring_id) => recurrings::confirm(user, &recurring_id).await,
            Err(message) => Ok(Err(message)),
        },
        "update_recurring" => match RecurringChange::parse(arguments) {
            Ok(change) => recurrings::update_recurring(user, &change).await,
            Err(message) => Ok(Err(message)),
        },
        "set_recurring_splits" => match RecurringSplits::parse(arguments) {
            Ok(change) => recurrings::set_splits(user, &change).await,
            Err(message) => Ok(Err(message)),
        },
        "add_to_recurring" => match RecurringAddition::parse(arguments) {
            Ok(addition) => recurrings::add(user, &addition).await,
            Err(message) => Ok(Err(message)),
        },
        "remove_from_recurring" => match RecurringRemoval::parse(arguments) {
            Ok(removal) => recurrings::remove(user, &removal).await,
            Err(message) => Ok(Err(message)),
        },
        "dismiss_recurring" => match recurrings::parse_recurring_id(arguments, "dismiss_recurring") {
            Ok(recurring_id) => recurrings::dismiss(user, &recurring_id).await,
            Err(message) => Ok(Err(message)),
        },
        "create_budget_item" => match ItemCreation::parse(arguments) {
            Ok(creation) => budget_edits::create_item(user, &creation).await,
            Err(message) => Ok(Err(message)),
        },
        "update_budget_item" => match ItemChange::parse(arguments) {
            Ok(change) => budget_edits::update_item(user, &change).await,
            Err(message) => Ok(Err(message)),
        },
        _ => return Ok(None),
    };
    Ok(Some(match result? {
        Ok(value) => success(value),
        Err(message) => failure(&message),
    }))
}

pub(super) type ToolResult = anyhow::Result<Result<Value, String>>;

pub(super) fn today() -> NaiveDate {
    Utc::now().date_naive()
}

pub(super) fn string_argument(arguments: &Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match arguments.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(format!("{key} must be a string.")),
    }
}

pub(super) fn integer_argument(arguments: &Map<String, Value>, key: &str, default: u64, min: u64, max: u64) -> Result<u64, String> {
    match arguments.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(value) => value
            .as_u64()
            .filter(|n| (min..=max).contains(n))
            .ok_or_else(|| format!("{key} must be an integer from {min} to {max}.")),
    }
}

pub(super) fn date_argument(arguments: &Map<String, Value>, key: &str) -> Result<Option<NaiveDate>, String> {
    let invalid = || format!("{key} must be a date as YYYY-MM-DD.");
    let Some(text) = string_argument(arguments, key)? else { return Ok(None) };
    // `%Y` reads more than four digits and `%m` one: only the exact form is a date here.
    let well_formed = text.len() == 10 && text.bytes().enumerate().all(|(i, b)| if i == 4 || i == 7 { b == b'-' } else { b.is_ascii_digit() });
    if !well_formed {
        return Err(invalid());
    }
    NaiveDate::parse_from_str(&text, "%Y-%m-%d").map(Some).map_err(|_| invalid())
}

/// `start_date` and `end_date`, checked: by default the 30 days up to
/// today, and at most a leap year long.
pub(super) fn date_range(arguments: &Map<String, Value>, today: NaiveDate) -> Result<(NaiveDate, NaiveDate), String> {
    let end = date_argument(arguments, "end_date")?.unwrap_or(today);
    let start = date_argument(arguments, "start_date")?.unwrap_or(end - Duration::days(DEFAULT_DAYS));
    if !YEARS.contains(&start.year()) || !YEARS.contains(&end.year()) {
        return Err(format!("The range must fall within the years {} to {}.", YEARS.start(), YEARS.end()));
    }
    if start > end {
        return Err("start_date must not be after end_date.".into());
    }
    if (end - start).num_days() > MAX_DAYS {
        return Err(format!("The range can be at most {MAX_DAYS} days: ask for a year at a time."));
    }
    Ok((start, end))
}

/// Refuses an argument the tool does not take, naming the ones it does.
pub(super) fn only_arguments(arguments: &Map<String, Value>, tool: &str, known: &[&str]) -> Result<(), String> {
    let Some(unknown) = arguments.keys().find(|key| !known.contains(&key.as_str())) else { return Ok(()) };
    let names = match known {
        [] => "no arguments".to_string(),
        [only] => only.to_string(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    };
    Err(format!("Unknown argument: {unknown}. {tool} takes {names}."))
}

/// An id argument the tool needs: a non-empty string.
pub(super) fn required_id(arguments: &Map<String, Value>, key: &str) -> Result<String, String> {
    string_argument(arguments, key)?.filter(|id| !id.is_empty()).ok_or_else(|| format!("{key} is required."))
}

/// An argument that may be a string or null: `None` when it is left out,
/// `Some(None)` when it is null or empty, which clears what it names.
pub(super) fn clearable_argument(arguments: &Map<String, Value>, key: &str) -> Result<Option<Option<String>>, String> {
    match arguments.get(key) {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(Value::String(value)) if value.is_empty() => Ok(Some(None)),
        Some(Value::String(value)) => Ok(Some(Some(value.clone()))),
        Some(_) => Err(format!("{key} must be a string or null.")),
    }
}

/// `update_transaction`'s arguments, checked.
#[derive(Debug, Clone, PartialEq)]
struct TransactionChange {
    transaction_id: String,
    category_id: Option<Option<String>>,
    budget_id: Option<Option<String>>,
    memo: Option<Option<String>>,
}

impl TransactionChange {
    const ARGUMENTS: [&'static str; 4] = ["transaction_id", "category_id", "budget_id", "memo"];

    fn parse(arguments: &Map<String, Value>) -> Result<TransactionChange, String> {
        only_arguments(arguments, "update_transaction", &Self::ARGUMENTS)?;
        let transaction_id = required_id(arguments, "transaction_id")?;
        let change = TransactionChange {
            transaction_id,
            category_id: clearable_argument(arguments, "category_id")?,
            budget_id: clearable_argument(arguments, "budget_id")?,
            memo: clearable_argument(arguments, "memo")?,
        };
        if change.category_id.is_none() && change.budget_id.is_none() && change.memo.is_none() {
            return Err("Nothing to change: give category_id, budget_id or memo.".into());
        }
        if change.memo.as_ref().and_then(Option::as_ref).is_some_and(|memo| memo.chars().count() > MAX_MEMO_CHARS) {
            return Err(format!("memo can be at most {MAX_MEMO_CHARS} characters."));
        }
        Ok(change)
    }

    /// The label fields it sets, as `POST /transaction` takes them.
    fn label(&self) -> Map<String, Value> {
        let mut label = Map::new();
        for (key, value) in [("category_id", &self.category_id), ("budget_id", &self.budget_id), ("memo", &self.memo)] {
            if let Some(value) = value {
                label.insert(key.into(), value.clone().map(Value::String).unwrap_or(Value::Null));
            }
        }
        label
    }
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
        let (start, end) = date_range(arguments, today)?;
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

pub(super) fn str_field<'a>(value: &'a Json, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Json::as_str)
}

/// The name an account shows under in the app: the user's own, when they gave one.
pub(super) fn account_name(account: &Json) -> Json {
    match str_field(account, "custom_name").filter(|name| !name.trim().is_empty()) {
        Some(name) => json!(name),
        None => account.get("name").cloned().unwrap_or(Json::Null),
    }
}

/// The value of `key`, or `null` when it is absent.
pub(super) fn field(value: &Json, key: &str) -> Json {
    value.get(key).cloned().unwrap_or(Json::Null)
}

pub(super) fn is_true(value: &Json, key: &str) -> bool {
    value.get(key).and_then(Json::as_bool).unwrap_or(false)
}

/// Each account's provider (`plaid`, `simple_fin` or `manual`), from its
/// connection: it decides the sign of the account's amounts.
pub(super) async fn providers(user: &MaskedUser) -> anyhow::Result<HashMap<String, Json>> {
    Ok(search_items(user, SearchItemsOptions::default())
        .await?
        .iter()
        .filter_map(|item| Some((str_field(item, "item_id")?.to_string(), field(item, "provider"))))
        .collect())
}

pub(super) fn provider_of(account: &Json, providers: &HashMap<String, Json>) -> Json {
    str_field(account, "item_id").and_then(|id| providers.get(id)).cloned().unwrap_or(Json::Null)
}

async fn list_accounts(user: &MaskedUser) -> ToolResult {
    let (accounts, providers) = futures::join!(get_accounts(user), providers(user));
    let (accounts, providers) = (accounts?, providers?);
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
                "institution": str_field(account, "institution_id").and_then(|id| institutions.get(id)).cloned().unwrap_or(Json::Null),
                "provider": provider_of(account, &providers),
                "type": field(account, "type"),
                "subtype": field(account, "subtype"),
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

/// A label's category, as the app counts it: `(confirmed, suggested)`.
/// Only a category the user confirmed (confidence 1) counts in budgets; one
/// the app suggested (confidence between 0 and 1) waits for the user.
pub(super) fn label_categories(label: &Json) -> (Option<&str>, Option<&str>) {
    let Some(category_id) = str_field(label, "category_id").filter(|id| !id.is_empty()) else { return (None, None) };
    match label.get("category_confidence").and_then(Json::as_f64) {
        Some(1.0) => (Some(category_id), None),
        Some(confidence) if confidence > 0.0 && confidence < 1.0 => (None, Some(category_id)),
        _ => (None, None),
    }
}

async fn list_transactions(user: &MaskedUser, query: &TransactionsQuery) -> ToolResult {
    let (accounts, providers) = futures::join!(get_accounts(user), providers(user));
    let (accounts, providers) = (accounts?, providers?);
    let accounts_by_id: HashMap<String, &Json> =
        accounts.iter().filter_map(|account| Some((str_field(account, "account_id")?.to_string(), account))).collect();
    let account_ids: Vec<String> = match &query.account_id {
        Some(id) if accounts_by_id.contains_key(id) => vec![id.clone()],
        Some(_) => return Ok(Err("account_id is not one of the user's accounts: list_accounts gives them.".into())),
        None => accounts_by_id.keys().cloned().collect(),
    };
    let (start, end) = (query.start.to_string(), query.end.to_string());
    let (limit, offset) = (query.limit as usize, query.offset as usize);
    // One row past the page says whether there is another. A text search
    // filters here, so it reads the range whole; the range is at most a year.
    let mut page = match &query.text {
        None => page_transactions_by_account_id(user, &account_ids, &start, &end, Some(limit as i64 + 1), offset as i64).await?,
        Some(text) => page_transactions_by_account_id(user, &account_ids, &start, &end, None, 0)
            .await?
            .into_iter()
            .filter(|transaction| matches_text(transaction, text))
            .skip(offset)
            .take(limit + 1)
            .collect(),
    };
    let more = page.len() > limit;
    page.truncate(limit);
    let page_ids: Vec<String> = page.iter().filter_map(|t| str_field(t, "transaction_id").map(str::to_string)).collect();

    let (splits, transfers, categories, sections, budgets) = futures::join!(
        search_split_transactions_by_transaction_ids(user, &page_ids),
        confirmed_transfer_transaction_ids(user, &page_ids),
        get_categories(user, None),
        get_sections(user, None),
        search_budgets(user, None),
    );
    let (splits, transfers, categories, sections, budgets) = (splits?, transfers?, categories?, sections?, budgets?);
    let names = |rows: &[Json], key: &str| -> HashMap<String, Json> {
        rows.iter().filter_map(|row| Some((str_field(row, key)?.to_string(), field(row, "name")))).collect()
    };
    let (category_names, budget_names) = (names(&categories, "category_id"), names(&budgets, "budget_id"));
    let name_of = |names: &HashMap<String, Json>, id: Option<&str>| id.and_then(|id| names.get(id)).cloned().unwrap_or(Json::Null);
    let parents = |rows: &[Json], key: &str, parent_key: &str| -> HashMap<String, String> {
        rows.iter().filter_map(|row| Some((str_field(row, key)?.to_string(), str_field(row, parent_key)?.to_string()))).collect()
    };
    let (category_sections, section_budgets) = (parents(&categories, "category_id", "section_id"), parents(&sections, "section_id", "budget_id"));
    // The budget a transaction counts toward, as the app has it: a confirmed
    // one's category's (none when that category is gone); any other's own,
    // or else its account's.
    let label_fields = |label: &Json, account: Option<&Json>| {
        let (confirmed, suggested) = label_categories(label);
        let budget = match confirmed {
            Some(category) => category_sections.get(category).and_then(|section| section_budgets.get(section)).map(String::as_str),
            None => {
                let account_budget = account.and_then(|account| account.get("label")).and_then(|label| str_field(label, "budget_id"));
                str_field(label, "budget_id").filter(|id| !id.is_empty()).or(account_budget.filter(|id| !id.is_empty()))
            }
        };
        (name_of(&category_names, confirmed), name_of(&category_names, suggested), name_of(&budget_names, budget))
    };
    let account_of = |item: &Json| str_field(item, "account_id").and_then(|id| accounts_by_id.get(id)).copied();
    let mut splits_by_transaction: HashMap<String, Vec<Json>> = HashMap::new();
    for split in &splits {
        let label = field(split, "label");
        let (category, suggested_category, budget) = label_fields(&label, account_of(split));
        splits_by_transaction.entry(str_field(split, "transaction_id").unwrap_or_default().to_string()).or_default().push(json!({
            "split_transaction_id": field(split, "split_transaction_id"),
            "name": field(split, "custom_name"),
            "amount": field(split, "amount"),
            "category": category,
            "suggested_category": suggested_category,
            "budget": budget,
            "memo": field(&label, "memo"),
        }));
    }

    let transactions: Vec<Json> = page
        .iter()
        .map(|transaction| {
            let id = str_field(transaction, "transaction_id").unwrap_or_default();
            let label = field(transaction, "label");
            let account = account_of(transaction);
            let (category, suggested_category, budget) = label_fields(&label, account);
            json!({
                "transaction_id": id,
                "date": field(transaction, "date"),
                "name": field(transaction, "name"),
                "merchant_name": field(transaction, "merchant_name"),
                "amount": field(transaction, "amount"),
                "iso_currency_code": field(transaction, "iso_currency_code"),
                "provider": account.map(|account| provider_of(account, &providers)).unwrap_or(Json::Null),
                "pending": is_true(transaction, "pending"),
                "account_id": field(transaction, "account_id"),
                "account_name": account.map(account_name).unwrap_or(Json::Null),
                "account_hidden": account.is_some_and(|account| is_true(account, "hide")),
                "category": category,
                "suggested_category": suggested_category,
                "budget": budget,
                "memo": field(&label, "memo"),
                "is_transfer": transfers.contains(id),
                "splits": splits_by_transaction.remove(id).unwrap_or_default(),
            })
        })
        .collect();
    Ok(Ok(json!({
        "start_date": start,
        "end_date": end,
        "transactions": transactions,
        "next_offset": if more { json!(offset + limit) } else { Json::Null },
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
                                    "roll_over_start_date": field(category, "roll_over_start_date"),
                                    "capacities": capacities_of(category),
                                })
                            })
                            .collect();
                    json!({
                        "section_id": field(section, "section_id"),
                        "name": field(section, "name"),
                        "roll_over": is_true(section, "roll_over"),
                        "roll_over_start_date": field(section, "roll_over_start_date"),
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
                "roll_over_start_date": field(budget, "roll_over_start_date"),
                "capacities": capacities_of(budget),
                "sections": sections,
            })
        })
        .collect();
    Ok(Ok(json!({ "budgets": budgets })))
}

/// Refuses a category or budget id that is not one list_budgets gives.
/// `None` and `Some(None)` (left out, cleared) pass.
pub(super) async fn check_label_ids(
    user: &MaskedUser,
    category_id: &Option<Option<String>>,
    budget_id: &Option<Option<String>>,
) -> anyhow::Result<Result<(), String>> {
    let given = |id: &Option<Option<String>>| id.clone().flatten().into_iter().collect::<Vec<String>>();
    check_label_id_lists(user, &given(category_id), &given(budget_id)).await
}

/// Refuses any of `category_ids` or `budget_ids` that is not one
/// list_budgets gives, reading the categories and budgets once.
pub(super) async fn check_label_id_lists(
    user: &MaskedUser,
    category_ids: &[String],
    budget_ids: &[String],
) -> anyhow::Result<Result<(), String>> {
    if category_ids.is_empty() && budget_ids.is_empty() {
        return Ok(Ok(()));
    }
    let (categories, budgets) = futures::join!(get_categories(user, None), search_budgets(user, None));
    let (categories, budgets) = (categories?, budgets?);
    let all_in = |rows: &[Json], key: &str, ids: &[String]| {
        ids.iter().all(|id| rows.iter().any(|row| str_field(row, key) == Some(id.as_str())))
    };
    if !all_in(&categories, "category_id", category_ids) {
        return Ok(Err("No category has that id: use a category_id from list_budgets.".into()));
    }
    if !all_in(&budgets, "budget_id", budget_ids) {
        return Ok(Err("No budget has that id: use a budget_id from list_budgets.".into()));
    }
    Ok(Ok(()))
}

/// The names of the user's categories and budgets, by id: what a label's ids
/// read as.
pub(super) struct LabelNames {
    categories: HashMap<String, Json>,
    budgets: HashMap<String, Json>,
}

impl LabelNames {
    pub(super) async fn load(user: &MaskedUser) -> anyhow::Result<LabelNames> {
        let (categories, budgets) = futures::join!(get_categories(user, None), search_budgets(user, None));
        let (categories, budgets) = (categories?, budgets?);
        let names = |rows: &[Json], key: &str| -> HashMap<String, Json> {
            rows.iter().filter_map(|row| Some((str_field(row, key)?.to_string(), field(row, "name")))).collect()
        };
        Ok(LabelNames { categories: names(&categories, "category_id"), budgets: names(&budgets, "budget_id") })
    }

    pub(super) fn category(&self, id: Option<&str>) -> Json {
        id.and_then(|id| self.categories.get(id)).cloned().unwrap_or(Json::Null)
    }

    pub(super) fn budget(&self, id: Option<&str>) -> Json {
        id.and_then(|id| self.budgets.get(id)).cloned().unwrap_or(Json::Null)
    }

    /// Names for none of them.
    #[cfg(test)]
    pub(super) fn empty() -> LabelNames {
        LabelNames { categories: HashMap::new(), budgets: HashMap::new() }
    }
}

async fn update_transaction(user: &MaskedUser, change: &TransactionChange) -> ToolResult {
    // The ids must be ones list_budgets gives: the update refuses others too,
    // but this says which.
    if let Err(message) = check_label_ids(user, &change.category_id, &change.budget_id).await? {
        return Ok(Err(message));
    }
    let label = change.label();
    let mut body = Map::new();
    body.insert("transaction_id".into(), json!(change.transaction_id));
    body.insert("label".into(), Value::Object(label.clone()));
    let result = apply_transaction_update(user, &change.transaction_id, &body).await?;
    match result.map(|result| result.status) {
        Some(200) => {}
        Some(304 | 404) => return Ok(Err("No transaction has that id: use a transaction_id from list_transactions.".into())),
        Some(422) => return Ok(Err("No category or budget has that id: use one from list_budgets.".into())),
        status => anyhow::bail!("The transaction update answered {status:?}."),
    }
    // The app's own write tells the open tabs of the user's sharing group to
    // re-sync from the router, which `/mcp` does not pass through.
    spawn_emit_to_sharing_group(&user.user_id, "transactions", None);
    let fields: Vec<&str> = label.keys().map(String::as_str).collect();
    logger::info(
        "Connector updated a transaction",
        Some(&crate::ctx! { "userId": user.user_id, "transactionId": change.transaction_id, "fields": fields.join(",") }),
    );
    let mut answer = Map::new();
    answer.insert("transaction_id".into(), json!(change.transaction_id));
    answer.extend(label);
    Ok(Ok(Value::Object(answer)))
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
    fn every_tool_reads_but_the_ones_that_write() {
        let definitions = definitions();
        let names: Vec<&str> = definitions.as_array().unwrap().iter().map(|tool| tool["name"].as_str().unwrap()).collect();
        assert_eq!(
            names,
            ORDER
        );
        assert_eq!(WRITE_TOOLS, ORDER[12..]);
        for tool in definitions.as_array().unwrap() {
            let name = tool["name"].as_str().unwrap();
            let writes = WRITE_TOOLS.contains(&name);
            assert_eq!(tool["annotations"]["readOnlyHint"], json!(!writes), "{name}");
            // Only adding is not destructive: it changes nothing that was there.
            let adds = ["create_split", "create_recurring", "add_to_recurring", "create_budget_item"].contains(&name);
            assert_eq!(tool["annotations"]["destructiveHint"], json!(writes && !adds), "{name}");
            assert_eq!(tool["inputSchema"]["type"], "object");
        }
    }

    #[test]
    fn a_transaction_change_sets_only_what_it_names() {
        let change = TransactionChange::parse(&args(json!({ "transaction_id": "t-1", "category_id": "c-1", "memo": null }))).unwrap();
        assert_eq!(
            change,
            TransactionChange { transaction_id: "t-1".into(), category_id: Some(Some("c-1".into())), budget_id: None, memo: Some(None) }
        );
        assert_eq!(Value::Object(change.label()), json!({ "category_id": "c-1", "memo": null }));
        let cleared = TransactionChange::parse(&args(json!({ "transaction_id": "t-1", "budget_id": "", "category_id": null }))).unwrap();
        assert_eq!(Value::Object(cleared.label()), json!({ "category_id": null, "budget_id": null }));
        let memo = TransactionChange::parse(&args(json!({ "transaction_id": "t-1", "memo": "Dinner with Sam" }))).unwrap();
        assert_eq!(Value::Object(memo.label()), json!({ "memo": "Dinner with Sam" }));
    }

    #[test]
    fn a_transaction_change_is_refused_when_it_is_not_one() {
        let refused = |value: Value| TransactionChange::parse(&args(value)).unwrap_err();
        assert_eq!(refused(json!({ "memo": "x" })), "transaction_id is required.");
        assert_eq!(refused(json!({ "transaction_id": "", "memo": "x" })), "transaction_id is required.");
        assert_eq!(refused(json!({ "transaction_id": 7, "memo": "x" })), "transaction_id must be a string.");
        assert_eq!(refused(json!({ "transaction_id": "t-1" })), "Nothing to change: give category_id, budget_id or memo.");
        assert_eq!(refused(json!({ "transaction_id": "t-1", "category_id": 3 })), "category_id must be a string or null.");
        assert_eq!(
            refused(json!({ "transaction_id": "t-1", "amount": 3 })),
            "Unknown argument: amount. update_transaction takes transaction_id, category_id, budget_id and memo."
        );
        assert_eq!(
            refused(json!({ "transaction_id": "t-1", "memo": "é".repeat(MAX_MEMO_CHARS + 1) })),
            format!("memo can be at most {MAX_MEMO_CHARS} characters.")
        );
        assert!(TransactionChange::parse(&args(json!({ "transaction_id": "t-1", "memo": "é".repeat(MAX_MEMO_CHARS) }))).is_ok());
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
    fn only_a_confirmed_category_is_the_category() {
        assert_eq!(label_categories(&json!({ "category_id": "c", "category_confidence": 1 })), (Some("c"), None));
        assert_eq!(label_categories(&json!({ "category_id": "c", "category_confidence": 1.0 })), (Some("c"), None));
        assert_eq!(label_categories(&json!({ "category_id": "c", "category_confidence": 0.42 })), (None, Some("c")));
        for label in [
            json!({ "category_id": "c" }),
            json!({ "category_id": "c", "category_confidence": 0 }),
            json!({ "category_id": "c", "category_confidence": null }),
            json!({ "category_id": "", "category_confidence": 1 }),
            json!({ "category_id": null, "category_confidence": 1 }),
            json!({}),
        ] {
            assert_eq!(label_categories(&label), (None, None), "{label}");
        }
    }

    #[test]
    fn dates_outside_the_years_the_database_takes_are_refused() {
        let today = day("2026-03-31");
        let refused = Err("The range must fall within the years 1900 to 9999.".to_string());
        assert_eq!(TransactionsQuery::parse(&args(json!({ "end_date": "0000-01-10" })), today), refused);
        assert_eq!(TransactionsQuery::parse(&args(json!({ "end_date": "1900-01-10" })), today), refused);
        assert_eq!(TransactionsQuery::parse(&args(json!({ "start_date": "1899-12-31", "end_date": "1900-01-10" })), today), refused);
        assert!(TransactionsQuery::parse(&args(json!({ "start_date": "1900-01-01", "end_date": "1900-01-10" })), today).is_ok());
        assert!(TransactionsQuery::parse(&args(json!({ "start_date": "9999-12-01", "end_date": "9999-12-31" })), today).is_ok());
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
        assert_eq!(
            call(&user, "update_transaction", &json!({ "transaction_id": "t-1" })).await.unwrap(),
            Some(json!({ "content": [{ "type": "text", "text": "Nothing to change: give category_id, budget_id or memo." }], "isError": true }))
        );
    }
}
