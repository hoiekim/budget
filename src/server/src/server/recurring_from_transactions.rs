//! Making a recurring by hand from transactions the user picks, as the
//! app's "mark as recurring" does (`POST /recurrings`) and the connector's
//! `create_recurring` tool does.

use serde_json::json;

use crate::filters;
use crate::js::{math_round, truthy, truthy_opt, Json, JsDate};
use crate::server::compute_tools::detect_recurrings::normalize_merchant_name;
use crate::server::database::database::SearchFilters;
use crate::server::database::models::common::{TRANSACTION_ID, USER_ID};
use crate::server::database::models::{transaction, MaskedUser};
use crate::server::database::repositories::recurrings::{create_recurring, CreateRecurringInput, RecurringResult};

/// The cadence a median interval (in days) reads as, for a recurring made by
/// hand: the first whose bound it does not exceed.
const CADENCE_BY_DAYS: [(f64, &str); 6] = [
    (10.0, "weekly"),
    (21.0, "biweekly"),
    (45.0, "monthly"),
    (120.0, "quarterly"),
    (270.0, "semiannual"),
    (f64::INFINITY, "annual"),
];

/// `t.merchant_name || t.name`, or `None` when both are empty.
fn name_of(transaction: &Json) -> Option<&str> {
    ["merchant_name", "name"]
        .into_iter()
        .filter_map(|key| transaction.get(key))
        .find(|value| truthy(value))
        .and_then(Json::as_str)
}

fn days_between_local(a: &str, b: &str) -> f64 {
    let midnight = |date: &str| JsDate::parse(&format!("{date}T00:00:00")).get_time();
    math_round((midnight(b) - midnight(a)) / 86_400_000.0)
}

/// Makes a recurring of `transaction_ids`, the user's own settled ones, as
/// the app's "mark as recurring" does (or un-dismisses the merchant's): they
/// must share a merchant and a direction; its cadence is the median interval
/// between them, and its name `custom_name` or else their most common name.
pub async fn create_from_transactions(
    user: &MaskedUser,
    transaction_ids: Vec<String>,
    custom_name: Option<String>,
) -> anyhow::Result<RecurringResult> {
    let rows = transaction::TABLE
        .query(
            filters! { USER_ID => user.user_id.as_str() },
            SearchFilters {
                in_filters: vec![(TRANSACTION_ID.to_string(), transaction_ids.iter().map(|id| json!(id)).collect())],
                ..Default::default()
            },
            None,
        )
        .await?;
    let txns: Vec<Json> = rows
        .iter()
        .map(transaction::to_json)
        .filter(|t| {
            !truthy_opt(t.get("is_deleted"))
                && !truthy_opt(t.get("pending"))
                && !matches!(t.get("amount"), Some(Json::Number(n)) if n.as_f64() == Some(0.0))
        })
        .collect();
    if txns.len() != transaction_ids.len() {
        return Ok(RecurringResult::Failed {
            error: "One or more transactions no longer exist (deleted or never belonged to this user).".to_string(),
        });
    }

    let keys: Vec<String> = txns.iter().map(|t| normalize_merchant_name(name_of(t).unwrap_or(""))).collect();
    let directions: Vec<bool> =
        txns.iter().map(|t| t.get("amount").and_then(Json::as_f64).is_some_and(|amount| amount < 0.0)).collect();
    let merchant_key = keys[0].clone();
    let is_income = directions[0];
    if merchant_key.is_empty() || !keys.iter().all(|k| *k == merchant_key) || !directions.iter().all(|d| *d == is_income) {
        return Ok(RecurringResult::Failed {
            error: "Those transactions don't form a single recurring group (same merchant and direction).".to_string(),
        });
    }

    let mut dates: Vec<String> = txns
        .iter()
        .map(|t| t.get("date").and_then(Json::as_str).unwrap_or("").chars().take(10).collect())
        .collect();
    dates.sort();
    let mut intervals: Vec<f64> = dates.windows(2).map(|pair| days_between_local(&pair[0], &pair[1])).collect();
    // A single transaction has no interval to measure, so default to monthly.
    // The detection job's auto-attach (`select_confirmed_attachments`) doesn't
    // trust it: until a recurring has two members it takes a charge one
    // period of any cadence later, and from then on it measures the cadence
    // from the members.
    let mut cadence = "monthly";
    if !intervals.is_empty() {
        intervals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let median_interval = intervals[intervals.len() / 2];
        // Only a NaN interval finds no bound; stored dates always parse, so
        // this fails, as reading `.cadence` of nothing does, only on a bad row.
        match CADENCE_BY_DAYS.iter().find(|(max_days, _)| median_interval <= *max_days) {
            Some((_, found)) => cadence = found,
            None => anyhow::bail!("undefined is not an object (evaluating 'CADENCE_BY_DAYS.find(...).cadence')"),
        }
    }

    let merchant_name = match &custom_name {
        Some(name) => name.clone(),
        None => {
            let mut counts: Vec<(&str, usize)> = Vec::new();
            let mut best = 0;
            let mut chosen = "";
            for t in &txns {
                let n = name_of(t).unwrap_or("");
                let count = match counts.iter_mut().find(|(name, _)| *name == n) {
                    Some((_, count)) => {
                        *count += 1;
                        *count
                    }
                    None => {
                        counts.push((n, 1));
                        1
                    }
                };
                if count > best {
                    best = count;
                    chosen = n;
                }
            }
            chosen.to_string()
        }
    };

    create_recurring(
        user,
        CreateRecurringInput {
            transaction_ids,
            merchant_key,
            merchant_name,
            name_is_custom: custom_name.is_some(),
            cadence: cadence.to_string(),
            is_income,
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_name_is_the_merchant_name_or_else_the_description() {
        assert_eq!(name_of(&json!({ "merchant_name": "Netflix", "name": "NETFLIX.COM" })), Some("Netflix"));
        assert_eq!(name_of(&json!({ "merchant_name": "", "name": "NETFLIX.COM" })), Some("NETFLIX.COM"));
        assert_eq!(name_of(&json!({ "merchant_name": null, "name": null })), None);
    }
}
