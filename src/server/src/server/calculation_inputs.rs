//! The budget calculations' inputs, cached per user so a tool call doesn't
//! read the user's whole history from the database each time.
//!
//! The cache is kept honest by the database layer itself: every statement
//! that writes to one of [`INPUT_TABLES`] bumps [`GENERATION`] once it has
//! taken effect (at once outside a transaction, on commit inside one), and an
//! entry loaded under an older generation is loaded again. Hooking the write
//! path rather than each route means every writer is covered: the API's
//! routes, the MCP tools, bank syncs, transfer detection and sharing
//! changes. The generation is global, so a write by anyone reloads everyone's
//! entry; that is coarse, but cheap to get right, and reads between writes
//! (the common case for an assistant asking several questions) hit the cache.
//! [`MAX_AGE`] is a backstop in case a write slips past the hook.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use futures::TryStreamExt;

use crate::calculation::inputs::{BudgetInputs, InputRows};
use crate::common::constants::{
    ACCOUNTS, BUDGETS, CATEGORIES, SECTIONS, SHARING_MEMBERS, SPLIT_TRANSACTIONS, TRANSACTIONS, TRANSACTION_PAIRS,
};
use crate::server::logger;
use crate::server::postgres::models::MaskedUser;
use crate::server::postgres::repositories::accounts::get_accounts;
use crate::server::postgres::repositories::budgets::{get_categories, get_sections, search_budgets};
use crate::server::postgres::repositories::split_transactions::{
    search_split_transactions, SearchSplitTransactionsOptions,
};
use crate::server::postgres::repositories::transactions::{search_transactions, SearchTransactionsOptions};
use crate::server::postgres::repositories::transfers::{get_transfer_pairs, GetTransferPairsOptions};

/// The tables the budget calculations read, directly or (sharing members) by
/// deciding whose rows a user sees.
pub const INPUT_TABLES: [&str; 8] =
    [TRANSACTIONS, SPLIT_TRANSACTIONS, ACCOUNTS, BUDGETS, SECTIONS, CATEGORIES, TRANSACTION_PAIRS, SHARING_MEMBERS];

/// Bumped after every write to one of [`INPUT_TABLES`].
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// How many users' inputs are kept at once; the oldest entry goes first.
const MAX_ENTRIES: usize = 32;

/// How long an entry is trusted even when no write was seen.
const MAX_AGE: Duration = Duration::from_secs(15 * 60);

pub fn is_input_table(table: &str) -> bool {
    INPUT_TABLES.contains(&table)
}

/// Mark the cached inputs stale.
pub fn note_input_write() {
    GENERATION.fetch_add(1, Ordering::SeqCst);
}

/// Mark the cached inputs stale if `table` is one they're read from.
pub fn note_write(table: &str) {
    if is_input_table(table) {
        note_input_write();
    }
}

struct Entry {
    generation: u64,
    loaded_at: Instant,
    inputs: Arc<BudgetInputs>,
}

fn cache() -> &'static Mutex<HashMap<String, Entry>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Entry>>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// The cached entry for `user_id`, if it's still current.
fn cached(user_id: &str, generation: u64) -> Option<Arc<BudgetInputs>> {
    let cache = cache().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    cache
        .get(user_id)
        .filter(|entry| entry.generation == generation && entry.loaded_at.elapsed() < MAX_AGE)
        .map(|entry| entry.inputs.clone())
}

fn store(user_id: &str, generation: u64, inputs: Arc<BudgetInputs>) {
    let mut cache = cache().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if !cache.contains_key(user_id) && cache.len() >= MAX_ENTRIES {
        let oldest = cache.iter().min_by_key(|(_, entry)| entry.loaded_at).map(|(id, _)| id.clone());
        if let Some(oldest) = oldest {
            cache.remove(&oldest);
        }
    }
    cache.insert(user_id.to_string(), Entry { generation, loaded_at: Instant::now(), inputs });
}

/// The inputs the client's budget calculations would see for `user`: their
/// own and their sharing group's rows, as the client's caches hold them.
pub async fn budget_inputs(user: &MaskedUser) -> anyhow::Result<Arc<BudgetInputs>> {
    // Read before loading: a write landing mid-load leaves the entry under
    // the older generation, so the next call loads again.
    let generation = GENERATION.load(Ordering::SeqCst);
    if let Some(inputs) = cached(&user.user_id, generation) {
        return Ok(inputs);
    }
    let rows = load_rows(user).await?;
    logger::info(
        "Budget inputs loaded",
        Some(&crate::ctx! { "userId": user.user_id, "transactions": rows.transactions.len() }),
    );
    let inputs = Arc::new(BudgetInputs::new(&rows));
    store(&user.user_id, generation, inputs.clone());
    Ok(inputs)
}

async fn load_rows(user: &MaskedUser) -> anyhow::Result<InputRows> {
    let transactions = async {
        let batches: Vec<Vec<serde_json::Value>> =
            search_transactions(user, &SearchTransactionsOptions::default()).transactions.try_collect().await?;
        anyhow::Ok(batches.into_iter().flatten().collect::<Vec<_>>())
    };
    let split_options = SearchSplitTransactionsOptions::default();
    let (transactions, split_transactions, accounts, budgets, sections, categories, transfers) = futures::join!(
        transactions,
        search_split_transactions(user, &split_options),
        get_accounts(user),
        search_budgets(user, None),
        get_sections(user, None),
        get_categories(user, None),
        get_transfer_pairs(user, GetTransferPairsOptions::default()),
    );
    Ok(InputRows {
        transactions: transactions?,
        split_transactions: split_transactions?,
        accounts: accounts?,
        budgets: budgets?,
        sections: sections?,
        categories: categories?,
        transfers: transfers?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_writes_to_input_tables_mark_the_inputs_stale() {
        let before = GENERATION.load(Ordering::SeqCst);
        note_write("api_keys");
        assert_eq!(GENERATION.load(Ordering::SeqCst), before);
        note_write(TRANSACTIONS);
        assert!(GENERATION.load(Ordering::SeqCst) > before);
    }

    #[test]
    fn a_stale_entry_is_not_served() {
        let inputs = Arc::new(BudgetInputs::new(&InputRows::default()));
        store("cache-test-user", 7, inputs);
        assert!(cached("cache-test-user", 7).is_some());
        assert!(cached("cache-test-user", 8).is_none());
    }

    #[test]
    fn the_cache_keeps_at_most_its_limit() {
        for i in 0..MAX_ENTRIES + 5 {
            store(&format!("cache-limit-user-{i}"), 0, Arc::new(BudgetInputs::new(&InputRows::default())));
        }
        assert!(cache().lock().unwrap().len() <= MAX_ENTRIES);
    }
}
