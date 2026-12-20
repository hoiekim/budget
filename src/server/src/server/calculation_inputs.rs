//! The calculations' inputs, cached per user so a tool call doesn't read the
//! user's whole history from the database each time. There are two kinds:
//! the budget calculations' ([`budget_inputs`]) and the account, holding and
//! investment-performance calculations' ([`portfolio_inputs`]).
//!
//! The caches are kept honest by the database layer itself: every statement
//! that writes to one of a kind's tables ([`INPUT_TABLES`],
//! [`PORTFOLIO_TABLES`]) bumps that kind's generation once it has taken
//! effect (at once outside a transaction, on commit inside one), and an entry
//! loaded under an older generation is loaded again. Hooking the write path
//! rather than each route means every writer is covered: the API's routes,
//! the MCP tools, bank syncs, transfer detection and sharing changes. A
//! generation is global, so a write by anyone reloads everyone's entry of
//! that kind; that is coarse, but cheap to get right, and reads between
//! writes (the common case for an assistant asking several questions) hit
//! the cache. [`MAX_AGE`] is a backstop in case a write slips past the hook.
//!
//! Each entry also keeps what the calculations make of its inputs for the
//! current day, so the month-by-month work runs once per write, not on every
//! call.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use futures::TryStreamExt;

use indexmap::IndexMap;

use crate::calculation::accounts::{balance_data, BalanceData};
use crate::calculation::budgets::{budget_data, BudgetData};
use crate::calculation::holdings::{holdings_value_data, with_derived_holding_snapshots, HoldingsValueData};
use crate::calculation::inputs::{BudgetInputs, InputRows};
use crate::calculation::portfolio::{HoldingSnapshot, PortfolioInputs, PortfolioRows, SecuritySnapshot};
use crate::common::constants::{
    ACCOUNTS, BUDGETS, CATEGORIES, HOLDINGS, INVESTMENT_TRANSACTIONS, SECTIONS, SECURITIES, SHARING_MEMBERS, SNAPSHOTS,
    SPLIT_TRANSACTIONS, TRANSACTIONS, TRANSACTION_PAIRS,
};
use crate::common::date::get_date_string;
use crate::js::JsDate;
use crate::server::logger;
use crate::server::database::models::MaskedUser;
use crate::server::database::repositories::accounts::get_accounts;
use crate::server::database::repositories::budgets::{get_categories, get_sections, search_budgets};
use crate::server::database::repositories::securities::get_securities_for_user;
use crate::server::database::repositories::snapshots::{search_snapshots_apart, SearchSnapshotsOptions, SnapshotBatches};
use crate::server::database::repositories::split_transactions::{
    search_split_transactions, SearchSplitTransactionsOptions,
};
use crate::server::database::repositories::transactions::{search_transactions, SearchTransactionsOptions};
use crate::server::database::repositories::transfers::{get_transfer_pairs, GetTransferPairsOptions};

/// The tables the budget calculations read, directly or (sharing members) by
/// deciding whose rows a user sees.
pub const INPUT_TABLES: [&str; 8] =
    [TRANSACTIONS, SPLIT_TRANSACTIONS, ACCOUNTS, BUDGETS, SECTIONS, CATEGORIES, TRANSACTION_PAIRS, SHARING_MEMBERS];

/// The tables the account, holding and performance calculations read:
/// snapshots of every kind, and the securities of the user's holdings.
pub const PORTFOLIO_TABLES: [&str; 7] =
    [TRANSACTIONS, INVESTMENT_TRANSACTIONS, ACCOUNTS, SNAPSHOTS, SECURITIES, HOLDINGS, SHARING_MEMBERS];

/// Bumped after every write to one of [`INPUT_TABLES`].
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// Bumped after every write to one of [`PORTFOLIO_TABLES`].
static PORTFOLIO_GENERATION: AtomicU64 = AtomicU64::new(0);

/// How many users' inputs of each kind are kept at once; the oldest entry goes first.
const MAX_ENTRIES: usize = 32;

/// How long an entry is trusted even when no write was seen.
const MAX_AGE: Duration = Duration::from_secs(15 * 60);

/// Whether a write to `table` makes some cached inputs stale.
pub fn is_input_table(table: &str) -> bool {
    INPUT_TABLES.contains(&table) || PORTFOLIO_TABLES.contains(&table)
}

/// Mark stale the cached inputs read from `table`, if any are.
pub fn note_write(table: &str) {
    let (budget, portfolio) = stale_after_write(table);
    if budget {
        GENERATION.fetch_add(1, Ordering::SeqCst);
    }
    if portfolio {
        PORTFOLIO_GENERATION.fetch_add(1, Ordering::SeqCst);
    }
}

/// Which cached inputs a write to `table` makes stale: (budget, portfolio).
fn stale_after_write(table: &str) -> (bool, bool) {
    (INPUT_TABLES.contains(&table), PORTFOLIO_TABLES.contains(&table))
}

/// What the calculations make of an entry's inputs, worked out once for a
/// day: callers for the same day wait for the first rather than each working
/// it out.
struct ByDay<T>(Mutex<Option<(String, Arc<T>)>>);

impl<T> ByDay<T> {
    fn new() -> ByDay<T> {
        ByDay(Mutex::new(None))
    }

    fn get(&self, now: JsDate, make: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<Arc<T>> {
        let day = get_date_string(now);
        let mut kept = self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((for_day, value)) = kept.as_ref() {
            if *for_day == day {
                return Ok(value.clone());
            }
        }
        let value = Arc::new(make()?);
        *kept = Some((day, value.clone()));
        Ok(value)
    }
}

/// A user's budget inputs, and what the calculations made of them, by day.
pub struct CachedInputs {
    pub inputs: BudgetInputs,
    data: ByDay<BudgetData>,
}

impl CachedInputs {
    pub fn new(inputs: BudgetInputs) -> CachedInputs {
        CachedInputs { inputs, data: ByDay::new() }
    }

    /// `budget_data(inputs, now)`, worked out once for `now`'s day (the only
    /// part of `now` it depends on: the month, and the date of a split whose
    /// transaction is gone).
    pub fn budget_data(&self, now: JsDate) -> Arc<BudgetData> {
        let data = self.data.get(now, || Ok(budget_data(&self.inputs, now)));
        data.unwrap_or_else(|_| unreachable!("budget_data does not fail"))
    }
}

/// What the app's account and holding calculations make of a user's
/// portfolio inputs on a day, as its calculations hold them.
pub struct PortfolioFigures {
    /// The stored holding snapshots and the positions derived from
    /// transactions (`withDerivedHoldingSnapshots`).
    pub holding_snapshots: IndexMap<String, HoldingSnapshot>,
    /// `getBalanceData`.
    pub balances: BalanceData,
    /// `getHoldingsValueData`.
    pub holdings: HoldingsValueData,
}

/// A user's portfolio inputs, and what the calculations made of them, by day.
pub struct CachedPortfolio {
    pub inputs: PortfolioInputs,
    figures: ByDay<PortfolioFigures>,
}

impl CachedPortfolio {
    pub fn new(inputs: PortfolioInputs) -> CachedPortfolio {
        CachedPortfolio { inputs, figures: ByDay::new() }
    }

    /// The figures for `now`'s day (the derived positions run through its
    /// month, and the live balance is dated on it).
    pub fn figures(&self, now: JsDate) -> anyhow::Result<Arc<PortfolioFigures>> {
        self.figures.get(now, || {
            let holding_snapshots = with_derived_holding_snapshots(&self.inputs, now)?;
            let balances = balance_data(&self.inputs, holding_snapshots.values(), now);
            let holdings = holdings_value_data(&self.inputs, &holding_snapshots);
            Ok(PortfolioFigures { holding_snapshots, balances, holdings })
        })
    }
}

struct Entry<T> {
    generation: u64,
    loaded_at: Instant,
    inputs: Arc<T>,
}

/// Users' inputs of one kind by user id, each with the generation it was loaded under.
struct Cache<T> {
    entries: Mutex<HashMap<String, Entry<T>>>,
}

impl<T> Default for Cache<T> {
    fn default() -> Cache<T> {
        Cache { entries: Mutex::new(HashMap::new()) }
    }
}

impl<T> Cache<T> {
    fn entries(&self) -> std::sync::MutexGuard<'_, HashMap<String, Entry<T>>> {
        self.entries.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The entry for `user_id`, if it's still current.
    fn get(&self, user_id: &str, generation: u64) -> Option<Arc<T>> {
        self.entries()
            .get(user_id)
            .filter(|entry| entry.generation == generation && entry.loaded_at.elapsed() < MAX_AGE)
            .map(|entry| entry.inputs.clone())
    }

    /// Keeps `inputs`, loaded under `generation`, unless a load under a later
    /// generation is already kept: a slow load must not replace a newer one.
    fn store(&self, user_id: &str, generation: u64, loaded_at: Instant, inputs: Arc<T>) {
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
        entries.insert(user_id.to_string(), Entry { generation, loaded_at, inputs });
    }

    /// The entry for `user_id`, loaded with `load` when there is no current
    /// one. The generation is read before loading: a write landing mid-load
    /// leaves the entry under the older generation, so the next call loads
    /// again. `load` gives the inputs and when the oldest of them was read,
    /// which the entry's age counts from.
    async fn get_or_load<F>(&self, user_id: &str, generation: &AtomicU64, load: F) -> anyhow::Result<Arc<T>>
    where
        F: std::future::Future<Output = anyhow::Result<(T, Instant)>>,
    {
        let loaded_under = generation.load(Ordering::SeqCst);
        if let Some(inputs) = self.get(user_id, loaded_under) {
            return Ok(inputs);
        }
        let (inputs, loaded_at) = load.await?;
        let inputs = Arc::new(inputs);
        // A write during the load made these stale already: answer with them,
        // as the call began before the write, but keep no entry for them.
        if generation.load(Ordering::SeqCst) == loaded_under {
            self.store(user_id, loaded_under, loaded_at, inputs.clone());
        }
        Ok(inputs)
    }
}

fn budget_cache() -> &'static Cache<CachedInputs> {
    static CACHE: OnceLock<Cache<CachedInputs>> = OnceLock::new();
    CACHE.get_or_init(Cache::default)
}

fn portfolio_cache() -> &'static Cache<CachedPortfolio> {
    static CACHE: OnceLock<Cache<CachedPortfolio>> = OnceLock::new();
    CACHE.get_or_init(Cache::default)
}

/// The inputs the client's budget calculations would see for `user`: their
/// own and their sharing group's rows, as the client's caches hold them.
pub async fn budget_inputs(user: &MaskedUser) -> anyhow::Result<Arc<CachedInputs>> {
    budget_cache()
        .get_or_load(&user.user_id, &GENERATION, async {
            let loaded_at = Instant::now();
            let rows = load_rows(user).await?;
            logger::info(
                "Budget inputs loaded",
                Some(&crate::ctx! { "userId": user.user_id, "transactions": rows.transactions.len() }),
            );
            Ok((CachedInputs::new(BudgetInputs::new(&rows)), loaded_at))
        })
        .await
}

/// The inputs the client's account, holding and performance calculations
/// would see for `user`: their own and their sharing group's rows, and the
/// security snapshots everyone shares.
pub async fn portfolio_inputs(user: &MaskedUser) -> anyhow::Result<Arc<CachedPortfolio>> {
    portfolio_cache()
        .get_or_load(&user.user_id, &PORTFOLIO_GENERATION, async {
            let started = Instant::now();
            let (rows, security_snapshots) = futures::join!(load_portfolio_rows(user), shared_security_snapshots());
            let (rows, (security_snapshots, snapshots_loaded_at)) = (rows?, security_snapshots?);
            logger::info(
                "Portfolio inputs loaded",
                Some(&crate::ctx! {
                    "userId": user.user_id,
                    "investmentTransactions": rows.investment_transactions.len(),
                    "snapshots": rows.snapshots.len(),
                }),
            );
            let inputs = PortfolioInputs::from_rows(&rows).with_security_snapshots(security_snapshots);
            // As old as its oldest part: the shared snapshots may have been read before.
            Ok((CachedPortfolio::new(inputs), started.min(snapshots_loaded_at)))
        })
        .await
}

type SecuritySnapshots = Arc<IndexMap<String, SecuritySnapshot>>;

/// The security snapshots, which belong to no user: read once for every
/// user's entry, and again after a write to their table, as an entry is.
/// With them, when they were read.
async fn shared_security_snapshots() -> anyhow::Result<(SecuritySnapshots, Instant)> {
    static SHARED: Mutex<Option<(u64, Instant, SecuritySnapshots)>> = Mutex::new(None);
    let loaded_under = PORTFOLIO_GENERATION.load(Ordering::SeqCst);
    let kept = SHARED.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).as_ref().and_then(|(generation, loaded_at, snapshots)| {
        (*generation == loaded_under && loaded_at.elapsed() < MAX_AGE).then(|| (snapshots.clone(), *loaded_at))
    });
    if let Some(kept) = kept {
        return Ok(kept);
    }
    let started = Instant::now();
    let (_, securities) = search_snapshots_apart(None, SearchSnapshotsOptions::default());
    let rows = match securities {
        Some(batches) => collect_rows(batches).await?,
        None => Vec::new(),
    };
    let snapshots = Arc::new(PortfolioInputs::read_security_snapshots(&rows));
    if PORTFOLIO_GENERATION.load(Ordering::SeqCst) == loaded_under {
        keep_shared(&mut SHARED.lock().unwrap_or_else(|poisoned| poisoned.into_inner()), loaded_under, started, &snapshots);
    }
    Ok((snapshots, started))
}

/// Keeps `snapshots`, loaded under `generation`, as the shared copy, unless
/// one loaded under a later generation is already kept: a slow load must
/// not replace a newer one, as in [`Cache::store`].
fn keep_shared(
    slot: &mut Option<(u64, Instant, SecuritySnapshots)>,
    generation: u64,
    loaded_at: Instant,
    snapshots: &SecuritySnapshots,
) {
    if slot.as_ref().is_some_and(|(kept, _, _)| *kept > generation) {
        return;
    }
    *slot = Some((generation, loaded_at, snapshots.clone()));
}

async fn collect_rows(batches: SnapshotBatches) -> anyhow::Result<Vec<serde_json::Value>> {
    let batches: Vec<Vec<serde_json::Value>> = batches.try_collect().await?;
    Ok(batches.into_iter().flatten().collect())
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

/// The user's rows; the security snapshots come from [`shared_security_snapshots`].
async fn load_portfolio_rows(user: &MaskedUser) -> anyhow::Result<PortfolioRows> {
    let streams = search_transactions(user, &SearchTransactionsOptions::default());
    let (snapshots, _) = search_snapshots_apart(Some(user), SearchSnapshotsOptions::default());
    let (transactions, investment_transactions, snapshots, accounts, securities) = futures::join!(
        collect_rows(streams.transactions),
        collect_rows(streams.investment_transactions),
        collect_rows(snapshots),
        get_accounts(user),
        get_securities_for_user(user),
    );
    Ok(PortfolioRows {
        accounts: accounts?,
        transactions: transactions?,
        investment_transactions: investment_transactions?,
        snapshots: snapshots?,
        securities: securities?,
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
        // This only notices a table taken off a list. Each list is what its
        // loader reads, and the sharing that decides whose rows: a table a
        // loader starts reading must be added both here and to its list.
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
        assert_eq!(
            PORTFOLIO_TABLES,
            ["transactions", "investment_transactions", "accounts", "snapshots", "securities", "holdings", "sharing_members"]
        );
        for table in ["api_keys", "recurrings", "users", "cpi_snapshots", "charts"] {
            assert!(!is_input_table(table), "{table}");
        }
    }

    #[test]
    fn a_write_makes_only_the_inputs_read_from_its_table_stale() {
        assert_eq!(stale_after_write("snapshots"), (false, true));
        assert_eq!(stale_after_write("budgets"), (true, false));
        assert_eq!(stale_after_write("transactions"), (true, true));
        assert_eq!(stale_after_write("api_keys"), (false, false));
        // And note_write bumps the generations it names; other tests write
        // too, so a bump is checked as at least one.
        let portfolio = PORTFOLIO_GENERATION.load(Ordering::SeqCst);
        note_write("snapshots");
        assert!(PORTFOLIO_GENERATION.load(Ordering::SeqCst) > portfolio);
        let budget = GENERATION.load(Ordering::SeqCst);
        note_write("budgets");
        assert!(GENERATION.load(Ordering::SeqCst) > budget);
    }

    #[test]
    fn the_portfolio_figures_are_worked_out_once_a_day() {
        let cached = CachedPortfolio::new(PortfolioInputs::default());
        let morning = JsDate::from_local_ymd(2026, 2, 10);
        let first = cached.figures(morning).unwrap();
        assert!(Arc::ptr_eq(&first, &cached.figures(JsDate::from_ms(morning.get_time() + 3_600_000.0)).unwrap()));
        assert!(!Arc::ptr_eq(&first, &cached.figures(JsDate::from_local_ymd(2026, 2, 11)).unwrap()));
    }

    #[test]
    fn a_stale_entry_is_not_served() {
        let cache = Cache::default();
        cache.store("someone", 7, Instant::now(), inputs());
        assert!(cache.get("someone", 7).is_some());
        assert!(cache.get("someone", 8).is_none());
        assert!(cache.get("someone else", 7).is_none());
    }

    #[test]
    fn an_entry_ages_from_when_its_oldest_inputs_were_read() {
        let cache = Cache::default();
        // Built just now from shared snapshots read a full MAX_AGE ago: already too old.
        // (Where the clock can't go back that far, there is nothing to test.)
        let Some(read_at) = Instant::now().checked_sub(MAX_AGE) else { return };
        cache.store("someone", 7, read_at, inputs());
        assert!(cache.get("someone", 7).is_none());
    }

    #[test]
    fn a_slow_load_does_not_replace_newer_shared_snapshots() {
        let mut slot = None;
        let (older, newer) = (SecuritySnapshots::default(), SecuritySnapshots::default());
        keep_shared(&mut slot, 8, Instant::now(), &newer);
        keep_shared(&mut slot, 7, Instant::now(), &older);
        assert!(slot.as_ref().is_some_and(|(generation, _, kept)| *generation == 8 && Arc::ptr_eq(kept, &newer)));
        keep_shared(&mut slot, 9, Instant::now(), &older);
        assert!(slot.as_ref().is_some_and(|(generation, _, kept)| *generation == 9 && Arc::ptr_eq(kept, &older)));
    }

    #[test]
    fn a_slow_load_does_not_replace_a_newer_one() {
        let cache = Cache::default();
        cache.store("someone", 8, Instant::now(), inputs());
        cache.store("someone", 7, Instant::now(), inputs());
        assert!(cache.get("someone", 8).is_some());
    }

    #[test]
    fn the_cache_keeps_at_most_its_limit() {
        let cache = Cache::default();
        for i in 0..MAX_ENTRIES + 5 {
            cache.store(&format!("user-{i}"), 0, Instant::now(), inputs());
        }
        assert_eq!(cache.entries().len(), MAX_ENTRIES);
        assert!(cache.get(&format!("user-{}", MAX_ENTRIES + 4), 0).is_some());
    }
}
