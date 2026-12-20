//! The results are enums, each `to_json` giving the object it stands for:
//! [`PairResult::Ok`] is `{ ok: true, pair_id }` and [`PairResult::Failed`]
//! is `{ ok: false, error }`; [`ConfirmResult::Ok`] is `{ ok: true }` and
//! [`ConfirmResult::Failed`] is `{ ok: false, error }`.

use std::collections::{HashMap, HashSet};

use hoie_database_client::{
    case, col, excluded, now, val, when, Expr, Insert, KeyRange, Query, Update,
};
use serde_json::json;

use crate::common::constants::{TRANSACTIONS, TRANSACTION_PAIRS};
use crate::filters;
use crate::js::{truthy, truthy_opt, Json, Obj};
use crate::server::database::client::{pool, Executor, Tx};
use crate::server::database::database::{
    live, shared_with, shared_with_expr, DateRange, SearchFilters,
};
use crate::server::database::models::base::{str_of, value_of};
use crate::server::database::models::common::{
    IS_DELETED, PAIR_ID, STATUS, TRANSACTION_ID, TRANSACTION_ID_A, TRANSACTION_ID_B, UPDATED, USER_ID,
};
use crate::server::database::models::transaction_pair::canonicalize_pair_ids;
use crate::server::database::models::{transaction, transaction_pair, MaskedUser, Row};

/// A transfer pair as the API delivers it, the client's `TransferPair`:
/// `{ pair_id, status, transactions, updated }`, where `transactions` holds
/// the two paired transactions as `JSONTransaction`s, or nothing on an
/// eviction signal. `updated` is bumped on every mutation
/// (confirm/reject/cascade-delete), which lets the client reduce over a delta
/// by `updated` instead of replacing its cache wholesale: the role `updated`
/// plays on transactions and snapshots.
pub type TransferPair = Json;

/// `GetTransferPairsOptions`.
#[derive(Clone, Debug, Default)]
pub struct GetTransferPairsOptions {
    /// When true, non-renderable pairs are included as eviction signals.
    /// Defaults to false: a caller that just wants the current pair list gets
    /// active-non-rejected rows only.
    pub include_deleted: bool,
    /// Delta cursor. When set (and not empty), only pairs whose
    /// `updated >= start_date` are returned, so a warm sync costs
    /// O(pairs-changed) instead of O(pairs). Backed by the
    /// `(user_id, updated)` composite index on the table.
    pub start_date: Option<String>,
}

/// Result of a pair mutation:
/// `{ ok: true, pair_id }` is `Ok { pair_id }` and `{ ok: false, error }` is
/// `Failed { error }`. The route turns a `Failed` into a
/// `{ status: "failed", message }` response so the client can surface the
/// conflict.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairResult {
    Ok { pair_id: String },
    Failed { error: String },
}

impl PairResult {
    /// The `{ ok, … }` object it stands for.
    pub fn to_json(&self) -> Json {
        match self {
            PairResult::Ok { pair_id } => json!({ "ok": true, "pair_id": pair_id }),
            PairResult::Failed { error } => json!({ "ok": false, "error": error }),
        }
    }
}

/// Result of a confirm: `{ ok: true }` is
/// `Ok` and `{ ok: false, error }` is `Failed { error }`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfirmResult {
    Ok,
    Failed { error: String },
}

impl ConfirmResult {
    /// The `{ ok, … }` object it stands for.
    pub fn to_json(&self) -> Json {
        match self {
            ConfirmResult::Ok => json!({ "ok": true }),
            ConfirmResult::Failed { error } => json!({ "ok": false, "error": error }),
        }
    }
}

const ALREADY_PAIRED: &str =
    "One of these transactions is already in another confirmed transfer pair. Reject or unpair the existing pair first.";

/// A pair is visible to the client only when it's active AND not
/// user-rejected. Both `is_deleted` (soft-delete / cascade) and
/// `status='rejected'` (user marked "no, these don't pair") hide a pair from
/// the Transfers view: rejected is transfers' second hidden axis
/// (transactions and snapshots have only `is_deleted`). Re-confirming a
/// rejected pair goes through `pair_transactions` (Mark as Transfer), which
/// un-rejects via ON CONFLICT. Rejection is checked here because
/// `Table::query` has no `<>` inequality.
fn is_visible(pair: &Row) -> bool {
    !truthy_opt(pair.get(IS_DELETED)) && str_of(pair, STATUS) != "rejected"
}

fn to_transfer_pair(pair: &Row, transactions: Vec<Json>) -> TransferPair {
    let mut out = Obj::new();
    out.insert("pair_id".into(), value_of(pair, PAIR_ID));
    out.insert("status".into(), value_of(pair, STATUS));
    out.insert("transactions".into(), Json::Array(transactions));
    out.insert("updated".into(), value_of(pair, UPDATED));
    Json::Object(out)
}

/// A pair the client must drop from its cache. Eviction signals need no
/// transaction resolution: a cascade soft-delete may have soft-deleted the
/// referenced transactions too, and the active-only transaction query
/// wouldn't find them.
fn to_eviction(pair: &Row) -> TransferPair {
    to_transfer_pair(pair, Vec::new())
}

/// The visible pairs with their two transactions inline, followed by
/// `evictions`. An active pair one of whose halves no longer resolves is
/// left out, and under `include_deleted` joins the evictions: omitting it was
/// enough while the client replaced its cache wholesale, but a delta reducer
/// never revisits an id it is not sent. This only reaches a cursor-filtered
/// caller when something bumped the pair's own `updated` after the cursor;
/// orphaning a half does not, so it is not on its own a stale-half fix.
fn resolve_pairs(
    visible_pairs: &[&Row],
    txn_by_id: &HashMap<String, Json>,
    include_deleted: bool,
    mut evictions: Vec<TransferPair>,
) -> Vec<TransferPair> {
    let mut active: Vec<TransferPair> = Vec::new();
    for pair in visible_pairs {
        let a = txn_by_id.get(str_of(pair, TRANSACTION_ID_A));
        let b = txn_by_id.get(str_of(pair, TRANSACTION_ID_B));
        match (a, b) {
            (Some(a), Some(b)) => active.push(to_transfer_pair(pair, vec![a.clone(), b.clone()])),
            _ => {
                if include_deleted {
                    evictions.push(to_eviction(pair));
                }
            }
        }
    }
    active.extend(evictions);
    active
}

/// Get all transfer pairs for a user, theirs and those of everyone sharing
/// data with them. Resolves the two transactions each pair references so the
/// response keeps one entry per pair, with the two paired transactions inline.
pub async fn get_transfer_pairs(user: &MaskedUser, options: GetTransferPairsOptions) -> anyhow::Result<Vec<TransferPair>> {
    get_transfer_pairs_on(pool(), user, options).await
}

async fn get_transfer_pairs_on(
    executor: &dyn Executor,
    user: &MaskedUser,
    options: GetTransferPairsOptions,
) -> anyhow::Result<Vec<TransferPair>> {
    // `Table::query` excludes soft-deleted rows by default. When the caller
    // opts into tombstone delivery, keep them by unsetting the exclusion,
    // matching the transactions/snapshots delta-delivery contract.
    // `start_date` narrows the read to rows whose `updated >= cursor`, so a
    // warm sync fetches only the delta instead of the full pair set.
    let all_pairs = transaction_pair::TABLE
        .query(
            filters! { USER_ID => shared_with(user) },
            SearchFilters {
                order_by: Some(PAIR_ID.to_string()),
                exclude_deleted: Some(!options.include_deleted),
                date_range: options
                    .start_date
                    .filter(|start| !start.is_empty())
                    .map(|start| DateRange { column: UPDATED.to_string(), start: Some(start), end: None }),
                ..Default::default()
            },
            Some(executor),
        )
        .await?;

    if all_pairs.is_empty() {
        return Ok(Vec::new());
    }

    let visible_pairs: Vec<&Row> = all_pairs.iter().filter(|pair| is_visible(pair)).collect();

    // Under `include_deleted`, every non-visible pair (soft-deleted OR
    // rejected) is delivered as an eviction signal so the delta-reducing
    // client removes it from its local cache. On the default path `all_pairs`
    // already excludes soft-deleted rows in the read and rejected pairs
    // are simply omitted, so there are no eviction signals.
    let evictions: Vec<TransferPair> = if options.include_deleted {
        all_pairs.iter().filter(|pair| !is_visible(pair)).map(to_eviction).collect()
    } else {
        Vec::new()
    };

    if visible_pairs.is_empty() {
        return Ok(evictions);
    }

    with_transactions(executor, user, &visible_pairs, options.include_deleted, evictions).await
}

/// `visible_pairs` with their two transactions inline, as
/// [`get_transfer_pairs`] delivers them, then `evictions`.
async fn with_transactions(
    executor: &dyn Executor,
    user: &MaskedUser,
    visible_pairs: &[&Row],
    include_deleted: bool,
    evictions: Vec<TransferPair>,
) -> anyhow::Result<Vec<TransferPair>> {
    // An empty id list would leave the read unfiltered (`select_with` skips
    // an empty `in_filters`), reading the group's every transaction.
    if visible_pairs.is_empty() {
        return Ok(evictions);
    }
    let txn_ids: Vec<Json> =
        visible_pairs.iter().flat_map(|pair| [value_of(pair, TRANSACTION_ID_A), value_of(pair, TRANSACTION_ID_B)]).collect();

    let txn_models = transaction::TABLE
        .query(
            filters! { USER_ID => shared_with(user) },
            SearchFilters { in_filters: vec![(TRANSACTION_ID.to_string(), txn_ids)], ..Default::default() },
            Some(executor),
        )
        .await?;

    let mut txn_by_id: HashMap<String, Json> = HashMap::new();
    for model in &txn_models {
        txn_by_id.insert(str_of(model, TRANSACTION_ID).to_string(), transaction::to_json(model));
    }

    Ok(resolve_pairs(visible_pairs, &txn_by_id, include_deleted, evictions))
}

/// The live, unrejected pairs of the user's sharing group that name one of
/// `transaction_ids` on either side, each with its two transactions inline
/// as [`get_transfer_pairs`] gives them: read through the pair columns'
/// indexes, so the cost follows the transactions asked about rather than
/// the group's whole transfer history.
pub async fn get_transfer_pairs_naming(user: &MaskedUser, transaction_ids: &[String]) -> anyhow::Result<Vec<TransferPair>> {
    let ids: Vec<Json> = transaction_ids.iter().map(|id| json!(id)).collect();
    let ids: Vec<&Json> = ids.iter().collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut pairs: Vec<Row> = Vec::new();
    let mut seen = HashSet::new();
    for side in SIDES {
        let query = pairs_naming(side, &ids)?
            .filter(shared_with_expr(USER_ID, &user.user_id)?)
            .filter(live())
            .filter(col(STATUS).ne("rejected"));
        for row in pool().query(query).await?.rows {
            // A pair naming two of the ids is read from both sides.
            if seen.insert(str_of(&row, PAIR_ID).to_string()) {
                pairs.push(row);
            }
        }
    }
    let pairs: Vec<&Row> = pairs.iter().collect();
    with_transactions(pool(), user, &pairs, false, Vec::new()).await
}

/// Whether the user's sharing group has a live, unrejected pair `pair_id`
/// (a UUID).
pub async fn has_transfer_pair(user: &MaskedUser, pair_id: &str) -> anyhow::Result<bool> {
    let pair_key = transaction_pair::TABLE.value(PAIR_ID, &json!(pair_id))?;
    let found = pool()
        .query(
            Query::table(TRANSACTION_PAIRS)
                .key([val(pair_key)])
                .filter(shared_with_expr(USER_ID, &user.user_id)?)
                .filter(live())
                .filter(col(STATUS).ne("rejected"))
                .columns([PAIR_ID]),
        )
        .await?;
    Ok(found.row_count.unwrap_or(0) > 0 && !found.rows.is_empty())
}

/// Ends the transaction a pair mutation ran in: commits a mutation that went
/// through, rolls back a refusal and a failure, and passes the failure on.
/// When the rollback fails too, its failure is the one passed on.
async fn settle<T>(
    tx: Tx,
    outcome: anyhow::Result<T>,
    went_through: fn(&T) -> bool,
) -> anyhow::Result<T> {
    match outcome {
        Ok(result) if went_through(&result) => {
            tx.commit().await?;
            Ok(result)
        }
        Ok(refused) => {
            tx.rollback().await?;
            Ok(refused)
        }
        Err(error) => {
            tx.rollback().await?;
            Err(error)
        }
    }
}

/// Of the rows the existence pre-check found, the owner of each transaction
/// by id. A repeated id keeps its last row, as a JavaScript `Map` does.
fn owners_by_transaction(rows: &[Obj]) -> HashMap<String, Json> {
    rows.iter().map(|row| (str_of(row, TRANSACTION_ID).to_string(), value_of(row, USER_ID))).collect()
}

/// A pair's two id columns, each with the index it is read through. An `OR`
/// over both columns has no single index, so the pairs that name a
/// transaction on either side are read one side at a time, a statement each.
pub(crate) const SIDES: [(&str, &str); 2] = [
    (TRANSACTION_ID_A, "idx_transaction_pairs_transaction_id_a"),
    (TRANSACTION_ID_B, "idx_transaction_pairs_transaction_id_b"),
];

/// The pairs that name one of `transaction_ids` in one column, `side` (one
/// of [`SIDES`]), read through that column's index.
pub(crate) fn pairs_naming(side: (&str, &str), transaction_ids: &[&Json]) -> anyhow::Result<Query> {
    let (column, index) = side;
    let mut ranges = Vec::new();
    let mut seen = HashSet::new();
    for id in transaction_ids {
        // Each id once: a range given twice would read its pairs twice.
        if seen.insert(id.to_string()) {
            ranges.push(KeyRange::eq([val(
                transaction_pair::TABLE.value(column, id)?
            )]));
        }
    }
    Ok(Query::table(TRANSACTION_PAIRS).index_ranges(index, ranges))
}

/// Which of `transaction_ids` are in a live confirmed transfer pair of the
/// user's sharing group: the transactions budgets leave out.
pub async fn confirmed_transfer_transaction_ids(user: &MaskedUser, transaction_ids: &[String]) -> anyhow::Result<HashSet<String>> {
    let ids: Vec<Json> = transaction_ids.iter().map(|id| json!(id)).collect();
    let ids: Vec<&Json> = ids.iter().collect();
    let mut confirmed = HashSet::new();
    if ids.is_empty() {
        return Ok(confirmed);
    }
    for side in SIDES {
        let (column, _) = side;
        let pairs = pairs_naming(side, &ids)?
            .filter(shared_with_expr(USER_ID, &user.user_id)?)
            .filter(live())
            .filter(col(STATUS).eq("confirmed"))
            .columns([column]);
        for row in pool().query(pairs).await?.rows {
            confirmed.insert(str_of(&row, column).to_string());
        }
    }
    Ok(confirmed)
}

/// The unique index on `(transaction_id_a, transaction_id_b)`.
pub(crate) fn pair_index() -> anyhow::Result<String> {
    transaction_pair::TABLE
        .unique_index_on(&[TRANSACTION_ID_A, TRANSACTION_ID_B])
        .ok_or_else(|| anyhow::anyhow!("{TRANSACTION_PAIRS} has no unique index on ({TRANSACTION_ID_A}, {TRANSACTION_ID_B})"))
}

/// Collision pre-check: whether a live confirmed pair of `user`'s sharing
/// group names either transaction, leaving out the pair `this_pair` matches.
async fn confirmed_elsewhere(
    client: &dyn Executor,
    user: &MaskedUser,
    transaction_ids: [&Json; 2],
    this_pair: Expr,
) -> anyhow::Result<bool> {
    for side in SIDES {
        let others = pairs_naming(side, &transaction_ids)?
            .filter(shared_with_expr(USER_ID, &user.user_id)?)
            .filter(live())
            .filter(col(STATUS).eq("confirmed"))
            .filter(this_pair.clone().not())
            .columns([PAIR_ID])
            .limit(1);
        if !client.query(others).await?.rows.is_empty() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Cleanup: REJECTS (status='rejected', `updated` stamped) every OTHER live
/// SUGGESTED pair of `user`'s sharing group that involves either
/// transaction. One statement per side: a pair that names the two on both
/// sides is rejected by the first and no longer suggested for the second.
///
/// Rejection (not soft-delete) is the persistent USER-intent denylist:
/// soft-delete is the SYSTEM cascade for when a referenced transaction
/// itself is removed, and the per-pair denylist does NOT apply to
/// soft-deleted rows. Existing rejected rows stay rejected.
async fn reject_rivals(
    client: &dyn Executor,
    user: &MaskedUser,
    transaction_ids: [&Json; 2],
    pair_id: &Json,
) -> anyhow::Result<()> {
    let pair_id = transaction_pair::TABLE.value(PAIR_ID, pair_id)?;
    for side in SIDES {
        let rivals = pairs_naming(side, &transaction_ids)?
            .filter(shared_with_expr(USER_ID, &user.user_id)?)
            .filter(live())
            .filter(col(STATUS).eq("suggested"))
            .filter(col(PAIR_ID).ne(val(pair_id.clone())));
        client
            .update(
                Update::rows(rivals)
                    .set(STATUS, "rejected")
                    .set(UPDATED, now()),
            )
            .await?;
    }
    Ok(())
}

/// Pair two transactions as a transfer. Runs in a single exclusive
/// transaction so the collision pre-check, upsert, and cleanup of other
/// suggestions are atomic, and no other transfer-pair write (a double-click,
/// two tabs, two people sharing data, the hourly job) can pass the same
/// check meanwhile. `status` is "suggested" when `None`.
///
/// Invariants enforced:
///   - REJECT if either transaction is already in ANOTHER active confirmed
///     pair (i.e. not the same `(a, b)` we're re-pairing). A transaction may
///     appear in at most one active confirmed pair.
///   - ALLOW re-pairing a previously-rejected `(a, b)`: the conflict update
///     un-rejects.
///   - On successful upsert, REJECT (status='rejected') any OTHER active
///     SUGGESTED pair that involves either `a` or `b`. The user's explicit
///     pairing is an implicit "the other engine guesses for these
///     transactions are wrong"; flipping them to 'rejected' persists that
///     intent through the engine's per-pair denylist on future runs.
///     Consistent with transaction labeling: confirming one category
///     implicitly rejects the engine's other category guesses, and the engine
///     remembers.
pub async fn pair_transactions(
    user: &MaskedUser,
    transaction_id_a: &str,
    transaction_id_b: &str,
    status: Option<&str>,
) -> anyhow::Result<PairResult> {
    let status = status.unwrap_or("suggested");
    let pair_id = uuid::Uuid::new_v4().to_string();
    let tx = pool().begin().await?;
    let outcome = pair_transactions_on(
        &tx,
        user,
        &pair_id,
        transaction_id_a,
        transaction_id_b,
        status,
    )
    .await;
    settle(tx, outcome, |result| {
        matches!(result, PairResult::Ok { .. })
    })
    .await
}

async fn pair_transactions_on(
    client: &dyn Executor,
    user: &MaskedUser,
    pair_id: &str,
    transaction_id_a: &str,
    transaction_id_b: &str,
    status: &str,
) -> anyhow::Result<PairResult> {
    let canonical = canonicalize_pair_ids(transaction_id_a, transaction_id_b);
    let (a, b) = (
        json!(canonical.transaction_id_a),
        json!(canonical.transaction_id_b),
    );

    // Existence pre-check: BOTH transactions must exist, be alive, and
    // belong to this user or to someone sharing data with them. Returns
    // 0/1/2 rows; we expect 2 (1 for a transaction paired with itself).
    // Postgres read them `FOR SHARE` so that a delete could not commit
    // between this read and the insert; in an exclusive transaction nothing
    // else writes until the commit.
    let mut keys = vec![[val(transaction::TABLE.value(TRANSACTION_ID, &a)?)]];
    if b != a {
        keys.push([val(transaction::TABLE.value(TRANSACTION_ID, &b)?)]);
    }
    let existence = client
        .query(
            Query::table(TRANSACTIONS)
                .keys(keys)
                .filter(shared_with_expr(USER_ID, &user.user_id)?)
                .filter(live())
                .columns([TRANSACTION_ID, USER_ID]),
        )
        .await?;
    let owner_of = owners_by_transaction(&existence.rows);
    // A pair belongs to an owner of its transactions, never to a third
    // member of their sharing group: once sharing ends, whoever still
    // holds both transactions still holds the pair.
    let pair_owner_id = owner_of
        .get(canonical.transaction_id_a)
        .filter(|owner| truthy(owner));
    let Some(pair_owner_id) =
        pair_owner_id.filter(|_| owner_of.contains_key(canonical.transaction_id_b))
    else {
        return Ok(PairResult::Failed {
            error:
                "One or both transactions no longer exist (deleted or never belonged to this user)."
                    .to_string(),
        });
    };

    // Collision pre-check: is EITHER transaction in another active
    // confirmed pair with a different counterparty? If so, refuse:
    // confirming would put the transaction in two simultaneous confirmed
    // pairs.
    let this_pair = col(TRANSACTION_ID_A)
        .eq(val(transaction_pair::TABLE.value(TRANSACTION_ID_A, &a)?))
        .and(col(TRANSACTION_ID_B).eq(val(transaction_pair::TABLE.value(TRANSACTION_ID_B, &b)?)));
    if confirmed_elsewhere(client, user, [&a, &b], this_pair).await? {
        return Ok(PairResult::Failed {
            error: ALREADY_PAIRED.to_string(),
        });
    }

    // A new pair is inserted. One that was soft-deleted or rejected is
    // revived with the offered status and a fresh `updated`; a live
    // suggested or confirmed one keeps its status and its `updated`. Either
    // way the id of the row that now stands comes back.
    let was_deleted = || col(IS_DELETED).eq(true);
    let was_rejected = || col(STATUS).eq("rejected");
    let upsert = Insert::into(TRANSACTION_PAIRS)
        .set(
            PAIR_ID,
            val(transaction_pair::TABLE.value(PAIR_ID, &json!(pair_id))?),
        )
        .set(
            USER_ID,
            val(transaction_pair::TABLE.value(USER_ID, pair_owner_id)?),
        )
        .set(
            TRANSACTION_ID_A,
            val(transaction_pair::TABLE.value(TRANSACTION_ID_A, &a)?),
        )
        .set(
            TRANSACTION_ID_B,
            val(transaction_pair::TABLE.value(TRANSACTION_ID_B, &b)?),
        )
        .set(
            STATUS,
            val(transaction_pair::TABLE.value(STATUS, &json!(status))?),
        )
        .on_conflict_update(&pair_index()?)
        .update(
            STATUS,
            case(
                [
                    (was_deleted(), excluded(STATUS)),
                    (was_rejected(), excluded(STATUS)),
                ],
                col(STATUS),
            ),
        )
        .update(IS_DELETED, false)
        .update(
            UPDATED,
            when(was_deleted().or(was_rejected()), now(), col(UPDATED)),
        )
        .returning([PAIR_ID]);
    let result = client.insert(upsert).await?;

    let effective_pair_id = result
        .rows
        .first()
        .and_then(|row| row.get(PAIR_ID))
        .and_then(|id| id.as_str())
        .ok_or_else(|| anyhow::anyhow!("The transfer pair upsert returned no {PAIR_ID}"))?
        .to_string();

    // The user's manual pair is an explicit "this is the right pairing", so
    // any other engine suggestion for the same transactions is implicitly
    // wrong; marking them `status='rejected'` keeps the engine's per-pair
    // denylist from re-suggesting them.
    reject_rivals(client, user, [&a, &b], &json!(effective_pair_id)).await?;

    Ok(PairResult::Ok {
        pair_id: effective_pair_id,
    })
}

/// Confirm a suggested transfer pair. Runs in a single exclusive transaction
/// so the lookup, collision pre-check, status update, and cleanup are atomic,
/// and a concurrent confirm of a different pair involving the same
/// transaction cannot slip past the collision check.
///
/// Invariants enforced:
///   - REJECT if either of the pair's transactions is already in ANOTHER
///     active confirmed pair. The data-integrity contract is "at most one
///     active confirmed pair per transaction": confirming the stale `(A, B)`
///     suggestion while `(A, C)` is already confirmed would violate that.
///   - On successful confirm, REJECT (status='rejected') any OTHER active
///     SUGGESTED pair involving the pair's transactions (engine-generated
///     alternatives for either half are now wrong, and the engine's per-pair
///     denylist remembers).
pub async fn confirm_transfer_pair(
    user: &MaskedUser,
    pair_id: &str,
) -> anyhow::Result<ConfirmResult> {
    let tx = pool().begin().await?;
    let outcome = confirm_transfer_pair_on(&tx, user, pair_id).await;
    settle(tx, outcome, |result| *result == ConfirmResult::Ok).await
}

async fn confirm_transfer_pair_on(
    client: &dyn Executor,
    user: &MaskedUser,
    pair_id: &str,
) -> anyhow::Result<ConfirmResult> {
    let pair_key = transaction_pair::TABLE.value(PAIR_ID, &json!(pair_id))?;

    // Look up the pair's transaction_ids. Missing, soft-deleted, or
    // rejection records all fail cleanly. The status filter blocks a
    // client from directly POSTing a rejected pair's pair_id to confirm
    // it. Postgres locked the row `FOR UPDATE` so a concurrent cascade of a
    // transaction delete could not turn the status update into a no-op; in
    // an exclusive transaction nothing else writes until the commit.
    let lookup = client
        .query(
            Query::table(TRANSACTION_PAIRS)
                .key([val(pair_key.clone())])
                .filter(shared_with_expr(USER_ID, &user.user_id)?)
                .filter(live())
                .filter(col(STATUS).ne("rejected"))
                .columns([TRANSACTION_ID_A, TRANSACTION_ID_B]),
        )
        .await?;
    let found = if lookup.row_count.unwrap_or(0) == 0 {
        None
    } else {
        lookup.rows.first()
    };
    let Some(found) = found else {
        return Ok(ConfirmResult::Failed {
            error: "Pair not found.".to_string(),
        });
    };
    let transaction_id_a = value_of(found, TRANSACTION_ID_A);
    let transaction_id_b = value_of(found, TRANSACTION_ID_B);
    let transaction_ids = [&transaction_id_a, &transaction_id_b];

    // Collision pre-check: is EITHER transaction already in ANOTHER
    // active confirmed pair?
    if confirmed_elsewhere(
        client,
        user,
        transaction_ids,
        col(PAIR_ID).eq(val(pair_key.clone())),
    )
    .await?
    {
        return Ok(ConfirmResult::Failed {
            error: ALREADY_PAIRED.to_string(),
        });
    }

    let confirm = Update::table(TRANSACTION_PAIRS)
        .key([val(pair_key)])
        .filter(shared_with_expr(USER_ID, &user.user_id)?)
        .filter(live())
        .set(STATUS, "confirmed")
        .set(UPDATED, now());
    client.update(confirm).await?;

    // Same intent and mechanism as in `pair_transactions`: confirming this
    // pair implicitly rejects any other engine suggestion for these
    // transactions, and the engine's per-pair denylist remembers the
    // rejection persistently.
    reject_rivals(client, user, transaction_ids, &json!(pair_id)).await?;

    Ok(ConfirmResult::Ok)
}

/// Reject a transfer pairing: marks the pair `status = 'rejected'` so the
/// suggestion engine remembers the user's "no" and won't re-suggest THIS
/// specific pair on future runs. The pair row stays present
/// (is_deleted = FALSE) so the rejection is queryable; the two transactions
/// remain eligible to be paired with OTHER counterparts.
///
/// Distinct from soft-deletion (`is_deleted = TRUE`): soft-deletion is the
/// system-side cascade when one of the paired transactions itself gets
/// removed (Plaid tombstone, manual delete). It has no user-intent semantics
/// and the surviving transaction is fully eligible for new suggestions,
/// including the same counterpart if it returns.
pub async fn reject_transfer_pair(user: &MaskedUser, pair_id: &str) -> anyhow::Result<()> {
    reject_transfer_pair_on(pool(), user, pair_id).await
}

async fn reject_transfer_pair_on(
    executor: &dyn Executor,
    user: &MaskedUser,
    pair_id: &str,
) -> anyhow::Result<()> {
    let reject = Update::table(TRANSACTION_PAIRS)
        .key([val(transaction_pair::TABLE.value(PAIR_ID, &json!(pair_id))?)])
        .filter(shared_with_expr(USER_ID, &user.user_id)?)
        .filter(live())
        .set(STATUS, "rejected")
        .set(UPDATED, now());
    executor.update(reject).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::transactions::testing::{
        new_pair, new_transaction, new_user, obj, row_of, share, unique_id, uuid_user, FakeExecutor,
    };
    use super::*;
    use crate::server::database::client::{sqlstate, test_database, Statement};

    fn user() -> MaskedUser {
        MaskedUser { user_id: "usr-1".into(), username: "tester".into() }
    }

    // A pair row, with `overrides` on top.
    fn pair_json(overrides: Json) -> Json {
        let mut row = obj(json!({
            "pair_id": "pair-1",
            "user_id": "usr-1",
            "transaction_id_a": "tx-1",
            "transaction_id_b": "tx-2",
            "status": "suggested",
            "created_at": "2026-04-01T00:00:00Z",
            "updated": "2026-04-01T00:00:00Z",
            "is_deleted": false,
        }));
        row.extend(obj(overrides));
        Json::Object(row)
    }

    fn pair_row(overrides: Json) -> Row {
        transaction_pair::TABLE.validate(obj(pair_json(overrides))).unwrap()
    }

    // A transaction row.
    fn tx_json(transaction_id: &str) -> Json {
        json!({
            "transaction_id": transaction_id,
            "user_id": "usr-1",
            "account_id": "acc-1",
            "name": "Transfer Out",
            "merchant_name": null,
            "amount": 100,
            "iso_currency_code": "USD",
            "date": "2026-04-01",
            "pending": false,
            "pending_transaction_id": null,
            "payment_channel": "other",
            "location_country": null,
            "location_region": null,
            "location_city": null,
            "label_budget_id": null,
            "label_category_id": null,
            "label_memo": null,
            "label_category_confidence": null,
            "raw": null,
            "updated": "2026-04-01T00:00:00Z",
            "is_deleted": false,
            "source": "plaid",
        })
    }

    /// The transactions as the JSON the model gives, by id.
    fn transactions(ids: &[&str]) -> HashMap<String, Json> {
        ids.iter()
            .map(|id| (id.to_string(), transaction::to_json(&transaction::TABLE.validate(obj(tx_json(id))).unwrap())))
            .collect()
    }

    /// What `get_transfer_pairs` makes of the rows its two queries returned.
    fn assemble(all_pairs: &[Row], txn_by_id: &HashMap<String, Json>, include_deleted: bool) -> Vec<TransferPair> {
        let visible: Vec<&Row> = all_pairs.iter().filter(|pair| is_visible(pair)).collect();
        let evictions =
            if include_deleted { all_pairs.iter().filter(|pair| !is_visible(pair)).map(to_eviction).collect() } else { Vec::new() };
        resolve_pairs(&visible, txn_by_id, include_deleted, evictions)
    }

    fn ids(pairs: &[TransferPair]) -> Vec<&str> {
        pairs.iter().map(|pair| pair["pair_id"].as_str().unwrap()).collect()
    }

    // Against the test database.

    /// When a row was written long before the test, as the database gives it back.
    const LONG_AGO: &str = "2026-01-01T00:00:00.000Z";

    /// Transaction ids of this test's own that sort as their names do: `id("a") < id("b")`.
    fn namer() -> impl Fn(&str) -> String {
        let prefix = unique_id("t");
        move |name| format!("{prefix}-{name}")
    }

    /// New transactions of `owner`'s with these ids.
    async fn add_transactions(owner: &MaskedUser, ids: &[&String]) {
        for id in ids {
            new_transaction(owner, "acc-1", json!({ "transaction_id": id })).await;
        }
    }

    /// A pair's `(status, is_deleted, updated)`.
    async fn state_of(pair_id: &str) -> (String, bool, String) {
        let row = row_of(&transaction_pair::TABLE, pair_id)
            .await
            .expect("the pair is there");
        (
            str_of(&row, STATUS).to_string(),
            row[IS_DELETED] == json!(true),
            str_of(&row, UPDATED).to_string(),
        )
    }

    /// Every pair, deleted or not, that names `transaction_id` on either side.
    async fn pairs_with(transaction_id: &str) -> Vec<Obj> {
        let mut pairs = Vec::new();
        for side in SIDES {
            pairs.extend(
                pool()
                    .query(pairs_naming(side, &[&json!(transaction_id)]).unwrap())
                    .await
                    .unwrap()
                    .rows,
            );
        }
        pairs
    }

    fn pair_id_of(result: &PairResult) -> &str {
        match result {
            PairResult::Ok { pair_id } => pair_id,
            PairResult::Failed { error } => panic!("not paired: {error}"),
        }
    }

    // getTransferPairs

    #[tokio::test]
    async fn no_pairs_means_no_transactions_query() {
        let executor = FakeExecutor::new();
        let result =
            get_transfer_pairs_on(&executor, &uuid_user(), GetTransferPairsOptions::default())
                .await
                .unwrap();
        assert!(result.is_empty());
        let read = |statement: &Statement| matches!(statement, Statement::Query(query) if query.table == TRANSACTIONS);
        assert!(!executor.calls().iter().any(read));
    }

    #[tokio::test]
    async fn no_visible_pairs_means_no_transactions_query() {
        // An empty id list would leave the read unfiltered.
        let executor = FakeExecutor::new();
        let result = with_transactions(&executor, &uuid_user(), &[], false, Vec::new()).await.unwrap();
        assert!(result.is_empty());
        let read = |statement: &Statement| matches!(statement, Statement::Query(query) if query.table == TRANSACTIONS);
        assert!(!executor.calls().iter().any(read));
    }

    #[test]
    fn loads_the_group_s_pairs_with_their_transactions_one_entry_per_pair() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (me, partner, stranger) = (new_user().await, new_user().await, new_user().await);
            share(&[&me, &partner]).await;
            let id = namer();
            let (a, b, c, d) = (id("a"), id("b"), id("c"), id("d"));
            add_transactions(&me, &[&a]).await;
            add_transactions(&partner, &[&b, &c]).await;
            add_transactions(&stranger, &[&d]).await;
            let confirmed = new_pair(&me, &b, &a, json!({ "status": "confirmed" })).await;
            let theirs = new_pair(&partner, &b, &c, json!({})).await;
            new_pair(&stranger, &d, &d, json!({})).await;

            let result = get_transfer_pairs(&me, GetTransferPairsOptions::default())
                .await
                .unwrap();
            let mut expected = vec![confirmed.as_str(), theirs.as_str()];
            expected.sort();
            assert_eq!(ids(&result), expected);
            let first = result
                .iter()
                .find(|pair| pair["pair_id"] == json!(confirmed))
                .unwrap();
            assert_eq!(first["status"], json!("confirmed"));
            let members: Vec<&Json> = first["transactions"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| &t["transaction_id"])
                .collect();
            assert_eq!(members, [&json!(b), &json!(a)]);
        })
    }

    #[test]
    fn confirmed_transfers_are_the_group_s_live_confirmed_pairs_on_either_side() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (me, partner, stranger) = (new_user().await, new_user().await, new_user().await);
            share(&[&me, &partner]).await;
            let id = namer();
            let [a, b, c, d, e, f, g, h, i, j, k, l] = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l"].map(id);
            add_transactions(&me, &[&a, &b, &e, &f, &g, &h, &i, &j]).await;
            add_transactions(&partner, &[&c, &d]).await;
            add_transactions(&stranger, &[&k, &l]).await;
            new_pair(&me, &a, &b, json!({ "status": "confirmed" })).await;
            new_pair(&partner, &c, &d, json!({ "status": "confirmed" })).await;
            new_pair(&me, &e, &f, json!({})).await;
            new_pair(&me, &g, &h, json!({ "status": "rejected" })).await;
            new_pair(&me, &i, &j, json!({ "status": "confirmed", "is_deleted": true })).await;
            new_pair(&stranger, &k, &l, json!({ "status": "confirmed" })).await;

            let asked: Vec<String> = [&a, &d, &e, &g, &i, &k].into_iter().cloned().collect();
            let mut confirmed: Vec<String> = confirmed_transfer_transaction_ids(&me, &asked).await.unwrap().into_iter().collect();
            confirmed.sort();
            // `b` and `c` are confirmed too, but were not asked about.
            assert_eq!(confirmed, [a, d]);
            assert!(confirmed_transfer_transaction_ids(&me, &[]).await.unwrap().is_empty());
        })
    }

    #[test]
    fn drops_a_pair_whose_transactions_are_not_retrievable() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (me, stranger) = (new_user().await, new_user().await);
            let id = namer();
            let (a, b, c) = (id("a"), id("b"), id("c"));
            add_transactions(&me, &[&a]).await;
            new_transaction(
                &me,
                "acc-1",
                json!({ "transaction_id": b, "is_deleted": true }),
            )
            .await;
            add_transactions(&stranger, &[&c]).await;
            let deleted_half = new_pair(&me, &a, &b, json!({})).await;
            let strangers_half = new_pair(&me, &a, &c, json!({})).await;

            assert!(get_transfer_pairs(&me, GetTransferPairsOptions::default())
                .await
                .unwrap()
                .is_empty());
            let options = GetTransferPairsOptions {
                include_deleted: true,
                start_date: None,
            };
            let result = get_transfer_pairs(&me, options).await.unwrap();
            let mut expected = vec![deleted_half.as_str(), strangers_half.as_str()];
            expected.sort();
            assert_eq!(ids(&result), expected);
            assert!(result.iter().all(|pair| pair["transactions"] == json!([])));
        })
    }

    #[test]
    fn the_cursor_and_evictions_shape_the_pair_read() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let me = new_user().await;
            let id = namer();
            let (a, b, c, d, e) = (id("a"), id("b"), id("c"), id("d"), id("e"));
            add_transactions(&me, &[&a, &b, &c, &d, &e]).await;
            let recent = "2026-07-01T00:00:00.000Z";
            let changed = new_pair(&me, &a, &b, json!({ "updated": recent })).await;
            let deleted = new_pair(
                &me,
                &a,
                &c,
                json!({ "updated": recent, "is_deleted": true }),
            )
            .await;
            let rejected = new_pair(
                &me,
                &a,
                &d,
                json!({ "updated": recent, "status": "rejected" }),
            )
            .await;
            let unchanged = new_pair(&me, &a, &e, json!({ "updated": LONG_AGO })).await;

            let options = GetTransferPairsOptions {
                include_deleted: true,
                start_date: Some("2026-06-01".into()),
            };
            let result = get_transfer_pairs(&me, options).await.unwrap();
            // The active pair first, then the evictions in pair_id order.
            let mut evicted = vec![deleted.as_str(), rejected.as_str()];
            evicted.sort();
            assert_eq!(ids(&result), [vec![changed.as_str()], evicted].concat());
            assert_eq!(result[1]["transactions"], json!([]));

            // An empty cursor narrows nothing.
            let options = GetTransferPairsOptions {
                include_deleted: false,
                start_date: Some(String::new()),
            };
            let result = get_transfer_pairs(&me, options).await.unwrap();
            let mut active = vec![changed.as_str(), unchanged.as_str()];
            active.sort();
            assert_eq!(ids(&result), active);
        })
    }

    #[test]
    fn a_pair_carries_its_two_transactions_in_a_then_b_order() {
        let pairs = [pair_row(json!({ "status": "confirmed", "transaction_id_a": "tx-2", "transaction_id_b": "tx-1" }))];
        let result = assemble(&pairs, &transactions(&["tx-1", "tx-2"]), false);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0]["updated"], "2026-04-01T00:00:00Z");
        let members: Vec<&str> =
            result[0]["transactions"].as_array().unwrap().iter().map(|t| t["transaction_id"].as_str().unwrap()).collect();
        assert_eq!(members, ["tx-2", "tx-1"]);
        let keys: Vec<&String> = result[0].as_object().unwrap().keys().collect();
        assert_eq!(keys, ["pair_id", "status", "transactions", "updated"]);
    }

    #[test]
    fn a_pair_missing_a_half_is_dropped_and_evicted_only_on_request() {
        let pairs = [pair_row(json!({ "transaction_id_b": "tx-MISSING" }))];
        let txns = transactions(&["tx-1"]);
        assert!(assemble(&pairs, &txns, false).is_empty());
        assert_eq!(
            assemble(&pairs, &txns, true),
            [json!({ "pair_id": "pair-1", "status": "suggested", "transactions": [], "updated": "2026-04-01T00:00:00Z" })]
        );
    }

    #[test]
    fn rejected_and_deleted_pairs_are_hidden() {
        assert!(is_visible(&pair_row(json!({}))));
        assert!(is_visible(&pair_row(json!({ "status": "confirmed", "is_deleted": null }))));
        assert!(!is_visible(&pair_row(json!({ "status": "rejected" }))));
        assert!(!is_visible(&pair_row(json!({ "is_deleted": true }))));
    }

    #[test]
    fn active_pairs_come_first_then_hidden_ones_then_unresolved_ones() {
        let pairs = [
            pair_row(json!({ "pair_id": "p1", "status": "rejected" })),
            pair_row(json!({ "pair_id": "p2", "transaction_id_a": "tx-gone", "transaction_id_b": "tx-1" })),
            pair_row(json!({ "pair_id": "p3", "status": "confirmed" })),
            pair_row(json!({ "pair_id": "p4", "is_deleted": true, "updated": null })),
        ];
        let txns = transactions(&["tx-1", "tx-2"]);

        let delta = assemble(&pairs, &txns, true);
        assert_eq!(ids(&delta), ["p3", "p1", "p4", "p2"]);
        assert_eq!(delta[0]["transactions"].as_array().unwrap().len(), 2);
        assert_eq!(delta[1], json!({ "pair_id": "p1", "status": "rejected", "transactions": [], "updated": "2026-04-01T00:00:00Z" }));
        assert_eq!(delta[2], json!({ "pair_id": "p4", "status": "suggested", "transactions": [], "updated": null }));

        // Without eviction signals the hidden and unresolved pairs are simply left out.
        assert_eq!(ids(&assemble(&pairs, &txns, false)), ["p3"]);
    }

    // pairTransactions

    #[test]
    fn pairing_writes_the_pair_in_canonical_order_and_returns_its_id() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let me = new_user().await;
            let id = namer();
            let (a, b, c, d) = (id("a"), id("b"), id("c"), id("d"));
            add_transactions(&me, &[&a, &b, &c, &d]).await;

            let result = pair_transactions(&me, &b, &a, None).await.unwrap();
            let row = row_of(&transaction_pair::TABLE, pair_id_of(&result))
                .await
                .unwrap();
            assert_eq!(
                (
                    &row[TRANSACTION_ID_A],
                    &row[TRANSACTION_ID_B],
                    &row[STATUS],
                    &row[USER_ID],
                    &row[IS_DELETED]
                ),
                (
                    &json!(a),
                    &json!(b),
                    &json!("suggested"),
                    &json!(me.user_id),
                    &json!(false)
                )
            );

            let result = pair_transactions(&me, &c, &d, Some("confirmed"))
                .await
                .unwrap();
            assert_eq!(state_of(pair_id_of(&result)).await.0, "confirmed");
        })
    }

    #[test]
    fn the_pair_belongs_to_the_owner_of_its_first_transaction_whoever_in_the_group_asked() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (me, partner, third) = (new_user().await, new_user().await, new_user().await);
            share(&[&me, &partner, &third]).await;
            let id = namer();
            let (a, b, c, d) = (id("a"), id("b"), id("c"), id("d"));
            add_transactions(&partner, &[&a, &c]).await;
            add_transactions(&third, &[&b, &d]).await;
            for (first, second) in [(&a, &b), (&d, &c)] {
                let result = pair_transactions(&me, first, second, None).await.unwrap();
                let row = row_of(&transaction_pair::TABLE, pair_id_of(&result))
                    .await
                    .unwrap();
                assert_eq!(row[USER_ID], json!(partner.user_id));
            }
        })
    }

    #[test]
    fn pairing_refuses_a_transaction_that_is_gone_or_not_the_group_s() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (me, stranger) = (new_user().await, new_user().await);
            let id = namer();
            let (a, deleted, strangers, missing) =
                (id("a"), id("deleted"), id("strangers"), id("missing"));
            add_transactions(&me, &[&a]).await;
            new_transaction(
                &me,
                "acc-1",
                json!({ "transaction_id": deleted, "is_deleted": true }),
            )
            .await;
            add_transactions(&stranger, &[&strangers]).await;
            for other in [&deleted, &strangers, &missing] {
                for (first, second) in [(&a, other), (other, &a)] {
                    let PairResult::Failed { error } =
                        pair_transactions(&me, first, second, None).await.unwrap()
                    else {
                        panic!("paired {first} and {second}")
                    };
                    assert_eq!(error, "One or both transactions no longer exist (deleted or never belonged to this user).");
                }
            }
            assert!(pairs_with(&a).await.is_empty());
        })
    }

    #[test]
    fn one_transaction_paired_with_itself_passes_the_existence_check() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let me = new_user().await;
            let a = namer()("a");
            add_transactions(&me, &[&a]).await;
            let result = pair_transactions(&me, &a, &a, None).await.unwrap();
            let row = row_of(&transaction_pair::TABLE, pair_id_of(&result))
                .await
                .unwrap();
            assert_eq!(
                (&row[TRANSACTION_ID_A], &row[TRANSACTION_ID_B]),
                (&json!(a), &json!(a))
            );
        })
    }

    #[test]
    fn pairing_refuses_a_transaction_already_in_another_confirmed_pair_of_the_group() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (me, partner, stranger) = (new_user().await, new_user().await, new_user().await);
            share(&[&me, &partner]).await;
            let id = namer();
            let (a, b, c, d, e, f) = (id("a"), id("b"), id("c"), id("d"), id("e"), id("f"));
            add_transactions(&me, &[&a, &b, &c, &d, &e, &f]).await;
            new_pair(&partner, &c, &b, json!({ "status": "confirmed" })).await;
            // Pairs that are deleted or not the group's do not count.
            new_pair(
                &me,
                &d,
                &e,
                json!({ "status": "confirmed", "is_deleted": true }),
            )
            .await;
            new_pair(&stranger, &d, &f, json!({ "status": "confirmed" })).await;

            assert_eq!(
                pair_transactions(&me, &a, &b, None).await.unwrap(),
                PairResult::Failed {
                    error: ALREADY_PAIRED.into()
                }
            );
            assert!(pairs_with(&a).await.is_empty());
            assert!(matches!(
                pair_transactions(&me, &d, &a, None).await.unwrap(),
                PairResult::Ok { .. }
            ));
        })
    }

    #[test]
    fn re_pairing_revives_a_rejected_or_deleted_pair_and_leaves_a_live_one_as_it_is() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let me = new_user().await;
            let id = namer();
            let (a, b, c, d, e, f) = (id("a"), id("b"), id("c"), id("d"), id("e"), id("f"));
            add_transactions(&me, &[&a, &b, &c, &d, &e, &f]).await;
            let rejected = new_pair(
                &me,
                &a,
                &b,
                json!({ "status": "rejected", "updated": LONG_AGO }),
            )
            .await;
            let deleted = new_pair(
                &me,
                &c,
                &d,
                json!({ "status": "confirmed", "is_deleted": true, "updated": LONG_AGO }),
            )
            .await;
            let confirmed = new_pair(
                &me,
                &e,
                &f,
                json!({ "status": "confirmed", "updated": LONG_AGO }),
            )
            .await;

            let revived = pair_transactions(&me, &b, &a, Some("confirmed"))
                .await
                .unwrap();
            assert_eq!(
                revived,
                PairResult::Ok {
                    pair_id: rejected.clone()
                }
            );
            let (status, is_deleted, updated) = state_of(&rejected).await;
            assert_eq!((status.as_str(), is_deleted), ("confirmed", false));
            assert_ne!(updated, LONG_AGO);

            assert_eq!(
                pair_transactions(&me, &c, &d, None).await.unwrap(),
                PairResult::Ok {
                    pair_id: deleted.clone()
                }
            );
            let (status, is_deleted, updated) = state_of(&deleted).await;
            assert_eq!((status.as_str(), is_deleted), ("suggested", false));
            assert_ne!(updated, LONG_AGO);

            // The collision check leaves out the pair being re-paired.
            assert_eq!(
                pair_transactions(&me, &e, &f, None).await.unwrap(),
                PairResult::Ok {
                    pair_id: confirmed.clone()
                }
            );
            assert_eq!(
                state_of(&confirmed).await,
                ("confirmed".to_string(), false, LONG_AGO.to_string())
            );
        })
    }

    #[test]
    fn pairing_rejects_the_group_s_other_live_suggestions_of_both_halves() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (me, partner, stranger) = (new_user().await, new_user().await, new_user().await);
            share(&[&me, &partner]).await;
            let id = namer();
            let (a, b, c, d, e) = (id("a"), id("b"), id("c"), id("d"), id("e"));
            add_transactions(&me, &[&a, &b, &c, &d, &e]).await;
            let of_a = new_pair(&me, &a, &c, json!({ "updated": LONG_AGO })).await;
            let of_b = new_pair(&partner, &d, &b, json!({ "updated": LONG_AGO })).await;
            let deleted = new_pair(
                &me,
                &a,
                &e,
                json!({ "is_deleted": true, "updated": LONG_AGO }),
            )
            .await;
            let strangers = new_pair(&stranger, &b, &e, json!({ "updated": LONG_AGO })).await;
            let neither = new_pair(&me, &c, &d, json!({ "updated": LONG_AGO })).await;

            let result = pair_transactions(&me, &a, &b, None).await.unwrap();
            assert_eq!(state_of(pair_id_of(&result)).await.0, "suggested");
            for rival in [&of_a, &of_b] {
                let (status, is_deleted, updated) = state_of(rival).await;
                assert_eq!(
                    (status.as_str(), is_deleted),
                    ("rejected", false),
                    "{rival}"
                );
                assert_ne!(updated, LONG_AGO);
            }
            assert_eq!(
                state_of(&deleted).await,
                ("suggested".to_string(), true, LONG_AGO.to_string())
            );
            for untouched in [&strangers, &neither] {
                assert_eq!(
                    state_of(untouched).await,
                    ("suggested".to_string(), false, LONG_AGO.to_string()),
                    "{untouched}"
                );
            }
        })
    }

    #[test]
    fn a_failed_statement_rolls_back_and_is_passed_on() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let me = new_user().await;
            let id = namer();
            let (a, b, c) = (id("a"), id("b"), id("c"));
            add_transactions(&me, &[&a, &b, &c]).await;
            let rival = new_pair(&me, &a, &c, json!({ "updated": LONG_AGO })).await;
            // The rivals are rejected after the insert, so nothing gets that far.
            let error = pair_transactions(&me, &a, &b, Some("a status that is far too long"))
                .await
                .unwrap_err();
            assert_eq!(sqlstate(&error).as_deref(), Some("22001"));
            assert_eq!(pairs_with(&b).await.len(), 0);
            assert_eq!(
                state_of(&rival).await,
                ("suggested".to_string(), false, LONG_AGO.to_string())
            );
            // The transaction ended: the next write goes through.
            assert!(matches!(
                pair_transactions(&me, &a, &b, None).await.unwrap(),
                PairResult::Ok { .. }
            ));
        })
    }

    // confirmTransferPair

    #[test]
    fn confirming_confirms_the_group_s_pair_and_rejects_the_other_suggestions_of_both_halves() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (me, partner) = (new_user().await, new_user().await);
            share(&[&me, &partner]).await;
            let id = namer();
            let (a, b, c, d) = (id("a"), id("b"), id("c"), id("d"));
            add_transactions(&partner, &[&a, &b, &c, &d]).await;
            let target = new_pair(&partner, &a, &b, json!({ "updated": LONG_AGO })).await;
            let of_a = new_pair(&partner, &a, &c, json!({ "updated": LONG_AGO })).await;
            let of_b = new_pair(&me, &d, &b, json!({ "updated": LONG_AGO })).await;
            let neither = new_pair(&me, &c, &d, json!({ "updated": LONG_AGO })).await;

            assert_eq!(
                confirm_transfer_pair(&me, &target).await.unwrap(),
                ConfirmResult::Ok
            );
            let (status, is_deleted, updated) = state_of(&target).await;
            assert_eq!((status.as_str(), is_deleted), ("confirmed", false));
            assert_ne!(updated, LONG_AGO);
            for rival in [&of_a, &of_b] {
                assert_eq!(state_of(rival).await.0, "rejected", "{rival}");
            }
            assert_eq!(
                state_of(&neither).await,
                ("suggested".to_string(), false, LONG_AGO.to_string())
            );
        })
    }

    #[test]
    fn confirming_a_pair_that_is_missing_deleted_rejected_or_not_the_group_s_fails() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (me, stranger) = (new_user().await, new_user().await);
            let id = namer();
            let (a, b) = (id("a"), id("b"));
            add_transactions(&me, &[&a, &b]).await;
            let deleted = new_pair(
                &me,
                &a,
                &b,
                json!({ "is_deleted": true, "updated": LONG_AGO }),
            )
            .await;
            let rejected = new_pair(
                &me,
                &b,
                &a,
                json!({ "status": "rejected", "updated": LONG_AGO }),
            )
            .await;
            let strangers = new_pair(&stranger, &a, &a, json!({ "updated": LONG_AGO })).await;
            let missing = uuid::Uuid::new_v4().to_string();

            for pair in [&deleted, &rejected, &strangers, &missing] {
                let result = confirm_transfer_pair(&me, pair).await.unwrap();
                assert_eq!(
                    result,
                    ConfirmResult::Failed {
                        error: "Pair not found.".into()
                    },
                    "{pair}"
                );
            }
            assert_eq!(
                state_of(&deleted).await,
                ("suggested".to_string(), true, LONG_AGO.to_string())
            );
            assert_eq!(
                state_of(&rejected).await,
                ("rejected".to_string(), false, LONG_AGO.to_string())
            );
            assert_eq!(
                state_of(&strangers).await,
                ("suggested".to_string(), false, LONG_AGO.to_string())
            );
        })
    }

    #[test]
    fn confirming_refuses_a_transaction_already_in_another_confirmed_pair() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let me = new_user().await;
            let id = namer();
            let (a, b, c, d) = (id("a"), id("b"), id("c"), id("d"));
            add_transactions(&me, &[&a, &b, &c, &d]).await;
            new_pair(&me, &b, &c, json!({ "status": "confirmed" })).await;
            let target = new_pair(&me, &a, &b, json!({ "updated": LONG_AGO })).await;
            let rival = new_pair(&me, &a, &d, json!({ "updated": LONG_AGO })).await;

            let result = confirm_transfer_pair(&me, &target).await.unwrap();
            assert_eq!(
                result,
                ConfirmResult::Failed {
                    error: ALREADY_PAIRED.into()
                }
            );
            for pair in [&target, &rival] {
                assert_eq!(
                    state_of(pair).await,
                    ("suggested".to_string(), false, LONG_AGO.to_string())
                );
            }
        })
    }

    // rejectTransferPair

    #[test]
    fn rejecting_sets_the_status_of_the_group_s_live_pair_and_keeps_the_row() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (me, partner, stranger) = (new_user().await, new_user().await, new_user().await);
            share(&[&me, &partner]).await;
            let id = namer();
            let (a, b) = (id("a"), id("b"));
            add_transactions(&me, &[&a, &b]).await;
            let theirs = new_pair(
                &partner,
                &a,
                &b,
                json!({ "status": "confirmed", "updated": LONG_AGO }),
            )
            .await;
            let deleted = new_pair(
                &me,
                &b,
                &a,
                json!({ "is_deleted": true, "updated": LONG_AGO }),
            )
            .await;
            let strangers = new_pair(&stranger, &a, &a, json!({ "updated": LONG_AGO })).await;

            for pair in [&theirs, &deleted, &strangers] {
                reject_transfer_pair(&me, pair).await.unwrap();
            }
            let (status, is_deleted, updated) = state_of(&theirs).await;
            assert_eq!((status.as_str(), is_deleted), ("rejected", false));
            assert_ne!(updated, LONG_AGO);
            assert_eq!(
                state_of(&deleted).await,
                ("suggested".to_string(), true, LONG_AGO.to_string())
            );
            assert_eq!(
                state_of(&strangers).await,
                ("suggested".to_string(), false, LONG_AGO.to_string())
            );
        })
    }

    // A route handler is a boxed `Send` future, so what it awaits has to be `Send` too.
    #[test]
    fn the_futures_can_be_awaited_from_a_route() {
        fn assert_send<T: Send>(_future: T) {}
        let user = user();
        assert_send(get_transfer_pairs(&user, GetTransferPairsOptions::default()));
        assert_send(pair_transactions(&user, "tx-1", "tx-2", None));
        assert_send(confirm_transfer_pair(&user, "pair-1"));
        assert_send(reject_transfer_pair(&user, "pair-1"));
    }

    #[test]
    fn results_are_their_ok_objects() {
        assert_eq!(
            crate::js::json_stringify(&PairResult::Ok { pair_id: "p".into() }.to_json()),
            r#"{"ok":true,"pair_id":"p"}"#
        );
        assert_eq!(
            crate::js::json_stringify(&PairResult::Failed { error: "no".into() }.to_json()),
            r#"{"ok":false,"error":"no"}"#
        );
        assert_eq!(crate::js::json_stringify(&ConfirmResult::Ok.to_json()), r#"{"ok":true}"#);
        assert_eq!(
            crate::js::json_stringify(&ConfirmResult::Failed { error: "Pair not found.".into() }.to_json()),
            r#"{"ok":false,"error":"Pair not found."}"#
        );
    }
}
