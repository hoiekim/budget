//! Suggests transfer pairs between a user's accounts, or between the accounts
//! of people who share data.

use std::collections::{HashMap, HashSet};

use hoie_database_client::{
    any, coalesce, col, exists, now, val, Insert, KeyRange, Query, Type, Update,
};
use serde_json::json;

use crate::common::constants::{TRANSACTIONS, TRANSACTION_PAIRS, TRANSFER_DATE_WINDOW_DAYS};
use crate::ctx;
use crate::js::{Json, Obj};
use crate::server::logger;
use crate::server::postgres::client::{pool, DbError, Executor, Tx};
use crate::server::postgres::database::{live, live_in, SearchFilters};
use crate::server::postgres::models::base::{str_of, Table};
use crate::server::postgres::models::common::{
    IS_DELETED, PAIR_ID, STATUS, TRANSACTION_ID_A, TRANSACTION_ID_B, UPDATED, USER_ID,
};
use crate::server::postgres::models::transaction_pair::canonicalize_pair_ids;
use crate::server::postgres::models::{transaction, transaction_pair, user};
use crate::server::postgres::repositories::sharing::get_sharing_user_ids;
use crate::server::postgres::repositories::transfers::{pair_index, pairs_naming, SIDES};

const BASE_CONFIDENCE: f64 = 0.7;
const PLAID_TRANSFER_BOOST: f64 = 0.2;
const SAME_DAY_BOOST: f64 = 0.1;
const SUGGEST_THRESHOLD: f64 = 0.7;
/// Kept under the local name the docs here use.
const DATE_WINDOW_DAYS: i64 = TRANSFER_DATE_WINDOW_DAYS;
const PER_USER_CANDIDATE_LIMIT: i64 = 500;
/// What each pair's insert is attempted under.
const PAIR_ATTEMPT: &str = "pair_attempt";

/// One candidate pair.
#[derive(Clone, Debug, PartialEq)]
pub struct DetectionCandidate {
    pub transaction_id_a: String,
    pub transaction_id_b: String,
    /// Who owns `transaction_id_a`: one of the people the run covers.
    pub user_id_a: String,
    /// Who owns `transaction_id_b`.
    pub user_id_b: String,
    pub date_delta: f64,
    pub is_plaid_transfer: bool,
}

/// How sure the engine is that a candidate is a transfer: a base, raised when
/// Plaid tagged either side as a transfer and when both land on one day.
pub fn score_confidence(is_plaid_transfer: bool, date_delta: f64) -> f64 {
    let mut confidence = BASE_CONFIDENCE;
    if is_plaid_transfer {
        confidence += PLAID_TRANSFER_BOOST;
    }
    if date_delta < 1.0 {
        confidence += SAME_DAY_BOOST;
    }
    confidence.min(0.99)
}

async fn fetch_users() -> anyhow::Result<Vec<String>> {
    let users = user::TABLE
        .query(Vec::new(), SearchFilters::default(), None)
        .await?;
    Ok(users
        .iter()
        .map(|row| str_of(row, "user_id").to_string())
        .collect())
}

/// The ranges of `table`'s index on `(user_id, …)` that hold the rows of `user_ids`.
fn owned_by(table: &Table, user_ids: &[String]) -> anyhow::Result<Vec<KeyRange>> {
    user_ids
        .iter()
        .map(|user_id| Ok(KeyRange::eq([val(table.value(USER_ID, &json!(user_id))?)])))
        .collect()
}

/// A transaction that can be half of a transfer: live, owned by one of the
/// people the run covers, on a visible account of that owner, with an amount
/// that is not zero.
#[derive(Clone, Debug, PartialEq)]
struct Half {
    transaction_id: String,
    user_id: String,
    account_id: String,
    amount: f64,
    /// The date as a day number.
    day: i64,
    /// Whether Plaid's `personal_finance_category.primary` starts with `TRANSFER`.
    tagged: bool,
}

/// The transactions of `user_ids` that can be half of a transfer.
async fn fetch_halves(user_ids: &[String], executor: &dyn Executor) -> anyhow::Result<Vec<Half>> {
    // Hidden-account exclusion: `account.hide=TRUE` marks an account as a
    // duplicate-data view of another (Plaid occasionally surfaces the same
    // product on two `account_id`s; the user hides the redundant one).
    // Transactions on hidden accounts mirror transactions on a visible
    // account, and the visible-side pairing is the real one. Including hidden
    // accounts as candidates makes duplicate-data transactions compete with
    // their visible twins, leaving labeled transactions on the hidden side
    // unpaired even when the engine would correctly pair the visible side.
    let halves = Query::table(TRANSACTIONS)
        .alias("t")
        .index_ranges(
            "idx_transactions_user_id_transaction_id",
            owned_by(&transaction::TABLE, user_ids)?,
        )
        // Scoped to the owner: a transaction's account_id can name another user's account.
        .join(
            Query::table("accounts")
                .alias("a")
                .key([col("t.account_id")])
                .filter(col("a.user_id").eq(col("t.user_id"))),
        )
        .filter(live_in("t"))
        .filter(col("t.amount").ne(0))
        .filter(coalesce([col("a.hide"), val(false)]).eq(false))
        .select("transaction_id", col("t.transaction_id"))
        .select("user_id", col("t.user_id"))
        .select("account_id", col("t.account_id"))
        .select("amount", col("t.amount"))
        .select("day", col("t.date").cast(Type::Int))
        .select(
            "tagged",
            col("t.raw")
                .json_text(["personal_finance_category", "primary"])
                .like("TRANSFER%"),
        );
    let rows = executor.query(halves).await?.rows;
    // The filter leaves out a null amount and the date is not null: a row
    // without either is no half of anything, as in a comparison in SQL.
    Ok(rows
        .iter()
        .filter_map(|row: &Obj| {
            Some(Half {
                transaction_id: str_of(row, "transaction_id").to_string(),
                user_id: str_of(row, "user_id").to_string(),
                account_id: str_of(row, "account_id").to_string(),
                amount: row.get("amount").and_then(Json::as_f64)?,
                day: row.get("day").and_then(Json::as_f64)? as i64,
                tagged: row.get("tagged") == Some(&Json::Bool(true)),
            })
        })
        .collect())
}

/// What the group's live pairs rule out.
#[derive(Debug, Default)]
struct Taken {
    /// Transactions in a suggested or confirmed pair. Block on those only:
    /// `status='rejected'` means the user said "no" to a specific pair, not
    /// "this transaction can never be paired", so the transactions stay
    /// eligible for OTHER counterparts.
    paired: HashSet<String>,
    /// The `(a, b)` of each rejected pair: the user's explicit rejection of
    /// THIS specific pair, which is not suggested again, in either order.
    rejected: HashSet<(String, String)>,
}

impl Taken {
    fn rejects(&self, x: &str, y: &str) -> bool {
        self.rejected.contains(&(x.to_string(), y.to_string()))
            || self.rejected.contains(&(y.to_string(), x.to_string()))
    }
}

async fn fetch_taken(user_ids: &[String], executor: &dyn Executor) -> anyhow::Result<Taken> {
    let pairs = Query::table(TRANSACTION_PAIRS)
        .index_ranges(
            "idx_transaction_pairs_user_id_updated",
            owned_by(&transaction_pair::TABLE, user_ids)?,
        )
        .filter(live())
        .columns([TRANSACTION_ID_A, TRANSACTION_ID_B, STATUS]);
    let mut taken = Taken::default();
    for pair in executor.query(pairs).await?.rows {
        let (a, b) = (
            str_of(&pair, TRANSACTION_ID_A).to_string(),
            str_of(&pair, TRANSACTION_ID_B).to_string(),
        );
        if str_of(&pair, STATUS) == "rejected" {
            taken.rejected.insert((a, b));
        } else {
            taken.paired.insert(a);
            taken.paired.insert(b);
        }
    }
    Ok(taken)
}

/// Pairs of `halves` that look like the two sides of a transfer: exactly
/// negated amounts on different accounts, at most `window` days apart, each
/// transaction free of `taken`'s pairs and the pair not rejected before.
/// Closest dates first, then by the first transaction's id (each pair once,
/// the smaller id first; ids compare by their bytes, as the database orders
/// text), then by the second's, an order Postgres left open; at most `limit`.
fn pair_candidates(
    halves: &[Half],
    taken: &Taken,
    window: i64,
    limit: usize,
) -> Vec<DetectionCandidate> {
    // Amounts are DECIMAL(15, 2): fifteen digits at most, so equal amounts
    // are equal doubles and the double of a negated amount is the negated
    // double.
    let mut by_amount: HashMap<u64, Vec<&Half>> = HashMap::new();
    for half in halves {
        by_amount
            .entry(half.amount.to_bits())
            .or_default()
            .push(half);
    }
    let free = |half: &Half| !taken.paired.contains(&half.transaction_id);
    let mut found: Vec<(i64, &Half, &Half)> = Vec::new();
    for first in halves.iter().filter(|half| free(half)) {
        for second in by_amount
            .get(&(-first.amount).to_bits())
            .into_iter()
            .flatten()
        {
            let date_delta = (first.day - second.day).abs();
            if first.transaction_id < second.transaction_id
                && first.account_id != second.account_id
                && date_delta <= window
                && free(second)
                && !taken.rejects(&first.transaction_id, &second.transaction_id)
            {
                found.push((date_delta, first, second));
            }
        }
    }
    found.sort_by(|x, y| {
        (x.0, &x.1.transaction_id, &x.2.transaction_id).cmp(&(
            y.0,
            &y.1.transaction_id,
            &y.2.transaction_id,
        ))
    });
    found.truncate(limit);
    found
        .into_iter()
        .map(|(date_delta, first, second)| DetectionCandidate {
            transaction_id_a: first.transaction_id.clone(),
            transaction_id_b: second.transaction_id.clone(),
            user_id_a: first.user_id.clone(),
            user_id_b: second.user_id.clone(),
            date_delta: date_delta as f64,
            is_plaid_transfer: first.tagged || second.tagged,
        })
        .collect()
}

/// Candidate pairs among the transactions of `user_ids` (a user and everyone
/// sharing data with them), so a transfer between two people's accounts is a
/// candidate like one between a single person's.
///
/// Postgres found them with one self-join, hash-joined on the amount. The
/// database has no hash join and the transactions no index on the amount, so
/// that join would read the group's transactions once for each of them:
/// instead the two sides are read once each (the candidate transactions and
/// the group's live pairs) and matched here, by the same rules.
async fn fetch_candidates(
    user_ids: &[String],
    limit: i64,
    executor: &dyn Executor,
) -> anyhow::Result<Vec<DetectionCandidate>> {
    let halves = fetch_halves(user_ids, executor).await?;
    let taken = fetch_taken(user_ids, executor).await?;
    Ok(pair_candidates(
        &halves,
        &taken,
        DATE_WINDOW_DAYS,
        usize::try_from(limit).unwrap_or(0),
    ))
}

/// Suggests `candidate` as a pair. The pair belongs to the owner of its first
/// transaction in canonical order, as a pair made by hand does, so that when
/// sharing ends it stays with whoever holds that transaction. The candidate's
/// own order is the database's order of text, which need not agree.
async fn create_pair(
    user_ids: &[String],
    candidate: &DetectionCandidate,
    executor: &dyn Executor,
) -> anyhow::Result<()> {
    let pair_id = uuid::Uuid::new_v4().to_string();
    let canonical = canonicalize_pair_ids(&candidate.transaction_id_a, &candidate.transaction_id_b);
    let owner_id = if canonical.transaction_id_a == candidate.transaction_id_a {
        &candidate.user_id_a
    } else {
        &candidate.user_id_b
    };
    let (a, b) = (
        json!(canonical.transaction_id_a),
        json!(canonical.transaction_id_b),
    );
    let group = transaction_pair::TABLE.in_list(
        USER_ID,
        &user_ids.iter().map(|id| json!(id)).collect::<Vec<_>>(),
    )?;
    let table = &transaction_pair::TABLE;

    // The pair is inserted unless the group already has a pair that rules it
    // out (`INSERT … SELECT … WHERE NOT EXISTS` in SQL: the row comes from no
    // table, and its condition decides whether there is one), instead of
    // ON CONFLICT. It is stronger than the unique index: it refuses any
    // insert that would reuse a transaction already in a non-deleted pair,
    // even with a different counterpart (the candidates already leave these
    // out, but the check is made again where the pair is written).
    let mut blocked: Vec<_> = SIDES
        .into_iter()
        .map(|side| {
            Ok(exists(
                pairs_naming(side, &[&a, &b])?
                    .filter(group.clone())
                    .filter(live())
                    .filter(col(STATUS).ne("rejected")),
            ))
        })
        .collect::<anyhow::Result<_>>()?;
    // Mirror the UNIQUE(transaction_id_a, transaction_id_b) index: any
    // existing row for this pair — including soft-deleted rejected
    // tombstones — would fail the insert with a unique violation. The
    // candidates leave out live pairs only, so a tombstone (catch-up
    // cleanup tombstoned a rejected pair before a fresh transaction
    // re-import) gets this far: pre-filtering by the same shape skips that
    // failure. No is_deleted condition: the unique index doesn't care about
    // is_deleted, so neither does this guard.
    let key = |x: &Json, y: &Json| -> anyhow::Result<KeyRange> {
        Ok(KeyRange::eq([
            val(table.value(TRANSACTION_ID_A, x)?),
            val(table.value(TRANSACTION_ID_B, y)?),
        ]))
    };
    blocked.push(exists(
        Query::table(TRANSACTION_PAIRS)
            .index_ranges(&pair_index()?, [key(&a, &b)?, key(&b, &a)?])
            .filter(group),
    ));

    let proposed = Query::row()
        .filter(any(blocked).not())
        .select(PAIR_ID, val(table.value(PAIR_ID, &json!(pair_id))?))
        .select(USER_ID, val(table.value(USER_ID, &json!(owner_id))?))
        .select(TRANSACTION_ID_A, val(table.value(TRANSACTION_ID_A, &a)?))
        .select(TRANSACTION_ID_B, val(table.value(TRANSACTION_ID_B, &b)?))
        .select(STATUS, val("suggested"));
    let insert = Insert::into(TRANSACTION_PAIRS)
        .columns([PAIR_ID, USER_ID, TRANSACTION_ID_A, TRANSACTION_ID_B, STATUS])
        .from_query(proposed);
    executor.insert(insert).await?;
    Ok(())
}

/// Cascade soft-delete every live pair of `user_ids` at least one of whose
/// transactions has been soft-deleted since the pair was created.
fn sweep_stale_pairs(user_ids: &[String]) -> anyhow::Result<Update> {
    let a_deleted_half = exists(
        Query::table(TRANSACTIONS)
            .alias("t")
            .keys([[col("tp.transaction_id_a")], [col("tp.transaction_id_b")]])
            .filter(col("t.is_deleted").eq(true)),
    );
    let stale = Query::table(TRANSACTION_PAIRS)
        .alias("tp")
        .index_ranges(
            "idx_transaction_pairs_user_id_updated",
            owned_by(&transaction_pair::TABLE, user_ids)?,
        )
        .filter(live_in("tp"))
        .filter(a_deleted_half);
    Ok(Update::rows(stale)
        .set(IS_DELETED, true)
        .set(UPDATED, now()))
}

/// What one group's run did.
struct GroupRun {
    members: usize,
    suggested: i64,
    candidates: usize,
}

/// One sharing group's run, anchored on `user_id`, inside the transaction the
/// caller opened. The group's members join `covered`.
async fn detect_for_group(
    tx: &Tx,
    user_id: &str,
    covered: &mut HashSet<String>,
) -> anyhow::Result<GroupRun> {
    let member_ids = get_sharing_user_ids(user_id, Some(tx)).await?;
    covered.extend(member_ids.iter().cloned());

    // Pre-step: cascade soft-delete any existing pair whose own `is_deleted`
    // is FALSE but at least one of whose transactions has been soft-deleted
    // since the pair was created. Without this, the surviving counterpart
    // stays "stuck" paired with a ghost: the candidates' existing-pair filter
    // excludes it from re-detection forever. Going forward,
    // `delete_transactions` cascades to pairs at the source, so this catch-up
    // step handles already-stale rows.
    let cleaned = tx
        .update(sweep_stale_pairs(&member_ids)?)
        .await?
        .row_count
        .unwrap_or(0);
    if cleaned > 0 {
        logger::info(
            "Cleaned stale transfer pairs",
            Some(&ctx! { "userId": user_id, "count": cleaned }),
        );
    }

    // Each member keeps the budget they had alone.
    let limit = PER_USER_CANDIDATE_LIMIT * member_ids.len() as i64;
    let candidates = fetch_candidates(&member_ids, limit, tx).await?;
    if candidates.len() as i64 == limit {
        // The limit just truncated the candidate set; the highest-`date_delta`
        // rows fell off the end. Surfaced so the cap can be tuned if
        // heavy-transfer users hit it routinely.
        logger::warn(
            "Transfer-detection candidate cap reached",
            Some(&ctx! { "userId": user_id, "members": member_ids.len(), "limit": limit }),
            None,
        );
    }
    let mut used_txn_ids: HashSet<&str> = HashSet::new();
    let mut suggested = 0;

    for candidate in &candidates {
        if used_txn_ids.contains(candidate.transaction_id_a.as_str())
            || used_txn_ids.contains(candidate.transaction_id_b.as_str())
        {
            continue;
        }

        let confidence = score_confidence(candidate.is_plaid_transfer, candidate.date_delta);
        if confidence < SUGGEST_THRESHOLD {
            continue;
        }

        // SAVEPOINT per pair: when a pair's insert fails (a unique violation,
        // a transient database error), roll back to the savepoint and carry
        // on with the rest of the candidates, rather than abort the group's
        // whole transaction and lose the pairs created earlier in the loop.
        tx.raw()
            .savepoint(PAIR_ATTEMPT)
            .await
            .map_err(DbError::from)?;
        match create_pair(&member_ids, candidate, tx).await {
            Ok(()) => {
                tx.raw()
                    .release(PAIR_ATTEMPT)
                    .await
                    .map_err(DbError::from)?;
                used_txn_ids.insert(&candidate.transaction_id_a);
                used_txn_ids.insert(&candidate.transaction_id_b);
                suggested += 1;
            }
            Err(error) => {
                tx.raw()
                    .rollback_to(PAIR_ATTEMPT)
                    .await
                    .map_err(DbError::from)?;
                logger::error(
                    "Failed to insert transfer pair",
                    Some(&ctx! {
                        "userId": user_id,
                        "transaction_id_a": candidate.transaction_id_a,
                        "transaction_id_b": candidate.transaction_id_b,
                    }),
                    Some(&error),
                );
            }
        }
    }

    Ok(GroupRun {
        members: member_ids.len(),
        suggested,
        candidates: candidates.len(),
    })
}

/// One group's run in an exclusive transaction of its own, the database's
/// only writer while it runs: it serializes against `pair_transactions` /
/// `confirm_transfer_pair` and against any other concurrent run of this job
/// (the scheduled run and a manual sync firing back to back). Without it,
/// both runs could see "A is free" and both insert pairs involving A: a
/// transaction in two simultaneous active pairs. Committed when the run
/// succeeds, rolled back when it fails.
async fn run_for_group(user_id: &str, covered: &mut HashSet<String>) -> anyhow::Result<GroupRun> {
    let tx = pool().begin().await?;
    let run = match detect_for_group(&tx, user_id, covered).await {
        Ok(run) => run,
        Err(error) => {
            let _ = tx.rollback().await;
            return Err(error);
        }
    };
    tx.commit().await?;
    if run.suggested > 0 {
        logger::info(
            "Suggested transfer pairs for user",
            Some(&ctx! {
                "userId": user_id,
                "members": run.members,
                "suggested": run.suggested,
                "candidatesConsidered": run.candidates,
            }),
        );
    }
    Ok(run)
}

/// Background job that scans unpaired transactions and suggests transfer pairs.
///
/// Match criteria (enforced by `fetch_candidates`):
///   - one user's transactions, or those of everyone in a sharing group;
///     different accounts
///   - equal absolute amount with opposite signs (debit/credit)
///   - |date_a - date_b| <= DATE_WINDOW_DAYS (currently 7)
///   - neither transaction already participates in a non-deleted pair
///
/// Confidence scoring (`score_confidence`):
///   - base 0.7
///   - +0.2 if Plaid tagged either transaction with personal_finance_category
///     primary = TRANSFER_IN/TRANSFER_OUT
///   - +0.1 if same calendar day (date_delta < 1)
///
/// Candidates with confidence >= 0.7 are inserted with status `suggested`.
///
/// Runs once per sharing group, anchored on its first member in the user
/// list, and once for each user who shares with nobody.
///
/// Concurrency: within one run, the first accepted pair for a transaction
/// removes that transaction from further pairing in this run, so one
/// transaction is never paired with several others when several candidates
/// fall in the date window.
///
/// Backfill semantics: the same code path handles incremental and historical
/// scans. The first run after deploy sees every previously-unpaired
/// transaction and emits pairs for it; later hourly runs are cheap because
/// `fetch_candidates` leaves out anything already in `transaction_pairs`.
pub async fn run_transfer_detection() -> anyhow::Result<()> {
    logger::info("Transfer-detection job started", None);

    let mut total_users = 0usize;
    let mut total_suggested = 0i64;

    match fetch_users().await {
        Ok(user_ids) => {
            // Everyone a finished run covered: the rest of a group needs no run of its own.
            let mut covered: HashSet<String> = HashSet::new();
            for user_id in &user_ids {
                if covered.contains(user_id) {
                    continue;
                }
                match run_for_group(user_id, &mut covered).await {
                    Ok(run) => {
                        total_suggested += run.suggested;
                        total_users += run.members;
                    }
                    Err(error) => {
                        logger::error(
                            "Transfer detection failed for user",
                            Some(&ctx! { "userId": user_id }),
                            Some(&error),
                        );
                    }
                }
            }
        }
        Err(error) => {
            logger::error(
                "Transfer-detection job failed to fetch users",
                None,
                Some(&error),
            );
        }
    }

    logger::info(
        "Transfer-detection job completed",
        Some(&ctx! { "usersProcessed": total_users, "pairsSuggested": total_suggested }),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::postgres::client::{sqlstate, test_database};
    use crate::server::postgres::models::MaskedUser;
    use crate::server::postgres::repositories::transactions::testing::{
        new_account, new_pair, new_transaction, new_user, row_of, share, unique_id,
    };

    #[test]
    fn base_confidence_for_a_same_window_non_plaid_match() {
        assert_eq!(score_confidence(false, 3.0), 0.7);
    }

    #[test]
    fn plaid_transfer_tag_adds_its_boost() {
        assert!((score_confidence(true, 3.0) - 0.9).abs() < 1e-9);
    }

    #[test]
    fn same_day_adds_its_boost() {
        assert!((score_confidence(false, 0.0) - 0.8).abs() < 1e-9);
    }

    #[test]
    fn boosts_stack_and_are_capped() {
        assert_eq!(score_confidence(true, 0.0), 0.99);
    }

    #[test]
    fn a_day_apart_is_not_the_same_day() {
        assert_eq!(score_confidence(false, 1.0), 0.7);
    }

    #[test]
    fn every_score_clears_the_threshold() {
        for (plaid, delta) in [(false, 7.0), (true, 7.0), (false, 0.0), (true, 0.0)] {
            assert!(score_confidence(plaid, delta) >= SUGGEST_THRESHOLD);
        }
    }

    // Pairing candidates.

    fn half(transaction_id: &str, account_id: &str, amount: f64, day: i64) -> Half {
        Half {
            transaction_id: transaction_id.to_string(),
            user_id: format!("owner-of-{transaction_id}"),
            account_id: account_id.to_string(),
            amount,
            day,
            tagged: false,
        }
    }

    fn tagged(half: Half) -> Half {
        Half {
            tagged: true,
            ..half
        }
    }

    /// Each candidate's `(a, b, date_delta, is_plaid_transfer)`.
    fn shapes(candidates: &[DetectionCandidate]) -> Vec<(&str, &str, f64, bool)> {
        candidates
            .iter()
            .map(|c| {
                (
                    c.transaction_id_a.as_str(),
                    c.transaction_id_b.as_str(),
                    c.date_delta,
                    c.is_plaid_transfer,
                )
            })
            .collect()
    }

    #[test]
    fn pairs_negated_amounts_on_different_accounts_within_the_window_closest_first() {
        let halves = [
            half("t-a", "acc-1", -100.0, 10),
            half("t-b", "acc-2", 100.0, 12),
            // The same account as t-a.
            half("t-c", "acc-1", 100.0, 10),
            // More than the window from every match.
            half("t-d", "acc-3", -100.0, 20),
            half("t-e", "acc-7", -100.0, 17),
            tagged(half("t-f", "acc-4", 100.0, 10)),
            // Same sign, other amounts.
            half("t-g", "acc-5", 100.0, 10),
            half("t-h", "acc-6", 99.99, 10),
        ];
        let candidates = pair_candidates(&halves, &Taken::default(), 7, 100);
        assert_eq!(
            shapes(&candidates),
            [
                ("t-a", "t-f", 0.0, true),
                ("t-a", "t-g", 0.0, false),
                ("t-a", "t-b", 2.0, false),
                ("t-b", "t-e", 5.0, false),
                ("t-c", "t-e", 7.0, false),
                ("t-e", "t-f", 7.0, true),
                ("t-e", "t-g", 7.0, false),
            ]
        );
        assert_eq!(
            (
                candidates[0].user_id_a.as_str(),
                candidates[0].user_id_b.as_str()
            ),
            ("owner-of-t-a", "owner-of-t-f")
        );
    }

    #[test]
    fn leaves_out_paired_transactions_and_pairs_rejected_in_either_order() {
        let halves = [
            half("t-a", "acc-1", -100.0, 0),
            half("t-b", "acc-2", 100.0, 0),
            half("t-c", "acc-3", 100.0, 1),
            half("t-d", "acc-4", -100.0, 1),
        ];
        let taken = Taken {
            paired: ["t-d".to_string()].into_iter().collect(),
            rejected: [("t-b".to_string(), "t-a".to_string())]
                .into_iter()
                .collect(),
        };
        assert_eq!(
            shapes(&pair_candidates(&halves, &taken, 7, 100)),
            [("t-a", "t-c", 1.0, false)]
        );
    }

    #[test]
    fn the_limit_keeps_the_closest_candidates() {
        let halves = [
            half("t-a", "acc-1", -5.0, 0),
            half("t-b", "acc-2", 5.0, 3),
            half("t-c", "acc-3", 5.0, 1),
            half("t-d", "acc-4", 5.0, 2),
        ];
        assert_eq!(
            shapes(&pair_candidates(&halves, &Taken::default(), 7, 2)),
            [("t-a", "t-c", 1.0, false), ("t-a", "t-d", 2.0, false)]
        );
        assert!(pair_candidates(&halves, &Taken::default(), 7, 0).is_empty());
    }

    // Postgres ordered the ids by its collation; the database orders text by its bytes.
    #[test]
    fn the_smaller_id_by_its_bytes_comes_first() {
        let halves = [half("a", "acc-1", -5.0, 0), half("B", "acc-2", 5.0, 0)];
        assert_eq!(
            shapes(&pair_candidates(&halves, &Taken::default(), 7, 10)),
            [("B", "a", 0.0, false)]
        );
    }

    // Against the test database.

    /// Transaction ids of this test's own that sort as their names do.
    fn namer() -> impl Fn(&str) -> String {
        let prefix = unique_id("t");
        move |name| format!("{prefix}-{name}")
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

    #[test]
    fn reads_the_halves_of_the_group_s_visible_accounts() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (me, partner, stranger) = (new_user().await, new_user().await, new_user().await);
            share(&[&me, &partner]).await;
            let (mine, theirs, hidden, strangers) = (
                new_account(&me, false).await,
                new_account(&partner, false).await,
                new_account(&me, true).await,
                new_account(&stranger, false).await,
            );
            let id = namer();
            let transfer_in = json!({ "personal_finance_category": { "primary": "TRANSFER_IN" } });
            let shopping =
                json!({ "personal_finance_category": { "primary": "GENERAL_MERCHANDISE" } });
            new_transaction(&me, &mine, json!({ "transaction_id": id("a"), "amount": -100, "date": "2026-03-01", "raw": transfer_in })).await;
            new_transaction(&partner, &theirs, json!({ "transaction_id": id("b"), "amount": 100.25, "date": "2026-03-03", "raw": shopping })).await;
            new_transaction(
                &me,
                &mine,
                json!({ "transaction_id": id("c"), "amount": 7, "date": "2026-02-27" }),
            )
            .await;
            // None of these is half of anything.
            new_transaction(
                &me,
                &hidden,
                json!({ "transaction_id": id("hidden"), "amount": 100 }),
            )
            .await;
            new_transaction(
                &me,
                &mine,
                json!({ "transaction_id": id("deleted"), "amount": 100, "is_deleted": true }),
            )
            .await;
            new_transaction(
                &me,
                &mine,
                json!({ "transaction_id": id("zero"), "amount": 0 }),
            )
            .await;
            new_transaction(
                &me,
                &mine,
                json!({ "transaction_id": id("null"), "amount": null }),
            )
            .await;
            // An account of the owner's only: this one names the partner's.
            new_transaction(
                &me,
                &theirs,
                json!({ "transaction_id": id("borrowed"), "amount": 100 }),
            )
            .await;
            new_transaction(
                &me,
                "acc-missing",
                json!({ "transaction_id": id("orphan"), "amount": 100 }),
            )
            .await;
            new_transaction(
                &stranger,
                &strangers,
                json!({ "transaction_id": id("strangers"), "amount": 100 }),
            )
            .await;

            let mut halves = fetch_halves(&[me.user_id.clone(), partner.user_id.clone()], pool())
                .await
                .unwrap();
            halves.sort_by(|x, y| x.transaction_id.cmp(&y.transaction_id));
            let day = halves[0].day;
            assert_eq!(
                halves,
                [
                    Half {
                        transaction_id: id("a"),
                        user_id: me.user_id.clone(),
                        account_id: mine.clone(),
                        amount: -100.0,
                        day,
                        tagged: true
                    },
                    Half {
                        transaction_id: id("b"),
                        user_id: partner.user_id.clone(),
                        account_id: theirs,
                        amount: 100.25,
                        day: day + 2,
                        tagged: false
                    },
                    Half {
                        transaction_id: id("c"),
                        user_id: me.user_id.clone(),
                        account_id: mine,
                        amount: 7.0,
                        day: day - 2,
                        tagged: false
                    },
                ]
            );
        })
    }

    #[test]
    fn a_run_suggests_the_group_s_transfers_once_each_and_sweeps_stale_pairs() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (me, partner, stranger) = (new_user().await, new_user().await, new_user().await);
            share(&[&me, &partner]).await;
            let mine = new_account(&me, false).await;
            let theirs = new_account(&partner, false).await;
            let strangers = new_account(&stranger, false).await;
            let id = namer();
            let add = |owner: &MaskedUser, account: &str, name: &str, amount: f64, date: &str| {
                let columns = json!({ "transaction_id": id(name), "amount": amount, "date": date });
                let (owner, account) = (owner.clone(), account.to_string());
                async move { new_transaction(&owner, &account, columns).await }
            };
            // Between the two people: suggested, owned by whoever holds the first transaction.
            add(&me, &mine, "x1", -100.0, "2026-03-01").await;
            add(&partner, &theirs, "x2", 100.0, "2026-03-03").await;
            // Two counterparts for one transaction: only the closest is suggested.
            add(&me, &mine, "s1", -60.0, "2026-03-01").await;
            add(&partner, &theirs, "s2", 60.0, "2026-03-02").await;
            add(&partner, &theirs, "s3", 60.0, "2026-03-01").await;
            // Rejected before: not suggested again.
            add(&me, &mine, "r1", -40.0, "2026-03-01").await;
            add(&partner, &theirs, "r2", 40.0, "2026-03-01").await;
            let rejected =
                new_pair(&me, &id("r1"), &id("r2"), json!({ "status": "rejected" })).await;
            // Already paired: left alone.
            add(&me, &mine, "p1", -30.0, "2026-03-01").await;
            add(&partner, &theirs, "p2", 30.0, "2026-03-01").await;
            add(&me, &mine, "p3", 30.0, "2026-03-01").await;
            let confirmed =
                new_pair(&me, &id("p1"), &id("p3"), json!({ "status": "confirmed" })).await;
            // A pair whose half is gone is swept, which frees the other half.
            add(&me, &mine, "d1", -20.0, "2026-03-01").await;
            add(&partner, &theirs, "d2", 20.0, "2026-03-01").await;
            new_transaction(
                &me,
                &mine,
                json!({ "transaction_id": id("d0"), "amount": 20, "is_deleted": true }),
            )
            .await;
            let stale = new_pair(&me, &id("d0"), &id("d1"), json!({ "status": "confirmed" })).await;
            // A stranger's transactions are not the group's.
            add(&me, &mine, "q1", -80.0, "2026-03-01").await;
            add(&stranger, &strangers, "q2", 80.0, "2026-03-01").await;

            let mut covered = HashSet::new();
            let run = run_for_group(&me.user_id, &mut covered).await.unwrap();
            assert_eq!((run.members, run.suggested), (2, 3));
            assert_eq!(
                covered,
                [me.user_id.clone(), partner.user_id.clone()]
                    .into_iter()
                    .collect()
            );

            let suggested_with = |name: &str| {
                let name = id(name);
                async move {
                    pairs_with(&name)
                        .await
                        .into_iter()
                        .filter(|pair| {
                            pair["status"] == json!("suggested")
                                && pair["is_deleted"] == json!(false)
                        })
                        .map(|pair| {
                            let text = |column: &str| str_of(&pair, column).to_string();
                            (
                                text("transaction_id_a"),
                                text("transaction_id_b"),
                                text("user_id"),
                            )
                        })
                        .collect::<Vec<_>>()
                }
            };
            assert_eq!(
                suggested_with("x1").await,
                [(id("x1"), id("x2"), me.user_id.clone())]
            );
            assert_eq!(
                suggested_with("s1").await,
                [(id("s1"), id("s3"), me.user_id.clone())]
            );
            assert!(suggested_with("s2").await.is_empty());
            assert_eq!(
                suggested_with("d1").await,
                [(id("d1"), id("d2"), me.user_id.clone())]
            );
            for name in ["r1", "p1", "p2", "q1"] {
                assert!(suggested_with(name).await.is_empty(), "{name}");
            }
            assert_eq!(
                row_of(&transaction_pair::TABLE, &rejected).await.unwrap()["status"],
                json!("rejected")
            );
            assert_eq!(
                row_of(&transaction_pair::TABLE, &confirmed).await.unwrap()["is_deleted"],
                json!(false)
            );
            assert_eq!(
                row_of(&transaction_pair::TABLE, &stale).await.unwrap()["is_deleted"],
                json!(true)
            );

            // A second run finds nothing new.
            let run = run_for_group(&partner.user_id, &mut HashSet::new())
                .await
                .unwrap();
            assert_eq!(run.suggested, 0);
        })
    }

    #[test]
    fn a_pair_is_not_created_over_a_pair_that_rules_it_out() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (me, partner) = (new_user().await, new_user().await);
            let id = namer();
            for name in ["a", "b", "c", "d", "e", "f", "g"] {
                new_transaction(&me, "acc-1", json!({ "transaction_id": id(name) })).await;
            }
            let group = [me.user_id.clone(), partner.user_id.clone()];
            let candidate = |a: &str, b: &str| DetectionCandidate {
                transaction_id_a: id(a),
                transaction_id_b: id(b),
                user_id_a: partner.user_id.clone(),
                user_id_b: me.user_id.clone(),
                date_delta: 0.0,
                is_plaid_transfer: false,
            };
            // A live suggested pair names c; a deleted, rejected tombstone is (e, d).
            new_pair(&me, &id("c"), &id("g"), json!({})).await;
            new_pair(
                &me,
                &id("e"),
                &id("d"),
                json!({ "status": "rejected", "is_deleted": true }),
            )
            .await;
            // A live pair that is rejected does not rule out its transactions with others.
            new_pair(&me, &id("f"), &id("g"), json!({ "status": "rejected" })).await;

            for (a, b) in [("a", "c"), ("d", "e")] {
                create_pair(&group, &candidate(a, b), pool()).await.unwrap();
                assert_eq!(
                    pairs_with(&id(a)).await.len(),
                    usize::from(a == "d"),
                    "{a} {b}"
                );
            }
            // In canonical order, owned by whoever holds the first of the two.
            create_pair(&group, &candidate("f", "b"), pool())
                .await
                .unwrap();
            let pairs = pairs_with(&id("b")).await;
            assert_eq!(pairs.len(), 1);
            let text = |column: &str| str_of(&pairs[0], column);
            assert_eq!(
                (
                    text("transaction_id_a"),
                    text("transaction_id_b"),
                    text("user_id"),
                    text("status")
                ),
                (
                    id("b").as_str(),
                    id("f").as_str(),
                    me.user_id.as_str(),
                    "suggested"
                )
            );
        })
    }

    // What the run does when a pair's insert fails: the rest of its transaction stands.
    #[test]
    fn a_failed_insert_rolls_back_to_its_savepoint_and_the_transaction_carries_on() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let me = new_user().await;
            let id = namer();
            for name in ["a", "b"] {
                new_transaction(&me, "acc-1", json!({ "transaction_id": id(name) })).await;
            }
            let group = [me.user_id.clone()];
            let candidate = |a: &str, b: &str| DetectionCandidate {
                transaction_id_a: id(a),
                transaction_id_b: id(b),
                user_id_a: me.user_id.clone(),
                user_id_b: me.user_id.clone(),
                date_delta: 0.0,
                is_plaid_transfer: false,
            };
            let tx = pool().begin().await.unwrap();
            tx.raw().savepoint(PAIR_ATTEMPT).await.unwrap();
            // No such transactions: the foreign keys refuse the pair.
            let error = create_pair(&group, &candidate("missing-1", "missing-2"), &tx)
                .await
                .unwrap_err();
            assert_eq!(sqlstate(&error).as_deref(), Some("23503"));
            tx.raw().rollback_to(PAIR_ATTEMPT).await.unwrap();
            tx.raw().savepoint(PAIR_ATTEMPT).await.unwrap();
            create_pair(&group, &candidate("a", "b"), &tx)
                .await
                .unwrap();
            tx.raw().release(PAIR_ATTEMPT).await.unwrap();
            tx.commit().await.unwrap();
            assert_eq!(pairs_with(&id("a")).await.len(), 1);
        })
    }
}
