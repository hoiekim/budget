//! The connector's tools for the history the app keeps besides transactions:
//! the daily balances it charts for each account (its account-balance
//! snapshots) and the trades of investment accounts.

use std::collections::HashMap;

use chrono::{Datelike, Days, NaiveDate};
use serde_json::{json, Map, Value};

use super::tools::{
    account_name, date_range, field, integer_argument, is_true, only_arguments, provider_of, providers, read_only, str_field,
    string_argument, ToolResult, DEFAULT_DAYS, DEFAULT_LIMIT, MAX_DAYS, MAX_LIMIT,
};
use crate::common::date::{get_date_string, local_date};
use crate::js::Json;
use crate::server::database::models::MaskedUser;
use crate::server::database::repositories::accounts::get_accounts;
use crate::server::database::repositories::investment_transactions::{get_investment_transactions, SearchInvestmentTransactionsOptions};
use crate::server::database::repositories::securities::search_securities_by_id;
use crate::server::database::repositories::snapshots::get_balance_snapshots;

/// What `tools/list` lists of these tools.
pub fn definitions() -> Vec<Value> {
    let start_date = json!({ "type": "string", "format": "date", "description": format!("First day, YYYY-MM-DD (default {DEFAULT_DAYS} days before end_date).") });
    let end_date = json!({ "type": "string", "format": "date", "description": format!("Last day, YYYY-MM-DD (default today, UTC). At most {MAX_DAYS} days after start_date.") });
    vec![
        json!({
            "name": "list_investment_transactions",
            "title": "List investment transactions",
            "description": "Trades and other activity in the user's investment accounts in a date range, newest first: \
                buys, sales, dividends, fees, transfers in and out. type and subtype are as the institution reported \
                them; quantity is in shares and price per share. amount is the cash it moved, positive when money \
                left the account's cash (a buy, a fee) and negative when it came in (a sale, a dividend). These are not \
                in list_transactions. next_offset is set while there are more.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "start_date": start_date,
                    "end_date": end_date,
                    "account_id": { "type": "string", "description": "Only this account's, as list_accounts gives it." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": MAX_LIMIT, "description": format!("At most this many (default {DEFAULT_LIMIT}).") },
                    "offset": { "type": "integer", "minimum": 0, "description": "Skip this many: next_offset of the previous page." },
                },
                "additionalProperties": false,
            },
            "annotations": read_only(),
        }),
        json!({
            "name": "list_balance_history",
            "title": "List balance history",
            "description": "Accounts' balances day by day, as the app charts them: for each account, the balances it \
                recorded on the days in the range, oldest first (a day the app recorded none is left out). current is \
                the balance, available what can be spent or drawn, limit a card's or credit line's limit, as \
                list_accounts gives them today. Give account_id for one account; a long range of every account is a \
                long answer.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "start_date": start_date,
                    "end_date": end_date,
                    "account_id": { "type": "string", "description": "Only this account's, as list_accounts gives it." },
                },
                "additionalProperties": false,
            },
            "annotations": read_only(),
        }),
    ]
}

/// `list_investment_transactions`' arguments, checked.
#[derive(Debug, Clone, PartialEq)]
pub struct TradesQuery {
    start: NaiveDate,
    end: NaiveDate,
    account_id: Option<String>,
    limit: u64,
    offset: u64,
}

impl TradesQuery {
    pub fn parse(arguments: &Map<String, Value>, today: NaiveDate) -> Result<TradesQuery, String> {
        only_arguments(arguments, "list_investment_transactions", &["start_date", "end_date", "account_id", "limit", "offset"])?;
        let (start, end) = date_range(arguments, today)?;
        let account_id = string_argument(arguments, "account_id")?.filter(|id| !id.is_empty());
        let limit = integer_argument(arguments, "limit", DEFAULT_LIMIT, 1, MAX_LIMIT)?;
        let offset = integer_argument(arguments, "offset", 0, 0, u64::from(u32::MAX))?;
        Ok(TradesQuery { start, end, account_id, limit, offset })
    }
}

/// `list_balance_history`'s arguments, checked.
#[derive(Debug, Clone, PartialEq)]
pub struct BalancesQuery {
    start: NaiveDate,
    end: NaiveDate,
    account_id: Option<String>,
}

impl BalancesQuery {
    pub fn parse(arguments: &Map<String, Value>, today: NaiveDate) -> Result<BalancesQuery, String> {
        only_arguments(arguments, "list_balance_history", &["start_date", "end_date", "account_id"])?;
        let (start, end) = date_range(arguments, today)?;
        let account_id = string_argument(arguments, "account_id")?.filter(|id| !id.is_empty());
        Ok(BalancesQuery { start, end, account_id })
    }
}

/// Refuses an `account_id` that is not one of the sharing group's accounts,
/// as list_transactions does, rather than answering it with nothing.
fn check_account(accounts: &[Json], account_id: &Option<String>) -> Result<(), String> {
    match account_id {
        Some(id) if !accounts.iter().any(|account| str_field(account, "account_id") == Some(id.as_str())) => {
            Err("account_id is not one of the user's accounts: list_accounts gives them.".into())
        }
        _ => Ok(()),
    }
}

/// The accounts of the user's sharing group by id.
fn by_id(accounts: &[Json]) -> HashMap<String, &Json> {
    accounts.iter().filter_map(|account| Some((str_field(account, "account_id")?.to_string(), account))).collect()
}

pub async fn list_investment_transactions(user: &MaskedUser, query: &TradesQuery) -> ToolResult {
    let options = SearchInvestmentTransactionsOptions {
        account_id: query.account_id.clone(),
        start_date: Some(query.start.to_string()),
        end_date: Some(query.end.to_string()),
        // One more than the page, to tell whether there are more.
        limit: Some(query.limit as i64 + 1),
        offset: Some(query.offset as i64),
    };
    let (accounts, providers) = futures::join!(get_accounts(user), providers(user));
    let (accounts, providers) = (accounts?, providers?);
    if let Err(message) = check_account(&accounts, &query.account_id) {
        return Ok(Err(message));
    }
    let trades = get_investment_transactions(user, &options).await?;
    // Securities are shared by every user: those the trades name, held or not.
    let mut security_ids: Vec<String> = trades.iter().filter_map(|trade| str_field(trade, "security_id").map(str::to_string)).collect();
    security_ids.sort();
    security_ids.dedup();
    let securities = search_securities_by_id(&security_ids).await?;
    let accounts = by_id(&accounts);
    let securities: HashMap<String, &Json> =
        securities.iter().filter_map(|security| Some((str_field(security, "security_id")?.to_string(), security))).collect();
    let more = trades.len() as u64 > query.limit;
    let trades: Vec<Json> = trades
        .iter()
        .take(query.limit as usize)
        .map(|trade| {
            let account = str_field(trade, "account_id").and_then(|id| accounts.get(id)).copied();
            let security = str_field(trade, "security_id").and_then(|id| securities.get(id)).copied();
            json!({
                "investment_transaction_id": field(trade, "investment_transaction_id"),
                "date": str_field(trade, "date").map(|date| date.chars().take(10).collect::<String>()),
                "name": field(trade, "name"),
                "type": field(trade, "type"),
                "subtype": field(trade, "subtype"),
                "amount": field(trade, "amount"),
                "quantity": field(trade, "quantity"),
                "price": field(trade, "price"),
                "iso_currency_code": field(trade, "iso_currency_code"),
                "security_id": field(trade, "security_id"),
                "security_name": security.map(|security| field(security, "name")).unwrap_or(Json::Null),
                "ticker_symbol": security.map(|security| field(security, "ticker_symbol")).unwrap_or(Json::Null),
                "provider": account.map(|account| provider_of(account, &providers)).unwrap_or(Json::Null),
                "account_id": field(trade, "account_id"),
                "account_name": account.map(account_name).unwrap_or(Json::Null),
                "account_hidden": account.is_some_and(|account| is_true(account, "hide")),
            })
        })
        .collect();
    Ok(Ok(json!({
        "start_date": query.start.to_string(),
        "end_date": query.end.to_string(),
        "investment_transactions": trades,
        "next_offset": if more { json!(query.offset + query.limit) } else { Json::Null },
    })))
}

/// The last moment the database can read: padding past it stops there.
const LAST_MOMENT: &str = "9999-12-31T23:59:59.999999Z";

/// The server's local day a snapshot was taken on: a sync dates each one at
/// the moment it ran.
fn snapshot_day(date: &str) -> String {
    get_date_string(local_date(date))
}

pub async fn list_balance_history(user: &MaskedUser, query: &BalancesQuery) -> ToolResult {
    let (accounts, providers) = futures::join!(get_accounts(user), providers(user));
    let (accounts, providers) = (accounts?, providers?);
    if let Err(message) = check_account(&accounts, &query.account_id) {
        return Ok(Err(message));
    }
    // A day either side, so a snapshot taken on a local day at either end is
    // read whatever the server's time zone; each is then kept or not by its
    // own local day.
    // The database reads four-digit years only, so the padding stops at the
    // years `date_range` allows.
    let around = |date: NaiveDate, days: Days, later: bool| {
        let padded = if later { date.checked_add_days(days) } else { date.checked_sub_days(days) };
        match padded.filter(|padded| padded.year() <= 9999) {
            Some(padded) => padded.to_string(),
            None if later => LAST_MOMENT.to_string(),
            None => date.to_string(),
        }
    };
    let rows = get_balance_snapshots(
        user,
        &around(query.start, Days::new(1), false),
        &around(query.end, Days::new(2), true),
        query.account_id.as_deref(),
    )
    .await?;
    let (start, end) = (query.start.to_string(), query.end.to_string());
    // Each account's balance on each day: the latest the app recorded that day.
    let mut days: HashMap<String, std::collections::BTreeMap<String, &Json>> = HashMap::new();
    for row in &rows {
        let (Some(account_id), Some(date)) = (str_field(row, "account_id"), str_field(row, "snapshot_date")) else { continue };
        let day = snapshot_day(date);
        if day < start || day > end {
            continue;
        }
        days.entry(account_id.to_string()).or_default().insert(day, row);
    }
    let accounts_by_id = by_id(&accounts);
    // In the order list_accounts gives them, then any other account's.
    let mut order: Vec<String> = accounts.iter().filter_map(|account| str_field(account, "account_id").map(str::to_string)).collect();
    let mut others: Vec<String> = days.keys().filter(|id| !accounts_by_id.contains_key(*id)).cloned().collect();
    others.sort();
    order.extend(others);
    let history: Vec<Json> = order
        .iter()
        .filter_map(|account_id| {
            let balances = days.get(account_id)?;
            let account = accounts_by_id.get(account_id).copied();
            Some(json!({
                "account_id": account_id,
                "account_name": account.map(account_name).unwrap_or(Json::Null),
                "provider": account.map(|account| provider_of(account, &providers)).unwrap_or(Json::Null),
                "account_hidden": account.is_some_and(|account| is_true(account, "hide")),
                "balances": balances.iter().map(|(day, row)| json!({
                    "date": day,
                    "current": field(row, "balances_current"),
                    "available": field(row, "balances_available"),
                    "limit": field(row, "balances_limit"),
                    "iso_currency_code": field(row, "balances_iso_currency_code"),
                })).collect::<Vec<Json>>(),
            }))
        })
        .collect();
    Ok(Ok(json!({ "start_date": start, "end_date": end, "accounts": history })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn history_takes_a_range_and_an_account() {
        let today = NaiveDate::from_ymd_opt(2026, 3, 31).unwrap();
        let query = BalancesQuery::parse(&args(json!({ "account_id": "a", "start_date": "2026-01-01" })), today).unwrap();
        assert_eq!(query, BalancesQuery { start: NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(), end: today, account_id: Some("a".into()) });
        assert_eq!(
            BalancesQuery::parse(&args(json!({ "limit": 5 })), today),
            Err("Unknown argument: limit. list_balance_history takes start_date, end_date and account_id.".into())
        );
        let trades = TradesQuery::parse(&args(json!({ "account_id": "" })), today).unwrap();
        assert_eq!(trades.account_id, None);
        assert_eq!(trades.limit, DEFAULT_LIMIT);
    }

    #[test]
    fn a_snapshot_is_of_its_local_day() {
        assert_eq!(snapshot_day("2026-01-02"), "2026-01-02");
        assert_eq!(snapshot_day("2026-01-02T00:00:00"), "2026-01-02");
    }
}
