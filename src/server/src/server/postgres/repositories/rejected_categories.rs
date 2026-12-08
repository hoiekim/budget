use hoie_database_client::{col, excluded, now, val, Delete, Insert, KeyRange, Query, PRIMARY};
use serde_json::json;

use crate::filters;
use crate::js::Json;
use crate::server::postgres::client::{pool, with_transaction, Executor};
use crate::server::postgres::database::{shared_with_expr, SearchFilters};
use crate::server::postgres::models::{rejected_category, transaction, MaskedUser};

/// Records a user's rejection of `category_id` for `transaction_id`. UPSERT
/// so a re-reject of the same pair just refreshes the timestamp.
///
/// The row belongs to the transaction's owner, whoever in their sharing group
/// rejected the category: the suggestion engine reads rejections per owner. A
/// transaction outside the group inserts nothing.
///
/// The owner check on the conflict's update is defense-in-depth:
/// transaction_id is globally unique today, but if a future schema change
/// ever lets two users share a transaction_id, this guard prevents
/// cross-user clobber.
pub async fn add_rejected_category(
    user: &MaskedUser,
    transaction_id: &str,
    category_id: &str,
) -> anyhow::Result<Option<Json>> {
    add_rejected_category_on(pool(), user, transaction_id, category_id).await
}

async fn add_rejected_category_on(
    executor: &dyn Executor,
    user: &MaskedUser,
    transaction_id: &str,
    category_id: &str,
) -> anyhow::Result<Option<Json>> {
    // Composite PRIMARY KEY (transaction_id, category_id): Table.upsert /
    // .update / .insert all assert a simple key and would fail. Carve-out.
    let table = &rejected_category::TABLE;
    // The row to insert is read from the transaction, by its key and within
    // the user's sharing group: a transaction outside the group proposes none.
    let proposed = Query::table(transaction::TABLE.name)
        .alias("t")
        .key([val(
            transaction::TABLE.value("transaction_id", &json!(transaction_id))?
        )])
        .filter(shared_with_expr("t.user_id", &user.user_id)?)
        .select("transaction_id", col("t.transaction_id"))
        .select("user_id", col("t.user_id"))
        .select(
            "category_id",
            val(table.value("category_id", &json!(category_id))?),
        );
    let insert = Insert::into(table.name)
        .columns(["transaction_id", "user_id", "category_id"])
        .from_query(proposed)
        .on_conflict_update(PRIMARY)
        .update("rejected_at", now())
        .update_where(col("user_id").eq(excluded("user_id")))
        .returning(table.columns());
    match executor.first(insert.into()).await? {
        Some(row) => Ok(Some(rejected_category::to_json(&table.validate(row)?))),
        None => Ok(None),
    }
}

/// Clears a rejection row: used when the user later confirms the same
/// category they once rejected ("changed my mind").
pub async fn remove_rejected_category(
    user: &MaskedUser,
    transaction_id: &str,
    category_id: &str,
) -> anyhow::Result<u64> {
    remove_rejected_category_on(pool(), user, transaction_id, category_id).await
}

async fn remove_rejected_category_on(
    executor: &dyn Executor,
    user: &MaskedUser,
    transaction_id: &str,
    category_id: &str,
) -> anyhow::Result<u64> {
    // Composite PRIMARY KEY: Table.delete_by_condition (and the rest of the
    // simple-key helpers) assert a simple key and would fail. Carve-out.
    let table = &rejected_category::TABLE;
    let delete = Delete::from(table.name)
        .key([
            val(table.value("transaction_id", &json!(transaction_id))?),
            val(table.value("category_id", &json!(category_id))?),
        ])
        .filter(shared_with_expr("user_id", &user.user_id)?);
    let result = executor.delete(delete).await?;
    Ok(result.row_count.unwrap_or(0))
}

/// Migrates rejection rows from a pending Plaid transaction_id onto the
/// posted transaction_id that supersedes it.
///
/// When Plaid transitions a transaction from pending → posted, the
/// stored row keeps its OLD `transaction_id` (the pending id) and a NEW
/// row is created with the POSTED id. Any rejection rows the user
/// recorded while the transaction was pending stay attached to the OLD
/// id and become orphaned signal from the engine's point of view (it
/// scans by transaction_id matching the current merchant join).
///
/// This migrates them in-place: copy rows from `pending` → `posted`,
/// skipping a category the posted id already has its own rejection row
/// for, then delete the original pending-side rows. Runs in a single
/// transaction so a partial failure can't leave both copies present.
///
/// Returns the number of rows migrated.
pub async fn migrate_rejected_categories_on_pending_posted(
    pending_transaction_id: &str,
    posted_transaction_id: &str,
) -> anyhow::Result<u64> {
    // A copy from rows to rows and a delete in one transaction: outside
    // Table.upsert's surface (composite key + cross-row copy + delete).
    if pending_transaction_id == posted_transaction_id {
        return Ok(0);
    }
    let (pending, posted) = (
        pending_transaction_id.to_string(),
        posted_transaction_id.to_string(),
    );
    with_transaction(|tx| {
        Box::pin(async move { migrate_rejected_categories_on(tx, &pending, &posted).await })
    })
    .await
}

/// The migration's statements, on the transaction it runs in. When one
/// fails, `with_transaction` rolls the whole migration back and reports
/// that statement's error.
async fn migrate_rejected_categories_on(
    executor: &dyn Executor,
    pending_transaction_id: &str,
    posted_transaction_id: &str,
) -> anyhow::Result<u64> {
    let table = &rejected_category::TABLE;
    // The rejections of a transaction: the leading part of the primary key.
    let rejections_of = |transaction_id: &str| -> anyhow::Result<Query> {
        Ok(Query::table(table.name).range(KeyRange::eq([val(
            table.value("transaction_id", &json!(transaction_id))?
        )])))
    };
    let copies = rejections_of(pending_transaction_id)?
        .select(
            "transaction_id",
            val(table.value("transaction_id", &json!(posted_transaction_id))?),
        )
        .select("user_id", col("user_id"))
        .select("category_id", col("category_id"))
        .select("rejected_at", col("rejected_at"));
    let copied = executor
        .insert(
            Insert::into(table.name)
                .columns(["transaction_id", "user_id", "category_id", "rejected_at"])
                .from_query(copies)
                .on_conflict_do_nothing_on(PRIMARY),
        )
        .await?;
    executor
        .delete(Delete::rows(rejections_of(pending_transaction_id)?))
        .await?;
    Ok(copied.row_count.unwrap_or(0))
}

/// Bulk read rejection rows across a set of transactions: used by
/// `get_merchant_signal` (Stage 2b) to count rejections per (merchant,
/// category).
pub async fn get_rejected_categories_for_transactions(
    user: &MaskedUser,
    transaction_ids: &[String],
) -> anyhow::Result<Vec<Json>> {
    get_rejected_categories_for_transactions_on(pool(), user, transaction_ids).await
}

async fn get_rejected_categories_for_transactions_on(
    executor: &dyn Executor,
    user: &MaskedUser,
    transaction_ids: &[String],
) -> anyhow::Result<Vec<Json>> {
    if transaction_ids.is_empty() {
        return Ok(Vec::new());
    }
    let models = rejected_category::TABLE
        .query(
            filters! { "user_id" => user.user_id.as_str() },
            SearchFilters {
                in_filters: vec![(
                    "transaction_id".to_string(),
                    transaction_ids.iter().map(|id| json!(id)).collect(),
                )],
                order_by: Some("transaction_id, rejected_at DESC".to_string()),
                ..Default::default()
            },
            Some(executor),
        )
        .await?;
    Ok(models.iter().map(rejected_category::to_json).collect())
}

/// Rows for the tests of the rejections and of the suggestions made around
/// them, on the test database (`client::test_database`). Every row has ids
/// of its own, so tests can share the database.
#[cfg(test)]
pub(crate) mod testing {
    use serde_json::json;

    use crate::js::{Json, Obj};
    use crate::server::postgres::models::{
        budget, category, section, sharing, transaction, user, MaskedUser,
    };

    /// The object a `json!` literal wrote.
    pub fn obj(value: Json) -> Obj {
        match value {
            Json::Object(map) => map,
            other => panic!("not an object: {other}"),
        }
    }

    /// An id no other row has.
    pub fn unique(prefix: &str) -> String {
        format!("{prefix}-{}", uuid::Uuid::new_v4().simple())
    }

    pub async fn new_user(name: &str) -> MaskedUser {
        let username = unique(name);
        let row = user::TABLE
            .insert(
                &obj(json!({ "username": username })),
                Some(&["user_id"]),
                false,
            )
            .await
            .unwrap()
            .unwrap();
        MaskedUser {
            user_id: row["user_id"].as_str().unwrap().to_string(),
            username,
        }
    }

    /// Puts `members` in a sharing group of their own.
    pub async fn share(members: &[&MaskedUser]) {
        let group = uuid::Uuid::new_v4().to_string();
        for member in members {
            sharing::MEMBERS_TABLE
                .insert(
                    &obj(json!({ "user_id": member.user_id, "group_id": group })),
                    None,
                    false,
                )
                .await
                .unwrap();
        }
    }

    /// A new budget of `owner` with one section: `(budget_id, section_id)`.
    pub async fn new_section(owner: &MaskedUser) -> (String, String) {
        let budget = budget::TABLE
            .insert(&obj(json!({ "user_id": owner.user_id })), None, false)
            .await
            .unwrap()
            .unwrap();
        let budget_id = budget["budget_id"].as_str().unwrap().to_string();
        let section = section::TABLE
            .insert(
                &obj(json!({ "user_id": owner.user_id, "budget_id": budget_id })),
                None,
                false,
            )
            .await
            .unwrap()
            .unwrap();
        (
            budget_id,
            section["section_id"].as_str().unwrap().to_string(),
        )
    }

    /// A new category of `owner` in `section_id`.
    pub async fn new_category(owner: &MaskedUser, section_id: &str) -> String {
        let row = category::TABLE
            .insert(
                &obj(json!({ "user_id": owner.user_id, "section_id": section_id })),
                None,
                false,
            )
            .await
            .unwrap()
            .unwrap();
        row["category_id"].as_str().unwrap().to_string()
    }

    /// A new transaction of `owner`: an account and a date, then `columns`.
    pub async fn new_transaction(owner: &MaskedUser, columns: Json) -> String {
        let transaction_id = unique("tx");
        let mut row = obj(
            json!({ "transaction_id": transaction_id, "user_id": owner.user_id, "account_id": "acc-1", "date": "2026-03-05" }),
        );
        row.extend(obj(columns));
        transaction::TABLE
            .insert(&row, None, false)
            .await
            .unwrap()
            .unwrap();
        transaction_id
    }
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use hoie_database_client::Update;
    use serde_json::json;

    use super::testing::{new_category, new_section, new_transaction, new_user, share};
    use super::*;
    use crate::server::postgres::client::{sqlstate, test_database, QueryResult, Statement};

    /// The rejections stored for `transaction_id`, by category: `(category_id, user_id, rejected_at)`.
    async fn stored(transaction_id: &str) -> Vec<(String, String, String)> {
        let query = Query::table("rejected_categories")
            .range(KeyRange::eq([transaction_id]))
            .order_by(col("category_id"));
        let rows = pool().query(query).await.unwrap().rows;
        let text = |row: &crate::js::Obj, column: &str| row[column].as_str().unwrap().to_string();
        rows.iter()
            .map(|row| {
                (
                    text(row, "category_id"),
                    text(row, "user_id"),
                    text(row, "rejected_at"),
                )
            })
            .collect()
    }

    async fn backdate(transaction_id: &str, category_id: &str, rejected_at: &str) {
        let table = &rejected_category::TABLE;
        let update = Update::table("rejected_categories")
            .key([
                val(transaction_id),
                val(table.value("category_id", &json!(category_id)).unwrap()),
            ])
            .set(
                "rejected_at",
                val(table.value("rejected_at", &json!(rejected_at)).unwrap()),
            );
        assert_eq!(pool().update(update).await.unwrap().row_count, Some(1));
    }

    /// Ann and Bob share data; Cy shares with nobody. The categories are Ann's.
    struct Household {
        ann: MaskedUser,
        bob: MaskedUser,
        cy: MaskedUser,
        categories: Vec<String>,
    }

    async fn household() -> Household {
        let (ann, bob, cy) = (
            new_user("ann").await,
            new_user("bob").await,
            new_user("cy").await,
        );
        share(&[&ann, &bob]).await;
        let (_, section) = new_section(&ann).await;
        let mut categories = Vec::new();
        for _ in 0..3 {
            categories.push(new_category(&ann, &section).await);
        }
        Household {
            ann,
            bob,
            cy,
            categories,
        }
    }

    /// Fails every delete, and runs everything else on `0`.
    struct FailingDeletes<'a>(&'a dyn Executor);

    #[async_trait]
    impl Executor for FailingDeletes<'_> {
        async fn run(&self, statement: Statement) -> anyhow::Result<QueryResult> {
            match statement {
                Statement::Delete(_) => Err(anyhow::anyhow!("simulated DELETE failure")),
                other => self.0.run(other).await,
            }
        }
    }

    /// Refuses to be asked anything.
    struct NoDatabase;

    #[async_trait]
    impl Executor for NoDatabase {
        async fn run(&self, statement: Statement) -> anyhow::Result<QueryResult> {
            panic!("no statement was expected, got {statement:?}")
        }
    }

    // "addRejectedCategory"

    #[test]
    fn a_rejection_is_recorded_under_the_transactions_owner_and_a_repeat_refreshes_it() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let home = household().await;
            let food = &home.categories[0];
            let tx = new_transaction(&home.ann, json!({})).await;

            // Bob, in Ann's group, rejects a suggestion on Ann's transaction: the row is hers.
            let added = add_rejected_category(&home.bob, &tx, food)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                added.as_object().unwrap().keys().collect::<Vec<_>>(),
                ["transaction_id", "category_id", "rejected_at"]
            );
            assert_eq!(
                (
                    added["transaction_id"].clone(),
                    added["category_id"].clone()
                ),
                (json!(tx), json!(food))
            );
            let rows = stored(&tx).await;
            assert_eq!(
                rows,
                [(
                    food.clone(),
                    home.ann.user_id.clone(),
                    added["rejected_at"].as_str().unwrap().to_string()
                )]
            );

            // A repeat keeps the one row and stamps it again.
            backdate(&tx, food, "2001-01-01T00:00:00.000Z").await;
            let again = add_rejected_category(&home.ann, &tx, food)
                .await
                .unwrap()
                .unwrap();
            assert!(again["rejected_at"].as_str().unwrap() > "2001-01-01T00:00:00.000Z");
            assert_eq!(stored(&tx).await.len(), 1);
        })
    }

    #[test]
    fn a_transaction_outside_the_group_or_missing_records_nothing() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let home = household().await;
            let food = &home.categories[0];
            let anns = new_transaction(&home.ann, json!({})).await;
            let cys = new_transaction(&home.cy, json!({})).await;
            assert!(add_rejected_category(&home.cy, &anns, food)
                .await
                .unwrap()
                .is_none());
            assert!(add_rejected_category(&home.ann, &cys, food)
                .await
                .unwrap()
                .is_none());
            assert!(
                add_rejected_category(&home.ann, "tx-that-does-not-exist", food)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(stored(&anns).await.is_empty() && stored(&cys).await.is_empty());
        })
    }

    #[test]
    fn a_rejection_stored_under_another_user_is_left_alone() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let home = household().await;
            let food = &home.categories[0];
            let tx = new_transaction(&home.ann, json!({})).await;
            let table = &rejected_category::TABLE;
            let foreign = Insert::into("rejected_categories")
                .set("transaction_id", val(tx.as_str()))
                .set(
                    "user_id",
                    val(table.value("user_id", &json!(home.cy.user_id)).unwrap()),
                )
                .set(
                    "category_id",
                    val(table.value("category_id", &json!(food)).unwrap()),
                )
                .set(
                    "rejected_at",
                    val(table
                        .value("rejected_at", &json!("2001-01-01T00:00:00Z"))
                        .unwrap()),
                );
            pool().insert(foreign).await.unwrap();

            assert!(add_rejected_category(&home.ann, &tx, food)
                .await
                .unwrap()
                .is_none());
            assert_eq!(
                stored(&tx).await,
                [(
                    food.clone(),
                    home.cy.user_id.clone(),
                    "2001-01-01T00:00:00.000Z".to_string()
                )]
            );
        })
    }

    #[test]
    fn a_category_that_does_not_exist_or_is_not_a_uuid_fails() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let ann = new_user("ann").await;
            let tx = new_transaction(&ann, json!({})).await;
            let missing = uuid::Uuid::new_v4().to_string();
            let error = add_rejected_category(&ann, &tx, &missing)
                .await
                .unwrap_err();
            assert_eq!(sqlstate(&error).as_deref(), Some("23503"));
            let error = add_rejected_category(&ann, &tx, "food").await.unwrap_err();
            assert_eq!(sqlstate(&error).as_deref(), Some("22P02"));
        })
    }

    // "removeRejectedCategory"

    #[test]
    fn a_rejection_is_cleared_within_the_group_and_the_count_is_the_answer() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let home = household().await;
            let (food, fun) = (&home.categories[0], &home.categories[1]);
            let tx = new_transaction(&home.ann, json!({})).await;
            add_rejected_category(&home.ann, &tx, food)
                .await
                .unwrap()
                .unwrap();
            add_rejected_category(&home.ann, &tx, fun)
                .await
                .unwrap()
                .unwrap();

            assert_eq!(
                remove_rejected_category(&home.cy, &tx, food).await.unwrap(),
                0
            );
            assert_eq!(
                remove_rejected_category(&home.bob, &tx, food)
                    .await
                    .unwrap(),
                1
            );
            assert_eq!(
                remove_rejected_category(&home.bob, &tx, food)
                    .await
                    .unwrap(),
                0
            );
            // Only that category's row went.
            assert_eq!(
                stored(&tx)
                    .await
                    .iter()
                    .map(|(category, _, _)| category.clone())
                    .collect::<Vec<_>>(),
                std::slice::from_ref(fun)
            );
        })
    }

    // "migrateRejectedCategoriesOnPendingPosted"

    // Guards against accidental no-op transitions; the database is not asked.
    #[tokio::test]
    async fn migrate_is_a_no_op_when_pending_and_posted_ids_match() {
        assert_eq!(
            migrate_rejected_categories_on_pending_posted("tx-same", "tx-same")
                .await
                .unwrap(),
            0
        );
    }

    #[test]
    fn migrate_moves_the_pending_rejections_onto_the_posted_id() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let home = household().await;
            let (food, fun, fuel) = (
                &home.categories[0],
                &home.categories[1],
                &home.categories[2],
            );
            let pending = new_transaction(&home.ann, json!({})).await;
            let posted = new_transaction(&home.ann, json!({})).await;
            for category in [food, fun, fuel] {
                add_rejected_category(&home.ann, &pending, category)
                    .await
                    .unwrap()
                    .unwrap();
            }
            backdate(&pending, food, "2001-01-01T00:00:00Z").await;
            // The posted id has its own rejection of `fun` already: it is kept.
            add_rejected_category(&home.ann, &posted, fun)
                .await
                .unwrap()
                .unwrap();
            backdate(&posted, fun, "2002-02-02T00:00:00Z").await;

            assert_eq!(
                migrate_rejected_categories_on_pending_posted(&pending, &posted)
                    .await
                    .unwrap(),
                2
            );
            assert!(stored(&pending).await.is_empty());
            let moved = stored(&posted).await;
            let mut categories: Vec<&String> =
                moved.iter().map(|(category, _, _)| category).collect();
            let mut expected = vec![food, fun, fuel];
            categories.sort();
            expected.sort();
            assert_eq!(categories, expected);
            // A copy keeps the original's owner and time; the posted id's own row is untouched.
            let at = |category: &String| {
                moved
                    .iter()
                    .find(|(c, _, _)| c == category)
                    .unwrap()
                    .clone()
            };
            assert_eq!(
                at(food),
                (
                    food.clone(),
                    home.ann.user_id.clone(),
                    "2001-01-01T00:00:00.000Z".to_string()
                )
            );
            assert_eq!(at(fun).2, "2002-02-02T00:00:00.000Z");
        })
    }

    // No partial state left behind: the copy is undone when the delete fails.
    #[test]
    fn migrate_rolls_the_copy_back_when_the_delete_fails() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let home = household().await;
            let food = &home.categories[0];
            let pending = new_transaction(&home.ann, json!({})).await;
            let posted = new_transaction(&home.ann, json!({})).await;
            add_rejected_category(&home.ann, &pending, food)
                .await
                .unwrap()
                .unwrap();

            let (from, to) = (pending.clone(), posted.clone());
            let error = with_transaction(|tx| {
                Box::pin(async move {
                    migrate_rejected_categories_on(&FailingDeletes(tx), &from, &to).await
                })
            })
            .await
            .unwrap_err();
            assert_eq!(error.to_string(), "simulated DELETE failure");
            assert_eq!(stored(&pending).await.len(), 1);
            assert!(stored(&posted).await.is_empty());
        })
    }

    // "getRejectedCategoriesForTransactions"

    #[tokio::test]
    async fn get_short_circuits_when_transaction_ids_is_empty() {
        let user = MaskedUser {
            user_id: "u-1".to_string(),
            username: "alice".to_string(),
        };
        assert!(
            get_rejected_categories_for_transactions_on(&NoDatabase, &user, &[])
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn get_reads_the_users_own_rejections_of_the_transactions_by_transaction_then_newest_first() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let home = household().await;
            let (food, fun) = (&home.categories[0], &home.categories[1]);
            let mut ids = Vec::new();
            for _ in 0..3 {
                ids.push(new_transaction(&home.ann, json!({})).await);
            }
            ids.sort();
            let bobs = new_transaction(&home.bob, json!({})).await;
            for (tx, category, at) in [
                (&ids[1], food, "2026-01-01T00:00:00Z"),
                (&ids[0], food, "2026-01-01T00:00:00Z"),
                (&ids[0], fun, "2026-02-01T00:00:00Z"),
                (&ids[2], fun, "2026-01-01T00:00:00Z"),
                (&bobs, fun, "2026-01-01T00:00:00Z"),
            ] {
                add_rejected_category(&home.ann, tx, category)
                    .await
                    .unwrap()
                    .unwrap();
                backdate(tx, category, at).await;
            }

            // Not the third transaction's, and not Bob's, though he shares with Ann.
            let asked = [ids[1].clone(), ids[0].clone(), bobs];
            let result = get_rejected_categories_for_transactions(&home.ann, &asked)
                .await
                .unwrap();
            assert_eq!(
                result,
                [
                    json!({ "transaction_id": ids[0], "category_id": fun, "rejected_at": "2026-02-01T00:00:00.000Z" }),
                    json!({ "transaction_id": ids[0], "category_id": food, "rejected_at": "2026-01-01T00:00:00.000Z" }),
                    json!({ "transaction_id": ids[1], "category_id": food, "rejected_at": "2026-01-01T00:00:00.000Z" }),
                ]
            );
        })
    }
}
