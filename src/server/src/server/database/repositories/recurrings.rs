//! The results are enums, each `to_json` giving the object it stands for:
//! [`RecurringResult::Ok`] is `{ ok: true, recurring_id }` and
//! [`RecurringResult::Failed`] is `{ ok: false, error }`;
//! [`RecurringConfirmResult::Ok`] is `{ ok: true }` and
//! [`RecurringConfirmResult::Failed`] is `{ ok: false, error }`.
//!
//! A `JSONRecurringLabel` (`{ budget_id, category_id }`) and a
//! `JSONRecurringSplit` (`{ amount, label }`) stay JSON, as request bodies
//! and rows do: the stored `splits` are read back raw, whatever they hold.

use std::collections::{HashMap, HashSet};

use hoie_database_client::{
    all, any, call, col, count, excluded, exists, max, now, val, when, Expr, Func, Insert,
    KeyRange, Query, Update, Value,
};
use indexmap::IndexSet;
use serde_json::json;

use crate::common::constants::{RECURRINGS, SPLIT_TRANSACTIONS, TRANSACTIONS};
use crate::common::date::get_date_string;
use crate::filters;
use crate::js::{
    js_length, math_round, num, number_to_string, to_js_string, to_number, truthy, truthy_opt,
    JsDate, Json, Obj,
};
use crate::server::database::client::{pool, with_transaction, Executor};
use crate::server::database::database::{
    live, live_in, shared_with, DateRange, Filter, SearchFilters,
};
use crate::server::database::models::base::{str_of, value_of};
use crate::server::database::models::common::{
    CADENCE, EXCLUDED_TRANSACTION_IDS, IS_DELETED, IS_INCOME, LABEL_BUDGET_ID, LABEL_CATEGORY_CONFIDENCE, LABEL_CATEGORY_ID, MERCHANT_KEY,
    MERCHANT_NAME, RECURRING_ID, SPLITS, SPLITS_SINCE, STATUS, TRANSACTION_ID, TRANSACTION_IDS, UPDATED, USER_ID,
};
use crate::server::database::models::{
    recurring, split_transaction, transaction, MaskedUser, Row, Table, UpdateArgs,
};
use crate::server::database::repositories::budgets::get_owned_label_ids;

/// A recurring as the API delivers it, the client's `Recurring`:
/// `{ recurring_id, merchant_key, merchant_name, cadence, is_income, status,
/// transactions, label, splits, updated }`. `transactions` holds its live
/// members as `JSONTransaction`s (none on an eviction signal), `label` is the
/// default `{ budget_id, category_id }` its transactions take while it's
/// confirmed, and `splits` the splits each charge joining it takes. `updated`
/// is bumped on every mutation (confirm/dismiss/create/auto-attach), which
/// lets the client reduce over a delta by `updated` instead of replacing its
/// cache wholesale: the role `updated` plays on transaction pairs.
pub type Recurring = Json;

/// `GetRecurringsOptions`.
#[derive(Clone, Debug, Default)]
pub struct GetRecurringsOptions {
    /// When true, non-renderable recurrings are included as eviction
    /// signals. Defaults to false: a caller that just wants the current list
    /// gets active-non-dismissed rows only.
    pub include_deleted: bool,
    /// Delta cursor. When set (and not empty), only recurrings whose
    /// `updated >= start_date` are returned. Backed by the
    /// `(user_id, updated)` composite index.
    pub start_date: Option<String>,
    /// Restrict to these recurrings: how a write route reads back the row it
    /// just changed so the writing tab can apply it without a refetch. An
    /// empty list restricts nothing.
    pub recurring_ids: Option<Vec<String>>,
}

/// A recurring write's result: `{ ok: true, recurring_id }` is
/// `Ok { recurring_id }` and `{ ok: false, error }` is `Failed { error }`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecurringResult {
    Ok { recurring_id: String },
    Failed { error: String },
}

impl RecurringResult {
    /// The `{ ok, … }` object it stands for.
    pub fn to_json(&self) -> Json {
        match self {
            RecurringResult::Ok { recurring_id } => json!({ "ok": true, "recurring_id": recurring_id }),
            RecurringResult::Failed { error } => json!({ "ok": false, "error": error }),
        }
    }

    fn failed(error: &str) -> Self {
        RecurringResult::Failed { error: error.to_string() }
    }
}

/// A recurring confirm's result: `{ ok: true }` is `Ok` and
/// `{ ok: false, error }` is `Failed { error }`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecurringConfirmResult {
    Ok,
    Failed { error: String },
}

impl RecurringConfirmResult {
    /// The `{ ok, … }` object it stands for.
    pub fn to_json(&self) -> Json {
        match self {
            RecurringConfirmResult::Ok => json!({ "ok": true }),
            RecurringConfirmResult::Failed { error } => json!({ "ok": false, "error": error }),
        }
    }

    fn not_found() -> Self {
        RecurringConfirmResult::Failed { error: "Recurring not found.".to_string() }
    }
}

const TRANSACTIONS_GONE: &str = "One or more transactions no longer exist (deleted or never belonged to this user).";
const IN_ANOTHER_RECURRING: &str =
    "One of these transactions is already in another recurring. Remove it from the existing recurring first.";
const NOT_A_MEMBER: &str = "That transaction is not in this recurring.";

/// A recurring is visible to the client only when it's active AND not
/// user-dismissed. `status='dismissed'` is the denylist signal (mirrors
/// transfers' `status='rejected'`): the engine won't re-suggest this
/// merchant group.
fn is_visible(recurring: &Row) -> bool {
    !truthy_opt(recurring.get(IS_DELETED)) && str_of(recurring, STATUS) != "dismissed"
}

/// `recurring.transaction_ids`.
fn transaction_ids_of(recurring: &Row) -> impl Iterator<Item = &str> {
    recurring.get(TRANSACTION_IDS).and_then(|ids| ids.as_array()).into_iter().flatten().filter_map(|id| id.as_str())
}

fn to_recurring(recurring: &Row, transactions: Vec<Json>) -> Recurring {
    let mut label = Obj::new();
    label.insert("budget_id".into(), value_of(recurring, LABEL_BUDGET_ID));
    label.insert("category_id".into(), value_of(recurring, LABEL_CATEGORY_ID));
    let mut out = Obj::new();
    for column in [RECURRING_ID, MERCHANT_KEY, MERCHANT_NAME, CADENCE, IS_INCOME, STATUS] {
        out.insert(column.into(), value_of(recurring, column));
    }
    out.insert("transactions".into(), Json::Array(transactions));
    out.insert("label".into(), Json::Object(label));
    out.insert("splits".into(), value_of(recurring, SPLITS));
    out.insert("updated".into(), value_of(recurring, UPDATED));
    Json::Object(out)
}

/// A recurring the client must drop from its cache.
fn to_eviction(recurring: &Row) -> Recurring {
    to_recurring(recurring, Vec::new())
}

/// The visible recurrings with their live members inline, followed by
/// `evictions`. An active recurring none of whose members resolves any more
/// (all soft-deleted) is left out, and under `include_deleted` it must be
/// evicted explicitly: a delta reducer never revisits an id it isn't sent.
fn resolve_recurrings(
    visible_recurrings: &[&Row],
    txn_by_id: &HashMap<String, Json>,
    include_deleted: bool,
    mut evictions: Vec<Recurring>,
) -> Vec<Recurring> {
    let mut active: Vec<Recurring> = Vec::new();
    for recurring in visible_recurrings {
        let transactions: Vec<Json> = transaction_ids_of(recurring).filter_map(|id| txn_by_id.get(id)).cloned().collect();
        if transactions.is_empty() {
            if include_deleted {
                evictions.push(to_eviction(recurring));
            }
            continue;
        }
        active.push(to_recurring(recurring, transactions));
    }
    active.extend(evictions);
    active
}

/// Get all recurrings for a user, theirs and those of everyone sharing data
/// with them. Resolves each recurring's `transaction_ids` to the live
/// transaction JSONs so the response shape stays denormalized (one entry per
/// recurring, members inline): the same contract `get_transfer_pairs` keeps
/// for pairs.
pub async fn get_recurrings(user: &MaskedUser, options: GetRecurringsOptions) -> anyhow::Result<Vec<Recurring>> {
    get_recurrings_on(pool(), user, options).await
}

async fn get_recurrings_on(executor: &dyn Executor, user: &MaskedUser, options: GetRecurringsOptions) -> anyhow::Result<Vec<Recurring>> {
    let all_recurrings = recurring::TABLE
        .query(
            filters! { USER_ID => shared_with(user) },
            SearchFilters {
                order_by: Some(RECURRING_ID.to_string()),
                exclude_deleted: Some(!options.include_deleted),
                in_filters: options
                    .recurring_ids
                    .map(|ids| vec![(RECURRING_ID.to_string(), ids.into_iter().map(Json::String).collect())])
                    .unwrap_or_default(),
                date_range: options
                    .start_date
                    .filter(|start| !start.is_empty())
                    .map(|start| DateRange { column: UPDATED.to_string(), start: Some(start), end: None }),
                ..Default::default()
            },
            Some(executor),
        )
        .await?;

    if all_recurrings.is_empty() {
        return Ok(Vec::new());
    }

    let visible_recurrings: Vec<&Row> = all_recurrings.iter().filter(|recurring| is_visible(recurring)).collect();

    let evictions: Vec<Recurring> = if options.include_deleted {
        all_recurrings.iter().filter(|recurring| !is_visible(recurring)).map(to_eviction).collect()
    } else {
        Vec::new()
    };

    if visible_recurrings.is_empty() {
        return Ok(evictions);
    }

    let txn_ids: IndexSet<&str> = visible_recurrings.iter().flat_map(|recurring| transaction_ids_of(recurring)).collect();

    let txn_models = transaction::TABLE
        .query(
            filters! { USER_ID => shared_with(user) },
            SearchFilters {
                in_filters: vec![(TRANSACTION_ID.to_string(), txn_ids.into_iter().map(|id| json!(id)).collect())],
                ..Default::default()
            },
            Some(executor),
        )
        .await?;

    let mut txn_by_id: HashMap<String, Json> = HashMap::new();
    for model in &txn_models {
        txn_by_id.insert(str_of(model, TRANSACTION_ID).to_string(), transaction::to_json(model));
    }

    Ok(resolve_recurrings(&visible_recurrings, &txn_by_id, options.include_deleted, evictions))
}

/// A `JSONRecurringLabel`: a default budget and category, each an id or null.
#[derive(Clone, Debug, PartialEq)]
struct Label {
    budget_id: Json,
    category_id: Json,
}

impl Label {
    const EMPTY: Label = Label { budget_id: Json::Null, category_id: Json::Null };

    /// The label two keys of `object` hold; one it lacks counts as null,
    /// which is also what the database is sent for it.
    fn of(object: &Obj, budget_key: &str, category_key: &str) -> Label {
        Label { budget_id: value_of(object, budget_key), category_id: value_of(object, category_key) }
    }

    fn is_empty(&self) -> bool {
        !truthy(&self.budget_id) && !truthy(&self.category_id)
    }

    /// What `label_category_confidence` a transaction given this label gets.
    /// A budget-only default marks the category as deliberately empty (0),
    /// not unlabeled (NULL): the suggestion engine only fills NULL rows, and
    /// its pick would move them to whatever budget its category sits under.
    fn confidence(&self) -> i64 {
        if truthy(&self.category_id) {
            1
        } else {
            0
        }
    }
}

/// `user_id = <user_id>` on a table's rows, the id written as a uuid.
fn owned_by(table: &Table, user_id: &str) -> anyhow::Result<Expr> {
    table.eq(USER_ID, &json!(user_id))
}

/// The keys of `transaction_ids` in `transactions`, each once: `= ANY($n)`
/// matched a row once however often the list named it.
fn transaction_keys(transaction_ids: &[Json]) -> anyhow::Result<Vec<[Expr; 1]>> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut keys = Vec::with_capacity(transaction_ids.len());
    for id in transaction_ids {
        let key = transaction::TABLE.value(TRANSACTION_ID, id)?;
        if let Value::Text(text) = &key {
            if !seen.insert(text.clone()) {
                continue;
            }
        }
        keys.push([val(key)]);
    }
    Ok(keys)
}

/// The recurring `recurring_id` of `user_id`, by key.
fn own_recurring(user_id: &str, recurring_id: &str) -> anyhow::Result<Query> {
    let key = recurring::TABLE.value(RECURRING_ID, &json!(recurring_id))?;
    Ok(Query::table(RECURRINGS)
        .key([val(key)])
        .filter(owned_by(&recurring::TABLE, user_id)?))
}

/// Stores `label` as the default of the recurring `recurring_id` of `user_id`.
fn set_default_label(user_id: &str, recurring_id: &str, label: &Label) -> anyhow::Result<Update> {
    Ok(Update::rows(own_recurring(user_id, recurring_id)?)
        .set(
            LABEL_BUDGET_ID,
            val(recurring::TABLE.value(LABEL_BUDGET_ID, &label.budget_id)?),
        )
        .set(
            LABEL_CATEGORY_ID,
            val(recurring::TABLE.value(LABEL_CATEGORY_ID, &label.category_id)?),
        )
        .set(UPDATED, now()))
}

/// Give `transaction_ids` a recurring's default label, skipping exceptions.
/// `previous` is the default they were following before this change. A
/// transaction follows the default when it is:
///   - unlabeled (confidence NULL) or holds an engine suggestion (0 < c < 1);
///   - confirmed (c = 1) with exactly the previous default;
///   - category-less by choice (c = 0, what a budget-only edit or a cleared
///     category leaves) with no budget or the previous default's budget.
///
/// Anything else the user chose (a different confirmed category, a move to
/// another budget) is an exception and keeps its label. An empty default
/// relabels nothing, and a transaction that already carries exactly the new
/// label is not written (its `updated` stays put).
async fn apply_recurring_label(
    executor: &dyn Executor,
    user_id: &str,
    label: &Label,
    transaction_ids: &[Json],
    previous: &Label,
) -> anyhow::Result<()> {
    if label.is_empty() || transaction_ids.is_empty() {
        return Ok(());
    }
    let table = &transaction::TABLE;
    let budget = table.value(LABEL_BUDGET_ID, &label.budget_id)?;
    let category = table.value(LABEL_CATEGORY_ID, &label.category_id)?;
    let confidence = table.value(LABEL_CATEGORY_CONFIDENCE, &json!(label.confidence()))?;
    let previous_budget = table.value(LABEL_BUDGET_ID, &previous.budget_id)?;
    let previous_category = table.value(LABEL_CATEGORY_ID, &previous.category_id)?;
    let confident = || col(LABEL_CATEGORY_CONFIDENCE);
    let follows_the_default = any([
        confident().is_null(),
        confident().gt(0).and(confident().lt(1)),
        all([
            confident().ge(1),
            col(LABEL_BUDGET_ID).is_not_distinct_from(val(previous_budget.clone())),
            col(LABEL_CATEGORY_ID).is_not_distinct_from(val(previous_category)),
        ]),
        confident().le(0).and(
            col(LABEL_BUDGET_ID)
                .is_null()
                .or(col(LABEL_BUDGET_ID).eq(val(previous_budget))),
        ),
    ]);
    let would_change = any([
        col(LABEL_BUDGET_ID).is_distinct_from(val(budget.clone())),
        col(LABEL_CATEGORY_ID).is_distinct_from(val(category.clone())),
        confident().is_distinct_from(val(confidence.clone())),
    ]);
    executor
        .update(
            Update::rows(Query::table(TRANSACTIONS).keys(transaction_keys(transaction_ids)?))
                .filter(owned_by(table, user_id)?)
                .filter(live())
                .filter(follows_the_default)
                .filter(would_change)
                .set(LABEL_BUDGET_ID, val(budget))
                .set(LABEL_CATEGORY_ID, val(category))
                .set(LABEL_CATEGORY_CONFIDENCE, val(confidence))
                .set(UPDATED, now()),
        )
        .await?;
    Ok(())
}

/// The label the user has confirmed most often on these transactions (most
/// recent wins a tie). It's what a recurring starts with when it's confirmed
/// without a default, and what its transactions count as following while it
/// has none.
async fn seed_recurring_label(executor: &dyn Executor, user_id: &str, transaction_ids: &[Json]) -> anyhow::Result<Label> {
    if transaction_ids.is_empty() {
        return Ok(Label::EMPTY);
    }
    let most_confirmed = Query::table(TRANSACTIONS)
        .keys(transaction_keys(transaction_ids)?)
        .filter(owned_by(&transaction::TABLE, user_id)?)
        .filter(live())
        .filter(
            col(LABEL_CATEGORY_CONFIDENCE)
                .eq(1)
                .and(col(LABEL_CATEGORY_ID).is_not_null()),
        )
        .group_by([col(LABEL_BUDGET_ID), col(LABEL_CATEGORY_ID)])
        .select("budget_id", col(LABEL_BUDGET_ID))
        .select("category_id", col(LABEL_CATEGORY_ID))
        .order_by(count().desc())
        .order_by(max(col("date")).desc())
        .limit(1);
    Ok(match executor.first(most_confirmed.into()).await? {
        Some(row) => Label::of(&row, "budget_id", "category_id"),
        None => Label::EMPTY,
    })
}

/// `split.label.<key>`: one id of a `JSONRecurringSplit`'s label, `None`
/// where the label has no such key. A split without a label is an error, as
/// reading through `undefined` is.
fn split_label_id<'a>(split: &'a Json, key: &str) -> anyhow::Result<Option<&'a Json>> {
    match split.get("label") {
        None | Some(Json::Null) => anyhow::bail!("A recurring split has no label"),
        Some(label) => Ok(label.get(key)),
    }
}

/// What a recurring's splits take from a charge, in cents exactly:
/// `splits.reduce((sum, s) => sum + s.amount, 0)`, rounded. An amount is a
/// number. One that is not adds the way JavaScript's `+` does, so both
/// servers reach the same total: null as 0, a missing one as NaN, and text
/// turns the sum into text that is read back as a number at the end.
fn splits_total(splits: &[Json]) -> f64 {
    enum Sum {
        Number(f64),
        Text(String),
    }
    let mut sum = Sum::Number(0.0);
    for split in splits {
        sum = match (sum, split.get("amount")) {
            (Sum::Number(sum), None) => Sum::Number(sum + f64::NAN),
            (Sum::Number(sum), Some(Json::Null)) => Sum::Number(sum),
            (Sum::Number(sum), Some(Json::Bool(amount))) => Sum::Number(sum + f64::from(u8::from(*amount))),
            (Sum::Number(sum), Some(Json::Number(amount))) => Sum::Number(sum + amount.as_f64().unwrap_or(f64::NAN)),
            (Sum::Number(sum), Some(amount)) => Sum::Text(number_to_string(sum) + &to_js_string(amount)),
            (Sum::Text(sum), None) => Sum::Text(sum + "undefined"),
            (Sum::Text(sum), Some(amount)) => Sum::Text(sum + &to_js_string(amount)),
        };
    }
    let sum = match sum {
        Sum::Number(sum) => sum,
        Sum::Text(sum) => to_number(&sum),
    };
    math_round(sum * 100.0) / 100.0
}

/// `splits.length === 0` for the stored `splits ?? []`: only a list or text
/// has a length.
fn has_no_splits(splits: Option<&Json>) -> bool {
    match splits {
        None | Some(Json::Null) => true,
        Some(Json::Array(splits)) => splits.is_empty(),
        Some(Json::String(text)) => js_length(text) == 0,
        Some(_) => false,
    }
}

/// Split each of `transaction_ids` dated on or after `since` by a recurring's
/// default splits. A charge that already has splits keeps them, and one too
/// small to leave a remainder on the parent is left whole.
async fn apply_recurring_splits(
    executor: &dyn Executor,
    user_id: &str,
    splits: Option<&Json>,
    since: &Json,
    transaction_ids: &[Json],
) -> anyhow::Result<()> {
    if has_no_splits(splits) || !truthy(since) || transaction_ids.is_empty() {
        return Ok(());
    }
    let Some(Json::Array(splits)) = splits else { anyhow::bail!("A recurring's splits are not a list") };
    let total = splits_total(splits);
    let mut amounts = Vec::with_capacity(splits.len());
    let mut budget_ids = Vec::with_capacity(splits.len());
    let mut category_ids = Vec::with_capacity(splits.len());
    for split in splits {
        amounts.push(split.get("amount").cloned().unwrap_or(Json::Null));
        budget_ids.push(split_label_id(split, "budget_id")?.cloned().unwrap_or(Json::Null));
        category_ids.push(split_label_id(split, "category_id")?.cloned().unwrap_or(Json::Null));
    }

    // In SQL one `INSERT .. SELECT` crossed the transactions with the splits
    // as three parallel array parameters (`UNNEST`), which the client has no
    // word for: the eligible transactions are read, then their splits go in
    // as one multi-row insert. The splits are written as their columns'
    // types first, so a bad one fails whether or not a transaction is
    // eligible, as binding those parameters did.
    let splits_table = &split_transaction::TABLE;
    let mut defaults = Vec::with_capacity(splits.len());
    for ((amount, budget_id), category_id) in amounts.iter().zip(&budget_ids).zip(&category_ids) {
        let amount = splits_table.value("amount", amount)?;
        let budget_id = splits_table.value(LABEL_BUDGET_ID, budget_id)?;
        let category_id = splits_table.value(LABEL_CATEGORY_ID, category_id)?;
        // A category is a confirmed label, a budget alone a cleared one, neither none.
        let confidence = match (&category_id, &budget_id) {
            (Value::Null, Value::Null) => Json::Null,
            (Value::Null, _) => json!(0),
            _ => json!(1),
        };
        let confidence = splits_table.value(LABEL_CATEGORY_CONFIDENCE, &confidence)?;
        defaults.push([amount, budget_id, category_id, confidence]);
    }

    let table = &transaction::TABLE;
    let already_split = exists(
        Query::table(SPLIT_TRANSACTIONS)
            .alias("x")
            .index(
                "idx_split_transactions_transaction_id",
                KeyRange::eq([col("t.transaction_id")]),
            )
            .filter(col("x.user_id").eq(col("t.user_id")).and(live_in("x"))),
    );
    let eligible = Query::table(TRANSACTIONS)
        .alias("t")
        .keys(transaction_keys(transaction_ids)?)
        .filter(all([
            col("t.user_id").eq(val(table.value(USER_ID, &json!(user_id))?)),
            live_in("t"),
            call(Func::Abs, [col("t.amount")]).gt(val(table.value("amount", &num(total))?)),
            col("t.date").ge(val(table.value("date", since)?)),
            already_split.not(),
        ]))
        .select(USER_ID, col("t.user_id"))
        .select(TRANSACTION_ID, col("t.transaction_id"))
        .select("account_id", col("t.account_id"))
        .select("amount", col("t.amount"))
        .select("date", col("t.date"));
    let parents = executor.query(eligible).await?.rows;
    if parents.is_empty() {
        return Ok(());
    }

    let mut insert = Insert::into(SPLIT_TRANSACTIONS).columns([
        USER_ID,
        TRANSACTION_ID,
        "account_id",
        "amount",
        "date",
        LABEL_BUDGET_ID,
        LABEL_CATEGORY_ID,
        LABEL_CATEGORY_CONFIDENCE,
    ]);
    for parent in &parents {
        let column = |name: &str| splits_table.value(name, parent.get(name).unwrap_or(&Json::Null));
        let (owner, parent_id, account_id, date) = (
            column(USER_ID)?,
            column(TRANSACTION_ID)?,
            column("account_id")?,
            column("date")?,
        );
        // Each split takes its parent's sign, computed and rounded to the cent by the server.
        let sign = call(
            Func::Sign,
            [val(table.value(
                "amount",
                parent.get("amount").unwrap_or(&Json::Null),
            )?)],
        );
        for [amount, budget_id, category_id, confidence] in &defaults {
            insert = insert.values([
                val(owner.clone()),
                val(parent_id.clone()),
                val(account_id.clone()),
                val(amount.clone()) * sign.clone(),
                val(date.clone()),
                val(budget_id.clone()),
                val(category_id.clone()),
                val(confidence.clone()),
            ]);
        }
    }
    executor.insert(insert).await?;
    Ok(())
}

/// The list `column` of a recurring read without its model.
fn id_list<'a>(row: &'a Obj, column: &str) -> anyhow::Result<&'a [Json]> {
    match row.get(column) {
        Some(Json::Array(ids)) => Ok(ids),
        _ => anyhow::bail!("A recurring's {column} are not a list"),
    }
}

/// `row.transaction_ids` of a recurring read without its model.
fn member_ids(row: &Obj) -> anyhow::Result<&[Json]> {
    id_list(row, TRANSACTION_IDS)
}

/// Whether a list of member ids holds none.
fn member_ids_are_empty(ids: &Json) -> bool {
    matches!(ids, Json::Array(ids) if ids.is_empty())
}

/// `excluded` without the ids of `added`: the user has just put those in
/// the recurring by hand, so detection may keep them there. `None` when
/// none of them was excluded.
fn readmitted(excluded: &[Json], added: &[String]) -> Option<Json> {
    let kept: Vec<Json> =
        excluded.iter().filter(|id| !added.iter().any(|added| id.as_str() == Some(added.as_str()))).cloned().collect();
    (kept.len() != excluded.len()).then_some(Json::Array(kept))
}

/// Bring a confirmed recurring's transactions in line with its default
/// label. Without `transaction_ids` (confirming or creating it) every member
/// is labeled, and a recurring with no default starts one from its members.
/// With them (charges joining it) only those are labeled, and only if it has
/// a default: one the user cleared stays cleared. Joining charges are also
/// split by its default splits. Runs inside the caller's exclusive
/// transaction: `executor` is that transaction.
pub async fn label_confirmed_recurring(
    executor: &dyn Executor,
    user_id: &str,
    recurring_id: &str,
    transaction_ids: Option<&[String]>,
) -> anyhow::Result<()> {
    let defaults = own_recurring(user_id, recurring_id)?
        .filter(col(STATUS).eq("confirmed"))
        .columns([
            LABEL_BUDGET_ID,
            LABEL_CATEGORY_ID,
            TRANSACTION_IDS,
            SPLITS,
            SPLITS_SINCE,
        ]);
    let Some(row) = executor.first(defaults.into()).await? else {
        return Ok(());
    };
    let row = &row;
    let transaction_ids: Option<Vec<Json>> =
        transaction_ids.map(|ids| ids.iter().map(|id| json!(id)).collect());
    if let Some(transaction_ids) = &transaction_ids {
        apply_recurring_splits(executor, user_id, row.get(SPLITS), &value_of(row, SPLITS_SINCE), transaction_ids).await?;
    }
    let mut label = Label::of(row, LABEL_BUDGET_ID, LABEL_CATEGORY_ID);
    if label.is_empty() {
        if transaction_ids.is_some() {
            return Ok(());
        }
        label = seed_recurring_label(executor, user_id, member_ids(row)?).await?;
        if label.is_empty() {
            return Ok(());
        }
        executor
            .update(set_default_label(user_id, recurring_id, &label)?)
            .await?;
    }
    let transaction_ids: &[Json] = match &transaction_ids {
        Some(transaction_ids) => transaction_ids,
        None => member_ids(row)?,
    };
    apply_recurring_label(executor, user_id, &label, transaction_ids, &label).await
}

/// Confirm a suggested recurring: status flips to "confirmed" and its
/// transactions take its default label (seeded from them if it has none).
/// Confirmed recurrings auto-attach future matching charges on subsequent
/// detection runs.
pub async fn confirm_recurring(
    user: &MaskedUser,
    recurring_id: &str,
) -> anyhow::Result<RecurringConfirmResult> {
    let (user, recurring_id) = (user.clone(), recurring_id.to_string());
    with_transaction(|client| {
        Box::pin(async move { confirm_recurring_on(client, &user, &recurring_id).await })
    })
    .await
}

/// The statements of `confirm_recurring`, in its exclusive transaction: the
/// database's only writer, so no lock is needed against a concurrent
/// confirm, create or detection run. A refusal has written nothing.
async fn confirm_recurring_on(
    client: &dyn Executor,
    user: &MaskedUser,
    recurring_id: &str,
) -> anyhow::Result<RecurringConfirmResult> {
    let confirmed = Update::rows(own_recurring(&user.user_id, recurring_id)?.filter(live()))
        .set(STATUS, "confirmed")
        .set(UPDATED, now())
        .returning([RECURRING_ID]);
    if client.update(confirmed).await?.row_count.unwrap_or(0) == 0 {
        return Ok(RecurringConfirmResult::not_found());
    }
    label_confirmed_recurring(client, &user.user_id, recurring_id, None).await?;
    Ok(RecurringConfirmResult::Ok)
}

/// Set a recurring's default label, a `JSONRecurringLabel`. While it's
/// confirmed its transactions follow the change, except ones the user labeled
/// differently from the old default. A suggested recurring just keeps the
/// label for when it's confirmed. An empty label clears the default: nothing
/// is relabeled, and charges joining later keep their own labels.
pub async fn set_recurring_label(
    user: &MaskedUser,
    recurring_id: &str,
    label: &Obj,
) -> anyhow::Result<RecurringConfirmResult> {
    let (user, recurring_id, label) = (user.clone(), recurring_id.to_string(), label.clone());
    with_transaction(|client| {
        Box::pin(async move { set_recurring_label_on(client, &user, &recurring_id, &label).await })
    })
    .await
}

/// The statements of `set_recurring_label`, in its exclusive transaction. A
/// refusal has written nothing.
async fn set_recurring_label_on(
    client: &dyn Executor,
    user: &MaskedUser,
    recurring_id: &str,
    label: &Obj,
) -> anyhow::Result<RecurringConfirmResult> {
    let found = own_recurring(&user.user_id, recurring_id)?
        .filter(live())
        .columns([LABEL_BUDGET_ID, LABEL_CATEGORY_ID, STATUS, TRANSACTION_IDS]);
    let Some(row) = client.first(found.into()).await? else {
        return Ok(RecurringConfirmResult::not_found());
    };
    let row = &row;
    let label = Label::of(label, "budget_id", "category_id");
    client
        .update(set_default_label(&user.user_id, recurring_id, &label)?)
        .await?;
    if str_of(row, STATUS) == "confirmed" {
        // With no stored default (one confirmed before defaults existed,
        // or one the user cleared), its transactions follow the label
        // they're most often confirmed with, so that's what moves to the
        // new default.
        let stored = Label::of(row, LABEL_BUDGET_ID, LABEL_CATEGORY_ID);
        let previous = if stored.is_empty() {
            seed_recurring_label(client, &user.user_id, member_ids(row)?).await?
        } else {
            stored
        };
        apply_recurring_label(client, &user.user_id, &label, member_ids(row)?, &previous).await?;
    }
    Ok(RecurringConfirmResult::Ok)
}

/// The ids the labels of `splits` name under `key`: every one that is set.
fn split_label_ids<'a>(splits: &'a [Json], key: &str) -> anyhow::Result<Vec<&'a Json>> {
    let mut ids = Vec::new();
    for split in splits {
        if let Some(id) = split_label_id(split, key)?.filter(|id| truthy(id)) {
            ids.push(id);
        }
    }
    Ok(ids)
}

/// Whether every one of `ids` is among `owned`. Only text is ever among them.
fn all_owned(ids: &[&Json], owned: &HashSet<String>) -> bool {
    ids.iter().all(|id| id.as_str().is_some_and(|id| owned.contains(id)))
}

/// Set the splits a recurring's joining charges take, `JSONRecurringSplit`s,
/// from today on: charges dated earlier, including ones a revived recurring
/// takes back, are left as they are. An empty list stops splitting new ones.
/// Every label must be the user's own.
pub async fn set_recurring_splits(user: &MaskedUser, recurring_id: &str, splits: &[Json]) -> anyhow::Result<RecurringConfirmResult> {
    let budget_ids = split_label_ids(splits, "budget_id")?;
    let category_ids = split_label_ids(splits, "category_id")?;
    // An id is text. One that is not is looked up as its text, and is never
    // among the ids found.
    let as_text = |ids: &[&Json]| -> Vec<String> { ids.iter().map(|id| to_js_string(id)).collect() };
    let owned = get_owned_label_ids(user, &as_text(&budget_ids), &as_text(&category_ids)).await?;
    if !all_owned(&budget_ids, &owned.budget_ids) || !all_owned(&category_ids, &owned.category_ids) {
        return Ok(RecurringConfirmResult::Failed { error: "A split's budget or category was not found.".to_string() });
    }
    // JSONB takes the array, not a string.
    let mut data = Obj::new();
    data.insert(SPLITS.into(), Json::Array(splits.to_vec()));
    data.insert(SPLITS_SINCE.into(), json!(get_date_string(JsDate::now())));
    let updated = recurring::TABLE
        .update(
            &json!(recurring_id),
            &data,
            UpdateArgs { user_id: Some(Filter::from(user.user_id.as_str())), exclude_deleted: Some(true), ..Default::default() },
        )
        .await?;
    if updated.is_none() {
        return Ok(RecurringConfirmResult::not_found());
    }
    Ok(RecurringConfirmResult::Ok)
}

/// One column of the user's own recurring set to `value`; `Recurring not
/// found.` when no live row of theirs has that id.
async fn update_own_recurring(
    user: &MaskedUser,
    recurring_id: &str,
    column: &str,
    value: Json,
) -> anyhow::Result<RecurringConfirmResult> {
    let mut data = Obj::new();
    data.insert(column.into(), value);
    let result = recurring::TABLE
        .update(
            &json!(recurring_id),
            &data,
            UpdateArgs { user_id: Some(Filter::from(user.user_id.as_str())), ..Default::default() },
        )
        .await?;
    if result.is_none() {
        return Ok(RecurringConfirmResult::not_found());
    }
    Ok(RecurringConfirmResult::Ok)
}

/// Dismiss a suggested (or confirmed) recurring: flips to
/// `status='dismissed'` (not soft-delete). The row persists as the detection
/// engine's per-merchant denylist signal so the same merchant group isn't
/// re-suggested on future runs, as `reject_transfer_pair` does for pairs.
/// Re-adding goes through `create_recurring`, which un-dismisses.
pub async fn dismiss_recurring(user: &MaskedUser, recurring_id: &str) -> anyhow::Result<RecurringConfirmResult> {
    update_own_recurring(user, recurring_id, STATUS, json!("dismissed")).await
}

/// Take one transaction out of a recurring (the detail page's "Mark as
/// Non-Recurring"): the rest of the group stays in it, as it was. The
/// transaction joins the recurring's `excluded_transaction_ids`, so the
/// detection job never attaches it again; adding it back by hand
/// (`create_recurring`, `add_to_recurring`) takes it off that list. Its own
/// label and splits stay as they are.
///
/// When it was the recurring's last live member there is no group left to
/// keep, and the recurring is dismissed, as `dismiss_recurring` does: the
/// merchant isn't suggested again. It still leaves the list.
///
/// `Recurring not found.` for a recurring that is missing, deleted or not
/// the user's; a transaction that isn't a member is refused, nothing written.
pub async fn remove_from_recurring(
    user: &MaskedUser,
    recurring_id: &str,
    transaction_id: &str,
) -> anyhow::Result<RecurringConfirmResult> {
    let (user, recurring_id, transaction_id) = (user.clone(), recurring_id.to_string(), transaction_id.to_string());
    with_transaction(|client| {
        Box::pin(async move { remove_from_recurring_on(client, &user, &recurring_id, &transaction_id).await })
    })
    .await
}

/// The statements of `remove_from_recurring`, in its exclusive transaction:
/// the database's only writer, so the lists read here are still the lists
/// when they are written back. A refusal has written nothing.
async fn remove_from_recurring_on(
    client: &dyn Executor,
    user: &MaskedUser,
    recurring_id: &str,
    transaction_id: &str,
) -> anyhow::Result<RecurringConfirmResult> {
    let found = own_recurring(&user.user_id, recurring_id)?
        .filter(live())
        .columns([TRANSACTION_IDS, EXCLUDED_TRANSACTION_IDS]);
    let Some(row) = client.first(found.into()).await? else {
        return Ok(RecurringConfirmResult::not_found());
    };
    let members = member_ids(&row)?;
    if !members.iter().any(|id| id.as_str() == Some(transaction_id)) {
        return Ok(RecurringConfirmResult::Failed { error: NOT_A_MEMBER.to_string() });
    }
    let rest: Vec<Json> = members.iter().filter(|id| id.as_str() != Some(transaction_id)).cloned().collect();
    let mut excluded = id_list(&row, EXCLUDED_TRANSACTION_IDS)?.to_vec();
    if !excluded.iter().any(|id| id.as_str() == Some(transaction_id)) {
        excluded.push(json!(transaction_id));
    }
    let rest = Json::Array(rest);

    let live_left = if member_ids_are_empty(&rest) {
        0
    } else {
        let any_live = own_transactions(&user.user_id, &rest, false)?.columns([TRANSACTION_ID]).limit(1);
        client.query(any_live).await?.row_count.unwrap_or(0)
    };

    let table = &recurring::TABLE;
    let mut update = Update::rows(own_recurring(&user.user_id, recurring_id)?)
        .set(TRANSACTION_IDS, val(table.value(TRANSACTION_IDS, &rest)?))
        .set(EXCLUDED_TRANSACTION_IDS, val(table.value(EXCLUDED_TRANSACTION_IDS, &Json::Array(excluded))?))
        .set(UPDATED, now());
    if live_left == 0 {
        update = update.set(STATUS, "dismissed");
    }
    client.update(update).await?;
    Ok(RecurringConfirmResult::Ok)
}

/// Rename a recurring. The name is display-only (grouping runs on
/// `merchant_key`), and detection never rewrites an existing row's name, so
/// the user's choice sticks.
pub async fn rename_recurring(user: &MaskedUser, recurring_id: &str, merchant_name: &str) -> anyhow::Result<RecurringConfirmResult> {
    update_own_recurring(user, recurring_id, MERCHANT_NAME, json!(merchant_name)).await
}

/// `CreateRecurringInput`.
#[derive(Clone, Debug, Default)]
pub struct CreateRecurringInput {
    pub transaction_ids: Vec<String>,
    pub merchant_key: String,
    pub merchant_name: String,
    /// The caller named the recurring explicitly, so the name also replaces
    /// an existing row's when the create lands on one.
    pub name_is_custom: bool,
    /// A `RecurringCadence`.
    pub cadence: String,
    pub is_income: bool,
}

/// `[...new Set(ids)]`: the distinct ids, each where it first appears.
fn unique_ids(ids: &[String]) -> Vec<String> {
    ids.iter().collect::<IndexSet<_>>().into_iter().cloned().collect()
}

/// Manually create a recurring from explicit transaction ids (the "mark as
/// recurring" affordance), or un-dismiss a previously-dismissed merchant
/// group. A single transaction is allowed: the user is asserting the pattern,
/// and the detection job's auto-attach will pick up future matches. Wrapped
/// in a single exclusive transaction (the database's only writer) so
/// concurrent creates can't put one transaction in two active recurrings.
///
/// Invariants enforced:
///   - REJECT if any transaction is already in ANOTHER active recurring. A
///     transaction may appear in at most one active recurring.
///   - ALLOW re-creating a previously-dismissed merchant group: the ON
///     CONFLICT branch un-dismisses (as `pair_transactions` un-rejects).
///     Landing on a still-suggested row confirms it too: either way the user
///     has just said this merchant recurs.
pub async fn create_recurring(user: &MaskedUser, input: CreateRecurringInput) -> anyhow::Result<RecurringResult> {
    let unique_ids = unique_ids(&input.transaction_ids);
    if unique_ids.is_empty() {
        return Ok(RecurringResult::failed("A recurring needs at least one transaction."));
    }
    let recurring_id = uuid::Uuid::new_v4().to_string();
    let user = user.clone();
    with_transaction(|client| {
        Box::pin(async move {
            create_recurring_on(client, &user, &recurring_id, &input, &unique_ids).await
        })
    })
    .await
}

/// The unique key a merchant's recurring is upserted on: one per user,
/// merchant and direction, dismissed and deleted rows included.
fn merchant_direction_key() -> anyhow::Result<String> {
    recurring::TABLE
        .unique_index_on(&[USER_ID, MERCHANT_KEY, IS_INCOME])
        .ok_or_else(|| {
            anyhow::anyhow!(
                "{RECURRINGS} has no unique index on ({USER_ID}, {MERCHANT_KEY}, {IS_INCOME})"
            )
        })
}

/// The user's live transactions among `ids` (settled ones only when
/// `settled`), with their amounts.
fn own_transactions(user_id: &str, ids: &Json, settled: bool) -> anyhow::Result<Query> {
    let Json::Array(ids) = ids else {
        anyhow::bail!("transaction ids are not a list")
    };
    let mut query = Query::table(TRANSACTIONS)
        .keys(transaction_keys(ids)?)
        .filter(owned_by(&transaction::TABLE, user_id)?)
        .filter(live());
    if settled {
        query = query.filter(col("pending").eq(false));
    }
    Ok(query)
}

/// One of the user's live recurrings other than `except` that is not
/// dismissed and already holds one of `ids`, if there is one: the overlap
/// probe (`transaction_ids && ids`).
fn colliding_recurring(user_id: &str, ids: &Json, except: Option<&str>) -> anyhow::Result<Query> {
    let table = &recurring::TABLE;
    let mut query = Query::table(RECURRINGS)
        .index(
            "idx_recurrings_user_id_updated",
            KeyRange::eq([val(table.value(USER_ID, &json!(user_id))?)]),
        )
        .filter(live())
        .filter(col(STATUS).ne("dismissed"))
        .filter(col(TRANSACTION_IDS).list_overlaps(val(table.value(TRANSACTION_IDS, ids)?)));
    if let Some(except) = except {
        query = query.filter(col(RECURRING_ID).ne(val(table.value(RECURRING_ID, &json!(except))?)));
    }
    Ok(query.columns([RECURRING_ID]).limit(1))
}

/// `ARRAY(SELECT DISTINCT UNNEST(transaction_ids || added))`: each id once.
/// Postgres left the order to its plan; the list keeps each id where it
/// first appears, the members already there first.
fn member_union(added: Expr) -> Expr {
    call(
        Func::ListDistinct,
        [col(TRANSACTION_IDS).list_concat(added)],
    )
}

/// The statements of `create_recurring`, in its exclusive transaction. A
/// refusal has written nothing.
async fn create_recurring_on(
    client: &dyn Executor,
    user: &MaskedUser,
    recurring_id: &str,
    input: &CreateRecurringInput,
    unique_ids: &[String],
) -> anyhow::Result<RecurringResult> {
    let ids = json!(unique_ids);

    // Existence pre-check: every transaction must exist, be alive, and
    // belong to this user. (No `FOR SHARE`: nothing else writes while the
    // transaction is open.)
    let existence = client
        .query(own_transactions(&user.user_id, &ids, false)?.columns([TRANSACTION_ID]))
        .await?;
    if existence.row_count.unwrap_or(0) != unique_ids.len() as u64 {
        return Ok(RecurringResult::failed(TRANSACTIONS_GONE));
    }

    // Collision pre-check: is ANY transaction already in another active
    // recurring? The transaction_ids list makes this a single overlap
    // probe. Rows for the same (merchant_key, is_income) that are merely
    // dismissed don't collide: the upsert below un-dismisses them.
    let collision = client
        .query(colliding_recurring(&user.user_id, &ids, None)?)
        .await?;
    if collision.row_count.unwrap_or(0) > 0 {
        return Ok(RecurringResult::failed(IN_ANOTHER_RECURRING));
    }

    let table = &recurring::TABLE;
    let value = |column: &str, value: Json| table.value(column, &value);
    let upsert = Insert::into(RECURRINGS)
        .set(RECURRING_ID, val(value(RECURRING_ID, json!(recurring_id))?))
        .set(USER_ID, val(value(USER_ID, json!(user.user_id))?))
        .set(
            MERCHANT_KEY,
            val(value(MERCHANT_KEY, json!(input.merchant_key))?),
        )
        .set(
            MERCHANT_NAME,
            val(value(MERCHANT_NAME, json!(input.merchant_name))?),
        )
        .set(CADENCE, val(value(CADENCE, json!(input.cadence))?))
        .set(IS_INCOME, val(value(IS_INCOME, json!(input.is_income))?))
        .set(STATUS, "confirmed")
        .set(TRANSACTION_IDS, val(value(TRANSACTION_IDS, ids.clone())?))
        .on_conflict_update(&merchant_direction_key()?)
        .update(STATUS, "confirmed")
        .update(
            MERCHANT_NAME,
            when(
                val(input.name_is_custom),
                excluded(MERCHANT_NAME),
                col(MERCHANT_NAME),
            ),
        )
        .update(TRANSACTION_IDS, member_union(excluded(TRANSACTION_IDS)))
        .update(IS_DELETED, false)
        .update(UPDATED, now())
        .returning([RECURRING_ID, EXCLUDED_TRANSACTION_IDS]);
    let result = client.insert(upsert).await?;
    let upserted = result
        .rows
        .first()
        .ok_or_else(|| anyhow::anyhow!("The recurring upsert returned no {RECURRING_ID}"))?;
    let created_id = upserted
        .get(RECURRING_ID)
        .and_then(|id| id.as_str())
        .ok_or_else(|| anyhow::anyhow!("The recurring upsert returned no {RECURRING_ID}"))?
        .to_string();
    // Landing on a row the user took some of these transactions out of
    // puts them back for good: they're marked recurring again by hand.
    if let Some(excluded) = readmitted(id_list(upserted, EXCLUDED_TRANSACTION_IDS)?, unique_ids) {
        let readmit = Update::rows(own_recurring(&user.user_id, &created_id)?)
            .set(EXCLUDED_TRANSACTION_IDS, val(table.value(EXCLUDED_TRANSACTION_IDS, &excluded)?));
        client.update(readmit).await?;
    }
    label_confirmed_recurring(client, &user.user_id, &created_id, None).await?;

    Ok(RecurringResult::Ok {
        recurring_id: created_id,
    })
}

/// Whether any of `transactions` runs against a recurring's direction: an
/// income recurring can't hold a charge, nor an expense one a deposit. A
/// negative amount is income; a missing one counts as 0.
fn wrong_direction(transactions: &[Obj], is_income: bool) -> bool {
    transactions.iter().any(|transaction| {
        let amount = transaction.get("amount").and_then(|amount| amount.as_f64()).unwrap_or(0.0);
        (amount < 0.0) != is_income
    })
}

/// Add transactions to an existing recurring (the "add to recurring"
/// affordance on the transaction detail page). The recurring keeps its
/// merchant_key/cadence/is_income; the added transactions just join its
/// member set.
///
/// Invariants enforced (same guards as `create_recurring`):
///   - The recurring must exist, belong to this user, be alive, and not be
///     dismissed (adding to a dismissed group would fight the denylist).
///   - Every transaction must exist, be alive, and belong to this user.
///   - REJECT if any transaction is already in ANOTHER active recurring.
///     Transactions already in THIS recurring are silently deduped.
///   - REJECT if a transaction's direction doesn't match the recurring's
///     is_income: an income recurring can't hold a charge.
pub async fn add_to_recurring(user: &MaskedUser, recurring_id: &str, transaction_ids: &[String]) -> anyhow::Result<RecurringResult> {
    let unique_ids = unique_ids(transaction_ids);
    if unique_ids.is_empty() {
        return Ok(RecurringResult::failed("No transactions to add."));
    }
    let (user, recurring_id) = (user.clone(), recurring_id.to_string());
    with_transaction(|client| {
        Box::pin(
            async move { add_to_recurring_on(client, &user, &recurring_id, &unique_ids).await },
        )
    })
    .await
}

/// The statements of `add_to_recurring`, in its exclusive transaction. A
/// refusal has written nothing.
async fn add_to_recurring_on(
    client: &dyn Executor,
    user: &MaskedUser,
    recurring_id: &str,
    unique_ids: &[String],
) -> anyhow::Result<RecurringResult> {
    let ids = json!(unique_ids);

    let found = own_recurring(&user.user_id, recurring_id)?
        .filter(live())
        .columns([RECURRING_ID, IS_INCOME, STATUS, EXCLUDED_TRANSACTION_IDS]);
    let Some(row) = client.first(found.into()).await? else {
        return Ok(RecurringResult::failed("That recurring no longer exists."));
    };
    if str_of(&row, STATUS) == "dismissed" {
        return Ok(RecurringResult::failed(
            "That recurring was dismissed. Confirm it again before adding transactions.",
        ));
    }
    let is_income = truthy_opt(row.get(IS_INCOME));

    // (No `FOR SHARE`: nothing else writes while the transaction is open.)
    let txns = client
        .query(own_transactions(&user.user_id, &ids, true)?.columns([TRANSACTION_ID, "amount"]))
        .await?;
    if txns.row_count.unwrap_or(0) != unique_ids.len() as u64 {
        return Ok(RecurringResult::failed(TRANSACTIONS_GONE));
    }
    if wrong_direction(&txns.rows, is_income) {
        return Ok(RecurringResult::failed(if is_income {
            "That recurring holds income — only deposits can join it."
        } else {
            "That recurring holds charges — only expenses can join it."
        }));
    }

    let collision = client
        .query(colliding_recurring(
            &user.user_id,
            &ids,
            Some(recurring_id),
        )?)
        .await?;
    if collision.row_count.unwrap_or(0) > 0 {
        return Ok(RecurringResult::failed(IN_ANOTHER_RECURRING));
    }

    let mut joined = Update::rows(own_recurring(&user.user_id, recurring_id)?)
        .set(
            TRANSACTION_IDS,
            member_union(val(recurring::TABLE.value(TRANSACTION_IDS, &ids)?)),
        )
        .set(UPDATED, now());
    // One the user took out before comes back for good.
    if let Some(excluded) = readmitted(id_list(&row, EXCLUDED_TRANSACTION_IDS)?, unique_ids) {
        joined = joined.set(
            EXCLUDED_TRANSACTION_IDS,
            val(recurring::TABLE.value(EXCLUDED_TRANSACTION_IDS, &excluded)?),
        );
    }
    client.update(joined).await?;
    label_confirmed_recurring(client, &user.user_id, recurring_id, Some(unique_ids)).await?;

    Ok(RecurringResult::Ok {
        recurring_id: recurring_id.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::js::json_stringify;
    use crate::server::database::client::test_database;
    use crate::server::database::models::{sharing, user};

    /// The object a `json!` literal wrote.
    fn obj(value: Json) -> Obj {
        match value {
            Json::Object(map) => map,
            other => panic!("not an object: {other}"),
        }
    }

    fn recurring_row(overrides: Json) -> Row {
        let mut row = obj(json!({
            "recurring_id": "rec-1",
            "user_id": "usr-1",
            "merchant_key": "netflix",
            "merchant_name": "Netflix",
            "cadence": "monthly",
            "is_income": false,
            "status": "confirmed",
            "transaction_ids": ["tx-1", "tx-2"],
            "excluded_transaction_ids": [],
            "label_budget_id": "b-1",
            "label_category_id": null,
            "splits": [{ "amount": 5, "label": { "budget_id": null, "category_id": "c-1" } }],
            "splits_since": "2026-03-01",
            "created_at": "2026-01-01T00:00:00.000Z",
            "updated": "2026-06-01T00:00:00.000Z",
            "is_deleted": false,
        }));
        row.extend(obj(overrides));
        recurring::TABLE.validate(row).unwrap()
    }

    fn transactions(ids: &[&str]) -> HashMap<String, Json> {
        ids.iter().map(|id| (id.to_string(), json!({ "transaction_id": id }))).collect()
    }

    /// What `get_recurrings` makes of the rows its two queries returned.
    fn assemble(all: &[Row], txn_by_id: &HashMap<String, Json>, include_deleted: bool) -> Vec<Recurring> {
        let visible: Vec<&Row> = all.iter().filter(|recurring| is_visible(recurring)).collect();
        let evictions = if include_deleted {
            all.iter().filter(|recurring| !is_visible(recurring)).map(to_eviction).collect()
        } else {
            Vec::new()
        };
        resolve_recurrings(&visible, txn_by_id, include_deleted, evictions)
    }

    fn ids(recurrings: &[Recurring]) -> Vec<&str> {
        recurrings.iter().map(|recurring| recurring["recurring_id"].as_str().unwrap()).collect()
    }

    #[test]
    fn a_recurring_carries_its_live_members_label_and_splits() {
        let rows = [recurring_row(json!({ "transaction_ids": ["tx-2", "tx-gone", "tx-1"] }))];
        let result = assemble(&rows, &transactions(&["tx-1", "tx-2"]), false);
        assert_eq!(
            json_stringify(&Json::Array(result)),
            json_stringify(&json!([{
                "recurring_id": "rec-1",
                "merchant_key": "netflix",
                "merchant_name": "Netflix",
                "cadence": "monthly",
                "is_income": false,
                "status": "confirmed",
                "transactions": [{ "transaction_id": "tx-2" }, { "transaction_id": "tx-1" }],
                "label": { "budget_id": "b-1", "category_id": null },
                "splits": [{ "amount": 5, "label": { "budget_id": null, "category_id": "c-1" } }],
                "updated": "2026-06-01T00:00:00.000Z",
            }]))
        );
    }

    #[test]
    fn dismissed_and_deleted_recurrings_are_hidden() {
        assert!(is_visible(&recurring_row(json!({}))));
        assert!(is_visible(&recurring_row(json!({ "status": "suggested", "is_deleted": null }))));
        assert!(!is_visible(&recurring_row(json!({ "status": "dismissed" }))));
        assert!(!is_visible(&recurring_row(json!({ "is_deleted": true }))));
    }

    #[test]
    fn active_recurrings_come_first_then_hidden_ones_then_memberless_ones() {
        let rows = [
            recurring_row(json!({ "recurring_id": "r1", "status": "dismissed" })),
            recurring_row(json!({ "recurring_id": "r2", "transaction_ids": ["tx-gone"] })),
            recurring_row(json!({ "recurring_id": "r3", "status": "suggested" })),
            recurring_row(json!({ "recurring_id": "r4", "is_deleted": true, "updated": null })),
            recurring_row(json!({ "recurring_id": "r5", "transaction_ids": [] })),
        ];
        let txns = transactions(&["tx-1", "tx-2"]);

        let delta = assemble(&rows, &txns, true);
        assert_eq!(ids(&delta), ["r3", "r1", "r4", "r2", "r5"]);
        assert_eq!(delta[0]["transactions"].as_array().unwrap().len(), 2);
        for eviction in &delta[1..] {
            assert_eq!(eviction["transactions"], json!([]));
            assert_eq!(eviction["label"], json!({ "budget_id": "b-1", "category_id": null }));
            assert_eq!(eviction["splits"].as_array().unwrap().len(), 1);
        }
        assert_eq!(delta[2]["updated"], Json::Null);

        // Without eviction signals the hidden and memberless recurrings are simply left out.
        assert_eq!(ids(&assemble(&rows, &txns, false)), ["r3"]);
    }

    #[test]
    fn a_label_is_empty_when_it_names_neither_a_budget_nor_a_category() {
        let label = |value: Json| Label::of(&obj(value), "budget_id", "category_id");
        assert!(label(json!({ "budget_id": null, "category_id": null })).is_empty());
        assert!(label(json!({})).is_empty());
        assert!(label(json!({ "budget_id": "", "category_id": "" })).is_empty());
        assert!(!label(json!({ "budget_id": "b-1", "category_id": null })).is_empty());
        assert!(!label(json!({ "budget_id": null, "category_id": "c-1" })).is_empty());
        assert!(Label::EMPTY.is_empty());
        assert_eq!(label(json!({ "category_id": "c-1" })), Label { budget_id: Json::Null, category_id: json!("c-1") });
    }

    #[test]
    fn a_budget_only_default_marks_the_category_empty_on_purpose() {
        let label = |value: Json| Label::of(&obj(value), "budget_id", "category_id");
        assert_eq!(label(json!({ "budget_id": "b-1", "category_id": null })).confidence(), 0);
        assert_eq!(label(json!({ "budget_id": "b-1", "category_id": "c-1" })).confidence(), 1);
        assert_eq!(label(json!({ "budget_id": null, "category_id": "c-1" })).confidence(), 1);
    }

    #[test]
    fn splits_total_is_rounded_to_cents() {
        let split = |amount: f64| json!({ "amount": amount, "label": { "budget_id": null, "category_id": null } });
        assert_eq!(splits_total(&[split(0.1), split(0.2)]), 0.3);
        assert_eq!(splits_total(&[split(12.34), split(5.0), split(0.01)]), 17.35);
        assert_eq!(splits_total(&[split(1.005)]), 1.0);
        assert_eq!(splits_total(&[]), 0.0);
    }

    // What `splits.reduce((sum, s) => sum + s.amount, 0)` gives in JavaScript, then rounded.
    #[test]
    fn splits_total_adds_what_is_not_a_number_as_javascript_does() {
        let total = |amounts: Json| -> f64 {
            let splits: Vec<Json> = amounts.as_array().unwrap().iter().map(|amount| json!({ "amount": amount })).collect();
            splits_total(&splits)
        };
        assert_eq!(total(json!([2.5, null, true, false])), 3.5);
        // 0 + "5" is "05", and "05" + 2.5 is "052.5".
        assert_eq!(total(json!(["5"])), 5.0);
        assert_eq!(total(json!(["5", 2.5])), 52.5);
        // "1.52null" is not a number.
        assert!(total(json!([1.5, "2", null])).is_nan());
        assert!(total(json!([1, {}])).is_nan());
        assert_eq!(total(json!([1, [2]])), 12.0);
        assert!(splits_total(&[json!({ "label": {} })]).is_nan());
        assert!(splits_total(&[json!({ "amount": "1" }), json!({})]).is_nan());
        assert!(splits_total(&[json!(5)]).is_nan());
    }

    #[test]
    fn split_label_ids_are_the_ones_the_splits_name() {
        let splits = [
            json!({ "amount": 1, "label": { "budget_id": "b-1", "category_id": null } }),
            json!({ "amount": 2, "label": { "budget_id": null, "category_id": "c-1" } }),
            json!({ "amount": 3, "label": { "budget_id": "b-1", "category_id": "c-2" } }),
            json!({ "amount": 4, "label": {} }),
            json!({ "amount": 5, "label": { "budget_id": "", "category_id": 0 } }),
        ];
        assert_eq!(split_label_ids(&splits, "budget_id").unwrap(), [&json!("b-1"), &json!("b-1")]);
        assert_eq!(split_label_ids(&splits, "category_id").unwrap(), [&json!("c-1"), &json!("c-2")]);

        // A split with no label is an error, as reading through `undefined` is.
        assert!(split_label_ids(&[json!({ "amount": 1 })], "budget_id").is_err());
        assert!(split_label_ids(&[json!({ "amount": 1, "label": null })], "category_id").is_err());
        assert!(split_label_ids(&[Json::Null], "budget_id").is_err());
    }

    #[test]
    fn unique_ids_keep_the_first_appearance_of_each() {
        let ids: Vec<String> = ["tx-2", "tx-1", "tx-2", "tx-3", "tx-1"].iter().map(|id| id.to_string()).collect();
        assert_eq!(unique_ids(&ids), ["tx-2", "tx-1", "tx-3"]);
        assert!(unique_ids(&[]).is_empty());
    }

    #[test]
    fn a_transaction_joins_only_a_recurring_of_its_direction() {
        let rows = |amounts: &[Json]| -> Vec<Obj> {
            amounts.iter().map(|amount| obj(json!({ "transaction_id": "tx", "amount": amount }))).collect()
        };
        // A negative amount is a deposit.
        assert!(!wrong_direction(&rows(&[json!(-1200), json!(-0.01)]), true));
        assert!(wrong_direction(&rows(&[json!(-1200), json!(15.99)]), true));
        assert!(!wrong_direction(&rows(&[json!(15.99), json!(9)]), false));
        assert!(wrong_direction(&rows(&[json!(15.99), json!(-9)]), false));
        // Zero and a missing amount count as charges.
        assert!(wrong_direction(&rows(&[json!(0)]), true));
        assert!(!wrong_direction(&rows(&[Json::Null]), false));
        assert!(!wrong_direction(&[], true));
    }


    fn user() -> MaskedUser {
        MaskedUser { user_id: "usr-1".into(), username: "tester".into() }
    }

    // A route handler and the detection job are boxed `Send` futures, so what they await has to be `Send` too.
    #[test]
    fn the_futures_can_be_awaited_from_a_route() {
        fn assert_send<T: Send>(_future: T) {}
        let user = user();
        let ids = ["tx-1".to_string()];
        assert_send(get_recurrings(&user, GetRecurringsOptions::default()));
        assert_send(label_confirmed_recurring(
            pool(),
            "usr-1",
            "rec-1",
            Some(&ids),
        ));
        assert_send(confirm_recurring(&user, "rec-1"));
        assert_send(set_recurring_label(&user, "rec-1", &Obj::new()));
        assert_send(set_recurring_splits(&user, "rec-1", &[]));
        assert_send(dismiss_recurring(&user, "rec-1"));
        assert_send(remove_from_recurring(&user, "rec-1", "tx-1"));
        assert_send(rename_recurring(&user, "rec-1", "Netflix"));
        assert_send(create_recurring(&user, CreateRecurringInput::default()));
        assert_send(add_to_recurring(&user, "rec-1", &ids));
    }

    #[test]
    fn results_are_their_ok_objects() {
        assert_eq!(
            json_stringify(
                &RecurringResult::Ok {
                    recurring_id: "r".into()
                }
                .to_json()
            ),
            r#"{"ok":true,"recurring_id":"r"}"#
        );
        assert_eq!(
            json_stringify(&RecurringResult::Failed { error: "no".into() }.to_json()),
            r#"{"ok":false,"error":"no"}"#
        );
        assert_eq!(
            json_stringify(&RecurringConfirmResult::Ok.to_json()),
            r#"{"ok":true}"#
        );
        assert_eq!(
            json_stringify(&RecurringConfirmResult::not_found().to_json()),
            r#"{"ok":false,"error":"Recurring not found."}"#
        );
    }

    // Against a real database (see `client::test_database`; skipped, passing,
    // without `TEST_DATABASE_URL`). Every test makes users, transactions and
    // recurrings of its own.

    fn new_id(prefix: &str) -> String {
        format!("{prefix}-{}", uuid::Uuid::new_v4().simple())
    }

    fn new_uuid() -> Json {
        json!(uuid::Uuid::new_v4().to_string())
    }

    async fn new_user() -> MaskedUser {
        let username = new_id("recurrings");
        let row = user::TABLE
            .insert(
                &obj(json!({ "username": username })),
                Some(&[USER_ID]),
                false,
            )
            .await
            .unwrap()
            .unwrap();
        MaskedUser {
            user_id: row[USER_ID].as_str().unwrap().to_string(),
            username,
        }
    }

    /// A settled $15.99 charge of `owner` on 2026-03-05, `fields` over that.
    async fn new_transaction(owner: &MaskedUser, fields: Json) -> String {
        let mut row = obj(json!({
            "transaction_id": new_id("tx"),
            "user_id": owner.user_id,
            "account_id": "acc-1",
            "amount": 15.99,
            "date": "2026-03-05",
            "pending": false,
        }));
        row.extend(obj(fields));
        let inserted = transaction::TABLE
            .insert(&row, None, false)
            .await
            .unwrap()
            .unwrap();
        inserted[TRANSACTION_ID].as_str().unwrap().to_string()
    }

    /// A confirmed recurring of `owner` with no members, `fields` over that.
    async fn new_recurring(owner: &MaskedUser, fields: Json) -> String {
        let mut row = obj(json!({
            "recurring_id": new_uuid(),
            "user_id": owner.user_id,
            "merchant_key": new_id("merchant"),
            "merchant_name": "Netflix",
            "cadence": "monthly",
            "is_income": false,
            "status": "confirmed",
            "transaction_ids": [],
        }));
        row.extend(obj(fields));
        let inserted = recurring::TABLE
            .insert(&row, None, false)
            .await
            .unwrap()
            .unwrap();
        inserted[RECURRING_ID].as_str().unwrap().to_string()
    }

    /// A recurring as stored, deleted or not.
    async fn stored(recurring_id: &str) -> Row {
        let options = SearchFilters {
            exclude_deleted: Some(false),
            ..Default::default()
        };
        let rows = recurring::TABLE
            .query(filters! { RECURRING_ID => recurring_id }, options, None)
            .await
            .unwrap();
        rows.into_iter()
            .next()
            .unwrap_or_else(|| panic!("no recurring {recurring_id}"))
    }

    /// A transaction's `(label_budget_id, label_category_id, label_category_confidence)`.
    async fn label_of(transaction_id: &str) -> (Json, Json, Json) {
        let query = Query::table(TRANSACTIONS).key([transaction_id]).columns([
            LABEL_BUDGET_ID,
            LABEL_CATEGORY_ID,
            LABEL_CATEGORY_CONFIDENCE,
        ]);
        let row = pool().first(query.into()).await.unwrap().unwrap();
        (
            row[LABEL_BUDGET_ID].clone(),
            row[LABEL_CATEGORY_ID].clone(),
            row[LABEL_CATEGORY_CONFIDENCE].clone(),
        )
    }

    fn labeled(budget_id: &Json, category_id: &Json, confidence: f64) -> (Json, Json, Json) {
        (budget_id.clone(), category_id.clone(), num(confidence))
    }

    const UNLABELED: (Json, Json, Json) = (Json::Null, Json::Null, Json::Null);

    /// A transaction's live splits as `(amount, label_budget_id,
    /// label_category_id, label_category_confidence)`, by amount.
    async fn splits_of(transaction_id: &str) -> Vec<(f64, Json, Json, Json)> {
        let query = Query::table(SPLIT_TRANSACTIONS)
            .index(
                "idx_split_transactions_transaction_id",
                KeyRange::eq([transaction_id]),
            )
            .filter(live())
            .order_by(col("amount"));
        let rows = pool().query(query).await.unwrap().rows;
        rows.iter()
            .map(|row| {
                (
                    row["amount"].as_f64().unwrap(),
                    row[LABEL_BUDGET_ID].clone(),
                    row[LABEL_CATEGORY_ID].clone(),
                    row[LABEL_CATEGORY_CONFIDENCE].clone(),
                )
            })
            .collect()
    }

    fn strings(ids: &[&String]) -> Vec<String> {
        ids.iter().map(|id| id.to_string()).collect()
    }

    // labelConfirmedRecurring

    #[test]
    fn labeling_a_recurring_that_is_not_confirmed_changes_nothing() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let ann = new_user().await;
            let tx = new_transaction(&ann, json!({})).await;
            let (budget, category) = (new_uuid(), new_uuid());
            let splits =
                json!([{ "amount": 5, "label": { "budget_id": null, "category_id": null } }]);
            for status in ["suggested", "dismissed"] {
                let recurring = new_recurring(
                    &ann,
                    json!({ "status": status, "label_budget_id": budget, "label_category_id": category, "splits": splits, "splits_since": "2026-01-01" }),
                )
                .await;
                label_confirmed_recurring(
                    pool(),
                    &ann.user_id,
                    &recurring,
                    Some(std::slice::from_ref(&tx)),
                )
                .await
                .unwrap();
                label_confirmed_recurring(pool(), &ann.user_id, &recurring, None)
                    .await
                    .unwrap();
            }
            // Nor is someone else's recurring labeled.
            let bob = new_user().await;
            let recurring = new_recurring(&ann, json!({ "label_budget_id": budget, "label_category_id": category, "transaction_ids": [tx] })).await;
            label_confirmed_recurring(pool(), &bob.user_id, &recurring, None)
                .await
                .unwrap();
            assert_eq!(label_of(&tx).await, UNLABELED);
            assert!(splits_of(&tx).await.is_empty());
        })
    }

    #[test]
    fn joining_charges_are_split_then_labeled_with_the_default() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let ann = new_user().await;
            let (budget, other_budget, category) = (new_uuid(), new_uuid(), new_uuid());
            let charge = new_transaction(&ann, json!({ "amount": 50, "date": "2026-03-10" })).await;
            let refund =
                new_transaction(&ann, json!({ "amount": -20, "date": "2026-04-01" })).await;
            // Before the splits' start, too small to leave a remainder, already split.
            let early = new_transaction(&ann, json!({ "amount": 50, "date": "2026-02-28" })).await;
            let small = new_transaction(&ann, json!({ "amount": 0.3, "date": "2026-03-10" })).await;
            let split = new_transaction(&ann, json!({ "amount": 50, "date": "2026-03-10" })).await;
            split_transaction::TABLE
                .insert(
                    &obj(json!({ "user_id": ann.user_id, "transaction_id": split, "account_id": "acc-1", "amount": 1, "date": "2026-03-10" })),
                    None,
                    false,
                )
                .await
                .unwrap();
            // One the user labeled otherwise keeps its label.
            let exception = new_transaction(&ann, json!({ "label_budget_id": other_budget, "label_category_id": category, "label_category_confidence": 1 })).await;
            let recurring = new_recurring(
                &ann,
                json!({
                    "label_budget_id": budget,
                    "label_category_id": null,
                    "splits": [
                        { "amount": 0.1, "label": { "budget_id": other_budget, "category_id": null } },
                        { "amount": 0.2, "label": { "budget_id": null, "category_id": category } },
                    ],
                    "splits_since": "2026-03-01",
                }),
            )
            .await;
            let joining = strings(&[&charge, &refund, &early, &small, &split, &exception]);
            label_confirmed_recurring(pool(), &ann.user_id, &recurring, Some(&joining))
                .await
                .unwrap();

            // Each split takes the charge's sign; a category is a confirmed
            // label, a budget alone a cleared one.
            assert_eq!(
                splits_of(&charge).await,
                [
                    (0.1, other_budget.clone(), Json::Null, json!(0)),
                    (0.2, Json::Null, category.clone(), json!(1))
                ]
            );
            assert_eq!(
                splits_of(&refund).await,
                [
                    (-0.2, Json::Null, category.clone(), json!(1)),
                    (-0.1, other_budget.clone(), Json::Null, json!(0))
                ]
            );
            for whole in [&early, &small] {
                assert!(splits_of(whole).await.is_empty(), "{whole}");
            }
            assert_eq!(splits_of(&split).await.len(), 1);
            // Whatever its label, a charge is split.
            assert_eq!(splits_of(&exception).await.len(), 2);
            // A budget-only default marks the category empty on purpose (0).
            for follower in [&charge, &refund, &early, &small, &split] {
                assert_eq!(
                    label_of(follower).await,
                    labeled(&budget, &Json::Null, 0.0),
                    "{follower}"
                );
            }
            assert_eq!(
                label_of(&exception).await,
                labeled(&other_budget, &category, 1.0)
            );
            // The recurring's members are not the ones labeled here.
            assert_eq!(stored(&recurring).await[TRANSACTION_IDS], json!([]));
        })
    }

    #[test]
    fn joining_charges_without_a_default_keep_their_labels() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let ann = new_user().await;
            let (budget, category) = (new_uuid(), new_uuid());
            let member = new_transaction(&ann, json!({ "label_budget_id": budget, "label_category_id": category, "label_category_confidence": 1 })).await;
            let joining = new_transaction(&ann, json!({})).await;
            let recurring = new_recurring(&ann, json!({ "transaction_ids": [member] })).await;
            label_confirmed_recurring(
                pool(),
                &ann.user_id,
                &recurring,
                Some(std::slice::from_ref(&joining)),
            )
            .await
            .unwrap();
            // A cleared default stays cleared: nothing is seeded, nothing labeled.
            let row = stored(&recurring).await;
            assert_eq!(
                (row[LABEL_BUDGET_ID].clone(), row[LABEL_CATEGORY_ID].clone()),
                (Json::Null, Json::Null)
            );
            assert_eq!(label_of(&joining).await, UNLABELED);

            // An empty list of joining charges is not a confirm either.
            let with_splits = new_recurring(
                &ann,
                json!({ "transaction_ids": [member], "splits": [{ "amount": 1, "label": { "budget_id": null, "category_id": null } }], "splits_since": "2026-01-01" }),
            )
            .await;
            label_confirmed_recurring(pool(), &ann.user_id, &with_splits, Some(&[]))
                .await
                .unwrap();
            assert_eq!(stored(&with_splits).await[LABEL_CATEGORY_ID], Json::Null);
            assert!(splits_of(&member).await.is_empty());
        })
    }

    #[test]
    fn splits_need_a_start_date() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let ann = new_user().await;
            let category = new_uuid();
            let joining = new_transaction(&ann, json!({ "amount": 40 })).await;
            let recurring = new_recurring(
                &ann,
                json!({ "label_category_id": category, "splits": [{ "amount": 1, "label": { "budget_id": null, "category_id": null } }] }),
            )
            .await;
            label_confirmed_recurring(
                pool(),
                &ann.user_id,
                &recurring,
                Some(std::slice::from_ref(&joining)),
            )
            .await
            .unwrap();
            assert!(splits_of(&joining).await.is_empty());
            // A category default is a confirmed label.
            assert_eq!(
                label_of(&joining).await,
                labeled(&Json::Null, &category, 1.0)
            );
        })
    }

    #[test]
    fn confirming_without_a_default_seeds_one_from_the_members() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let ann = new_user().await;
            let (budget, streaming, films) = (new_uuid(), new_uuid(), new_uuid());
            let confirmed = |category: &Json, date: &str| json!({ "label_budget_id": budget, "label_category_id": category, "label_category_confidence": 1, "date": date });
            let k1 = new_transaction(&ann, confirmed(&streaming, "2026-03-01")).await;
            let k2 = new_transaction(&ann, confirmed(&streaming, "2026-04-01")).await;
            let k3 = new_transaction(&ann, confirmed(&films, "2026-05-01")).await;
            let k4 = new_transaction(&ann, json!({ "date": "2026-06-01" })).await;
            let suggested = new_transaction(&ann, json!({ "label_budget_id": budget, "label_category_id": films, "label_category_confidence": 0.6 })).await;
            let recurring = new_recurring(
                &ann,
                json!({
                    "transaction_ids": [k1, k2, k3, k4, suggested],
                    "splits": [{ "amount": 1, "label": { "budget_id": null, "category_id": null } }],
                    "splits_since": "2026-01-01",
                }),
            )
            .await;
            label_confirmed_recurring(pool(), &ann.user_id, &recurring, None)
                .await
                .unwrap();
            // Streaming was confirmed twice, films once.
            let row = stored(&recurring).await;
            assert_eq!(
                (row[LABEL_BUDGET_ID].clone(), row[LABEL_CATEGORY_ID].clone()),
                (budget.clone(), streaming.clone())
            );
            for follower in [&k1, &k2, &k4, &suggested] {
                assert_eq!(
                    label_of(follower).await,
                    labeled(&budget, &streaming, 1.0),
                    "{follower}"
                );
            }
            assert_eq!(label_of(&k3).await, labeled(&budget, &films, 1.0));
            // Confirming splits none of the members.
            for member in [&k1, &k2, &k3, &k4] {
                assert!(splits_of(member).await.is_empty());
            }

            // On a tie, the label confirmed most recently wins.
            let tied = new_recurring(&ann, json!({ "transaction_ids": [k1, k3] })).await;
            label_confirmed_recurring(pool(), &ann.user_id, &tied, None)
                .await
                .unwrap();
            assert_eq!(stored(&tied).await[LABEL_CATEGORY_ID], films);
            // A member listed twice counts once: films, twice, beats streaming.
            let f1 = new_transaction(&ann, confirmed(&films, "2026-01-01")).await;
            let f2 = new_transaction(&ann, confirmed(&films, "2026-01-02")).await;
            let repeated =
                new_recurring(&ann, json!({ "transaction_ids": [k1, k1, f1, f2] })).await;
            label_confirmed_recurring(pool(), &ann.user_id, &repeated, None)
                .await
                .unwrap();
            assert_eq!(stored(&repeated).await[LABEL_CATEGORY_ID], films);
        })
    }

    #[test]
    fn nothing_to_seed_from_relabels_nothing() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let ann = new_user().await;
            let (budget, category) = (new_uuid(), new_uuid());
            let unlabeled = new_transaction(&ann, json!({})).await;
            // Labeled, but only as a suggestion, or confirmed with no category, or deleted.
            let suggested = new_transaction(&ann, json!({ "label_budget_id": budget, "label_category_id": category, "label_category_confidence": 0.9 })).await;
            let cleared = new_transaction(
                &ann,
                json!({ "label_budget_id": budget, "label_category_confidence": 1 }),
            )
            .await;
            let deleted = new_transaction(&ann, json!({ "label_category_id": category, "label_category_confidence": 1, "is_deleted": true })).await;
            let recurring = new_recurring(
                &ann,
                json!({ "transaction_ids": [unlabeled, suggested, cleared, deleted] }),
            )
            .await;
            label_confirmed_recurring(pool(), &ann.user_id, &recurring, None)
                .await
                .unwrap();
            assert_eq!(stored(&recurring).await[LABEL_CATEGORY_ID], Json::Null);
            assert_eq!(label_of(&unlabeled).await, UNLABELED);
            assert_eq!(label_of(&suggested).await, labeled(&budget, &category, 0.9));
        })
    }

    #[test]
    fn stored_splits_that_are_not_a_list_fail_only_when_they_would_be_applied() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let ann = new_user().await;
            let joining = [new_transaction(&ann, json!({ "amount": 40 })).await];
            for (splits, since, fails) in [
                (json!({}), json!("2026-01-01"), true),
                (json!("text"), json!("2026-01-01"), true),
                (json!(5), json!("2026-01-01"), true),
                (json!({}), Json::Null, false),
                (json!(""), json!("2026-01-01"), false),
            ] {
                // Stored as is, past the model's checks.
                let recurring = uuid::Uuid::new_v4().to_string();
                let insert = Insert::into(RECURRINGS)
                    .set(
                        RECURRING_ID,
                        val(recurring::TABLE
                            .value(RECURRING_ID, &json!(recurring))
                            .unwrap()),
                    )
                    .set(
                        USER_ID,
                        val(recurring::TABLE
                            .value(USER_ID, &json!(ann.user_id))
                            .unwrap()),
                    )
                    .set(MERCHANT_KEY, new_id("merchant").as_str())
                    .set(MERCHANT_NAME, "Netflix")
                    .set(CADENCE, "monthly")
                    .set(IS_INCOME, false)
                    .set(STATUS, "confirmed")
                    .set(
                        SPLITS,
                        val(Value::Json(crate::server::database::client::to_db_json(
                            &splits,
                        ))),
                    )
                    .set(
                        SPLITS_SINCE,
                        val(recurring::TABLE.value(SPLITS_SINCE, &since).unwrap()),
                    );
                pool().insert(insert).await.unwrap();
                let result =
                    label_confirmed_recurring(pool(), &ann.user_id, &recurring, Some(&joining))
                        .await;
                assert_eq!(result.is_err(), fails, "{splits} since {since}");
            }
            assert!(splits_of(&joining[0]).await.is_empty());
        })
    }

    #[test]
    fn a_split_value_that_is_not_of_its_column_fails_whether_or_not_a_charge_is_split() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let ann = new_user().await;
            // Before the splits' start: no charge is eligible.
            let joining =
                [new_transaction(&ann, json!({ "amount": 40, "date": "2025-01-01" })).await];
            for split in [
                json!({ "amount": "lots", "label": { "budget_id": null, "category_id": null } }),
                json!({ "amount": 1, "label": { "budget_id": "not-a-uuid", "category_id": null } }),
            ] {
                let recurring = new_recurring(
                    &ann,
                    json!({ "splits": [split], "splits_since": "2026-01-01" }),
                )
                .await;
                let error =
                    label_confirmed_recurring(pool(), &ann.user_id, &recurring, Some(&joining))
                        .await
                        .unwrap_err();
                assert_eq!(
                    crate::server::database::client::sqlstate(&error).as_deref(),
                    Some("22P02"),
                    "{split}"
                );
            }
            // A split without a label fails before anything is read.
            let recurring = new_recurring(
                &ann,
                json!({ "splits": [{ "amount": 1 }], "splits_since": "2026-01-01" }),
            )
            .await;
            let error = label_confirmed_recurring(pool(), &ann.user_id, &recurring, Some(&joining))
                .await
                .unwrap_err();
            assert_eq!(error.to_string(), "A recurring split has no label");
        })
    }

    // confirmRecurring

    #[test]
    fn confirming_flips_the_status_and_labels_the_members() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let ann = new_user().await;
            let (budget, category) = (new_uuid(), new_uuid());
            let member = new_transaction(&ann, json!({})).await;
            let recurring = new_recurring(
                &ann,
                json!({ "status": "suggested", "label_budget_id": budget, "label_category_id": category, "transaction_ids": [member], "updated": "2001-01-01T00:00:00.000Z" }),
            )
            .await;
            assert_eq!(
                confirm_recurring(&ann, &recurring).await.unwrap(),
                RecurringConfirmResult::Ok
            );
            let row = stored(&recurring).await;
            assert_eq!(row[STATUS], json!("confirmed"));
            assert_ne!(row[UPDATED], json!("2001-01-01T00:00:00.000Z"));
            assert_eq!(label_of(&member).await, labeled(&budget, &category, 1.0));
        })
    }

    #[test]
    fn confirming_a_missing_deleted_or_someone_elses_recurring_is_not_found() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (ann, bob) = (new_user().await, new_user().await);
            let missing = uuid::Uuid::new_v4().to_string();
            assert_eq!(
                confirm_recurring(&ann, &missing).await.unwrap(),
                RecurringConfirmResult::not_found()
            );
            let deleted =
                new_recurring(&ann, json!({ "status": "suggested", "is_deleted": true })).await;
            assert_eq!(
                confirm_recurring(&ann, &deleted).await.unwrap(),
                RecurringConfirmResult::not_found()
            );
            let anns = new_recurring(&ann, json!({ "status": "suggested" })).await;
            assert_eq!(
                confirm_recurring(&bob, &anns).await.unwrap(),
                RecurringConfirmResult::not_found()
            );
            for recurring in [&deleted, &anns] {
                assert_eq!(stored(recurring).await[STATUS], json!("suggested"));
            }
            // An id that is no uuid is an error, as Postgres refused it.
            let error = confirm_recurring(&ann, "rec-1").await.unwrap_err();
            assert_eq!(
                crate::server::database::client::sqlstate(&error).as_deref(),
                Some("22P02")
            );
        })
    }

    // setRecurringLabel

    #[test]
    fn a_suggested_recurring_keeps_the_label_without_relabeling() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let ann = new_user().await;
            let budget = new_uuid();
            let member = new_transaction(&ann, json!({})).await;
            let recurring = new_recurring(
                &ann,
                json!({ "status": "suggested", "transaction_ids": [member] }),
            )
            .await;
            let result = set_recurring_label(
                &ann,
                &recurring,
                &obj(json!({ "budget_id": budget, "category_id": null })),
            )
            .await
            .unwrap();
            assert_eq!(result, RecurringConfirmResult::Ok);
            let row = stored(&recurring).await;
            assert_eq!(
                (row[LABEL_BUDGET_ID].clone(), row[LABEL_CATEGORY_ID].clone()),
                (budget, Json::Null)
            );
            assert_eq!(label_of(&member).await, UNLABELED);
        })
    }

    #[test]
    fn a_confirmed_recurring_moves_the_followers_of_the_old_default() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let ann = new_user().await;
            let (old_budget, new_budget, other_budget) = (new_uuid(), new_uuid(), new_uuid());
            let (old_category, new_category, films) = (new_uuid(), new_uuid(), new_uuid());
            let follower = new_transaction(&ann, json!({ "label_budget_id": old_budget, "label_category_id": old_category, "label_category_confidence": 1 })).await;
            let unlabeled = new_transaction(&ann, json!({})).await;
            let cleared = new_transaction(
                &ann,
                json!({ "label_budget_id": old_budget, "label_category_confidence": 0 }),
            )
            .await;
            let exception = new_transaction(&ann, json!({ "label_budget_id": old_budget, "label_category_id": films, "label_category_confidence": 1 })).await;
            let moved = new_transaction(
                &ann,
                json!({ "label_budget_id": other_budget, "label_category_confidence": 0 }),
            )
            .await;
            let recurring = new_recurring(
                &ann,
                json!({ "label_budget_id": old_budget, "label_category_id": old_category, "transaction_ids": [follower, unlabeled, cleared, exception, moved] }),
            )
            .await;
            set_recurring_label(
                &ann,
                &recurring,
                &obj(json!({ "budget_id": new_budget, "category_id": new_category })),
            )
            .await
            .unwrap();
            for member in [&follower, &unlabeled, &cleared] {
                assert_eq!(
                    label_of(member).await,
                    labeled(&new_budget, &new_category, 1.0),
                    "{member}"
                );
            }
            assert_eq!(
                label_of(&exception).await,
                labeled(&old_budget, &films, 1.0)
            );
            assert_eq!(
                label_of(&moved).await,
                labeled(&other_budget, &Json::Null, 0.0)
            );
        })
    }

    #[test]
    fn with_no_stored_default_the_followers_are_those_of_the_most_confirmed_label() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let ann = new_user().await;
            let (budget, new_budget, category, films) =
                (new_uuid(), new_uuid(), new_uuid(), new_uuid());
            let confirmed = |category: &Json| json!({ "label_budget_id": budget, "label_category_id": category, "label_category_confidence": 1 });
            let (a, b) = (
                new_transaction(&ann, confirmed(&category)).await,
                new_transaction(&ann, confirmed(&category)).await,
            );
            let exception = new_transaction(&ann, confirmed(&films)).await;
            let recurring =
                new_recurring(&ann, json!({ "transaction_ids": [a, b, exception] })).await;
            set_recurring_label(&ann, &recurring, &obj(json!({ "budget_id": new_budget })))
                .await
                .unwrap();
            // A budget-only default: the category is cleared on purpose.
            for follower in [&a, &b] {
                assert_eq!(
                    label_of(follower).await,
                    labeled(&new_budget, &Json::Null, 0.0)
                );
            }
            assert_eq!(label_of(&exception).await, labeled(&budget, &films, 1.0));
        })
    }

    #[test]
    fn clearing_the_default_relabels_nothing_and_a_missing_recurring_is_not_found() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (ann, bob) = (new_user().await, new_user().await);
            let budget = new_uuid();
            let member = new_transaction(&ann, json!({})).await;
            let recurring = new_recurring(
                &ann,
                json!({ "label_budget_id": budget, "transaction_ids": [member] }),
            )
            .await;
            // A missing key is null.
            assert_eq!(
                set_recurring_label(&ann, &recurring, &Obj::new())
                    .await
                    .unwrap(),
                RecurringConfirmResult::Ok
            );
            assert_eq!(stored(&recurring).await[LABEL_BUDGET_ID], Json::Null);
            assert_eq!(label_of(&member).await, UNLABELED);

            let label = obj(json!({ "budget_id": budget }));
            assert_eq!(
                set_recurring_label(&bob, &recurring, &label).await.unwrap(),
                RecurringConfirmResult::not_found()
            );
            let deleted = new_recurring(&ann, json!({ "is_deleted": true })).await;
            assert_eq!(
                set_recurring_label(&ann, &deleted, &label).await.unwrap(),
                RecurringConfirmResult::not_found()
            );
            assert_eq!(stored(&recurring).await[LABEL_BUDGET_ID], Json::Null);
            // A label that is no uuid is an error, and nothing is stored.
            let error = set_recurring_label(&ann, &recurring, &obj(json!({ "budget_id": "b-1" })))
                .await
                .unwrap_err();
            assert_eq!(
                crate::server::database::client::sqlstate(&error).as_deref(),
                Some("22P02")
            );
        })
    }

    // createRecurring

    fn input(merchant_key: &str, transaction_ids: &[&String]) -> CreateRecurringInput {
        CreateRecurringInput {
            transaction_ids: strings(transaction_ids),
            merchant_key: merchant_key.into(),
            merchant_name: "Netflix".into(),
            name_is_custom: false,
            cadence: "monthly".into(),
            is_income: false,
        }
    }

    fn created(result: RecurringResult) -> String {
        match result {
            RecurringResult::Ok { recurring_id } => recurring_id,
            RecurringResult::Failed { error } => panic!("{error}"),
        }
    }

    #[test]
    fn creating_inserts_a_confirmed_recurring_and_labels_it() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let ann = new_user().await;
            let (budget, category) = (new_uuid(), new_uuid());
            let labeled_one = new_transaction(&ann, json!({ "label_budget_id": budget, "label_category_id": category, "label_category_confidence": 1 })).await;
            let unlabeled = new_transaction(&ann, json!({})).await;
            let merchant = new_id("netflix");
            let id = created(
                create_recurring(
                    &ann,
                    input(&merchant, &[&unlabeled, &labeled_one, &unlabeled]),
                )
                .await
                .unwrap(),
            );
            let row = stored(&id).await;
            assert_eq!(
                (
                    row[STATUS].clone(),
                    row[MERCHANT_KEY].clone(),
                    row[TRANSACTION_IDS].clone(),
                    row[LABEL_CATEGORY_ID].clone()
                ),
                (
                    json!("confirmed"),
                    json!(merchant),
                    json!([unlabeled, labeled_one]),
                    category.clone()
                )
            );
            assert_eq!(label_of(&unlabeled).await, labeled(&budget, &category, 1.0));

            let none = create_recurring(&ann, input(&merchant, &[])).await.unwrap();
            assert_eq!(
                none,
                RecurringResult::failed("A recurring needs at least one transaction.")
            );
        })
    }

    #[test]
    fn creating_lands_on_the_merchants_row_and_unions_its_members() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let ann = new_user().await;
            let (n1, n2, n3) = (
                new_transaction(&ann, json!({})).await,
                new_transaction(&ann, json!({})).await,
                new_transaction(&ann, json!({})).await,
            );
            let merchant = new_id("netflix");
            let dismissed = new_recurring(
                &ann,
                json!({ "merchant_key": merchant, "merchant_name": "Netflix", "cadence": "weekly", "status": "dismissed", "transaction_ids": [n1, n2], "is_deleted": true }),
            )
            .await;
            let again = CreateRecurringInput {
                merchant_name: "NETFLIX.COM".into(),
                ..input(&merchant, &[&n3, &n2])
            };
            assert_eq!(
                created(create_recurring(&ann, again.clone()).await.unwrap()),
                dismissed
            );
            let row = stored(&dismissed).await;
            // Undismissed and undeleted; the members are both lists, each
            // once; the name and the cadence are kept.
            assert_eq!(
                (
                    row[STATUS].clone(),
                    row[IS_DELETED].clone(),
                    row[TRANSACTION_IDS].clone(),
                    row[MERCHANT_NAME].clone(),
                    row[CADENCE].clone()
                ),
                (
                    json!("confirmed"),
                    json!(false),
                    json!([n1, n2, n3]),
                    json!("Netflix"),
                    json!("weekly")
                )
            );
            // A custom name replaces the stored one.
            let renamed = CreateRecurringInput {
                name_is_custom: true,
                ..again
            };
            let n4 = new_transaction(&ann, json!({})).await;
            let renamed = CreateRecurringInput {
                transaction_ids: strings(&[&n4]),
                ..renamed
            };
            assert_eq!(
                created(create_recurring(&ann, renamed).await.unwrap()),
                dismissed
            );
            let row = stored(&dismissed).await;
            assert_eq!(
                (row[MERCHANT_NAME].clone(), row[TRANSACTION_IDS].clone()),
                (json!("NETFLIX.COM"), json!([n1, n2, n3, n4]))
            );
            // The same merchant as income is another recurring.
            let refund = new_transaction(&ann, json!({ "amount": -15.99 })).await;
            let income = created(
                create_recurring(
                    &ann,
                    CreateRecurringInput {
                        is_income: true,
                        ..input(&merchant, &[&refund])
                    },
                )
                .await
                .unwrap(),
            );
            assert_ne!(income, dismissed);
        })
    }

    #[test]
    fn creating_refuses_missing_and_taken_transactions() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (ann, bob) = (new_user().await, new_user().await);
            let mine = new_transaction(&ann, json!({})).await;
            let deleted = new_transaction(&ann, json!({ "is_deleted": true })).await;
            let bobs = new_transaction(&bob, json!({})).await;
            let unknown = new_id("tx");
            let merchant = new_id("hulu");
            for stranger in [&deleted, &bobs, &unknown] {
                let result = create_recurring(&ann, input(&merchant, &[&mine, stranger]))
                    .await
                    .unwrap();
                assert_eq!(
                    result,
                    RecurringResult::failed(TRANSACTIONS_GONE),
                    "{stranger}"
                );
            }
            // In another live recurring that is not dismissed.
            let taken = new_transaction(&ann, json!({})).await;
            new_recurring(
                &ann,
                json!({ "status": "suggested", "transaction_ids": [taken] }),
            )
            .await;
            let result = create_recurring(&ann, input(&merchant, &[&mine, &taken]))
                .await
                .unwrap();
            assert_eq!(result, RecurringResult::failed(IN_ANOTHER_RECURRING));
            let ids = recurring::TABLE
                .query(
                    filters! { MERCHANT_KEY => merchant.as_str() },
                    SearchFilters::default(),
                    None,
                )
                .await
                .unwrap();
            assert!(ids.is_empty());
            // A dismissed or deleted recurring holds on to nothing.
            let released = new_transaction(&ann, json!({})).await;
            new_recurring(
                &ann,
                json!({ "status": "dismissed", "transaction_ids": [released] }),
            )
            .await;
            new_recurring(
                &ann,
                json!({ "transaction_ids": [released], "is_deleted": true }),
            )
            .await;
            created(
                create_recurring(&ann, input(&merchant, &[&released]))
                    .await
                    .unwrap(),
            );
        })
    }

    // addToRecurring

    #[test]
    fn adding_refuses_a_missing_or_dismissed_recurring() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (ann, bob) = (new_user().await, new_user().await);
            let tx = new_transaction(&ann, json!({})).await;
            let ids = strings(&[&tx]);
            let missing = uuid::Uuid::new_v4().to_string();
            let bobs = new_recurring(&bob, json!({})).await;
            let deleted = new_recurring(&ann, json!({ "is_deleted": true })).await;
            for recurring in [&missing, &bobs, &deleted] {
                let result = add_to_recurring(&ann, recurring, &ids).await.unwrap();
                assert_eq!(
                    result,
                    RecurringResult::failed("That recurring no longer exists.")
                );
            }
            let dismissed = new_recurring(&ann, json!({ "status": "dismissed" })).await;
            let result = add_to_recurring(&ann, &dismissed, &ids).await.unwrap();
            assert_eq!(
                result,
                RecurringResult::failed(
                    "That recurring was dismissed. Confirm it again before adding transactions."
                )
            );
            assert_eq!(stored(&dismissed).await[TRANSACTION_IDS], json!([]));
            assert_eq!(
                add_to_recurring(&ann, &dismissed, &[]).await.unwrap(),
                RecurringResult::failed("No transactions to add.")
            );
        })
    }

    #[test]
    fn adding_refuses_pending_transactions_and_ones_of_the_other_direction() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let ann = new_user().await;
            for (is_income, amount, message) in [
                (
                    true,
                    12.5,
                    "That recurring holds income — only deposits can join it.",
                ),
                (
                    false,
                    -12.5,
                    "That recurring holds charges — only expenses can join it.",
                ),
            ] {
                let recurring = new_recurring(&ann, json!({ "is_income": is_income })).await;
                let tx = new_transaction(&ann, json!({ "amount": amount })).await;
                assert_eq!(
                    add_to_recurring(&ann, &recurring, &[tx]).await.unwrap(),
                    RecurringResult::failed(message)
                );
            }
            let recurring = new_recurring(&ann, json!({})).await;
            let pending = new_transaction(&ann, json!({ "pending": true })).await;
            let unknown_pending = new_transaction(&ann, json!({ "pending": null })).await;
            for tx in [pending, unknown_pending] {
                assert_eq!(
                    add_to_recurring(&ann, &recurring, &[tx]).await.unwrap(),
                    RecurringResult::failed(TRANSACTIONS_GONE)
                );
            }
        })
    }

    #[test]
    fn adding_joins_the_members_and_labels_only_the_new_ones() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let ann = new_user().await;
            let (budget, category) = (new_uuid(), new_uuid());
            let (t1, t2, t3) = (
                new_transaction(&ann, json!({})).await,
                new_transaction(&ann, json!({})).await,
                new_transaction(&ann, json!({ "amount": 0 })).await,
            );
            let recurring =
                new_recurring(&ann, json!({ "label_budget_id": budget, "label_category_id": category, "transaction_ids": [t1, t2] })).await;
            let result = add_to_recurring(&ann, &recurring, &strings(&[&t2, &t3, &t3]))
                .await
                .unwrap();
            assert_eq!(
                result,
                RecurringResult::Ok {
                    recurring_id: recurring.clone()
                }
            );
            assert_eq!(
                stored(&recurring).await[TRANSACTION_IDS],
                json!([t1, t2, t3])
            );
            assert_eq!(label_of(&t1).await, UNLABELED);
            for joining in [&t2, &t3] {
                assert_eq!(label_of(joining).await, labeled(&budget, &category, 1.0));
            }
            // A member of another active recurring stays there.
            let other = new_recurring(&ann, json!({ "status": "suggested", "transaction_ids": [new_transaction(&ann, json!({})).await] })).await;
            let taken = stored(&other).await[TRANSACTION_IDS][0]
                .as_str()
                .unwrap()
                .to_string();
            assert_eq!(
                add_to_recurring(&ann, &recurring, &[taken]).await.unwrap(),
                RecurringResult::failed(IN_ANOTHER_RECURRING)
            );
        })
    }

    // removeFromRecurring

    /// `(status, transaction_ids, excluded_transaction_ids)` as stored.
    async fn membership(recurring_id: &str) -> (Json, Json, Json) {
        let row = stored(recurring_id).await;
        (row[STATUS].clone(), row[TRANSACTION_IDS].clone(), row[EXCLUDED_TRANSACTION_IDS].clone())
    }

    #[test]
    fn readmitting_takes_only_the_added_ids_off_the_exclusions() {
        let excluded = [json!("a"), json!("b"), json!("c")];
        assert_eq!(readmitted(&excluded, &["b".to_string(), "z".to_string()]), Some(json!(["a", "c"])));
        assert_eq!(readmitted(&excluded, &["z".to_string()]), None);
        assert_eq!(readmitted(&[], &["a".to_string()]), None);
    }

    #[test]
    fn removing_takes_one_transaction_out_and_leaves_the_rest_of_the_group() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let ann = new_user().await;
            let (budget, category) = (new_uuid(), new_uuid());
            let followed = json!({ "label_budget_id": budget, "label_category_id": category, "label_category_confidence": 1 });
            let [a, b, c] = [
                new_transaction(&ann, followed.clone()).await,
                new_transaction(&ann, followed.clone()).await,
                new_transaction(&ann, followed.clone()).await,
            ];
            // Stored as updated long ago, so the removal's own timestamp can't
            // land in the same millisecond as the insert's.
            let recurring = new_recurring(
                &ann,
                json!({ "transaction_ids": [a, b, c], "excluded_transaction_ids": ["earlier"], "label_budget_id": budget, "label_category_id": category, "updated": "2001-01-01T00:00:00.000Z" }),
            )
            .await;
            let before = stored(&recurring).await[UPDATED].clone();
            assert_eq!(before, json!("2001-01-01T00:00:00.000Z"));

            assert_eq!(remove_from_recurring(&ann, &recurring, &b).await.unwrap(), RecurringConfirmResult::Ok);
            assert_eq!(membership(&recurring).await, (json!("confirmed"), json!([a, c]), json!(["earlier", b])));
            assert_ne!(stored(&recurring).await[UPDATED], before);
            // Every transaction keeps its label, the one taken out too.
            for tx in [&a, &b, &c] {
                assert_eq!(label_of(tx).await, labeled(&budget, &category, 1.0));
            }
            // The others still read back as the recurring's members.
            let read = get_recurrings(&ann, GetRecurringsOptions { recurring_ids: Some(vec![recurring.clone()]), ..Default::default() })
                .await
                .unwrap();
            let members: Vec<&str> =
                read[0]["transactions"].as_array().unwrap().iter().map(|t| t["transaction_id"].as_str().unwrap()).collect();
            assert_eq!(members, [a.as_str(), c.as_str()]);

            // A suggestion loses the one transaction the same way.
            let [d, e] = [new_transaction(&ann, json!({})).await, new_transaction(&ann, json!({})).await];
            let suggested = new_recurring(&ann, json!({ "status": "suggested", "transaction_ids": [d, e] })).await;
            assert_eq!(remove_from_recurring(&ann, &suggested, &e).await.unwrap(), RecurringConfirmResult::Ok);
            assert_eq!(membership(&suggested).await, (json!("suggested"), json!([d]), json!([e])));
        })
    }

    #[test]
    fn removing_the_last_live_member_dismisses_the_recurring() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let ann = new_user().await;
            let only = new_transaction(&ann, json!({})).await;
            let gone = new_transaction(&ann, json!({ "is_deleted": true })).await;
            let recurring = new_recurring(&ann, json!({ "transaction_ids": [gone, only] })).await;
            assert_eq!(remove_from_recurring(&ann, &recurring, &only).await.unwrap(), RecurringConfirmResult::Ok);
            assert_eq!(membership(&recurring).await, (json!("dismissed"), json!([gone]), json!([only])));
            assert_eq!(stored(&recurring).await[IS_DELETED], json!(false));

            let alone = new_transaction(&ann, json!({})).await;
            let single = new_recurring(&ann, json!({ "transaction_ids": [alone] })).await;
            assert_eq!(remove_from_recurring(&ann, &single, &alone).await.unwrap(), RecurringConfirmResult::Ok);
            assert_eq!(membership(&single).await, (json!("dismissed"), json!([]), json!([alone])));
        })
    }

    #[test]
    fn removing_refuses_a_transaction_that_is_not_a_member_and_a_recurring_that_is_not_found() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let ann = new_user().await;
            let bob = new_user().await;
            let [a, b, outsider] = [
                new_transaction(&ann, json!({})).await,
                new_transaction(&ann, json!({})).await,
                new_transaction(&ann, json!({})).await,
            ];
            let recurring = new_recurring(&ann, json!({ "transaction_ids": [a, b], "excluded_transaction_ids": [outsider] })).await;
            for not_a_member in [&outsider, &"tx-nowhere".to_string()] {
                assert_eq!(
                    remove_from_recurring(&ann, &recurring, not_a_member).await.unwrap(),
                    RecurringConfirmResult::Failed { error: NOT_A_MEMBER.to_string() }
                );
            }
            // Someone else's, a deleted one and one that doesn't exist.
            let deleted = new_recurring(&ann, json!({ "transaction_ids": [a], "is_deleted": true })).await;
            let missing = uuid::Uuid::new_v4().to_string();
            assert_eq!(remove_from_recurring(&bob, &recurring, &a).await.unwrap(), RecurringConfirmResult::not_found());
            assert_eq!(remove_from_recurring(&ann, &deleted, &a).await.unwrap(), RecurringConfirmResult::not_found());
            assert_eq!(remove_from_recurring(&ann, &missing, &a).await.unwrap(), RecurringConfirmResult::not_found());
            assert_eq!(membership(&recurring).await, (json!("confirmed"), json!([a, b]), json!([outsider])));
            assert_eq!(membership(&deleted).await, (json!("confirmed"), json!([a]), json!([])));
        })
    }

    #[test]
    fn adding_or_creating_by_hand_puts_a_removed_transaction_back_for_good() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let ann = new_user().await;
            let [a, b, c] = [
                new_transaction(&ann, json!({})).await,
                new_transaction(&ann, json!({})).await,
                new_transaction(&ann, json!({})).await,
            ];
            let recurring = new_recurring(&ann, json!({ "transaction_ids": [a, b, c] })).await;
            remove_from_recurring(&ann, &recurring, &b).await.unwrap();
            remove_from_recurring(&ann, &recurring, &c).await.unwrap();
            assert_eq!(membership(&recurring).await, (json!("confirmed"), json!([a]), json!([b, c])));

            add_to_recurring(&ann, &recurring, std::slice::from_ref(&b)).await.unwrap();
            assert_eq!(membership(&recurring).await, (json!("confirmed"), json!([a, b]), json!([c])));

            // "Mark as Recurring" lands on the merchant's row, here a dismissed one.
            let merchant = new_id("netflix");
            let [d, e] = [new_transaction(&ann, json!({})).await, new_transaction(&ann, json!({})).await];
            let dismissed = new_recurring(
                &ann,
                json!({ "merchant_key": merchant, "status": "dismissed", "transaction_ids": [d], "excluded_transaction_ids": [e, "other"] }),
            )
            .await;
            assert_eq!(created(create_recurring(&ann, input(&merchant, &[&e])).await.unwrap()), dismissed);
            assert_eq!(membership(&dismissed).await, (json!("confirmed"), json!([d, e]), json!(["other"])));
            // A new row starts with nothing excluded.
            let f = new_transaction(&ann, json!({})).await;
            let fresh = created(create_recurring(&ann, input(&new_id("hulu"), &[&f])).await.unwrap());
            assert_eq!(membership(&fresh).await, (json!("confirmed"), json!([f]), json!([])));
        })
    }

    #[test]
    fn a_failure_rolls_the_whole_transaction_back() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let ann = new_user().await;
            let tx = new_transaction(&ann, json!({ "amount": 40 })).await;
            // Splits that are no list fail once a charge joins: after the member list was written.
            let recurring = uuid::Uuid::new_v4().to_string();
            let insert = Insert::into(RECURRINGS)
                .set(
                    RECURRING_ID,
                    val(recurring::TABLE
                        .value(RECURRING_ID, &json!(recurring))
                        .unwrap()),
                )
                .set(
                    USER_ID,
                    val(recurring::TABLE
                        .value(USER_ID, &json!(ann.user_id))
                        .unwrap()),
                )
                .set(MERCHANT_KEY, new_id("merchant").as_str())
                .set(MERCHANT_NAME, "Netflix")
                .set(CADENCE, "monthly")
                .set(IS_INCOME, false)
                .set(STATUS, "confirmed")
                .set(
                    SPLITS,
                    val(Value::Json(crate::server::database::client::to_db_json(
                        &json!({}),
                    ))),
                )
                .set(
                    SPLITS_SINCE,
                    val(recurring::TABLE
                        .value(SPLITS_SINCE, &json!("2026-01-01"))
                        .unwrap()),
                );
            pool().insert(insert).await.unwrap();
            let error = add_to_recurring(&ann, &recurring, &[tx]).await.unwrap_err();
            assert_eq!(error.to_string(), "A recurring's splits are not a list");
            let row = pool()
                .first(
                    own_recurring(&ann.user_id, &recurring)
                        .unwrap()
                        .columns([TRANSACTION_IDS])
                        .into(),
                )
                .await
                .unwrap()
                .unwrap();
            assert_eq!(row[TRANSACTION_IDS], json!([]));
        })
    }

    // getRecurrings

    #[test]
    fn get_recurrings_reads_the_sharing_group_and_resolves_each_member_once() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (ann, bob, cy) = (new_user().await, new_user().await, new_user().await);
            let group = uuid::Uuid::new_v4().to_string();
            for member in [&ann, &bob] {
                sharing::MEMBERS_TABLE
                    .insert(
                        &obj(json!({ "user_id": member.user_id, "group_id": group })),
                        None,
                        false,
                    )
                    .await
                    .unwrap();
            }
            let (b1, b2) = (
                new_transaction(&bob, json!({})).await,
                new_transaction(&bob, json!({})).await,
            );
            let a1 = new_transaction(&ann, json!({})).await;
            let gone = new_transaction(&bob, json!({ "is_deleted": true })).await;
            let bobs = new_recurring(&bob, json!({ "transaction_ids": [b2, gone, b1] })).await;
            let anns = new_recurring(&ann, json!({ "status": "suggested", "transaction_ids": [a1, b1], "updated": "2001-01-01T00:00:00.000Z" })).await;
            let dismissed = new_recurring(
                &ann,
                json!({ "status": "dismissed", "transaction_ids": [a1] }),
            )
            .await;
            let memberless = new_recurring(&bob, json!({ "transaction_ids": [gone] })).await;
            new_recurring(
                &cy,
                json!({ "transaction_ids": [new_transaction(&cy, json!({})).await] }),
            )
            .await;

            let ids = |recurrings: &[Recurring]| -> Vec<String> {
                recurrings
                    .iter()
                    .map(|recurring| recurring[RECURRING_ID].as_str().unwrap().to_string())
                    .collect()
            };
            let members = |recurring: &Recurring| -> Vec<String> {
                recurring["transactions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|t| t[TRANSACTION_ID].as_str().unwrap().to_string())
                    .collect()
            };
            let mut visible = vec![bobs.clone(), anns.clone()];
            visible.sort();
            let all = get_recurrings(&ann, GetRecurringsOptions::default())
                .await
                .unwrap();
            assert_eq!(ids(&all), visible);
            let of_bob = all
                .iter()
                .find(|recurring| recurring[RECURRING_ID] == json!(bobs))
                .unwrap();
            assert_eq!(members(of_bob), [b2.clone(), b1.clone()]);
            let of_ann = all
                .iter()
                .find(|recurring| recurring[RECURRING_ID] == json!(anns))
                .unwrap();
            assert_eq!(members(of_ann), [a1.clone(), b1.clone()]);
            // Bob sees the same group.
            assert_eq!(
                ids(&get_recurrings(&bob, GetRecurringsOptions::default())
                    .await
                    .unwrap()),
                visible
            );

            // Some ids, as a delta, with eviction signals.
            let options = GetRecurringsOptions {
                include_deleted: true,
                start_date: Some("2020-01-01".into()),
                recurring_ids: Some(vec![anns.clone(), dismissed.clone(), memberless.clone()]),
            };
            // The hidden ones first, then those with no live member left.
            let delta = get_recurrings(&ann, options).await.unwrap();
            assert_eq!(ids(&delta), [dismissed.clone(), memberless.clone()]);
            assert!(delta
                .iter()
                .all(|recurring| recurring["transactions"] == json!([])));
        })
    }
}
