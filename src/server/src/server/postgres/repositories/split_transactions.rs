use hoie_database_client::{now, val, KeyRange, Query, Update};
use serde_json::json;

use super::transactions::{date_range, id_context, id_of, utc_today, Deleted};
use crate::filters;
use crate::server::postgres::database::shared_with;
use crate::js::{math_round, num, Json, Obj};
use crate::server::logger;
use crate::server::postgres::client::{pool, with_transaction, Executor};
use crate::server::postgres::database::{
    error_result, live, no_change_result, success_result, Filters, QueryData, SearchFilters,
    UpsertResult,
};
use crate::server::postgres::models::{split_transaction, transaction, MaskedUser, UpdateArgs};

#[derive(Clone, Debug, Default)]
pub struct SearchSplitTransactionsOptions {
    pub transaction_id: Option<String>,
    pub account_id: Option<String>,
    pub start_date: Option<String>,
    pub end_date: Option<String>,
    /// When true, soft-deleted (`is_deleted = TRUE`) rows are INCLUDED in
    /// the response so the client can treat them as tombstones and evict
    /// them from its local cache. Defaults to `false`.
    pub include_deleted: bool,
}

/// A (partial) `JSONSplitTransaction` that names its `split_transaction_id`.
pub type PartialSplitTransaction = Obj;

async fn get_split_transactions_by_transaction(user: &MaskedUser, transaction_id: &str) -> anyhow::Result<Vec<Json>> {
    let models = split_transaction::TABLE
        .query(
            filters! { "user_id" => shared_with(user), "transaction_id" => transaction_id },
            SearchFilters::default(),
            None,
        )
        .await?;
    Ok(models.iter().map(split_transaction::to_json).collect())
}

fn search_filters(user: &MaskedUser, options: &SearchSplitTransactionsOptions) -> Filters {
    let mut filters = filters! { "user_id" => shared_with(user) };
    if let Some(transaction_id) = options.transaction_id.as_deref().filter(|id| !id.is_empty()) {
        filters.extend(filters! { "transaction_id" => transaction_id });
    }
    if let Some(account_id) = options.account_id.as_deref().filter(|id| !id.is_empty()) {
        filters.extend(filters! { "account_id" => account_id });
    }
    filters
}

pub async fn search_split_transactions(user: &MaskedUser, options: &SearchSplitTransactionsOptions) -> anyhow::Result<Vec<Json>> {
    search_split_transactions_on(pool(), user, options).await
}

async fn search_split_transactions_on(
    executor: &dyn Executor,
    user: &MaskedUser,
    options: &SearchSplitTransactionsOptions,
) -> anyhow::Result<Vec<Json>> {
    let models = split_transaction::TABLE
        .query(
            search_filters(user, options),
            SearchFilters {
                date_range: date_range("updated", options.start_date.as_deref(), options.end_date.as_deref()),
                order_by: Some("date DESC".to_string()),
                exclude_deleted: Some(!options.include_deleted),
                ..Default::default()
            },
            Some(executor),
        )
        .await?;
    Ok(models.iter().map(split_transaction::to_json).collect())
}

/// The live splits of any of `transaction_ids`, of the user's sharing group.
pub async fn search_split_transactions_by_transaction_ids(user: &MaskedUser, transaction_ids: &[String]) -> anyhow::Result<Vec<Json>> {
    if transaction_ids.is_empty() {
        return Ok(Vec::new());
    }
    let ids = transaction_ids.iter().map(|id| json!(id)).collect();
    let models = split_transaction::TABLE
        .query(
            filters! { "user_id" => shared_with(user) },
            SearchFilters { in_filters: vec![("transaction_id".to_string(), ids)], ..Default::default() },
            None,
        )
        .await?;
    Ok(models.iter().map(split_transaction::to_json).collect())
}

/// The live split `split_transaction_id` names, of the user's sharing group.
/// The id must be a UUID.
pub async fn get_split_transaction(user: &MaskedUser, split_transaction_id: &str) -> anyhow::Result<Option<Json>> {
    let model = split_transaction::TABLE
        .query_one(filters! { "user_id" => shared_with(user), "split_transaction_id" => split_transaction_id })
        .await?;
    Ok(model.map(|row| split_transaction::to_json(&row)))
}

/// The columns an update of `tx` sets: never its id or its owner.
fn update_row(tx: &PartialSplitTransaction, user_id: &str) -> QueryData {
    let mut row = split_transaction::from_json(tx, user_id);
    row.shift_remove("split_transaction_id");
    row.shift_remove("user_id");
    row
}

/// Never fails: a split that cannot be written is logged and reported with status 500.
pub async fn update_split_transactions(user: &MaskedUser, transactions: &[PartialSplitTransaction]) -> Vec<UpsertResult> {
    let mut results = Vec::new();

    for tx in transactions {
        let id = id_of(tx, "split_transaction_id");
        let row = update_row(tx, &user.user_id);

        // Scope the update to the caller's user_id: without this a caller
        // could patch another user's split transaction by id.
        // Soft-deleted rows keep their primary key but are invisible to every
        // read. Updating one would report a change no user can see; excluding
        // them here keeps "update" and "reachable" in agreement.
        let updated = split_transaction::TABLE
            .update(
                tx.get("split_transaction_id").unwrap_or(&Json::Null),
                &row,
                UpdateArgs { user_id: Some(shared_with(user)), exclude_deleted: Some(true), ..Default::default() },
            )
            .await;
        match updated {
            Ok(Some(_)) => results.push(success_result(&id, Some(1))),
            Ok(None) => results.push(no_change_result(&id)),
            Err(error) => {
                logger::error(
                    "Failed to update split transaction",
                    Some(&id_context("splitTransactionId", tx, "split_transaction_id")),
                    Some(&error),
                );
                results.push(error_result(&id));
            }
        }
    }
    results
}

pub async fn delete_split_transactions(
    user: &MaskedUser,
    split_transaction_ids: &[String],
    client: Option<&dyn Executor>,
) -> anyhow::Result<Deleted> {
    if split_transaction_ids.is_empty() {
        return Ok(Deleted { deleted: 0 });
    }
    let ids: Vec<Json> = split_transaction_ids.iter().map(|id| json!(id)).collect();
    let deleted = split_transaction::TABLE.bulk_soft_delete(&ids, &[("user_id", shared_with(user))], client).await?;
    Ok(Deleted { deleted })
}

/// Soft-deletes the live splits of a transaction. They are looked up on the
/// pool, outside the caller's transaction, and deleted on `client`.
pub async fn delete_split_transactions_by_transaction(
    user: &MaskedUser,
    transaction_id: &str,
    client: Option<&dyn Executor>,
) -> anyhow::Result<Deleted> {
    let txs = get_split_transactions_by_transaction(user, transaction_id).await?;
    if txs.is_empty() {
        return Ok(Deleted { deleted: 0 });
    }
    let ids: Vec<String> = txs
        .iter()
        .map(|tx| tx.get("split_transaction_id").and_then(|id| id.as_str()).unwrap_or_default().to_string())
        .collect();
    delete_split_transactions(user, &ids, client).await
}

/// Re-points a pending transaction's live split rows onto the posted
/// transaction that supersedes it (pending→posted transition).
///
/// Without this, `sync_plaid_transactions` tombstones the pending row's
/// splits in the removal cascade (`delete_transactions` soft-deletes
/// splits by `transaction_id`, and the per-id helper repeats it) while
/// the label and `rejected_categories` migrate: the user's split
/// silently disappears and the parent's full amount reverts to a single
/// category in every rollup. The caller must run this AFTER the posted
/// row is upserted and BEFORE the removal cascade for the pending id:
/// the posted id arrives in the same batch, so it carries no user
/// splits of its own yet, and re-pointing first keeps the cascade from
/// ever seeing these rows under the pending id.
///
/// Guard: if the posted id already carries live splits (the posted row
/// was re-served in a later modified batch after splits were created
/// against it), merging the pending side's splits on top would stack
/// two sets under one parent and double-count in rollups. Skip and
/// warn instead; the pending side's splits stay put and the removal
/// cascade handles them as before.
///
/// Scoped to the caller's `user_id` and to live rows only: a split the
/// user already deleted stays deleted under the pending id. Bumps
/// `updated` so delta/cursor syncs pick the re-pointed rows up.
/// Returns the number of rows re-pointed.
pub async fn repoint_split_transactions_on_pending_posted(
    user: &MaskedUser,
    pending_transaction_id: &str,
    posted_transaction_id: &str,
) -> anyhow::Result<u64> {
    repoint_split_transactions_on(pool(), user, pending_transaction_id, posted_transaction_id).await
}

async fn repoint_split_transactions_on(
    executor: &dyn Executor,
    user: &MaskedUser,
    pending_transaction_id: &str,
    posted_transaction_id: &str,
) -> anyhow::Result<u64> {
    if pending_transaction_id == posted_transaction_id {
        return Ok(0);
    }
    let owner = split_transaction::TABLE.eq("user_id", &json!(user.user_id))?;
    let splits_of = |transaction_id: &str| -> anyhow::Result<Query> {
        let parent = KeyRange::eq([val(
            split_transaction::TABLE.value("transaction_id", &json!(transaction_id))?
        )]);
        Ok(Query::table("split_transactions")
            .index("idx_split_transactions_transaction_id", parent)
            .filter(owner.clone())
            .filter(live()))
    };
    // Non-canonical path: the posted row was re-served in a later batch
    // after live splits were created against it. Merging on top would
    // stack two sets under one parent, so skip and warn instead.
    let posted_live = executor
        .query(
            splits_of(posted_transaction_id)?
                .columns(["split_transaction_id"])
                .limit(1),
        )
        .await?;
    if posted_live.row_count.unwrap_or(0) > 0 {
        logger::warn(
            "Skipping split re-point: posted transaction already has live splits",
            Some(&crate::ctx! { "pending": pending_transaction_id, "posted": posted_transaction_id }),
            None,
        );
        return Ok(0);
    }
    let repoint = Update::rows(splits_of(pending_transaction_id)?)
        .set(
            "transaction_id",
            val(split_transaction::TABLE.value("transaction_id", &json!(posted_transaction_id))?),
        )
        .set("updated", now());
    let result = executor.update(repoint).await?;
    Ok(result.row_count.unwrap_or(0))
}

#[derive(Clone, Debug, Default)]
pub struct CreateSplitTransactionInput {
    pub transaction_id: String,
    pub account_id: String,
}

fn new_split_transaction_row(user_id: &str, input: &CreateSplitTransactionInput, date: &str) -> QueryData {
    let mut tx = Obj::new();
    tx.insert("transaction_id".into(), json!(input.transaction_id));
    tx.insert("account_id".into(), json!(input.account_id));
    tx.insert("amount".into(), json!(0));
    tx.insert("date".into(), json!(date));
    tx.insert("custom_name".into(), json!(""));
    split_transaction::from_json(&tx, user_id)
}

pub async fn create_split_transaction(user: &MaskedUser, input: &CreateSplitTransactionInput) -> anyhow::Result<Json> {
    let row = new_split_transaction_row(&user.user_id, input, &utc_today());

    let Some(result) = split_transaction::TABLE.insert(&row, Some(&["*"]), false).await? else {
        anyhow::bail!("Failed to create split transaction");
    };
    let model = split_transaction::TABLE.validate(result)?;
    Ok(split_transaction::to_json(&model))
}

/// What [`replace_split_transactions`] did.
#[derive(Clone, Debug, PartialEq)]
pub enum ReplacedSplits {
    /// The new splits, as `JSONSplitTransaction`s.
    Replaced(Vec<Json>),
    /// `user` has no live transaction with that id.
    NotFound,
    /// The splits add up to more than the transaction's amount, in cents.
    Exceeds { amount: f64 },
}

/// Replaces the live splits of `user`'s transaction `transaction_id`
/// with `splits`, partial `JSONSplitTransaction`s holding `amount` and
/// `label`. Each amount is a size: the split takes its parent's sign, as
/// the app's split rows do, and its parent's account and date. In one
/// exclusive transaction, so the old splits go only when the new ones are
/// written; a refusal writes nothing. An empty `splits` leaves the
/// transaction whole.
pub async fn replace_split_transactions(
    user: &MaskedUser,
    transaction_id: &str,
    splits: &[PartialSplitTransaction],
) -> anyhow::Result<ReplacedSplits> {
    let (user, transaction_id, splits) = (user.clone(), transaction_id.to_string(), splits.to_vec());
    with_transaction(|client| {
        Box::pin(async move { replace_split_transactions_on(client, &user, &transaction_id, &splits).await })
    })
    .await
}

/// Amounts in whole cents, so a sum of them compares exactly.
fn cents(amount: f64) -> i64 {
    math_round(amount * 100.0) as i64
}

async fn replace_split_transactions_on(
    client: &dyn Executor,
    user: &MaskedUser,
    transaction_id: &str,
    splits: &[PartialSplitTransaction],
) -> anyhow::Result<ReplacedSplits> {
    let parents = transaction::TABLE
        .query(
            filters! { "transaction_id" => transaction_id, "user_id" => user.user_id.as_str() },
            SearchFilters::default(),
            Some(client),
        )
        .await?;
    let Some(parent) = parents.first() else { return Ok(ReplacedSplits::NotFound) };
    let amount = parent.get("amount").and_then(Json::as_f64).unwrap_or(0.0);
    let total: i64 = splits.iter().map(|split| cents(split.get("amount").and_then(Json::as_f64).unwrap_or(0.0).abs())).sum();
    if total > cents(amount.abs()) {
        return Ok(ReplacedSplits::Exceeds { amount });
    }

    let existing = split_transaction::TABLE
        .query(
            filters! { "user_id" => shared_with(user), "transaction_id" => transaction_id },
            SearchFilters::default(),
            Some(client),
        )
        .await?;
    let existing: Vec<String> = existing.iter().map(|split| id_of(split, "split_transaction_id")).collect();
    delete_split_transactions(user, &existing, Some(client)).await?;

    let sign = if amount < 0.0 { -1.0 } else { 1.0 };
    let rows: Vec<QueryData> = splits
        .iter()
        .map(|split| {
            let mut row = split.clone();
            let size = split.get("amount").and_then(Json::as_f64).unwrap_or(0.0).abs();
            row.insert("split_transaction_id".into(), json!(uuid::Uuid::new_v4().to_string()));
            row.insert("transaction_id".into(), json!(transaction_id));
            row.insert("account_id".into(), parent.get("account_id").cloned().unwrap_or(Json::Null));
            row.insert("amount".into(), num(sign * size));
            row.insert("date".into(), parent.get("date").cloned().unwrap_or(Json::Null));
            row.insert("custom_name".into(), json!(""));
            split_transaction::from_json(&row, &user.user_id)
        })
        .collect();
    let written = split_transaction::TABLE.upsert_many(&rows, None, Some(client)).await?;
    let written = written.into_iter().map(|row| split_transaction::TABLE.validate(row)).collect::<anyhow::Result<Vec<_>>>()?;
    Ok(ReplacedSplits::Replaced(written.iter().map(split_transaction::to_json).collect()))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::transactions::testing::{
        is_deleted, new_split, new_transaction, new_user, obj, row_of, share, unique_id, user, uuid_user,
        FakeExecutor,
    };
    use super::*;
    use crate::js::json_stringify;
    use crate::server::postgres::client::test_database;

    fn ids_of(rows: &[Json]) -> Vec<String> {
        rows.iter()
            .map(|row| row["split_transaction_id"].as_str().unwrap().to_string())
            .collect()
    }

    // "replaceSplitTransactions"

    /// The live splits of `transaction_id`, as (owner, amount, category) by amount.
    async fn live_splits(transaction_id: &str) -> Vec<(String, f64, Json)> {
        let rows = split_transaction::TABLE
            .query(filters! { "transaction_id" => transaction_id }, SearchFilters::default(), None)
            .await
            .unwrap();
        let mut splits: Vec<(String, f64, Json)> = rows
            .iter()
            .map(|row| (row["user_id"].as_str().unwrap().to_string(), row["amount"].as_f64().unwrap(), row["label_category_id"].clone()))
            .collect();
        splits.sort_by(|a, b| a.1.total_cmp(&b.1));
        splits
    }

    fn split(amount: f64, category_id: Option<&str>) -> PartialSplitTransaction {
        obj(json!({ "amount": amount, "label": { "budget_id": null, "category_id": category_id, "category_confidence": if category_id.is_some() { 1 } else { 0 } } }))
    }

    #[test]
    fn replacing_splits_writes_them_with_the_transaction_s_sign_account_and_date_and_drops_the_group_s_old_ones() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (me, partner, stranger) = (new_user().await, new_user().await, new_user().await);
            share(&[&me, &partner]).await;
            let category = uuid::Uuid::new_v4().to_string();
            let refund = new_transaction(&me, "acc-9", json!({ "amount": -40, "date": "2026-03-05" })).await;
            let mine = new_split(&me, &refund, json!({ "amount": -10 })).await;
            let partners = new_split(&partner, &refund, json!({ "amount": -5 })).await;
            let strangers = new_split(&stranger, &refund, json!({ "amount": -5 })).await;

            let replaced = replace_split_transactions(&me, &refund, &[split(25.0, Some(&category)), split(15.0, None)]).await.unwrap();
            let ReplacedSplits::Replaced(written) = replaced else { panic!("{replaced:?}") };
            let mut written: Vec<(f64, Json, Json, Json, Json)> = written
                .iter()
                .map(|split| (split["amount"].as_f64().unwrap(), split["account_id"].clone(), split["date"].clone(), split["label"]["category_id"].clone(), split["label"]["category_confidence"].clone()))
                .collect();
            written.sort_by(|a, b| a.0.total_cmp(&b.0));
            assert_eq!(
                written,
                [
                    (-25.0, json!("acc-9"), json!("2026-03-05"), json!(category), json!(1)),
                    (-15.0, json!("acc-9"), json!("2026-03-05"), Json::Null, json!(0)),
                ]
            );
            assert!(is_deleted(&split_transaction::TABLE, &mine).await);
            assert!(is_deleted(&split_transaction::TABLE, &partners).await);
            assert!(!is_deleted(&split_transaction::TABLE, &strangers).await);
            let me_id = me.user_id.clone();
            assert_eq!(
                live_splits(&refund).await,
                [(me_id.clone(), -25.0, json!(category)), (me_id, -15.0, Json::Null), (stranger.user_id.clone(), -5.0, Json::Null)]
            );
        })
    }

    #[test]
    fn replacing_splits_refuses_more_than_the_transaction_and_a_transaction_that_is_not_the_owner_s_writing_nothing() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (me, partner) = (new_user().await, new_user().await);
            share(&[&me, &partner]).await;
            let rent = new_transaction(&me, "acc-9", json!({ "amount": 40 })).await;
            let kept = new_split(&me, &rent, json!({ "amount": 10 })).await;
            assert_eq!(
                replace_split_transactions(&me, &rent, &[split(30.0, None), split(10.01, None)]).await.unwrap(),
                ReplacedSplits::Exceeds { amount: 40.0 }
            );
            // The splits are the transaction's owner's: someone sharing data with them is no owner.
            assert_eq!(replace_split_transactions(&partner, &rent, &[split(1.0, None)]).await.unwrap(), ReplacedSplits::NotFound);
            let gone = new_transaction(&me, "acc-9", json!({ "is_deleted": true })).await;
            assert_eq!(replace_split_transactions(&me, &gone, &[split(1.0, None)]).await.unwrap(), ReplacedSplits::NotFound);
            assert_eq!(replace_split_transactions(&me, &unique_id("tx"), &[]).await.unwrap(), ReplacedSplits::NotFound);
            assert!(!is_deleted(&split_transaction::TABLE, &kept).await);

            // The whole amount can be split, and no splits leave the transaction whole.
            let whole = replace_split_transactions(&me, &rent, &[split(30.0, None), split(10.0, None)]).await.unwrap();
            assert!(matches!(&whole, ReplacedSplits::Replaced(written) if written.len() == 2), "{whole:?}");
            assert_eq!(replace_split_transactions(&me, &rent, &[]).await.unwrap(), ReplacedSplits::Replaced(vec![]));
            assert!(live_splits(&rent).await.is_empty());
        })
    }

    // "searchSplitTransactions"

    #[test]
    fn search_reads_the_group_s_live_splits_newest_first_and_tombstones_when_asked() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (me, partner, stranger) = (new_user().await, new_user().await, new_user().await);
            share(&[&me, &partner]).await;
            let mine = new_split(&me, "tx-1", json!({ "date": "2026-03-01" })).await;
            let theirs = new_split(&partner, "tx-2", json!({ "date": "2026-03-03" })).await;
            let deleted = new_split(
                &me,
                "tx-1",
                json!({ "date": "2026-03-02", "is_deleted": true }),
            )
            .await;
            new_split(&stranger, "tx-3", json!({})).await;

            let found = search_split_transactions(&me, &SearchSplitTransactionsOptions::default())
                .await
                .unwrap();
            assert_eq!(ids_of(&found), [theirs.clone(), mine.clone()]);

            let options = SearchSplitTransactionsOptions {
                include_deleted: true,
                ..Default::default()
            };
            let found = search_split_transactions(&me, &options).await.unwrap();
            assert_eq!(ids_of(&found), [theirs, deleted, mine]);
            assert_eq!(found[1]["is_deleted"], json!(true));
            assert_eq!(found[0]["is_deleted"], json!(false));
        })
    }

    #[test]
    fn search_by_transaction_ids_reads_the_group_s_live_splits_of_those_transactions() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (me, partner, stranger) = (new_user().await, new_user().await, new_user().await);
            share(&[&me, &partner]).await;
            let (first, second, other) = (unique_id("tx"), unique_id("tx"), unique_id("tx"));
            let mine = new_split(&me, &first, json!({})).await;
            let theirs = new_split(&partner, &second, json!({})).await;
            new_split(&me, &first, json!({ "is_deleted": true })).await;
            new_split(&me, &other, json!({})).await;
            new_split(&stranger, &first, json!({})).await;

            let found = search_split_transactions_by_transaction_ids(&me, &[first.clone(), second.clone()]).await.unwrap();
            let mut found = ids_of(&found);
            found.sort();
            let mut expected = vec![mine, theirs];
            expected.sort();
            assert_eq!(found, expected);
            assert!(search_split_transactions_by_transaction_ids(&me, &[]).await.unwrap().is_empty());
        })
    }

    #[test]
    fn search_filters_by_transaction_and_account_and_skips_an_empty_one() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let me = new_user().await;
            let (transaction, other_transaction) = (unique_id("tx"), unique_id("tx"));
            let both = new_split(&me, &transaction, json!({ "account_id": "acc-9" })).await;
            let transaction_only =
                new_split(&me, &transaction, json!({ "account_id": "acc-8" })).await;
            let account_only =
                new_split(&me, &other_transaction, json!({ "account_id": "acc-9" })).await;

            let search = |transaction_id: Option<&str>, account_id: Option<&str>| {
                let options = SearchSplitTransactionsOptions {
                    transaction_id: transaction_id.map(str::to_string),
                    account_id: account_id.map(str::to_string),
                    ..Default::default()
                };
                let me = me.clone();
                async move {
                    let mut ids = ids_of(&search_split_transactions(&me, &options).await.unwrap());
                    ids.sort();
                    ids
                }
            };
            let sorted = |mut ids: Vec<String>| {
                ids.sort();
                ids
            };
            assert_eq!(
                search(Some(&transaction), Some("acc-9")).await,
                std::slice::from_ref(&both)
            );
            assert_eq!(
                search(Some(&transaction), None).await,
                sorted(vec![both.clone(), transaction_only.clone()])
            );
            assert_eq!(
                search(Some(""), Some("")).await,
                sorted(vec![both, transaction_only, account_only])
            );
        })
    }

    #[test]
    fn search_applies_the_date_range_on_the_updated_column_when_provided() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let me = new_user().await;
            let changed = new_split(
                &me,
                "tx-1",
                json!({ "date": "2026-01-01", "updated": "2026-03-15T00:00:00Z" }),
            )
            .await;
            new_split(
                &me,
                "tx-1",
                json!({ "date": "2026-03-15", "updated": "2026-05-01T00:00:00Z" }),
            )
            .await;
            let options = SearchSplitTransactionsOptions {
                start_date: Some("2026-03-01".into()),
                end_date: Some("2026-04-01".into()),
                ..Default::default()
            };
            assert_eq!(
                ids_of(&search_split_transactions(&me, &options).await.unwrap()),
                [changed]
            );
        })
    }

    #[test]
    fn search_returns_is_deleted_false_for_active_rows_when_the_column_is_null() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let me = new_user().await;
            let split = new_split(&me, "tx-1", json!({ "is_deleted": null })).await;
            let found = search_split_transactions(&me, &SearchSplitTransactionsOptions::default())
                .await
                .unwrap();
            assert_eq!(ids_of(&found), [split]);
            assert_eq!(found[0]["is_deleted"], json!(false));
        })
    }

    // "repointSplitTransactionsOnPendingPosted"

    #[test]
    fn repoint_moves_the_user_s_live_splits_to_the_posted_id_and_bumps_updated() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (me, partner) = (new_user().await, new_user().await);
            share(&[&me, &partner]).await;
            let (pending, posted) = (unique_id("tx-pending"), unique_id("tx-posted"));
            let long_ago = json!({ "updated": "2026-01-01T00:00:00.000Z" });
            let first = new_split(&me, &pending, long_ago.clone()).await;
            let second = new_split(&me, &pending, long_ago.clone()).await;
            let deleted = new_split(&me, &pending, json!({ "is_deleted": true })).await;
            // Scoped to the caller alone, not to the sharing group.
            let partners = new_split(&partner, &pending, json!({})).await;

            assert_eq!(
                repoint_split_transactions_on_pending_posted(&me, &pending, &posted)
                    .await
                    .unwrap(),
                2
            );
            for (split, parent) in [
                (&first, &posted),
                (&second, &posted),
                (&deleted, &pending),
                (&partners, &pending),
            ] {
                assert_eq!(
                    row_of(&split_transaction::TABLE, split).await.unwrap()["transaction_id"],
                    json!(parent),
                    "{split}"
                );
            }
            assert_ne!(
                row_of(&split_transaction::TABLE, &first).await.unwrap()["updated"],
                long_ago["updated"]
            );

            // Nothing live is left to move.
            assert_eq!(
                repoint_split_transactions_on_pending_posted(&me, &pending, &unique_id("tx-other"))
                    .await
                    .unwrap(),
                0
            );
        })
    }

    #[test]
    fn repoint_skips_the_update_when_the_posted_id_already_has_live_splits() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (me, stranger) = (new_user().await, new_user().await);
            let (pending, posted) = (unique_id("tx-pending"), unique_id("tx-posted"));
            let waiting = new_split(&me, &pending, json!({})).await;
            new_split(&me, &posted, json!({})).await;
            assert_eq!(
                repoint_split_transactions_on_pending_posted(&me, &pending, &posted)
                    .await
                    .unwrap(),
                0
            );
            assert_eq!(
                row_of(&split_transaction::TABLE, &waiting).await.unwrap()["transaction_id"],
                json!(pending)
            );

            // Only the caller's live splits on the posted id count.
            let (pending, posted) = (unique_id("tx-pending"), unique_id("tx-posted"));
            let waiting = new_split(&me, &pending, json!({})).await;
            new_split(&me, &posted, json!({ "is_deleted": true })).await;
            new_split(&stranger, &posted, json!({})).await;
            assert_eq!(
                repoint_split_transactions_on_pending_posted(&me, &pending, &posted)
                    .await
                    .unwrap(),
                1
            );
            assert_eq!(
                row_of(&split_transaction::TABLE, &waiting).await.unwrap()["transaction_id"],
                json!(posted)
            );
        })
    }

    #[tokio::test]
    async fn repoint_reports_the_rows_the_update_re_pointed() {
        // The guard finds no live splits on the posted id; the update re-points two.
        let executor = FakeExecutor::new().count(0).count(2);
        assert_eq!(
            repoint_split_transactions_on(&executor, &uuid_user(), "tx-pending", "tx-posted")
                .await
                .unwrap(),
            2
        );
        assert_eq!(executor.calls().len(), 2);

        // A guard that finds a row stops there.
        let executor = FakeExecutor::new().rows(vec![
            json!({ "split_transaction_id": uuid::Uuid::new_v4().to_string() }),
        ]);
        assert_eq!(
            repoint_split_transactions_on(&executor, &uuid_user(), "tx-pending", "tx-posted")
                .await
                .unwrap(),
            0
        );
        assert_eq!(executor.calls().len(), 1);
    }

    #[tokio::test]
    async fn repoint_is_a_no_op_without_issuing_a_query_when_pending_and_posted_ids_match() {
        let executor = FakeExecutor::new();
        assert_eq!(repoint_split_transactions_on(&executor, &user("usr-1"), "tx-same", "tx-same").await.unwrap(), 0);
        assert!(executor.calls().is_empty());
    }

    #[tokio::test]
    async fn repoint_fails_when_the_guard_fails_without_updating() {
        let executor = FakeExecutor::new().failure("guard failed");
        let error =
            repoint_split_transactions_on(&executor, &uuid_user(), "tx-pending", "tx-posted")
                .await
                .unwrap_err();
        assert_eq!(error.to_string(), "guard failed");
        assert_eq!(executor.calls().len(), 1);
    }

    // Updates, deletes and the shell row.

    #[test]
    fn an_update_never_sets_the_key_or_the_owner() {
        let row = update_row(
            &obj(json!({ "split_transaction_id": "split-1", "user_id": "usr-2", "amount": 4.5 })),
            "usr-1",
        );
        assert!(!row.contains_key("split_transaction_id"));
        assert!(!row.contains_key("user_id"));
        assert_eq!(row["amount"], json!(4.5));
    }

    #[test]
    fn an_update_is_scoped_to_the_group_s_live_splits() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (me, partner, stranger) = (new_user().await, new_user().await, new_user().await);
            share(&[&me, &partner]).await;
            let mine = new_split(&me, "tx-1", json!({ "label_memo": "whole" })).await;
            let theirs = new_split(&partner, "tx-2", json!({})).await;
            let strangers = new_split(&stranger, "tx-3", json!({})).await;
            let deleted = new_split(&me, "tx-1", json!({ "is_deleted": true })).await;
            let change = |id: &str| {
                obj(json!({
                    "split_transaction_id": id,
                    "user_id": stranger.user_id,
                    "amount": 4.5,
                    "label": { "category_id": null, "memo": "half" },
                }))
            };
            let nothing = obj(json!({ "split_transaction_id": mine }));

            let results = update_split_transactions(
                &me,
                &[
                    change(&mine),
                    change(&theirs),
                    change(&strangers),
                    change(&deleted),
                    nothing,
                ],
            )
            .await;
            let statuses: Vec<(&str, u16)> = results
                .iter()
                .map(|result| (result.id.as_str(), result.status))
                .collect();
            assert_eq!(
                statuses,
                [
                    (mine.as_str(), 200),
                    (theirs.as_str(), 200),
                    (strangers.as_str(), 304),
                    (deleted.as_str(), 304),
                    (mine.as_str(), 304)
                ]
            );
            let row = row_of(&split_transaction::TABLE, &mine).await.unwrap();
            assert_eq!(
                (&row["amount"], &row["label_memo"], &row["user_id"]),
                (&json!(4.5), &json!("half"), &json!(me.user_id))
            );
            assert_eq!(
                row_of(&split_transaction::TABLE, &strangers).await.unwrap()["amount"],
                json!(0)
            );
        })
    }

    #[tokio::test]
    async fn update_returns_empty_array_for_empty_input() {
        assert!(update_split_transactions(&user("usr-1"), &[]).await.is_empty());
    }

    #[test]
    fn delete_soft_deletes_the_group_s_splits_by_id() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (me, partner, stranger) = (new_user().await, new_user().await, new_user().await);
            share(&[&me, &partner]).await;
            let mine = new_split(&me, "tx-1", json!({})).await;
            let theirs = new_split(&partner, "tx-2", json!({})).await;
            let strangers = new_split(&stranger, "tx-3", json!({})).await;
            let kept = new_split(&me, "tx-1", json!({})).await;

            let ids = [mine.clone(), theirs.clone(), strangers.clone()];
            assert_eq!(
                delete_split_transactions(&me, &ids, None).await.unwrap(),
                Deleted { deleted: 2 }
            );
            for (split, deleted) in [
                (&mine, true),
                (&theirs, true),
                (&strangers, false),
                (&kept, false),
            ] {
                assert_eq!(
                    is_deleted(&split_transaction::TABLE, split).await,
                    deleted,
                    "{split}"
                );
            }
        })
    }

    #[tokio::test]
    async fn delete_with_no_ids_issues_no_statement() {
        let executor = FakeExecutor::new();
        assert_eq!(delete_split_transactions(&user("usr-1"), &[], Some(&executor)).await.unwrap(), Deleted { deleted: 0 });
        assert!(executor.calls().is_empty());
    }

    #[test]
    fn a_new_split_starts_as_an_unnamed_zero_amount_row() {
        let input = CreateSplitTransactionInput { transaction_id: "tx-1".into(), account_id: "acc-1".into() };
        assert_eq!(
            json_stringify(&Json::Object(new_split_transaction_row("usr-1", &input, "2026-11-21"))),
            r#"{"user_id":"usr-1","transaction_id":"tx-1","account_id":"acc-1","amount":0,"date":"2026-11-21","custom_name":""}"#
        );
    }
}
