use serde_json::json;

use super::transactions::soft_delete_transaction_pairs_by_accounts;
use crate::filters;
use crate::js::{to_js_string, Json, Obj};
use crate::server::logger;
use crate::server::postgres::client::{with_transaction, Executor};
use crate::server::postgres::database::shared_with;
use crate::server::postgres::database::{
    error_result, no_change_result, success_result, QueryData, SearchFilters, UpsertResult,
};
use crate::server::postgres::models::{
    account, holding, investment_transaction, snapshot, split_transaction, transaction, MaskedUser,
    UpdateArgs,
};

/// `PartialAccount`: an account's `account_id` with any of the other `JSONAccount` fields.
pub type PartialAccount = Obj;

pub async fn get_accounts(user: &MaskedUser) -> anyhow::Result<Vec<Json>> {
    let models = account::TABLE
        .query(
            filters! { "user_id" => shared_with(user) },
            SearchFilters::default(),
            None,
        )
        .await?;
    Ok(models.iter().map(account::to_json).collect())
}

pub async fn get_account(user: &MaskedUser, account_id: &str) -> anyhow::Result<Option<Json>> {
    let model = account::TABLE
        .query_one(filters! { "user_id" => shared_with(user), "account_id" => account_id })
        .await?;
    Ok(model.map(|model| account::to_json(&model)))
}

pub async fn search_accounts_by_item_id(
    user: &MaskedUser,
    item_id: &str,
) -> anyhow::Result<Vec<Json>> {
    let models = account::TABLE
        .query(
            filters! { "user_id" => shared_with(user), "item_id" => item_id },
            SearchFilters::default(),
            None,
        )
        .await?;
    Ok(models.iter().map(account::to_json).collect())
}

/// The filters of `search_accounts`; one that is absent or empty is not applied.
#[derive(Clone, Debug, Default)]
pub struct SearchAccountsOptions {
    pub account_id: Option<String>,
    pub item_id: Option<String>,
    pub institution_id: Option<String>,
    pub r#type: Option<String>,
}

pub async fn search_accounts(
    user: &MaskedUser,
    options: SearchAccountsOptions,
) -> anyhow::Result<Vec<Json>> {
    let mut filters = filters! { "user_id" => shared_with(user) };
    if let Some(account_id) = options
        .account_id
        .filter(|account_id| !account_id.is_empty())
    {
        filters.extend(filters! { "account_id" => account_id });
    }
    if let Some(item_id) = options.item_id.filter(|item_id| !item_id.is_empty()) {
        filters.extend(filters! { "item_id" => item_id });
    }
    if let Some(institution_id) = options
        .institution_id
        .filter(|institution_id| !institution_id.is_empty())
    {
        filters.extend(filters! { "institution_id" => institution_id });
    }
    if let Some(account_type) = options
        .r#type
        .filter(|account_type| !account_type.is_empty())
    {
        filters.extend(filters! { "type" => account_type });
    }

    let models = account::TABLE
        .query(filters, SearchFilters::default(), None)
        .await?;
    Ok(models.iter().map(account::to_json).collect())
}

pub async fn search_accounts_by_id(
    user: &MaskedUser,
    account_ids: &[String],
) -> anyhow::Result<Vec<Json>> {
    if account_ids.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<Json> = account_ids
        .iter()
        .map(|account_id| json!(account_id))
        .collect();
    let models = account::TABLE
        .query_by_ids(&ids, &[("user_id", shared_with(user))])
        .await?;
    Ok(models.iter().map(account::to_json).collect())
}

/// What `create_manual_account` makes the account from.
#[derive(Clone, Debug, Default)]
pub struct ManualAccountInput {
    pub item_id: String,
    /// `Unknown` when absent.
    pub institution_id: Option<String>,
    /// An `AccountGraphOptions` object.
    pub graph_options: Option<Json>,
}

/// The row of a new manual account.
fn manual_account_row(
    user: &MaskedUser,
    account_id: &str,
    input: &ManualAccountInput,
) -> QueryData {
    let mut account = Obj::new();
    account.insert("account_id".into(), json!(account_id));
    account.insert("item_id".into(), json!(input.item_id));
    account.insert(
        "institution_id".into(),
        json!(input.institution_id.as_deref().unwrap_or("Unknown")),
    );
    account.insert("name".into(), json!("Unknown"));
    account.insert("type".into(), json!("other"));
    account.insert("subtype".into(), Json::Null);
    account.insert(
        "balances".into(),
        json!({ "current": null, "available": null, "limit": null, "iso_currency_code": null, "unofficial_currency_code": null }),
    );
    account.insert("mask".into(), Json::Null);
    account.insert("official_name".into(), Json::Null);
    if let Some(graph_options) = &input.graph_options {
        account.insert("graphOptions".into(), graph_options.clone());
    }
    let mut row = account::from_json(&account, &user.user_id);
    // `raw` exists to hold a provider's payload; a manual account has none,
    // so `from_json` would fill it with a verbatim copy of the caller-supplied
    // init: unbounded, unvalidated, and a duplicate of the columns written
    // beside it.
    row.shift_remove("raw");
    row
}

/// Mints a shell `accounts` row for a manual item. The `account_id` is
/// server-generated (`manual-<uuid>`) so the client never needs to invent
/// one, as for manual transactions. Ownership and provider gating live at the
/// route boundary. `None` when the account could not be created; the failure
/// is logged.
pub async fn create_manual_account(user: &MaskedUser, input: ManualAccountInput) -> Option<Json> {
    let account_id = format!("manual-{}", uuid::Uuid::new_v4());
    let row = manual_account_row(user, &account_id, &input);
    let created = async {
        let Some(inserted) = account::TABLE.insert(&row, Some(&["*"]), false).await? else {
            return Ok(None);
        };
        anyhow::Ok(Some(account::to_json(&account::TABLE.validate(inserted)?)))
    };
    match created.await {
        Ok(created) => created,
        Err(error) => {
            logger::error(
                "Failed to create manual account",
                Some(&crate::ctx! { "account_id": account_id, "item_id": input.item_id }),
                Some(&error),
            );
            None
        }
    }
}

/// Writes each account, reporting one result per account: a failed write is
/// logged and answers 500 for that account alone.
pub async fn upsert_accounts(
    user: &MaskedUser,
    accounts: &[Obj],
    client: Option<&dyn Executor>,
) -> Vec<UpsertResult> {
    let mut results = Vec::new();

    for account in accounts {
        let account_id = account
            .get("account_id")
            .map(to_js_string)
            .unwrap_or_default();
        let row = account::from_json(account, &user.user_id);
        match account::TABLE.upsert(&row, None, client, None).await {
            Ok(_) => results.push(success_result(&account_id, Some(1))),
            Err(error) => {
                logger::error(
                    "Failed to upsert account",
                    Some(&crate::ctx! { "accountId": account.get("account_id") }),
                    Some(&error),
                );
                results.push(error_result(&account_id));
            }
        }
    }
    results
}

/// The columns `update_accounts` sets for one account.
fn account_update_row(user: &MaskedUser, account: &PartialAccount) -> QueryData {
    let mut row = account::from_json(account, &user.user_id);
    row.shift_remove("account_id");
    row.shift_remove("user_id");
    // `institution_id` and `item_id` are create-only: an edit body naming
    // either would move an owned account between items or persist an
    // arbitrary institution string (neither column carries a foreign key).
    // `create_manual_account` is the sole writer of both: the mint route is
    // the only surface that can create or reparent.
    row.shift_remove("institution_id");
    row.shift_remove("item_id");
    row
}

/// Updates each of the user's accounts, reporting one result per account:
/// 304 when there is no such live account or nothing to set, 500 when the
/// write fails (which is logged).
pub async fn update_accounts(user: &MaskedUser, accounts: &[PartialAccount]) -> Vec<UpsertResult> {
    let mut results = Vec::new();

    for account in accounts {
        let account_id = account
            .get("account_id")
            .map(to_js_string)
            .unwrap_or_default();
        let row = account_update_row(user, account);

        // Soft-deleted rows keep their primary key but are invisible to every
        // read. Updating one would report a change no user can see; excluding
        // them here keeps "update" and "reachable" in agreement.
        let updated = account::TABLE
            .update(
                account.get("account_id").unwrap_or(&Json::Null),
                &row,
                UpdateArgs {
                    user_id: Some(shared_with(user)),
                    exclude_deleted: Some(true),
                    ..Default::default()
                },
            )
            .await;
        match updated {
            Ok(Some(_)) => results.push(success_result(&account_id, Some(1))),
            Ok(None) => results.push(no_change_result(&account_id)),
            Err(error) => {
                logger::error(
                    "Failed to update account",
                    Some(&crate::ctx! { "accountId": account.get("account_id") }),
                    Some(&error),
                );
                results.push(error_result(&account_id));
            }
        }
    }
    results
}

/// Soft-deletes the user's accounts with everything they hold; returns how
/// many accounts were deleted.
pub async fn delete_accounts(user: &MaskedUser, account_ids: &[String]) -> anyhow::Result<u64> {
    if account_ids.is_empty() {
        return Ok(0);
    }

    // All the deletes happen in one transaction: if any fails, none is kept.
    let (user, account_ids) = (user.clone(), account_ids.to_vec());
    with_transaction(|client| {
        Box::pin(async move { soft_delete_accounts(&user, &account_ids, client).await })
    })
    .await
}

/// The statements of `delete_accounts`, on the transaction's `client`.
async fn soft_delete_accounts(
    user: &MaskedUser,
    account_ids: &[String],
    client: &dyn Executor,
) -> anyhow::Result<u64> {
    for account_id in account_ids {
        let account = json!(account_id);
        transaction::TABLE
            .bulk_soft_delete_by_column(
                "account_id",
                &account,
                Some(shared_with(user)),
                Some(client),
            )
            .await?;
        investment_transaction::TABLE
            .bulk_soft_delete_by_column(
                "account_id",
                &account,
                Some(shared_with(user)),
                Some(client),
            )
            .await?;
        split_transaction::TABLE
            .bulk_soft_delete_by_column(
                "account_id",
                &account,
                Some(shared_with(user)),
                Some(client),
            )
            .await?;
        // Account-balance snapshots store the account in `account_id`; holding
        // snapshots store it in `holding_account_id` (their `account_id` is NULL).
        // Soft-delete both so deleting an account leaves no orphaned holding history.
        snapshot::TABLE
            .bulk_soft_delete_by_column(
                "account_id",
                &account,
                Some(shared_with(user)),
                Some(client),
            )
            .await?;
        snapshot::TABLE
            .bulk_soft_delete_by_column(
                "holding_account_id",
                &account,
                Some(shared_with(user)),
                Some(client),
            )
            .await?;
        holding::TABLE
            .bulk_soft_delete_by_column(
                "account_id",
                &account,
                Some(shared_with(user)),
                Some(client),
            )
            .await?;
    }

    soft_delete_transaction_pairs_by_accounts(user, account_ids, Some(client)).await?;

    let ids: Vec<Json> = account_ids
        .iter()
        .map(|account_id| json!(account_id))
        .collect();
    account::TABLE
        .bulk_soft_delete(&ids, &[("user_id", shared_with(user))], Some(client))
        .await
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use async_trait::async_trait;
    use hoie_database_client::{val, Query, Update};

    use super::*;
    use crate::server::postgres::client::{pool, test_database, QueryResult, Statement};
    use crate::server::postgres::models::{sharing, transaction_pair, user, Table};

    /// A user of no database, for what is decided before a statement goes out.
    fn test_user() -> MaskedUser {
        MaskedUser {
            user_id: "usr-1".to_string(),
            username: "hoie".to_string(),
        }
    }

    fn obj(value: Json) -> Obj {
        match value {
            Json::Object(map) => map,
            other => panic!("not an object: {other}"),
        }
    }

    /// An id no other row of the test database has.
    fn unique(prefix: &str) -> String {
        format!("{prefix}-{}", uuid::Uuid::new_v4().simple())
    }

    async fn new_user(name: &str) -> MaskedUser {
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

    async fn share(members: &[&MaskedUser]) {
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

    /// Records each statement; answers none of them, or fails every one.
    #[derive(Default)]
    struct FakeExecutor {
        statements: Mutex<Vec<Statement>>,
        failing: bool,
    }

    #[async_trait]
    impl Executor for FakeExecutor {
        async fn run(&self, statement: Statement) -> anyhow::Result<QueryResult> {
            self.statements.lock().unwrap().push(statement);
            if self.failing {
                anyhow::bail!("DB unavailable");
            }
            Ok(QueryResult {
                rows: Vec::new(),
                row_count: Some(1),
            })
        }
    }

    /// The stored row of `table` with this primary key, deleted or not.
    async fn stored(table: &Table, id: &str) -> Obj {
        let query = Query::table(table.name)
            .key([val(table.value(table.primary_key, &json!(id)).unwrap())])
            .columns(table.columns());
        pool()
            .first(query.into())
            .await
            .unwrap()
            .unwrap_or_else(|| panic!("no {} {id}", table.name))
    }

    async fn is_deleted(table: &Table, id: &str) -> bool {
        stored(table, id).await["is_deleted"] == json!(true)
    }

    /// Moves a row's `updated` into the past, so the test can tell whether a write stamps it.
    async fn backdate(table: &Table, id: &str) {
        let key = val(table.value(table.primary_key, &json!(id)).unwrap());
        let at = val(table
            .value("updated", &json!("2001-01-01T00:00:00Z"))
            .unwrap());
        pool()
            .update(Update::table(table.name).key([key]).set("updated", at))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn search_accounts_by_id_answers_no_ids_without_a_query() {
        assert!(search_accounts_by_id(&test_user(), &[])
            .await
            .unwrap()
            .is_empty());
    }

    /// An account as a sync hands it over: `institution_id` is required.
    fn account(account_id: &str) -> Obj {
        obj(json!({
            "account_id": account_id,
            "item_id": "item-1",
            "institution_id": "ins-1",
            "name": "Test Account",
            "type": "depository",
            "balances": { "available": 100, "current": 100, "limit": null, "iso_currency_code": "USD" },
        }))
    }

    #[tokio::test]
    async fn upsert_accounts_answers_no_accounts_without_a_query() {
        let client = FakeExecutor::default();
        assert!(upsert_accounts(&test_user(), &[], Some(&client))
            .await
            .is_empty());
        assert!(client.statements.lock().unwrap().is_empty());
    }

    #[test]
    fn upsert_accounts_reports_a_success_per_account() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let owner = new_user("ann").await;
            let ids = [unique("acc"), unique("acc"), unique("acc")];
            let accounts: Vec<Obj> = ids.iter().map(|id| account(id)).collect();
            let results = upsert_accounts(&owner, &accounts, None).await;
            let reported: Vec<(&str, u16)> = results
                .iter()
                .map(|result| (result.id.as_str(), result.status))
                .collect();
            assert_eq!(
                reported,
                [
                    (ids[0].as_str(), 200),
                    (ids[1].as_str(), 200),
                    (ids[2].as_str(), 200)
                ]
            );
            for id in &ids {
                assert_eq!(
                    stored(&account::TABLE, id).await["user_id"],
                    json!(owner.user_id)
                );
            }
        })
    }

    #[tokio::test]
    async fn upsert_accounts_reports_an_error_when_the_query_fails() {
        let client = FakeExecutor {
            failing: true,
            ..Default::default()
        };
        let owner = MaskedUser {
            user_id: uuid::Uuid::new_v4().to_string(),
            ..test_user()
        };
        let results = upsert_accounts(&owner, &[account("acc-err")], Some(&client)).await;
        assert_eq!(
            (results[0].id.as_str(), results[0].status),
            ("acc-err", 500)
        );
    }

    #[test]
    fn upsert_accounts_rewrites_every_column_it_was_given_and_no_other() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let owner = new_user("ann").await;
            let id = unique("acc");
            upsert_accounts(&owner, &[account(&id)], None).await;
            let renamed = obj(json!({ "account_id": id, "custom_name": "Everyday" }));
            assert_eq!(update_accounts(&owner, &[renamed]).await[0].status, 200);

            let again = obj(json!({
                "account_id": id,
                "item_id": "item-2",
                "institution_id": "ins-2",
                "name": "Renamed",
                "type": "credit",
                "balances": { "available": 5, "current": 7, "limit": 1000, "iso_currency_code": "EUR" },
            }));
            assert_eq!(upsert_accounts(&owner, &[again], None).await[0].status, 200);
            let row = stored(&account::TABLE, &id).await;
            let columns = [
                "item_id",
                "institution_id",
                "name",
                "type",
                "balances_available",
                "balances_current",
                "balances_limit",
                "balances_iso_currency_code",
            ];
            let values: Vec<&Json> = columns.iter().map(|column| &row[*column]).collect();
            let expected = [
                json!("item-2"),
                json!("ins-2"),
                json!("Renamed"),
                json!("credit"),
                json!(5),
                json!(7),
                json!(1000),
                json!("EUR"),
            ];
            assert_eq!(values, expected.iter().collect::<Vec<_>>());
            // The upsert was not given a custom name: the one stored stays.
            assert_eq!(row["custom_name"], json!("Everyday"));
        })
    }

    fn manual_input(item_id: &str) -> ManualAccountInput {
        ManualAccountInput {
            item_id: item_id.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn create_manual_account_stores_a_new_account_of_the_requesting_user_under_the_item() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let owner = new_user("ann").await;
            let item_id = unique("item");
            let created = create_manual_account(&owner, manual_input(&item_id))
                .await
                .unwrap();
            let account_id = created["account_id"].as_str().unwrap();
            assert!(account_id.starts_with("manual-"));
            assert_eq!(
                (
                    created["item_id"].clone(),
                    created["institution_id"].clone()
                ),
                (json!(item_id), json!("Unknown"))
            );

            let row = stored(&account::TABLE, account_id).await;
            assert_eq!(
                (row["user_id"].clone(), row["item_id"].clone()),
                (json!(owner.user_id), json!(item_id))
            );
            assert_eq!(
                (row["name"].clone(), row["type"].clone()),
                (json!("Unknown"), json!("other"))
            );
            // A manual account has no provider payload.
            assert_eq!(row["raw"], Json::Null);
            // Each call mints an account of its own.
            let another = create_manual_account(&owner, manual_input(&item_id))
                .await
                .unwrap();
            assert_ne!(another["account_id"], created["account_id"]);
        })
    }

    #[test]
    fn create_manual_account_defaults_institution_id_to_the_unknown_sentinel() {
        let row = manual_account_row(&test_user(), "manual-abc", &manual_input("item-1"));
        assert_eq!(row["institution_id"], json!("Unknown"));

        let input = ManualAccountInput {
            institution_id: Some("ins-1".to_string()),
            ..manual_input("item-1")
        };
        let row = manual_account_row(&test_user(), "manual-abc", &input);
        assert_eq!(row["institution_id"], json!("ins-1"));
    }

    #[test]
    fn create_manual_account_does_not_write_the_raw_column() {
        let input = ManualAccountInput {
            graph_options: Some(json!({ "useTransactions": false })),
            ..manual_input("item-1")
        };
        assert!(!manual_account_row(&test_user(), "manual-abc", &input).contains_key("raw"));
    }

    #[test]
    fn a_manual_account_starts_as_an_unnamed_other_account_with_no_balances() {
        let row = manual_account_row(&test_user(), "manual-abc", &manual_input("item-1"));
        assert_eq!(
            crate::js::json_stringify(&Json::Object(row)),
            concat!(
                r#"{"user_id":"usr-1","account_id":"manual-abc","item_id":"item-1","institution_id":"Unknown","#,
                r#""name":"Unknown","type":"other","subtype":null,"balances_available":null,"balances_current":null,"#,
                r#""balances_limit":null,"balances_iso_currency_code":null}"#
            )
        );

        let input = ManualAccountInput {
            graph_options: Some(json!({ "useTransactions": false })),
            ..manual_input("item-1")
        };
        let row = manual_account_row(&test_user(), "manual-abc", &input);
        assert_eq!(row["graph_options_use_transactions"], json!(false));
        assert!(!row.contains_key("graph_options_use_snapshots"));
    }

    #[test]
    fn update_accounts_never_sets_the_key_the_owner_the_item_or_the_institution() {
        let body = obj(json!({
            "account_id": "acc-1",
            "item_id": "item-other",
            "institution_id": "ins-other",
            "custom_name": "Everyday",
            "label": { "budget_id": null },
            "balances": { "current": 5 },
        }));
        let row = account_update_row(&test_user(), &body);
        let columns: Vec<&str> = row.keys().map(|column| column.as_str()).collect();
        assert_eq!(
            columns,
            ["custom_name", "label_budget_id", "balances_current", "raw"]
        );
    }

    #[tokio::test]
    async fn delete_accounts_answers_no_ids_without_a_query() {
        assert_eq!(delete_accounts(&test_user(), &[]).await.unwrap(), 0);
    }

    /// What hangs off one account: the ids of its rows, by table.
    struct Holdings {
        account_id: String,
        transaction_id: String,
        investment_transaction_id: String,
        split_transaction_id: String,
        balance_snapshot_id: String,
        holding_snapshot_id: String,
        holding_id: String,
    }

    async fn insert(table: &Table, row: Json) -> Obj {
        table
            .insert(&obj(row), Some(&["*"]), false)
            .await
            .unwrap()
            .unwrap()
    }

    /// An account of `owner` with one row of each kind that hangs off it.
    async fn account_with_everything(owner: &MaskedUser) -> Holdings {
        let (user_id, account_id) = (owner.user_id.as_str(), unique("acc"));
        let date = "2026-03-05";
        insert(&account::TABLE, json!({ "account_id": account_id, "user_id": user_id, "item_id": "item-1", "institution_id": "ins-1" })).await;
        let transaction_id = unique("tx");
        insert(&transaction::TABLE, json!({ "transaction_id": transaction_id, "user_id": user_id, "account_id": account_id, "date": date })).await;
        let investment_transaction_id = unique("itx");
        let investment = json!({ "investment_transaction_id": investment_transaction_id, "user_id": user_id, "account_id": account_id, "date": date });
        insert(&investment_transaction::TABLE, investment).await;
        let split = json!({ "user_id": user_id, "transaction_id": transaction_id, "account_id": account_id, "date": date });
        let split_transaction_id = insert(&split_transaction::TABLE, split).await
            ["split_transaction_id"]
            .as_str()
            .unwrap()
            .to_string();
        let (balance_snapshot_id, holding_snapshot_id) = (unique("snap"), unique("snap"));
        let at = "2026-03-05T00:00:00Z";
        let balance = json!({ "snapshot_id": balance_snapshot_id, "user_id": user_id, "snapshot_date": at, "snapshot_type": "account_balance", "account_id": account_id });
        insert(&snapshot::TABLE, balance).await;
        let holding_snapshot = json!({
            "snapshot_id": holding_snapshot_id, "user_id": user_id, "snapshot_date": at, "snapshot_type": "holding",
            "holding_account_id": account_id, "holding_security_id": "sec-1",
        });
        insert(&snapshot::TABLE, holding_snapshot).await;
        let holding_id = unique("hold");
        insert(&holding::TABLE, json!({ "holding_id": holding_id, "user_id": user_id, "account_id": account_id, "security_id": "sec-1" })).await;
        Holdings {
            account_id,
            transaction_id,
            investment_transaction_id,
            split_transaction_id,
            balance_snapshot_id,
            holding_snapshot_id,
            holding_id,
        }
    }

    /// Whether each row of `rows` is deleted, account first.
    async fn deleted(rows: &Holdings) -> Vec<bool> {
        vec![
            is_deleted(&account::TABLE, &rows.account_id).await,
            is_deleted(&transaction::TABLE, &rows.transaction_id).await,
            is_deleted(
                &investment_transaction::TABLE,
                &rows.investment_transaction_id,
            )
            .await,
            is_deleted(&split_transaction::TABLE, &rows.split_transaction_id).await,
            is_deleted(&snapshot::TABLE, &rows.balance_snapshot_id).await,
            is_deleted(&snapshot::TABLE, &rows.holding_snapshot_id).await,
            is_deleted(&holding::TABLE, &rows.holding_id).await,
        ]
    }

    async fn pair(owner: &MaskedUser, transaction_id_a: &str, transaction_id_b: &str) -> String {
        let pair_id = uuid::Uuid::new_v4().to_string();
        let row = json!({
            "pair_id": pair_id, "user_id": owner.user_id, "transaction_id_a": transaction_id_a,
            "transaction_id_b": transaction_id_b, "status": "suggested",
        });
        insert(&transaction_pair::TABLE, row).await;
        backdate(&transaction_pair::TABLE, &pair_id).await;
        pair_id
    }

    #[test]
    fn delete_accounts_soft_deletes_each_account_with_everything_it_holds() {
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
            let (a, b, kept) = (
                account_with_everything(&ann).await,
                account_with_everything(&ann).await,
                account_with_everything(&ann).await,
            );
            backdate(&account::TABLE, &a.account_id).await;
            // A pair names a deleted account's transaction on either side, or neither.
            let pair_a = pair(&ann, &a.transaction_id, &kept.transaction_id).await;
            let pair_b = pair(&ann, &kept.transaction_id, &b.transaction_id).await;
            let pair_kept = pair(&ann, &kept.transaction_id, &kept.transaction_id).await;

            // Someone outside the group deletes nothing.
            assert_eq!(
                delete_accounts(&cy, std::slice::from_ref(&a.account_id))
                    .await
                    .unwrap(),
                0
            );
            assert_eq!(deleted(&a).await, [false; 7]);

            // Bob, in Ann's group, deletes two of her accounts.
            let ids = [
                a.account_id.clone(),
                b.account_id.clone(),
                "acc-that-does-not-exist".to_string(),
            ];
            assert_eq!(delete_accounts(&bob, &ids).await.unwrap(), 2);
            // Account-balance snapshots name the account in `account_id`,
            // holding snapshots in `holding_account_id`: both are deleted.
            assert_eq!(deleted(&a).await, [true; 7]);
            assert_eq!(deleted(&b).await, [true; 7]);
            assert_eq!(deleted(&kept).await, [false; 7]);
            assert!(is_deleted(&transaction_pair::TABLE, &pair_a).await);
            assert!(is_deleted(&transaction_pair::TABLE, &pair_b).await);
            assert!(!is_deleted(&transaction_pair::TABLE, &pair_kept).await);
            // The `updated` bump is what lets a delta sync deliver the tombstones.
            let updated = |row: Obj| row["updated"].as_str().unwrap().to_string();
            assert!(
                updated(stored(&account::TABLE, &a.account_id).await).as_str()
                    > "2001-01-01T00:00:00.000Z"
            );
            assert!(
                updated(stored(&transaction_pair::TABLE, &pair_a).await).as_str()
                    > "2001-01-01T00:00:00.000Z"
            );
            assert_eq!(
                updated(stored(&transaction_pair::TABLE, &pair_kept).await),
                "2001-01-01T00:00:00.000Z"
            );
        })
    }
}
