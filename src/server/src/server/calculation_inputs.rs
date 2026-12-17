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
//!
//! Each entry also keeps what the calculations make of its inputs for the
//! current month ([`CachedInputs::budget_data`]), so the month-by-month
//! rollover runs once per write, not on every call.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use futures::TryStreamExt;

use crate::calculation::budgets::{budget_data, BudgetData};
use crate::calculation::inputs::{BudgetInputs, InputRows};
use crate::common::date::get_date_string;
use crate::js::JsDate;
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

/// A user's inputs, and what the calculations made of them, by month.
pub struct CachedInputs {
    pub inputs: BudgetInputs,
    data: Mutex<Option<(String, Arc<BudgetData>)>>,
}

impl CachedInputs {
    pub fn new(inputs: BudgetInputs) -> CachedInputs {
        CachedInputs { inputs, data: Mutex::new(None) }
    }

    /// `budget_data(inputs, now)`, worked out once for `now`'s day (the only
    /// part of `now` it depends on: the month, and the date of a split whose
    /// transaction is gone). Callers for the same day wait for the first
    /// rather than each working it out.
    pub fn budget_data(&self, now: JsDate) -> Arc<BudgetData> {
        let day = get_date_string(now);
        let mut data = self.data.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((for_day, data)) = data.as_ref() {
            if *for_day == day {
                return data.clone();
            }
        }
        let computed = Arc::new(budget_data(&self.inputs, now));
        *data = Some((day, computed.clone()));
        computed
    }
}

struct Entry {
    generation: u64,
    loaded_at: Instant,
    inputs: Arc<CachedInputs>,
}

/// Users' inputs by user id, each with the generation it was loaded under.
#[derive(Default)]
struct Cache {
    entries: Mutex<HashMap<String, Entry>>,
}

impl Cache {
    fn entries(&self) -> std::sync::MutexGuard<'_, HashMap<String, Entry>> {
        self.entries.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The entry for `user_id`, if it's still current.
    fn get(&self, user_id: &str, generation: u64) -> Option<Arc<CachedInputs>> {
        self.entries()
            .get(user_id)
            .filter(|entry| entry.generation == generation && entry.loaded_at.elapsed() < MAX_AGE)
            .map(|entry| entry.inputs.clone())
    }

    /// Keeps `inputs`, loaded under `generation`, unless a load under a later
    /// generation is already kept: a slow load must not replace a newer one.
    fn store(&self, user_id: &str, generation: u64, inputs: Arc<CachedInputs>) {
        let mut entries = self.entries();
        if entries.get(user_id).is_some_and(|entry| entry.generation > generation) {
            return;
        }
        if !entries.contains_key(user_id) && entries.len() >= MAX_ENTRIES {
            let oldest = entries.iter().min_by_key(|(_, entry)| entry.loaded_at).map(|(id, _)| id.clone());
            if let Some(oldest) = oldest {
                entries.remove(&oldest);
            }
        }
        entries.insert(user_id.to_string(), Entry { generation, loaded_at: Instant::now(), inputs });
    }
}

fn cache() -> &'static Cache {
    static CACHE: OnceLock<Cache> = OnceLock::new();
    CACHE.get_or_init(Cache::default)
}

/// The inputs the client's budget calculations would see for `user`: their
/// own and their sharing group's rows, as the client's caches hold them.
pub async fn budget_inputs(user: &MaskedUser) -> anyhow::Result<Arc<CachedInputs>> {
    // Read before loading: a write landing mid-load leaves the entry under
    // the older generation, so the next call loads again.
    let generation = GENERATION.load(Ordering::SeqCst);
    if let Some(inputs) = cache().get(&user.user_id, generation) {
        return Ok(inputs);
    }
    let rows = load_rows(user).await?;
    logger::info(
        "Budget inputs loaded",
        Some(&crate::ctx! { "userId": user.user_id, "transactions": rows.transactions.len() }),
    );
    let inputs = Arc::new(CachedInputs::new(BudgetInputs::new(&rows)));
    // A write during the load made these stale already: answer with them,
    // as the call began before the write, but keep no entry for them.
    if GENERATION.load(Ordering::SeqCst) == generation {
        cache().store(&user.user_id, generation, inputs.clone());
    }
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

    fn inputs() -> Arc<CachedInputs> {
        Arc::new(CachedInputs::new(BudgetInputs::new(&InputRows::default())))
    }

    #[test]
    fn the_calculations_run_once_a_day_per_entry() {
        let cached = inputs();
        let morning = JsDate::from_local_ymd(2026, 2, 10);
        let first = cached.budget_data(morning);
        let evening = JsDate::from_ms(morning.get_time() + 20.0 * 3_600_000.0);
        assert!(Arc::ptr_eq(&first, &cached.budget_data(evening)));
        let next_day = cached.budget_data(JsDate::from_local_ymd(2026, 2, 11));
        assert!(!Arc::ptr_eq(&first, &next_day));
        assert!(Arc::ptr_eq(&next_day, &cached.budget_data(JsDate::from_local_ymd(2026, 2, 11))));
    }

    #[test]
    fn the_tables_that_mark_the_inputs_stale_are_pinned() {
        // This only notices a table taken off the list. It is what `load_rows`
        // reads, and the sharing that decides whose rows: a table it starts
        // reading must be added both here and to INPUT_TABLES.
        assert_eq!(
            INPUT_TABLES,
            [
                "transactions",
                "split_transactions",
                "accounts",
                "budgets",
                "sections",
                "categories",
                "transaction_pairs",
                "sharing_members",
            ]
        );
        for table in ["api_keys", "snapshots", "holdings", "recurrings", "users"] {
            assert!(!is_input_table(table), "{table}");
        }
    }

    #[test]
    fn a_stale_entry_is_not_served() {
        let cache = Cache::default();
        cache.store("someone", 7, inputs());
        assert!(cache.get("someone", 7).is_some());
        assert!(cache.get("someone", 8).is_none());
        assert!(cache.get("someone else", 7).is_none());
    }

    #[test]
    fn a_slow_load_does_not_replace_a_newer_one() {
        let cache = Cache::default();
        cache.store("someone", 8, inputs());
        cache.store("someone", 7, inputs());
        assert!(cache.get("someone", 8).is_some());
    }

    #[test]
    fn the_cache_keeps_at_most_its_limit() {
        let cache = Cache::default();
        for i in 0..MAX_ENTRIES + 5 {
            cache.store(&format!("user-{i}"), 0, inputs());
        }
        assert_eq!(cache.entries().len(), MAX_ENTRIES);
        assert!(cache.get(&format!("user-{}", MAX_ENTRIES + 4), 0).is_some());
    }
}
