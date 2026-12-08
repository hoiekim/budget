use hoie_database_client::{col, val, Query};
use serde_json::json;

use super::transactions::soft_delete_transaction_pairs_by_accounts;
use crate::filters;
use crate::js::{to_js_string, JsDate, Json, Obj};
use crate::server::logger;
use crate::server::postgres::client::{pool, to_value_as_given, with_transaction, Executor};
use crate::server::postgres::database::shared_with;
use crate::server::postgres::database::{
    error_result, live_in, success_result, SearchFilters, UpsertResult,
};
use crate::server::postgres::models::base::str_of;
use crate::server::postgres::models::{
    account, holding, investment_transaction, item, snapshot, split_transaction, transaction, user,
    MaskedUser, UpdateArgs,
};

/// `PartialItem`: an item's `item_id` with any of the other `JSONItem` fields.
pub type PartialItem = Obj;

pub async fn get_item(user: &MaskedUser, item_id: &str) -> anyhow::Result<Option<Json>> {
    let model = item::TABLE
        .query_one(filters! { "user_id" => shared_with(user), "item_id" => item_id })
        .await?;
    Ok(model.map(|model| item::to_json(&model)))
}

pub async fn get_all_items() -> anyhow::Result<Vec<Json>> {
    let models = item::TABLE
        .query(Vec::new(), SearchFilters::default(), None)
        .await?;
    Ok(models.iter().map(item::to_json).collect())
}

/// The filters of `search_items`; one that is absent or empty is not applied.
#[derive(Clone, Debug, Default)]
pub struct SearchItemsOptions {
    pub item_id: Option<String>,
    pub institution_id: Option<String>,
    /// An `ItemProvider`: `plaid`, `simple_fin` or `manual`.
    pub provider: Option<String>,
}

pub async fn search_items(
    user: &MaskedUser,
    options: SearchItemsOptions,
) -> anyhow::Result<Vec<Json>> {
    let mut filters = filters! { "user_id" => shared_with(user) };
    if let Some(item_id) = options.item_id.filter(|item_id| !item_id.is_empty()) {
        filters.extend(filters! { "item_id" => item_id });
    }
    if let Some(institution_id) = options
        .institution_id
        .filter(|institution_id| !institution_id.is_empty())
    {
        filters.extend(filters! { "institution_id" => institution_id });
    }
    if let Some(provider) = options.provider.filter(|provider| !provider.is_empty()) {
        filters.extend(filters! { "provider" => provider });
    }

    let models = item::TABLE
        .query(filters, SearchFilters::default(), None)
        .await?;
    Ok(models.iter().map(item::to_json).collect())
}

/// Projects an item to the shape the browser may see. The server-side
/// credential (`access_token`) never crosses to the client.
pub fn to_client_item(item: &Json) -> Json {
    let rest: Obj = match item {
        Json::Object(item) => item
            .iter()
            .filter(|(key, _)| *key != "access_token")
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
        _ => Obj::new(),
    };
    Json::Object(rest)
}

/// What `get_user_item` finds: an item and the user it belongs to.
#[derive(Clone, Debug)]
pub struct UserItem {
    pub user: MaskedUser,
    pub item: Json,
}

pub async fn get_user_item(item_id: &str) -> anyhow::Result<Option<UserItem>> {
    get_user_item_of(&json!(item_id)).await
}

/// [`get_user_item`] for an id that may be any value a request carried: a
/// number or a boolean keeps its own kind, so comparing it with the text key
/// fails in the database, and `undefined` is passed as null, which names no
/// item.
pub async fn get_user_item_of(item_id: &Json) -> anyhow::Result<Option<UserItem>> {
    let key = to_value_as_given(item_id, item::TABLE.column_type("item_id").as_ref())?;
    // The item with its owner's `username`, which is outside `Table::query`'s surface.
    let mut query = Query::table(item::TABLE.name)
        .alias("i")
        .key([val(key)])
        .filter(live_in("i"))
        .join(
            Query::table(user::TABLE.name)
                .alias("u")
                .key([col("i.user_id")]),
        );
    for column in item::TABLE.columns() {
        query = query.select(column, col(&format!("i.{column}")));
    }
    let query = query.select("username", col("u.username"));
    let Some(row) = pool().first(query.into()).await? else {
        return Ok(None);
    };
    let user = MaskedUser {
        user_id: str_of(&row, "user_id").to_string(),
        username: str_of(&row, "username").to_string(),
    };
    Ok(Some(UserItem {
        user,
        item: item::to_json(&item::TABLE.validate(row)?),
    }))
}

/// Columns an item conflict may rewrite. `Table::upsert` otherwise defaults to
/// every supplied key, which lets a colliding `item_id` reassign the row's
/// owner.
const ITEM_UPDATE_COLUMNS: &[&str] = &[
    "access_token",
    "institution_id",
    "available_products",
    "cursor",
    "status",
    "status_reason",
    "provider",
    "last_sync_status",
    "last_sync_at",
    "last_sync_error",
    "raw",
];

/// Writes each item, reporting one result per item: a failed write is logged
/// and answers 500 for that item alone.
pub async fn upsert_items(
    user: &MaskedUser,
    items: &[PartialItem],
    client: Option<&dyn Executor>,
) -> Vec<UpsertResult> {
    let mut results = Vec::new();

    for item in items {
        let item_id = item.get("item_id").map(to_js_string).unwrap_or_default();
        let row = item::from_json(item, &user.user_id);
        match item::TABLE
            .upsert(&row, Some(ITEM_UPDATE_COLUMNS), client, None)
            .await
        {
            Ok(_) => results.push(success_result(&item_id, Some(1))),
            Err(error) => {
                logger::error(
                    "Failed to upsert item",
                    Some(&crate::ctx! { "itemId": item.get("item_id") }),
                    Some(&error),
                );
                results.push(error_result(&item_id));
            }
        }
    }
    results
}

pub async fn update_item_status(
    user: &MaskedUser,
    item_id: &str,
    status: &str,
    status_reason: Option<&str>,
) -> anyhow::Result<bool> {
    let mut data = Obj::new();
    data.insert("status".into(), json!(status));
    data.insert("status_reason".into(), json!(status_reason));
    let updated = item::TABLE
        .update(
            &json!(item_id),
            &data,
            UpdateArgs {
                user_id: Some(shared_with(user)),
                ..Default::default()
            },
        )
        .await?;
    Ok(updated.is_some())
}

/// The outcome of one sync attempt, as `update_item_sync_status` stores it.
#[derive(Clone, Debug, Default)]
pub struct SyncResult {
    pub success: bool,
    pub error: Option<String>,
}

pub async fn update_item_sync_status(item_id: &str, result: &SyncResult) -> anyhow::Result<bool> {
    let mut data = Obj::new();
    data.insert(
        "last_sync_status".into(),
        json!(if result.success { "success" } else { "failed" }),
    );
    data.insert("last_sync_at".into(), JsDate::now().to_json());
    data.insert("last_sync_error".into(), json!(result.error));
    let updated = item::TABLE
        .update(&json!(item_id), &data, UpdateArgs::default())
        .await?;
    Ok(updated.is_some())
}

/// Soft-deletes the user's item with its accounts and everything they hold,
/// in one transaction. `false` when there was no such item to delete.
pub async fn delete_item(user: &MaskedUser, item_id: &str) -> anyhow::Result<bool> {
    let accounts = account::TABLE
        .query(
            filters! { "item_id" => item_id, "user_id" => shared_with(user) },
            SearchFilters::default(),
            None,
        )
        .await?;
    let account_ids: Vec<String> = accounts
        .iter()
        .map(|account| str_of(account, "account_id").to_string())
        .collect();

    let (user, item_id) = (user.clone(), item_id.to_string());
    with_transaction(|client| {
        Box::pin(async move { soft_delete_item(&user, &item_id, &account_ids, client).await })
    })
    .await
}

/// The statements of `delete_item`, on the transaction's `client`.
async fn soft_delete_item(
    user: &MaskedUser,
    item_id: &str,
    account_ids: &[String],
    client: &dyn Executor,
) -> anyhow::Result<bool> {
    let owner = [("user_id", shared_with(user))];
    let ids: Vec<Json> = account_ids
        .iter()
        .map(|account_id| json!(account_id))
        .collect();
    let accounts = Json::Array(ids.clone());

    // Each cascade covers all of the item's accounts in one statement
    // instead of six per account. An empty list deletes nothing and sends
    // nothing.
    transaction::TABLE
        .bulk_soft_delete_by_column(
            "account_id",
            &accounts,
            Some(shared_with(user)),
            Some(client),
        )
        .await?;
    investment_transaction::TABLE
        .bulk_soft_delete_by_column(
            "account_id",
            &accounts,
            Some(shared_with(user)),
            Some(client),
        )
        .await?;
    split_transaction::TABLE
        .bulk_soft_delete_by_column(
            "account_id",
            &accounts,
            Some(shared_with(user)),
            Some(client),
        )
        .await?;
    soft_delete_transaction_pairs_by_accounts(user, account_ids, Some(client)).await?;
    // Account-balance snapshots store the account in `account_id`; holding
    // snapshots store it in `holding_account_id` (their `account_id` is NULL).
    // Soft-delete both so removing an item leaves no orphaned holding history.
    snapshot::TABLE
        .bulk_soft_delete_by_column(
            "account_id",
            &accounts,
            Some(shared_with(user)),
            Some(client),
        )
        .await?;
    snapshot::TABLE
        .bulk_soft_delete_by_column(
            "holding_account_id",
            &accounts,
            Some(shared_with(user)),
            Some(client),
        )
        .await?;
    holding::TABLE
        .bulk_soft_delete_by_column(
            "account_id",
            &accounts,
            Some(shared_with(user)),
            Some(client),
        )
        .await?;

    if !ids.is_empty() {
        account::TABLE
            .bulk_soft_delete(&ids, &owner, Some(client))
            .await?;
    }

    let deleted = item::TABLE
        .bulk_soft_delete(&[json!(item_id)], &owner, Some(client))
        .await?;
    Ok(deleted > 0)
}

/// What the tests of the account-side repositories share.
#[cfg(test)]
pub(super) mod testing {
    use std::sync::Mutex;

    use async_trait::async_trait;
    use serde_json::json;

    use crate::js::{Json, Obj};
    use crate::server::postgres::client::{DbError, Executor, QueryResult, Statement};
    use crate::server::postgres::models::{sharing, user, MaskedUser};

    /// The user these tests run as. Its id is not a uuid, so a statement
    /// that writes or matches a uuid owner column refuses it (22P02) before
    /// anything is sent: use [`uuid_user`] for those.
    pub fn test_user() -> MaskedUser {
        MaskedUser {
            user_id: "usr-1".to_string(),
            username: "hoie".to_string(),
        }
    }

    /// A user whose id is a uuid, in no database: for statements a fake executor answers.
    pub fn uuid_user() -> MaskedUser {
        MaskedUser {
            user_id: uuid::Uuid::new_v4().to_string(),
            username: "hoie".to_string(),
        }
    }

    /// The object a `json!` literal wrote.
    pub fn obj(value: Json) -> Obj {
        match value {
            Json::Object(map) => map,
            other => panic!("not an object: {other}"),
        }
    }

    /// An executor that records each statement and answers it with no rows
    /// and a row count of one; a failing one refuses every statement instead.
    #[derive(Default)]
    pub struct FakeExecutor {
        calls: Mutex<Vec<Statement>>,
        failing: bool,
    }

    impl FakeExecutor {
        pub fn failing() -> Self {
            FakeExecutor {
                failing: true,
                ..Default::default()
            }
        }

        /// Every statement run so far.
        pub fn calls(&self) -> Vec<Statement> {
            self.calls.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl Executor for FakeExecutor {
        async fn run(&self, statement: Statement) -> anyhow::Result<QueryResult> {
            self.calls.lock().unwrap().push(statement);
            if self.failing {
                return Err(DbError {
                    code: None,
                    kind: None,
                    message: "DB unavailable".to_string(),
                    constraint: None,
                    table: None,
                }
                .into());
            }
            Ok(QueryResult {
                rows: Vec::new(),
                row_count: Some(1),
            })
        }
    }

    /// The table of each update among `statements`, in order.
    pub fn updated_tables(statements: &[Statement]) -> Vec<String> {
        statements
            .iter()
            .filter_map(|statement| match statement {
                Statement::Update(update) => Some(update.rows.table.clone()),
                _ => None,
            })
            .collect()
    }

    /// An id of this test's own, so tests can share the test database.
    pub fn unique_id(prefix: &str) -> String {
        format!("{prefix}-{}", uuid::Uuid::new_v4().simple())
    }

    /// A new user of the test database, named `<name>-<random>`.
    pub async fn new_user(name: &str) -> MaskedUser {
        let username = unique_id(name);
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

    /// Puts `users` in one new sharing group, as accepting invitations does.
    pub async fn share(users: &[&MaskedUser]) {
        let group = uuid::Uuid::new_v4().to_string();
        for member in users {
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
}

#[cfg(test)]
mod tests {
    use hoie_database_client::OnConflict;
    use serde_json::json;

    use super::testing::{
        new_user, obj, share, unique_id, updated_tables, uuid_user, FakeExecutor,
    };
    use super::*;
    use crate::server::postgres::client::{sqlstate, test_database, Statement};
    use crate::server::postgres::models::{transaction_pair, Table};

    /// Inserts a row into the test database, answering its primary key.
    async fn insert(table: &Table, row: Json) -> String {
        let inserted = table
            .insert(&obj(row), None, false)
            .await
            .unwrap()
            .expect("inserted");
        inserted[table.primary_key].as_str().unwrap().to_string()
    }

    /// The row `id` names, soft-deleted or not.
    async fn stored(table: &Table, id: &str) -> Obj {
        let rows = table
            .query(
                filters! { table.primary_key => id },
                SearchFilters {
                    exclude_deleted: Some(false),
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();
        rows.into_iter()
            .next()
            .unwrap_or_else(|| panic!("no {} {id}", table.name))
    }

    async fn deleted(table: &Table, id: &str) -> bool {
        stored(table, id).await["is_deleted"] == json!(true)
    }

    #[test]
    fn deleting_an_item_soft_deletes_its_accounts_and_everything_in_them_for_the_whole_group_and_nothing_else(
    ) {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (ann, bob, cy) = (
                new_user("ann").await,
                new_user("bob").await,
                new_user("cy").await,
            );
            share(&[&ann, &bob]).await;
            let (item_id, account_id, other_account) =
                (unique_id("item"), unique_id("acc"), unique_id("acc"));
            insert(
                &item::TABLE,
                json!({ "item_id": item_id, "user_id": ann.user_id }),
            )
            .await;
            insert(&account::TABLE, json!({ "account_id": account_id, "user_id": ann.user_id, "item_id": item_id, "institution_id": "ins" }))
                .await;
            let other_item = unique_id("item");
            insert(&account::TABLE, json!({ "account_id": other_account, "user_id": ann.user_id, "item_id": other_item, "institution_id": "ins" }))
                .await;

            let txn = |owner: &MaskedUser, account: &str| json!({ "transaction_id": unique_id("t"), "user_id": owner.user_id, "account_id": account, "date": "2026-03-05" });
            let t1 = insert(&transaction::TABLE, txn(&ann, &account_id)).await;
            let kept = insert(&transaction::TABLE, txn(&ann, &other_account)).await;
            let kept_too = insert(&transaction::TABLE, txn(&ann, &other_account)).await;
            // Someone outside the group with an account of the same id.
            let outsiders = insert(&transaction::TABLE, txn(&cy, &account_id)).await;
            let investment = insert(
                &investment_transaction::TABLE,
                json!({ "investment_transaction_id": unique_id("it"), "user_id": ann.user_id, "account_id": account_id, "date": "2026-03-05" }),
            )
            .await;
            let split = insert(
                &split_transaction::TABLE,
                json!({ "user_id": ann.user_id, "transaction_id": t1, "account_id": account_id, "date": "2026-03-05" }),
            )
            .await;
            let snapshot = |extra: Json| {
                let mut row = obj(
                    json!({ "snapshot_id": unique_id("s"), "user_id": ann.user_id, "snapshot_date": "2026-03-05T00:00:00.000Z" }),
                );
                row.extend(obj(extra));
                Json::Object(row)
            };
            let balance = insert(
                &snapshot::TABLE,
                snapshot(json!({ "snapshot_type": "account_balance", "account_id": account_id })),
            )
            .await;
            let position = insert(
                &snapshot::TABLE,
                snapshot(json!({ "snapshot_type": "holding", "holding_account_id": account_id })),
            )
            .await;
            let holding = insert(
                &holding::TABLE,
                json!({ "holding_id": unique_id("h"), "user_id": ann.user_id, "account_id": account_id, "security_id": "sec" }),
            )
            .await;
            let pair = |a: &str, b: &str| json!({ "pair_id": uuid::Uuid::new_v4().to_string(), "user_id": ann.user_id, "transaction_id_a": a, "transaction_id_b": b, "status": "confirmed" });
            let pair_a = insert(&transaction_pair::TABLE, pair(&t1, &kept)).await;
            let pair_b = insert(&transaction_pair::TABLE, pair(&kept, &t1)).await;
            let pair_kept = insert(&transaction_pair::TABLE, pair(&kept, &kept_too)).await;

            // Not the outsider's to delete: nothing changes.
            assert!(!delete_item(&cy, &item_id).await.unwrap());
            assert!(!deleted(&item::TABLE, &item_id).await);
            assert!(!deleted(&transaction::TABLE, &t1).await);

            // Anyone in the owner's group may.
            assert!(delete_item(&bob, &item_id).await.unwrap());
            for (table, id) in [
                (&item::TABLE, &item_id),
                (&account::TABLE, &account_id),
                (&transaction::TABLE, &t1),
                (&investment_transaction::TABLE, &investment),
                (&split_transaction::TABLE, &split),
                // Both kinds of snapshot: an account's balance under
                // `account_id`, a holding's under `holding_account_id`.
                (&snapshot::TABLE, &balance),
                (&snapshot::TABLE, &position),
                (&holding::TABLE, &holding),
                // A pair goes with a transaction on either side.
                (&transaction_pair::TABLE, &pair_a),
                (&transaction_pair::TABLE, &pair_b),
            ] {
                assert!(deleted(table, id).await, "{} {id}", table.name);
            }
            for (table, id) in [
                (&account::TABLE, &other_account),
                (&transaction::TABLE, &kept),
                (&transaction::TABLE, &kept_too),
                (&transaction::TABLE, &outsiders),
                (&transaction_pair::TABLE, &pair_kept),
            ] {
                assert!(!deleted(table, id).await, "{} {id}", table.name);
            }
        })
    }

    #[tokio::test]
    async fn an_item_that_owns_no_accounts_is_deleted_alone() {
        // An empty list of accounts writes nothing and reads nothing: the
        // one read is the sharing group the item's own update is scoped to.
        let client = FakeExecutor::default();
        assert!(soft_delete_item(&uuid_user(), "item-del", &[], &client)
            .await
            .unwrap());
        let calls = client.calls();
        assert_eq!(updated_tables(&calls), ["items"]);
        assert_eq!(calls.len(), 2);
    }

    #[test]
    fn an_item_is_found_with_its_owner_by_any_id_a_request_carried() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let ann = new_user("ann").await;
            let (live, gone) = (unique_id("item"), unique_id("item"));
            insert(
                &item::TABLE,
                json!({ "item_id": live, "user_id": ann.user_id, "provider": "plaid" }),
            )
            .await;
            insert(
                &item::TABLE,
                json!({ "item_id": gone, "user_id": ann.user_id, "is_deleted": true }),
            )
            .await;

            let found = get_user_item(&live).await.unwrap().expect("a live item");
            assert_eq!(found.user, ann);
            assert_eq!(
                (
                    found.item["item_id"].clone(),
                    found.item["provider"].clone()
                ),
                (json!(live), json!("plaid"))
            );
            assert!(get_user_item(&gone).await.unwrap().is_none());
            assert!(get_user_item(&unique_id("item")).await.unwrap().is_none());
            // `undefined` names no item; a number or a boolean can't be
            // compared with the text key, and the database says so.
            assert!(get_user_item_of(&Json::Null).await.unwrap().is_none());
            for id in [json!(5), json!(2.5), json!(true)] {
                let error = get_user_item_of(&id).await.unwrap_err();
                assert_eq!(sqlstate(&error).as_deref(), Some("22P02"), "{id}");
            }
        })
    }

    #[tokio::test]
    async fn upsert_items_writes_through_the_executor_it_is_handed() {
        let client = FakeExecutor::default();
        let results = upsert_items(
            &uuid_user(),
            &[obj(json!({ "item_id": "item-1" }))],
            Some(&client),
        )
        .await;
        assert_eq!(client.calls().len(), 1);
        assert_eq!(results.len(), 1);
        assert_eq!((results[0].id.as_str(), results[0].status), ("item-1", 200));
    }

    #[tokio::test]
    async fn upsert_items_is_an_upsert_so_a_supplied_id_never_keys_a_bare_update() {
        let client = FakeExecutor::default();
        upsert_items(
            &uuid_user(),
            &[obj(json!({ "item_id": "item-1" }))],
            Some(&client),
        )
        .await;
        let calls = client.calls();
        assert!(
            matches!(&calls[..], [Statement::Insert(insert)] if matches!(insert.on_conflict, OnConflict::DoUpdate { .. }))
        );
        assert!(updated_tables(&calls).is_empty());
    }

    #[test]
    fn a_conflicting_item_id_rewrites_the_items_fields_it_carries_never_its_owner() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (ann, cy) = (new_user("ann").await, new_user("cy").await);
            let item_id = unique_id("item");
            upsert_items(
                &ann,
                &[obj(
                    json!({ "item_id": item_id, "institution_id": "ins-1", "status": "ok" }),
                )],
                None,
            )
            .await;
            let results = upsert_items(
                &cy,
                &[obj(
                    json!({ "item_id": item_id, "institution_id": "ins-2" }),
                )],
                None,
            )
            .await;
            assert_eq!(results[0].status, 200);
            let row = stored(&item::TABLE, &item_id).await;
            assert_eq!(row["user_id"], json!(ann.user_id));
            assert_eq!(row["institution_id"], json!("ins-2"));
            assert_eq!(
                row["raw"],
                json!({ "item_id": item_id, "institution_id": "ins-2" })
            );
            // What the second write did not carry stays.
            assert_eq!(row["status"], json!("ok"));
        })
    }

    #[tokio::test]
    async fn upsert_items_answers_500_for_an_item_whose_write_fails() {
        let client = FakeExecutor::failing();
        let items = [
            obj(json!({ "item_id": "item-1" })),
            obj(json!({ "item_id": "item-2" })),
        ];
        let results = upsert_items(&uuid_user(), &items, Some(&client)).await;
        let reported: Vec<(&str, u16)> = results
            .iter()
            .map(|result| (result.id.as_str(), result.status))
            .collect();
        assert_eq!(reported, [("item-1", 500), ("item-2", 500)]);
    }

    #[tokio::test]
    async fn upsert_items_with_no_items_writes_nothing() {
        let client = FakeExecutor::default();
        assert!(upsert_items(&uuid_user(), &[], Some(&client))
            .await
            .is_empty());
        assert!(client.calls().is_empty());
    }

    #[test]
    fn to_client_item_strips_the_server_side_credential_and_keeps_every_other_field() {
        let item = json!({
            "item_id": "i-1",
            "access_token": "access-production-secret",
            "institution_id": "ins-1",
            "available_products": [],
            "provider": "plaid",
            "status": "ok",
        });
        let client = to_client_item(&item);
        assert_eq!(
            crate::js::json_stringify(&client),
            r#"{"item_id":"i-1","institution_id":"ins-1","available_products":[],"provider":"plaid","status":"ok"}"#
        );
        // The input is not changed: the server still needs the credential.
        assert_eq!(item["access_token"], json!("access-production-secret"));
    }
}
