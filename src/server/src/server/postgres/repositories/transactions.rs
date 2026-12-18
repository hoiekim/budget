use std::collections::HashSet;

use futures::stream::BoxStream;
use futures::StreamExt;
use hoie_database_client::{call, coalesce, col, max, val, Func, KeyRange, Query, Type};
use serde_json::json;

use super::budgets::get_owned_label_ids;
use crate::filters;
use crate::server::postgres::database::shared_with;
use crate::js::{number_to_string, to_js_string, truthy, Json, JsDate, Obj};
use crate::server::logger;
use crate::server::postgres::client::{pool, Executor};
use crate::server::postgres::database::{
    error_result, no_change_result, refused_result, success_result, DateRange, Filters, QueryData, SearchFilters, UpsertResult,
};
use crate::server::postgres::models::{
    investment_transaction, split_transaction, transaction, transaction_pair, MaskedUser, Row, UpdateArgs, STREAM_BATCH_SIZE,
};

#[derive(Clone, Debug, Default)]
pub struct SearchTransactionsOptions {
    pub account_id: Option<String>,
    /// Read by no query.
    pub account_ids: Option<Vec<String>>,
    /// Bounds `updated`, not `date`: a search by dates is a delta read.
    pub start_date: Option<String>,
    pub end_date: Option<String>,
    /// Applies to transactions only; investment transactions are never pending.
    pub pending: Option<bool>,
    /// When true, soft-deleted (`is_deleted = TRUE`) rows are INCLUDED in
    /// the response so the client can treat them as tombstones and evict
    /// them from its local cache (IDB + in-memory dict). Defaults to
    /// `false`: consumers that filter to active-only rows (the engine,
    /// the sync-plaid delta computation) keep their previous behavior.
    pub include_deleted: bool,
}

/// A (partial) `JSONTransaction` that names its `transaction_id`.
pub type PartialTransaction = Obj;

/// What a delete reports: how many rows it soft-deleted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Deleted {
    pub deleted: u64,
}

impl Deleted {
    pub fn to_json(&self) -> Json {
        json!({ "deleted": self.deleted })
    }
}

/// A row's id as an `UpsertResult` carries it. The callers hand over ids
/// that are strings; any other value is written as `String(value)`, and
/// one that is missing as the empty string.
pub(super) fn id_of(tx: &Obj, key: &str) -> String {
    match tx.get(key) {
        Some(Json::String(id)) => id.clone(),
        Some(other) => to_js_string(other),
        None => String::new(),
    }
}

/// `{ [name]: tx[key] }` as a logging context: empty when the row has no such id.
pub(super) fn id_context(name: &str, tx: &Obj, key: &str) -> Obj {
    let mut context = Obj::new();
    if let Some(id) = tx.get(key) {
        context.insert(name.to_string(), id.clone());
    }
    context
}

/// `start || end ? { column, start, end } : undefined`.
pub(super) fn date_range(column: &str, start: Option<&str>, end: Option<&str>) -> Option<DateRange> {
    let given = |bound: Option<&str>| bound.is_some_and(|text| !text.is_empty());
    (given(start) || given(end)).then(|| DateRange {
        column: column.to_string(),
        start: start.map(str::to_string),
        end: end.map(str::to_string),
    })
}

/// `new Date().toISOString().split("T")[0]`: today's date in UTC.
pub(super) fn utc_today() -> String {
    let now = JsDate::now().to_iso_string().unwrap_or_default();
    now.split('T').next().unwrap_or_default().to_string()
}

/// One past the highest `Unknown_N` a `MAX(…) AS max` row reports; 1 when
/// the row is missing or its `max` is not a finite number.
pub(super) fn next_unknown_index(row: Option<&Obj>) -> f64 {
    let current_max = row.and_then(|row| row.get("max")).and_then(|max| max.as_f64()).unwrap_or(0.0);
    (if current_max.is_finite() { current_max } else { 0.0 }) + 1.0
}

fn ids_of(ids: &[String]) -> Vec<Json> {
    ids.iter().map(|id| json!(id)).collect()
}

pub async fn get_transaction(user: &MaskedUser, transaction_id: &str) -> anyhow::Result<Option<Json>> {
    let model = transaction::TABLE
        .query_one(filters! { "user_id" => shared_with(user), "transaction_id" => transaction_id })
        .await?;
    Ok(model.map(|row| transaction::to_json(&row)))
}

/// The two streams `search_transactions` returns, each yielding one batch of JSON rows at a time.
pub struct TransactionBatches {
    pub transactions: BoxStream<'static, anyhow::Result<Vec<Json>>>,
    pub investment_transactions: BoxStream<'static, anyhow::Result<Vec<Json>>>,
}

/// Every batch of rows as its models' JSON.
fn to_json_batches(
    batches: BoxStream<'static, anyhow::Result<Vec<Row>>>,
    to_json: fn(&Row) -> Json,
) -> BoxStream<'static, anyhow::Result<Vec<Json>>> {
    batches.map(move |models| models.map(|models| models.iter().map(to_json).collect())).boxed()
}

fn search_query_options(options: &SearchTransactionsOptions) -> SearchFilters {
    SearchFilters {
        date_range: date_range("updated", options.start_date.as_deref(), options.end_date.as_deref()),
        exclude_deleted: Some(!options.include_deleted),
        ..Default::default()
    }
}

/// `{ user_id, account_id }`: what both reads of a search filter by.
fn search_investment_transaction_filters(user: &MaskedUser, options: &SearchTransactionsOptions) -> Filters {
    let mut filters = filters! { "user_id" => shared_with(user) };
    if let Some(account_id) = &options.account_id {
        filters.extend(filters! { "account_id" => account_id.as_str() });
    }
    filters
}

/// `{ user_id, account_id, pending }`: only transactions are ever pending.
fn search_transaction_filters(user: &MaskedUser, options: &SearchTransactionsOptions) -> Filters {
    let mut filters = search_investment_transaction_filters(user, options);
    if let Some(pending) = options.pending {
        filters.extend(filters! { "pending" => pending });
    }
    filters
}

/// The user's transactions and investment transactions in primary-key order,
/// read and yielded one batch at a time. Nothing is queried until the caller
/// starts reading a stream.
pub fn search_transactions(user: &MaskedUser, options: &SearchTransactionsOptions) -> TransactionBatches {
    let query_options = search_query_options(options);
    let transactions =
        transaction::TABLE.query_in_batches(search_transaction_filters(user, options), query_options.clone(), STREAM_BATCH_SIZE);
    let investment_transactions = investment_transaction::TABLE.query_in_batches(
        search_investment_transaction_filters(user, options),
        query_options,
        STREAM_BATCH_SIZE,
    );
    TransactionBatches {
        transactions: to_json_batches(transactions, transaction::to_json),
        investment_transactions: to_json_batches(investment_transactions, investment_transaction::to_json),
    }
}

pub async fn search_transactions_by_id(user: &MaskedUser, transaction_ids: &[String]) -> anyhow::Result<Vec<Json>> {
    if transaction_ids.is_empty() {
        return Ok(Vec::new());
    }
    let models = transaction::TABLE.query_by_ids(&ids_of(transaction_ids), &[("user_id", shared_with(user))]).await?;
    Ok(models.iter().map(transaction::to_json).collect())
}

/// Never fails: a transaction that cannot be written is logged and reported with status 500.
pub async fn upsert_transactions(user: &MaskedUser, transactions: &[Obj], client: Option<&dyn Executor>) -> Vec<UpsertResult> {
    let mut results = Vec::new();
    for tx in transactions {
        let id = id_of(tx, "transaction_id");
        let row = transaction::from_json(tx, &user.user_id);
        match transaction::TABLE.upsert(&row, None, client, None).await {
            Ok(_) => results.push(success_result(&id, Some(1))),
            Err(error) => {
                logger::error("Failed to upsert transaction", Some(&id_context("transactionId", tx, "transaction_id")), Some(&error));
                results.push(error_result(&id));
            }
        }
    }
    results
}

/// The ids, under `label[key]`, the transactions name: the strings that are not empty.
fn label_ids(transactions: &[PartialTransaction], key: &str) -> Vec<String> {
    transactions
        .iter()
        .filter_map(|tx| tx.get("label")?.get(key)?.as_str())
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .collect()
}

/// Whether the transaction's label names a budget or a category outside the owned ones.
fn names_unowned_label(tx: &PartialTransaction, budget_ids: &HashSet<String>, category_ids: &HashSet<String>) -> bool {
    let label = tx.get("label");
    let unowned = |key: &str, owned: &HashSet<String>| match label.and_then(|label| label.get(key)) {
        Some(id) if truthy(id) => !id.as_str().is_some_and(|id| owned.contains(id)),
        _ => false,
    };
    unowned("budget_id", budget_ids) || unowned("category_id", category_ids)
}

/// The columns an update of `tx` sets: never its id, its owner, its account or
/// its origin. Provenance is fixed at creation; the delete gate and sync removal
/// both key on it.
fn update_row(tx: &PartialTransaction, user_id: &str) -> QueryData {
    let mut row = transaction::from_json(tx, user_id);
    row.shift_remove("transaction_id");
    row.shift_remove("user_id");
    row.shift_remove("account_id");
    row.shift_remove("source");
    row
}

pub async fn update_transactions(user: &MaskedUser, transactions: &[PartialTransaction]) -> anyhow::Result<Vec<UpsertResult>> {
    if transactions.is_empty() {
        return Ok(Vec::new());
    }
    let mut results = Vec::new();

    let owned =
        get_owned_label_ids(user, &label_ids(transactions, "budget_id"), &label_ids(transactions, "category_id")).await?;

    for tx in transactions {
        let id = id_of(tx, "transaction_id");
        if names_unowned_label(tx, &owned.budget_ids, &owned.category_ids) {
            results.push(refused_result(&id));
            continue;
        }
        let row = update_row(tx, &user.user_id);

        // Soft-deleted rows keep their primary key but are invisible to every
        // read. Updating one would report a change no user can see; excluding
        // them here keeps "update" and "reachable" in agreement.
        let updated = transaction::TABLE
            .update(
                tx.get("transaction_id").unwrap_or(&Json::Null),
                &row,
                UpdateArgs { user_id: Some(shared_with(user)), exclude_deleted: Some(true), ..Default::default() },
            )
            .await;
        match updated {
            Ok(Some(_)) => results.push(success_result(&id, Some(1))),
            Ok(None) => results.push(no_change_result(&id)),
            Err(error) => {
                logger::error("Failed to update transaction", Some(&id_context("transactionId", tx, "transaction_id")), Some(&error));
                results.push(error_result(&id));
            }
        }
    }
    Ok(results)
}

/// Queries the highest `Unknown_N` name for the user on `transactions` and
/// returns `N + 1`: the shell mint gets a spot-in-the-list identifier the
/// user can recognize and clean up later. Soft-deleted rows count too so a
/// later undelete can't collide.
async fn next_unknown_tx_index(user_id: &str) -> anyhow::Result<f64> {
    // Postgres matched `^Unknown_[0-9]+$` and cast the digits. With no
    // regular expressions, the name is the prefix (`like`, its underscore
    // escaped) followed by one or more characters that are all digits
    // (nothing is left once each digit is replaced away), and the digits are
    // read as a BIGINT where Postgres read an INTEGER: a number past
    // INTEGER's range, which Postgres refused, counts here, and one past
    // BIGINT's is skipped.
    let digits = col("name").substr(9, col("name").length());
    let only_digits = (0..10).fold(digits.clone(), |rest, digit| {
        call(Func::Replace, [rest, val(digit.to_string()), val("")])
    });
    let highest = Query::table("transactions")
        .index(
            "idx_transactions_user_id_transaction_id",
            KeyRange::eq([val(transaction::TABLE.value("user_id", &json!(user_id))?)]),
        )
        .filter(col("name").like("Unknown\\_%"))
        .filter(col("name").length().gt(8))
        .filter(only_digits.eq(""))
        .select("max", coalesce([max(digits.try_cast(Type::Int)), val(0)]));
    let result = pool().query(highest).await?;
    Ok(next_unknown_index(result.rows.first()))
}

#[derive(Clone, Debug, Default)]
pub struct CreateManualTransactionInput {
    pub account_id: String,
    pub iso_currency_code: Option<String>,
}

fn manual_transaction_row(
    user_id: &str,
    input: &CreateManualTransactionInput,
    transaction_id: &str,
    index: f64,
    date: &str,
) -> QueryData {
    let mut tx = Obj::new();
    tx.insert("transaction_id".into(), json!(transaction_id));
    tx.insert("account_id".into(), json!(input.account_id));
    tx.insert("name".into(), json!(format!("Unknown_{}", number_to_string(index))));
    tx.insert("amount".into(), json!(0));
    tx.insert("iso_currency_code".into(), json!(input.iso_currency_code));
    tx.insert("date".into(), json!(date));
    tx.insert("pending".into(), json!(false));
    tx.insert("source".into(), json!("manual"));
    transaction::from_json(&tx, user_id)
}

/// Inserts a shell `transactions` row for the user to fill in on the
/// detail page. Callers gate `account_id` on `items.provider === MANUAL`
/// so we don't accidentally create a duplicate manual row against a
/// Plaid-synced account. `None` when the row could not be written.
pub async fn create_manual_transaction(user: &MaskedUser, input: &CreateManualTransactionInput) -> anyhow::Result<Option<Json>> {
    let transaction_id = format!("manual-{}", uuid::Uuid::new_v4());
    let index = next_unknown_tx_index(&user.user_id).await?;
    let row = manual_transaction_row(&user.user_id, input, &transaction_id, index, &utc_today());
    let created = async {
        let Some(result) = transaction::TABLE.insert(&row, Some(&["*"]), false).await? else { return Ok(None) };
        anyhow::Ok(Some(transaction::to_json(&transaction::TABLE.validate(result)?)))
    };
    match created.await {
        Ok(created) => Ok(created),
        Err(error) => {
            logger::error(
                "Failed to create manual transaction",
                Some(&crate::ctx! { "transaction_id": transaction_id, "account_id": input.account_id }),
                Some(&error),
            );
            Ok(None)
        }
    }
}

/// Soft-deletes every pair that references a transaction on one of `account_ids`.
///
/// A pair joins `transactions` by id, so a cascade that only knows accounts has
/// to travel through them. Left live, the surviving half stays bundled as a
/// transfer to an account that no longer exists, the detection engine treats it
/// as already-paired and will not re-suggest it, and an untouched `updated`
/// keeps any delta sync from correcting the client.
///
/// Call this AFTER the caller's `transactions` soft-delete. In one exclusive
/// transaction with it, nothing else writes in between; where the two are not
/// one transaction, a `pair_transactions` that runs between them either finds
/// the transactions deleted or mints its pair before this cascade, which
/// then catches it.
///
/// Both join columns, one statement each, whatever the account count.
pub async fn soft_delete_transaction_pairs_by_accounts(
    user: &MaskedUser,
    account_ids: &[String],
    client: Option<&dyn Executor>,
) -> anyhow::Result<()> {
    let match_values = ids_of(account_ids);
    for column in ["transaction_id_a", "transaction_id_b"] {
        transaction_pair::TABLE
            .bulk_soft_delete_by_related_column(
                column,
                transaction::TABLE.name,
                "transaction_id",
                "account_id",
                &match_values,
                Some(shared_with(user)),
                client,
            )
            .await?;
    }
    Ok(())
}

pub async fn delete_transactions(user: &MaskedUser, transaction_ids: &[String], client: Option<&dyn Executor>) -> anyhow::Result<Deleted> {
    if transaction_ids.is_empty() {
        return Ok(Deleted { deleted: 0 });
    }
    let ids = ids_of(transaction_ids);
    let any_of_ids = Json::Array(ids.clone());

    // Soft-delete splits attached to each transaction (existing cascade).
    split_transaction::TABLE.bulk_soft_delete_by_column("transaction_id", &any_of_ids, Some(shared_with(user)), client).await?;

    // Cascade to transaction_pairs: a pair that references any soft-deleted
    // transaction must itself be soft-deleted, otherwise the surviving
    // counterpart stays "stuck" paired with a ghost: the engine sees it
    // as already-paired and refuses to suggest a new candidate. Plaid
    // pending+settled duplicates hit this path. Two UPDATEs per cascade
    // (one per join column) instead of 2N for N transactions.
    transaction_pair::TABLE.bulk_soft_delete_by_column("transaction_id_a", &any_of_ids, Some(shared_with(user)), client).await?;
    transaction_pair::TABLE.bulk_soft_delete_by_column("transaction_id_b", &any_of_ids, Some(shared_with(user)), client).await?;

    let deleted = transaction::TABLE.bulk_soft_delete(&ids, &[("user_id", shared_with(user))], client).await?;
    Ok(Deleted { deleted })
}

/// The dates a search by account is bounded to: `range?: { start?: Date; end?: Date }`.
#[derive(Clone, Copy, Debug, Default)]
pub struct TransactionDateRange {
    pub start: Option<JsDate>,
    pub end: Option<JsDate>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SearchTransactionsByAccountIdOptions {
    pub include_deleted: bool,
}

/// What `search_transactions_by_account_id` returns.
#[derive(Clone, Debug, Default)]
pub struct AccountTransactions {
    pub transactions: Vec<Json>,
    pub investment_transactions: Vec<Json>,
}

impl AccountTransactions {
    pub fn to_json(&self) -> Json {
        json!({ "transactions": self.transactions, "investment_transactions": self.investment_transactions })
    }
}

/// A `Date` bound as the query takes it: its UTC day,
/// `toISOString().split("T")[0]`. An invalid date goes to the database as
/// `Invalid Date`, and the database refuses it.
fn date_bound(date: JsDate) -> String {
    match date.to_iso_string() {
        Some(iso) => iso.split('T').next().unwrap_or_default().to_string(),
        None => "Invalid Date".to_string(),
    }
}

pub async fn search_transactions_by_account_id(
    user: &MaskedUser,
    account_ids: &[String],
    range: &TransactionDateRange,
    options: &SearchTransactionsByAccountIdOptions,
) -> anyhow::Result<AccountTransactions> {
    search_transactions_by_account_id_on(pool(), user, account_ids, range, options).await
}

/// The search on a given executor: the pool, or a test's stand-in for it.
async fn search_transactions_by_account_id_on(
    executor: &dyn Executor,
    user: &MaskedUser,
    account_ids: &[String],
    range: &TransactionDateRange,
    options: &SearchTransactionsByAccountIdOptions,
) -> anyhow::Result<AccountTransactions> {
    if account_ids.is_empty() {
        return Ok(AccountTransactions::default());
    }

    let date_range = if range.start.is_some() || range.end.is_some() {
        Some(DateRange {
            column: "date".to_string(),
            start: range.start.map(date_bound),
            end: range.end.map(date_bound),
        })
    } else {
        None
    };

    let query_options = SearchFilters {
        in_filters: vec![("account_id".to_string(), ids_of(account_ids))],
        date_range,
        order_by: Some("date DESC".to_string()),
        exclude_deleted: Some(!options.include_deleted),
        ..Default::default()
    };

    // Both reads are issued and run to their end, as under `Promise.all`,
    // whether or not the other fails.
    let (tx_models, inv_models) = futures::join!(
        transaction::TABLE.query(filters! { "user_id" => shared_with(user) }, query_options.clone(), Some(executor)),
        investment_transaction::TABLE.query(filters! { "user_id" => shared_with(user) }, query_options, Some(executor)),
    );

    Ok(AccountTransactions {
        transactions: tx_models?.iter().map(transaction::to_json).collect(),
        investment_transactions: inv_models?.iter().map(investment_transaction::to_json).collect(),
    })
}

/// A page of the live transactions on `account_ids` of `user`'s sharing
/// group dated `start` to `end` (`YYYY-MM-DD`, both included), newest first
/// and then by id, so every page is cut from the same order: `limit` of
/// them after `offset`, or all of them from `offset` when `limit` is `None`.
pub async fn page_transactions_by_account_id(
    user: &MaskedUser,
    account_ids: &[String],
    start: &str,
    end: &str,
    limit: Option<i64>,
    offset: i64,
) -> anyhow::Result<Vec<Json>> {
    if account_ids.is_empty() {
        return Ok(Vec::new());
    }
    let options = SearchFilters {
        in_filters: vec![("account_id".to_string(), ids_of(account_ids))],
        date_range: Some(DateRange { column: "date".to_string(), start: Some(start.to_string()), end: Some(end.to_string()) }),
        order_by: Some("date DESC, transaction_id DESC".to_string()),
        limit,
        offset: (offset > 0).then_some(offset),
        ..Default::default()
    };
    let models = transaction::TABLE.query(filters! { "user_id" => shared_with(user) }, options, None).await?;
    Ok(models.iter().map(transaction::to_json).collect())
}

/// What the repositories' tests share.
#[cfg(test)]
pub(crate) mod testing {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use async_trait::async_trait;
    use hoie_database_client::{val, Query};
    use serde_json::json;

    use crate::js::{Json, Obj};
    use crate::server::postgres::client::{pool, Executor, QueryResult, Statement};
    use crate::server::postgres::models::{
        account, investment_transaction, sharing, split_transaction, transaction, transaction_pair,
        user as users, MaskedUser, Table,
    };

    pub fn user(user_id: &str) -> MaskedUser {
        MaskedUser { user_id: user_id.to_string(), username: "hoie".to_string() }
    }

    /// A user whose id is a uuid, in no database: for statements a fake
    /// executor answers (an owner that is not a uuid is refused, 22P02,
    /// before anything is sent).
    pub fn uuid_user() -> MaskedUser {
        user(&uuid::Uuid::new_v4().to_string())
    }

    /// The object a `json!` literal wrote.
    pub fn obj(value: Json) -> Obj {
        match value {
            Json::Object(map) => map,
            other => panic!("not an object: {other}"),
        }
    }

    enum Answer {
        Result { rows: Vec<Obj>, row_count: u64 },
        Failure(&'static str),
    }

    /// An executor that records each statement and answers the statements in
    /// the order they arrive with what the test scripted; with nothing left
    /// scripted, with no rows and a row count of 0.
    #[derive(Default)]
    pub struct FakeExecutor {
        calls: Mutex<Vec<Statement>>,
        answers: Mutex<VecDeque<Answer>>,
    }

    impl FakeExecutor {
        pub fn new() -> Self {
            FakeExecutor::default()
        }

        fn script(self, answer: Answer) -> Self {
            self.answers.lock().unwrap().push_back(answer);
            self
        }

        /// The next statement resolves to these rows, counted.
        pub fn rows(self, rows: Vec<Json>) -> Self {
            let rows: Vec<Obj> = rows.into_iter().map(obj).collect();
            let row_count = rows.len() as u64;
            self.script(Answer::Result { rows, row_count })
        }

        /// The next statement resolves to no rows and this row count.
        pub fn count(self, row_count: u64) -> Self {
            self.script(Answer::Result { rows: Vec::new(), row_count })
        }

        /// The next statement fails with this message.
        pub fn failure(self, message: &'static str) -> Self {
            self.script(Answer::Failure(message))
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
            match self.answers.lock().unwrap().pop_front() {
                Some(Answer::Result { rows, row_count }) => Ok(QueryResult { rows, row_count: Some(row_count) }),
                Some(Answer::Failure(message)) => Err(anyhow::anyhow!(message)),
                None => Ok(QueryResult { rows: Vec::new(), row_count: Some(0) }),
            }
        }
    }

    /// An id of this test's own, so tests can share the test database.
    pub fn unique_id(prefix: &str) -> String {
        format!("{prefix}-{}", uuid::Uuid::new_v4().simple())
    }

    /// A new user of the test database.
    pub async fn new_user() -> MaskedUser {
        let username = unique_id("user");
        let row = users::TABLE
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

    /// Puts `members` in one new sharing group, as accepting invitations does.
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

    /// A new account of `owner`'s, hidden when `hide`.
    pub async fn new_account(owner: &MaskedUser, hide: bool) -> String {
        let account_id = unique_id("acc");
        let row = json!({ "account_id": account_id, "user_id": owner.user_id, "item_id": "item", "institution_id": "ins", "hide": hide });
        account::TABLE.insert(&obj(row), None, false).await.unwrap();
        account_id
    }

    /// Inserts `row` over `defaults` and returns the row's primary key.
    async fn insert(table: &Table, defaults: Json, row: Json) -> String {
        let mut data = obj(defaults);
        data.extend(obj(row));
        table.insert(&data, None, false).await.unwrap();
        data[table.primary_key].as_str().unwrap().to_string()
    }

    /// A new transaction of `owner`'s on `account_id`: `columns` over a named one of 5.50 on 2026-03-01.
    pub async fn new_transaction(owner: &MaskedUser, account_id: &str, columns: Json) -> String {
        let defaults = json!({
            "transaction_id": unique_id("tx"),
            "user_id": owner.user_id,
            "account_id": account_id,
            "name": "Coffee",
            "amount": 5.5,
            "date": "2026-03-01",
        });
        insert(&transaction::TABLE, defaults, columns).await
    }

    /// A new investment transaction of `owner`'s on `account_id`, `columns` over one on 2026-03-01.
    pub async fn new_investment_transaction(
        owner: &MaskedUser,
        account_id: &str,
        columns: Json,
    ) -> String {
        let defaults = json!({
            "investment_transaction_id": unique_id("inv"),
            "user_id": owner.user_id,
            "account_id": account_id,
            "date": "2026-03-01",
        });
        insert(&investment_transaction::TABLE, defaults, columns).await
    }

    /// A new split of `owner`'s of `transaction_id`, `columns` over one on 2026-03-01.
    pub async fn new_split(owner: &MaskedUser, transaction_id: &str, columns: Json) -> String {
        let defaults = json!({
            "split_transaction_id": uuid::Uuid::new_v4().to_string(),
            "user_id": owner.user_id,
            "transaction_id": transaction_id,
            "account_id": "acc",
            "date": "2026-03-01",
        });
        insert(&split_transaction::TABLE, defaults, columns).await
    }

    /// A new pair of `owner`'s of the two transactions, `columns` over a suggested one.
    pub async fn new_pair(
        owner: &MaskedUser,
        transaction_id_a: &str,
        transaction_id_b: &str,
        columns: Json,
    ) -> String {
        let defaults = json!({
            "pair_id": uuid::Uuid::new_v4().to_string(),
            "user_id": owner.user_id,
            "transaction_id_a": transaction_id_a,
            "transaction_id_b": transaction_id_b,
            "status": "suggested",
        });
        insert(&transaction_pair::TABLE, defaults, columns).await
    }

    /// The row of `table` whose primary key is `id`, deleted or not.
    pub async fn row_of(table: &Table, id: &str) -> Option<Obj> {
        let key = val(table.value(table.primary_key, &json!(id)).unwrap());
        pool()
            .query(Query::table(table.name).key([key]))
            .await
            .unwrap()
            .rows
            .into_iter()
            .next()
    }

    /// Whether the row of `table` whose primary key is `id` is soft-deleted.
    pub async fn is_deleted(table: &Table, id: &str) -> bool {
        row_of(table, id).await.expect("the row is there")["is_deleted"] == json!(true)
    }
}

#[cfg(test)]
mod tests {
    use futures::TryStreamExt;
    use serde_json::json;

    use super::testing::{
        is_deleted, new_investment_transaction, new_pair, new_split, new_transaction, new_user,
        obj, row_of, share, unique_id, user, uuid_user, FakeExecutor,
    };
    use super::*;
    use crate::server::postgres::client::{sqlstate, test_database};

    /// Every row of a stream of batches.
    async fn read_all(batches: BoxStream<'static, anyhow::Result<Vec<Json>>>) -> Vec<Json> {
        batches.try_concat().await.unwrap()
    }

    /// The `key` of each row, in order.
    fn ids_of_rows(rows: &[Json], key: &str) -> Vec<String> {
        rows.iter()
            .map(|row| row[key].as_str().unwrap().to_string())
            .collect()
    }

    fn sorted(mut ids: Vec<String>) -> Vec<String> {
        ids.sort();
        ids
    }

    /// The ids of the transactions and the investment transactions a search reads.
    async fn search(
        user: &MaskedUser,
        options: &SearchTransactionsOptions,
    ) -> (Vec<String>, Vec<String>) {
        let batches = search_transactions(user, options);
        (
            ids_of_rows(&read_all(batches.transactions).await, "transaction_id"),
            ids_of_rows(
                &read_all(batches.investment_transactions).await,
                "investment_transaction_id",
            ),
        )
    }

    // "searchTransactions"

    #[test]
    fn a_search_reads_the_sharing_group_s_rows_and_no_one_else_s() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (me, partner, stranger) = (new_user().await, new_user().await, new_user().await);
            share(&[&me, &partner]).await;
            let mine = new_transaction(&me, "acc-1", json!({})).await;
            let theirs = new_transaction(&partner, "acc-2", json!({})).await;
            new_transaction(&stranger, "acc-3", json!({})).await;
            let my_investment = new_investment_transaction(&me, "acc-1", json!({})).await;
            let their_investment = new_investment_transaction(&partner, "acc-2", json!({})).await;
            new_investment_transaction(&stranger, "acc-3", json!({})).await;

            let (transactions, investment_transactions) =
                search(&me, &SearchTransactionsOptions::default()).await;
            assert_eq!(transactions, sorted(vec![mine, theirs]));
            assert_eq!(
                investment_transactions,
                sorted(vec![my_investment, their_investment])
            );
        })
    }

    #[test]
    fn a_delta_read_bounds_rows_by_when_they_changed_not_by_their_date() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let me = new_user().await;
            let changed = new_transaction(
                &me,
                "acc-1",
                json!({ "date": "2026-01-01", "updated": "2026-10-05T00:00:00Z" }),
            )
            .await;
            new_transaction(
                &me,
                "acc-1",
                json!({ "date": "2026-10-05", "updated": "2026-01-01T00:00:00Z" }),
            )
            .await;
            let investment_changed = new_investment_transaction(
                &me,
                "acc-1",
                json!({ "date": "2026-01-01", "updated": "2026-10-05T00:00:00Z" }),
            )
            .await;
            new_investment_transaction(
                &me,
                "acc-1",
                json!({ "date": "2026-10-05", "updated": "2026-01-01T00:00:00Z" }),
            )
            .await;

            let options = SearchTransactionsOptions {
                start_date: Some("2026-10-01T00:00:00.000Z".into()),
                ..Default::default()
            };
            assert_eq!(
                search(&me, &options).await,
                (vec![changed], vec![investment_changed])
            );
        })
    }

    #[test]
    fn soft_deleted_rows_are_included_only_when_asked_for_as_tombstones() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let me = new_user().await;
            let live = new_transaction(&me, "acc-1", json!({})).await;
            let deleted = new_transaction(&me, "acc-1", json!({ "is_deleted": true })).await;
            let investment_live = new_investment_transaction(&me, "acc-1", json!({})).await;
            let investment_deleted =
                new_investment_transaction(&me, "acc-1", json!({ "is_deleted": true })).await;

            assert_eq!(
                search(&me, &SearchTransactionsOptions::default()).await,
                (vec![live.clone()], vec![investment_live.clone()])
            );
            let with_tombstones = SearchTransactionsOptions {
                include_deleted: true,
                ..Default::default()
            };
            assert_eq!(
                search(&me, &with_tombstones).await,
                (
                    sorted(vec![live, deleted]),
                    sorted(vec![investment_live, investment_deleted])
                )
            );
        })
    }

    #[test]
    fn narrows_both_reads_to_an_account_when_one_is_given() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let me = new_user().await;
            let specific = new_transaction(&me, "acc-specific", json!({})).await;
            new_transaction(&me, "acc-other", json!({})).await;
            let investment_specific =
                new_investment_transaction(&me, "acc-specific", json!({})).await;
            new_investment_transaction(&me, "acc-other", json!({})).await;

            let options = SearchTransactionsOptions {
                account_id: Some("acc-specific".into()),
                ..Default::default()
            };
            assert_eq!(
                search(&me, &options).await,
                (vec![specific], vec![investment_specific])
            );
        })
    }

    #[test]
    fn only_the_transactions_read_takes_the_pending_filter() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let me = new_user().await;
            let settled = new_transaction(
                &me,
                "acc-1",
                json!({ "pending": false, "updated": "2026-10-01T00:00:00Z" }),
            )
            .await;
            new_transaction(
                &me,
                "acc-1",
                json!({ "pending": true, "updated": "2026-10-01T00:00:00Z" }),
            )
            .await;
            new_transaction(
                &me,
                "acc-1",
                json!({ "pending": false, "updated": "2026-11-02T00:00:00Z" }),
            )
            .await;
            let investment = new_investment_transaction(
                &me,
                "acc-1",
                json!({ "updated": "2026-10-01T00:00:00Z" }),
            )
            .await;
            new_investment_transaction(&me, "acc-1", json!({ "updated": "2026-11-02T00:00:00Z" }))
                .await;

            let options = SearchTransactionsOptions {
                pending: Some(false),
                end_date: Some("2026-11-01".into()),
                ..Default::default()
            };
            assert_eq!(
                search(&me, &options).await,
                (vec![settled], vec![investment])
            );
        })
    }

    // Building the streams needs neither a runtime nor a database: reading them does.
    #[test]
    fn nothing_is_queried_until_the_batches_are_read() {
        let batches = search_transactions(&user("usr-1"), &SearchTransactionsOptions::default());
        drop(batches);
    }

    #[test]
    fn a_date_range_needs_a_bound_that_is_not_empty() {
        assert!(date_range("updated", None, None).is_none());
        assert!(date_range("updated", Some(""), Some("")).is_none());
        let range = date_range("updated", Some(""), Some("2026-04-01")).unwrap();
        assert_eq!((range.column.as_str(), range.start.as_deref(), range.end.as_deref()), ("updated", Some(""), Some("2026-04-01")));
    }

    // "searchTransactionsById"

    #[tokio::test]
    async fn search_by_id_returns_empty_array_for_empty_input() {
        assert!(search_transactions_by_id(&user("usr-1"), &[]).await.unwrap().is_empty());
    }

    // "searchTransactionsByAccountId"

    /// The ids of the transactions and the investment transactions a search by account reads, in order.
    async fn search_by_account(
        user: &MaskedUser,
        accounts: &[String],
        range: &TransactionDateRange,
        options: SearchTransactionsByAccountIdOptions,
    ) -> anyhow::Result<(Vec<String>, Vec<String>)> {
        let found = search_transactions_by_account_id(user, accounts, range, &options).await?;
        Ok((
            ids_of_rows(&found.transactions, "transaction_id"),
            ids_of_rows(&found.investment_transactions, "investment_transaction_id"),
        ))
    }

    #[test]
    fn search_by_account_defaults_to_active_only_and_includes_deleted_rows_when_asked() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let me = new_user().await;
            let account = unique_id("acc");
            let live = new_transaction(&me, &account, json!({ "date": "2026-03-01" })).await;
            let deleted = new_transaction(
                &me,
                &account,
                json!({ "date": "2026-03-02", "is_deleted": true }),
            )
            .await;
            new_transaction(&me, "acc-other", json!({})).await;
            let investment_live =
                new_investment_transaction(&me, &account, json!({ "date": "2026-03-02" })).await;
            let investment_deleted = new_investment_transaction(
                &me,
                &account,
                json!({ "date": "2026-03-01", "is_deleted": true }),
            )
            .await;

            let accounts = [account];
            let range = TransactionDateRange::default();
            let active = search_by_account(&me, &accounts, &range, Default::default())
                .await
                .unwrap();
            assert_eq!(active, (vec![live.clone()], vec![investment_live.clone()]));

            // Newest first, the tombstones among them.
            let options = SearchTransactionsByAccountIdOptions {
                include_deleted: true,
            };
            let everything = search_by_account(&me, &accounts, &range, options)
                .await
                .unwrap();
            assert_eq!(
                everything,
                (
                    vec![deleted, live],
                    vec![investment_live, investment_deleted]
                )
            );
        })
    }

    #[test]
    fn search_by_account_returns_deleted_rows_as_their_json() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let me = new_user().await;
            let account = unique_id("acc");
            let deleted = new_transaction(&me, &account, json!({ "is_deleted": true })).await;
            let options = SearchTransactionsByAccountIdOptions {
                include_deleted: true,
            };
            let found = search_transactions_by_account_id(
                &me,
                &[account],
                &TransactionDateRange::default(),
                &options,
            )
            .await
            .unwrap();
            assert_eq!(found.transactions.len(), 1);
            assert_eq!(found.transactions[0]["transaction_id"], json!(deleted));
            assert_eq!(found.transactions[0]["is_deleted"], json!(true));
            assert!(found.investment_transactions.is_empty());
        })
    }

    #[tokio::test]
    async fn search_by_account_short_circuits_on_empty_account_ids_without_touching_the_db() {
        let executor = FakeExecutor::new();
        let result = search_transactions_by_account_id_on(
            &executor,
            &user("usr-1"),
            &[],
            &TransactionDateRange::default(),
            &SearchTransactionsByAccountIdOptions::default(),
        )
        .await
        .unwrap();
        assert_eq!(crate::js::json_stringify(&result.to_json()), r#"{"transactions":[],"investment_transactions":[]}"#);
        assert!(executor.calls().is_empty());
    }

    #[test]
    fn search_by_account_bounds_the_date_by_the_utc_day_of_each_end_of_the_range() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let me = new_user().await;
            let (first, second) = (unique_id("acc"), unique_id("acc"));
            new_transaction(&me, &first, json!({ "date": "2026-01-31" })).await;
            let start_day = new_transaction(&me, &first, json!({ "date": "2026-02-01" })).await;
            let middle = new_transaction(&me, &first, json!({ "date": "2026-02-15" })).await;
            let end_day = new_transaction(&me, &first, json!({ "date": "2026-03-01" })).await;
            new_transaction(&me, &first, json!({ "date": "2026-03-02" })).await;
            let other_account =
                new_transaction(&me, &second, json!({ "date": "2026-02-10" })).await;

            // 23:30 on the 31st in UTC-8 is the 1st in UTC.
            let range = TransactionDateRange {
                start: Some(JsDate::parse("2026-01-31T23:30:00-08:00")),
                end: Some(JsDate::parse("2026-03-01T00:00:00Z")),
            };
            let accounts = [first.clone(), second];
            let (transactions, _) = search_by_account(&me, &accounts, &range, Default::default())
                .await
                .unwrap();
            assert_eq!(
                transactions,
                vec![end_day, middle, other_account, start_day]
            );

            // One end alone bounds that side only; a date that is not one is refused.
            let range = TransactionDateRange {
                start: None,
                end: Some(JsDate::INVALID),
            };
            let error = search_by_account(&me, &accounts[..1], &range, Default::default())
                .await
                .unwrap_err();
            assert_eq!(sqlstate(&error).as_deref(), Some("22P02"));
        })
    }

    // "upsertTransactions"

    #[tokio::test]
    async fn upsert_returns_empty_array_for_empty_input() {
        let executor = FakeExecutor::new();
        assert!(upsert_transactions(&user("usr-1"), &[], Some(&executor)).await.is_empty());
        assert!(executor.calls().is_empty());
    }

    #[test]
    fn upsert_writes_each_transaction_and_rewrites_it_when_it_is_there() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let me = new_user().await;
            let id = unique_id("tx");
            let tx = |name: &str| {
                obj(json!({
                    "transaction_id": id,
                    "account_id": "acc-1",
                    "name": name,
                    "amount": 5.0,
                    "date": "2026-03-01",
                    "pending": false,
                    "merchant_name": null,
                    "iso_currency_code": "USD",
                }))
            };
            let result = upsert_transactions(&me, &[tx("Coffee")], None).await;
            assert_eq!(result.len(), 1);
            assert_eq!(
                (result[0].id.as_str(), result[0].status),
                (id.as_str(), 200)
            );
            let row = row_of(&transaction::TABLE, &id).await.unwrap();
            assert_eq!(
                (&row["user_id"], &row["name"], &row["amount"]),
                (&json!(me.user_id), &json!("Coffee"), &json!(5))
            );

            let result = upsert_transactions(&me, &[tx("Cafe")], None).await;
            assert_eq!(result[0].status, 200);
            assert_eq!(
                row_of(&transaction::TABLE, &id).await.unwrap()["name"],
                json!("Cafe")
            );
        })
    }

    #[tokio::test]
    async fn upsert_returns_an_error_result_on_query_failure_and_carries_on() {
        let executor = FakeExecutor::new().failure("DB error");
        let transactions = [
            obj(json!({ "transaction_id": "tx-bad", "account_id": "acc-1", "name": "Failed", "amount": 1.0, "date": "2026-03-01", "pending": false })),
            obj(json!({ "transaction_id": "tx-good", "account_id": "acc-1", "date": "2026-03-01" })),
        ];
        let result = upsert_transactions(&uuid_user(), &transactions, Some(&executor)).await;
        assert_eq!((result[0].id.as_str(), result[0].status), ("tx-bad", 500));
        assert_eq!((result[1].id.as_str(), result[1].status), ("tx-good", 200));
        assert_eq!(executor.calls().len(), 2);
    }

    // "updateTransactions"

    fn owned(ids: &[&str]) -> HashSet<String> {
        ids.iter().map(|id| id.to_string()).collect()
    }

    #[tokio::test]
    async fn update_returns_empty_array_for_empty_input() {
        assert!(update_transactions(&user("usr-1"), &[]).await.unwrap().is_empty());
    }

    #[test]
    fn update_never_sets_source() {
        for source in [json!("manual"), Json::Null, json!("x".repeat(21))] {
            let row = update_row(
                &obj(json!({ "transaction_id": "tx-1", "source": source, "amount": 4.5 })),
                "usr-1",
            );
            assert!(!row.contains_key("source"));
            assert_eq!(row["amount"], json!(4.5));

            let source_only = update_row(
                &obj(json!({ "transaction_id": "tx-1", "source": source })),
                "usr-1",
            );
            assert!(
                transaction::TABLE
                    .update_statement(&json!("tx-1"), &source_only, &[], true)
                    .unwrap()
                    .is_none()
            );
        }
    }

    #[test]
    fn update_preserves_caller_supplied_category_confidence_as_is() {
        let row = update_row(
            &obj(
                json!({ "transaction_id": "tx-2", "label": { "category_id": "cat-2", "category_confidence": 0.0 } }),
            ),
            "usr-1",
        );
        assert_eq!(row["label_category_confidence"], json!(0.0));
    }

    #[test]
    fn update_does_not_inject_confidence_when_the_caller_omits_it() {
        let row = update_row(
            &obj(json!({ "transaction_id": "tx-1", "label": { "category_id": "cat-1" } })),
            "usr-1",
        );
        assert_eq!(row["label_category_id"], json!("cat-1"));
        assert!(!row.contains_key("label_category_confidence"));
    }

    #[test]
    fn a_label_naming_a_budget_or_category_the_caller_does_not_own_is_refused() {
        let (budgets, categories) = (owned(&["bud-1"]), owned(&["cat-1", "cat-2"]));
        let refused = |label: Json| names_unowned_label(&obj(json!({ "transaction_id": "tx-3", "label": label })), &budgets, &categories);
        assert!(refused(json!({ "category_id": "someone-elses-cat" })));
        assert!(refused(json!({ "budget_id": "someone-elses-budget" })));
        assert!(refused(json!({ "budget_id": "bud-1", "category_id": "no-such-cat" })));
        // An id that is not a string is in no set of owned ids.
        assert!(refused(json!({ "budget_id": 5 })));
        assert!(refused(json!({ "category_id": ["cat-1"] })));

        assert!(!refused(json!({ "budget_id": "bud-1", "category_id": "cat-1" })));
        assert!(!refused(json!({ "category_id": "cat-2" })));
        // Clearing a label, or naming nothing, asks for no one's row.
        assert!(!refused(json!({ "budget_id": null, "category_id": null })));
        assert!(!refused(json!({ "budget_id": "", "category_id": "" })));
        assert!(!refused(json!({ "memo": "lunch" })));
        assert!(!refused(Json::Null));
        assert!(!refused(json!("cat-1")));
        assert!(!names_unowned_label(&obj(json!({ "transaction_id": "tx-3" })), &budgets, &categories));
    }

    #[test]
    fn the_ownership_lookup_asks_about_the_named_ids_only() {
        let transactions = [
            obj(json!({ "transaction_id": "a", "label": { "budget_id": "bud-1", "category_id": "cat-1" } })),
            obj(json!({ "transaction_id": "b", "label": { "budget_id": null, "category_id": "" } })),
            obj(json!({ "transaction_id": "c", "label": { "budget_id": 7, "category_id": "cat-1" } })),
            obj(json!({ "transaction_id": "d", "label": null })),
            obj(json!({ "transaction_id": "e", "label": "bud-9" })),
            obj(json!({ "transaction_id": "f" })),
        ];
        assert_eq!(label_ids(&transactions, "budget_id"), ["bud-1"]);
        assert_eq!(label_ids(&transactions, "category_id"), ["cat-1", "cat-1"]);
    }

    #[test]
    fn an_update_never_moves_a_transaction_to_another_account() {
        let row = update_row(
            &obj(
                json!({ "transaction_id": "tx-6", "account_id": "someone-elses-account", "name": "renamed" }),
            ),
            "usr-1",
        );
        assert!(!row.contains_key("account_id"));
        assert!(!row.contains_key("user_id"));
        assert!(!row.contains_key("transaction_id"));
        assert_eq!(row["name"], json!("renamed"));
    }

    #[test]
    fn an_update_that_names_no_column_is_no_statement() {
        let statement = |tx: Json| {
            transaction::TABLE
                .update_statement(&json!("tx-7"), &update_row(&obj(tx), "usr-1"), &[], true)
                .unwrap()
        };
        assert!(statement(json!({ "transaction_id": "tx-7" })).is_none());
        assert!(
            statement(json!({ "transaction_id": "tx-7", "account_id": "acc-2", "label": {} }))
                .is_none()
        );
    }

    #[test]
    fn an_update_writes_the_group_s_live_transactions_only() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (me, partner, stranger) = (new_user().await, new_user().await, new_user().await);
            share(&[&me, &partner]).await;
            let mine = new_transaction(&me, "acc-1", json!({})).await;
            let theirs = new_transaction(&partner, "acc-2", json!({})).await;
            let strangers = new_transaction(&stranger, "acc-3", json!({})).await;
            let deleted = new_transaction(&me, "acc-1", json!({ "is_deleted": true })).await;
            let rename = |id: &str| {
                obj(
                    json!({ "transaction_id": id, "account_id": "acc-elsewhere", "name": "renamed", "label": { "memo": "lunch" } }),
                )
            };
            let unowned_category = obj(
                json!({ "transaction_id": mine, "label": { "category_id": uuid::Uuid::new_v4().to_string() } }),
            );
            let nothing = obj(json!({ "transaction_id": mine, "account_id": "acc-elsewhere" }));

            let results = update_transactions(
                &me,
                &[
                    rename(&mine),
                    rename(&theirs),
                    rename(&strangers),
                    rename(&deleted),
                    unowned_category,
                    nothing,
                ],
            )
            .await
            .unwrap();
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
                    (mine.as_str(), 422),
                    (mine.as_str(), 304)
                ]
            );

            let row = row_of(&transaction::TABLE, &mine).await.unwrap();
            assert_eq!(
                (&row["name"], &row["label_memo"], &row["account_id"]),
                (&json!("renamed"), &json!("lunch"), &json!("acc-1"))
            );
            assert_eq!(row["label_category_id"], Json::Null);
            assert_eq!(
                row_of(&transaction::TABLE, &theirs).await.unwrap()["name"],
                json!("renamed")
            );
            assert_eq!(
                row_of(&transaction::TABLE, &strangers).await.unwrap()["name"],
                json!("Coffee")
            );
            assert_eq!(
                row_of(&transaction::TABLE, &deleted).await.unwrap()["name"],
                json!("Coffee")
            );
        })
    }

    // "createManualTransaction"

    #[test]
    fn a_manual_transaction_starts_as_a_named_zero_amount_shell() {
        let input = CreateManualTransactionInput { account_id: "acc-1".into(), iso_currency_code: None };
        let row = manual_transaction_row("usr-1", &input, "manual-1", 3.0, "2026-11-21");
        assert_eq!(
            crate::js::json_stringify(&Json::Object(row)),
            r#"{"user_id":"usr-1","transaction_id":"manual-1","account_id":"acc-1","name":"Unknown_3","amount":0,"iso_currency_code":null,"date":"2026-11-21","pending":false,"source":"manual","raw":{"transaction_id":"manual-1","account_id":"acc-1","name":"Unknown_3","amount":0,"iso_currency_code":null,"date":"2026-11-21","pending":false}}"#
        );
        let input = CreateManualTransactionInput { account_id: "acc-1".into(), iso_currency_code: Some("KRW".into()) };
        assert_eq!(manual_transaction_row("usr-1", &input, "manual-1", 1.0, "2026-11-21")["iso_currency_code"], json!("KRW"));
    }

    #[test]
    fn the_next_unknown_index_is_one_past_the_highest() {
        assert_eq!(next_unknown_index(Some(&obj(json!({ "max": 0 })))), 1.0);
        assert_eq!(next_unknown_index(Some(&obj(json!({ "max": 41 })))), 42.0);
        assert_eq!(next_unknown_index(Some(&obj(json!({ "max": null })))), 1.0);
        assert_eq!(next_unknown_index(Some(&obj(json!({})))), 1.0);
        assert_eq!(next_unknown_index(None), 1.0);
    }

    #[test]
    fn the_next_unknown_index_counts_the_user_s_unknown_n_names_only() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (me, stranger) = (new_user().await, new_user().await);
            assert_eq!(next_unknown_tx_index(&me.user_id).await.unwrap(), 1.0);

            for name in ["Unknown_3", "Unknown_12", "Unknown_007"] {
                new_transaction(&me, "acc-1", json!({ "name": name })).await;
            }
            // Soft-deleted rows count, so an undelete cannot collide.
            new_transaction(
                &me,
                "acc-1",
                json!({ "name": "Unknown_20", "is_deleted": true }),
            )
            .await;
            // Not `Unknown_` followed by digits only.
            for name in [
                "Unknown-99",
                "UnknownX99",
                "unknown_99",
                "Unknown_",
                "Unknown_9a",
                "Unknown_ 99",
                "xUnknown_99",
                "Unknown_99x",
            ] {
                new_transaction(&me, "acc-1", json!({ "name": name })).await;
            }
            new_transaction(&me, "acc-1", json!({ "name": null })).await;
            new_transaction(&stranger, "acc-2", json!({ "name": "Unknown_500" })).await;
            assert_eq!(next_unknown_tx_index(&me.user_id).await.unwrap(), 21.0);
        })
    }

    #[test]
    fn manual_transactions_take_the_next_unknown_names_in_turn() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let me = new_user().await;
            let input = CreateManualTransactionInput {
                account_id: "acc-1".into(),
                iso_currency_code: Some("USD".into()),
            };
            let first = create_manual_transaction(&me, &input)
                .await
                .unwrap()
                .unwrap();
            let second = create_manual_transaction(&me, &input)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                (&first["name"], &second["name"]),
                (&json!("Unknown_1"), &json!("Unknown_2"))
            );
            assert_eq!(
                (&first["amount"], &first["account_id"], &first["date"]),
                (&json!(0), &json!("acc-1"), &json!(utc_today()))
            );
            assert!(first["transaction_id"]
                .as_str()
                .unwrap()
                .starts_with("manual-"));
        })
    }

    #[test]
    fn an_id_is_reported_as_the_text_it_is() {
        let tx = obj(json!({ "transaction_id": "tx-1", "n": 7 }));
        assert_eq!(id_of(&tx, "transaction_id"), "tx-1");
        assert_eq!(id_of(&tx, "n"), "7");
        assert_eq!(id_of(&tx, "absent"), "");
        assert_eq!(crate::js::json_stringify(&Json::Object(id_context("transactionId", &tx, "transaction_id"))), r#"{"transactionId":"tx-1"}"#);
        assert!(id_context("transactionId", &tx, "absent").is_empty());
    }

    // The cascades run on the caller's executor.

    #[test]
    fn delete_cascades_to_splits_and_pairs_of_the_group_s_transactions() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (me, partner, stranger) = (new_user().await, new_user().await, new_user().await);
            share(&[&me, &partner]).await;
            let mine = new_transaction(&me, "acc-1", json!({})).await;
            let theirs = new_transaction(&partner, "acc-2", json!({})).await;
            let kept = new_transaction(&me, "acc-1", json!({})).await;
            let strangers = new_transaction(&stranger, "acc-3", json!({})).await;
            let split = new_split(&me, &mine, json!({})).await;
            let kept_split = new_split(&me, &kept, json!({})).await;
            let by_a = new_pair(&me, &mine, &kept, json!({})).await;
            let by_b = new_pair(&partner, &kept, &theirs, json!({})).await;
            let kept_pair = new_pair(&stranger, &strangers, &kept, json!({})).await;

            let ids = [mine.clone(), theirs.clone(), strangers.clone()];
            let result = delete_transactions(&me, &ids, None).await.unwrap();
            assert_eq!(result, Deleted { deleted: 2 });
            for (table, id, deleted) in [
                (&transaction::TABLE, &mine, true),
                (&transaction::TABLE, &theirs, true),
                (&transaction::TABLE, &kept, false),
                (&transaction::TABLE, &strangers, false),
                (&split_transaction::TABLE, &split, true),
                (&split_transaction::TABLE, &kept_split, false),
                (&transaction_pair::TABLE, &by_a, true),
                (&transaction_pair::TABLE, &by_b, true),
                (&transaction_pair::TABLE, &kept_pair, false),
            ] {
                assert_eq!(is_deleted(table, id).await, deleted, "{} {id}", table.name);
            }
        })
    }

    #[tokio::test]
    async fn delete_with_no_ids_issues_no_statement() {
        let executor = FakeExecutor::new();
        assert_eq!(delete_transactions(&user("usr-1"), &[], Some(&executor)).await.unwrap(), Deleted { deleted: 0 });
        assert!(executor.calls().is_empty());
    }

    #[test]
    fn pairs_are_soft_deleted_through_the_transactions_of_the_accounts() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (me, stranger) = (new_user().await, new_user().await);
            let (closed, open) = (unique_id("acc"), unique_id("acc"));
            let on_closed = new_transaction(&me, &closed, json!({})).await;
            let also_on_closed = new_transaction(&me, &closed, json!({})).await;
            let on_open = new_transaction(&me, &open, json!({})).await;
            let also_on_open = new_transaction(&me, &open, json!({})).await;
            let by_a = new_pair(&me, &on_closed, &on_open, json!({})).await;
            let by_b = new_pair(&me, &also_on_open, &also_on_closed, json!({})).await;
            let untouched = new_pair(&me, &on_open, &also_on_open, json!({})).await;
            let strangers = new_pair(&stranger, &on_closed, &also_on_open, json!({})).await;

            soft_delete_transaction_pairs_by_accounts(&me, &[closed], None)
                .await
                .unwrap();
            for (pair, deleted) in [
                (&by_a, true),
                (&by_b, true),
                (&untouched, false),
                (&strangers, false),
            ] {
                assert_eq!(
                    is_deleted(&transaction_pair::TABLE, pair).await,
                    deleted,
                    "{pair}"
                );
            }

            let executor = FakeExecutor::new();
            soft_delete_transaction_pairs_by_accounts(&me, &[], Some(&executor))
                .await
                .unwrap();
            assert!(executor.calls().is_empty());
        })
    }

    #[test]
    fn a_page_is_the_group_s_live_transactions_on_those_accounts_in_the_range_newest_first() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (me, partner, stranger) = (new_user().await, new_user().await, new_user().await);
            share(&[&me, &partner]).await;
            let (mine, theirs, other) = (unique_id("acc"), unique_id("acc"), unique_id("acc"));
            let first_day = new_transaction(&me, &mine, json!({ "date": "2026-03-01", "transaction_id": unique_id("tx-a") })).await;
            let last_day_low = new_transaction(&me, &mine, json!({ "date": "2026-03-31", "transaction_id": unique_id("tx-b") })).await;
            let last_day_high = new_transaction(&partner, &theirs, json!({ "date": "2026-03-31", "transaction_id": unique_id("tx-c") })).await;
            let middle = new_transaction(&me, &mine, json!({ "date": "2026-03-15" })).await;
            new_transaction(&me, &mine, json!({ "date": "2026-02-28" })).await;
            new_transaction(&me, &mine, json!({ "date": "2026-04-01" })).await;
            new_transaction(&me, &mine, json!({ "date": "2026-03-10", "is_deleted": true })).await;
            new_transaction(&me, &other, json!({ "date": "2026-03-10" })).await;
            new_transaction(&stranger, &mine, json!({ "date": "2026-03-10" })).await;
            new_investment_transaction(&me, &mine, json!({ "date": "2026-03-10" })).await;

            let accounts = [mine.clone(), theirs.clone()];
            let page = |limit, offset| page_transactions_by_account_id(&me, &accounts, "2026-03-01", "2026-03-31", limit, offset);
            let all = ids_of_rows(&page(None, 0).await.unwrap(), "transaction_id");
            assert_eq!(all, vec![last_day_high.clone(), last_day_low.clone(), middle.clone(), first_day.clone()]);
            assert_eq!(ids_of_rows(&page(Some(2), 0).await.unwrap(), "transaction_id"), vec![last_day_high, last_day_low]);
            assert_eq!(ids_of_rows(&page(Some(2), 2).await.unwrap(), "transaction_id"), vec![middle.clone(), first_day.clone()]);
            assert_eq!(ids_of_rows(&page(None, 3).await.unwrap(), "transaction_id"), vec![first_day]);
            assert!(page_transactions_by_account_id(&me, &[], "2026-03-01", "2026-03-31", None, 0).await.unwrap().is_empty());
        })
    }
}
