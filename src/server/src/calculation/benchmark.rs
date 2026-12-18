//! The investment performance figures (`src/client/lib/hooks/calculation/benchmark.ts`
//! and `performance.ts`): money- and time-weighted returns over a window,
//! the same money put in VOO instead, and the holdings that disagree with
//! their transactions.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::LazyLock;

use indexmap::{IndexMap, IndexSet};

use super::portfolio::{HoldingSnapshot, InvestmentTransaction, PortfolioInputs, SecuritySnapshot};
use crate::common::constants::BENCHMARK_TICKER;
use crate::common::date::get_date_string;
use crate::js::{math_pow, to_number, JsDate};

/// A day's net money into (positive) or out of the account's securities.
#[derive(Clone, Debug, PartialEq)]
pub struct CashFlow {
    pub date: String,
    pub amount: f64,
}

/// `computeMWR`, `computeTWR` and `computeBenchmarkTWR`'s results: `None` figures when there is no answer.
#[derive(Clone, Debug, PartialEq)]
pub struct Rate {
    pub ok: bool,
    pub annualized: Option<f64>,
    pub cumulative: Option<f64>,
}

impl Rate {
    fn none() -> Rate {
        Rate { ok: false, annualized: None, cumulative: None }
    }
}

fn is_cash_shape(holding: &HoldingSnapshot) -> bool {
    holding.institution_price == Some(1.0) && matches!(holding.cost_basis, None | Some(0.0))
}

fn cash_securities(holdings: &[&HoldingSnapshot], account_id: &str) -> IndexSet<String> {
    holdings.iter().filter(|h| h.account_id == account_id && is_cash_shape(h)).map(|h| h.security_id.clone()).collect()
}

/// A trade that moves shares of a security other than cash, in the account.
fn is_asset_trade<'a>(t: &'a InvestmentTransaction, account_id: &str, cash: &IndexSet<String>) -> Option<&'a str> {
    if t.account_id.as_deref() != Some(account_id) {
        return None;
    }
    let security_id = t.security_id.as_deref()?;
    if cash.contains(security_id) || matches!(t.quantity, None | Some(0.0)) || !t.is_trade() {
        return None;
    }
    Some(security_id)
}

/// `(a, b) => (a.date < b.date ? -1 : 1)` for days known to differ.
fn sort_by_date(flows: &mut [CashFlow]) {
    flows.sort_by(|a, b| a.date.cmp(&b.date));
}

/// `extractCashFlows` for one account: each day's net trades.
fn cash_flows(transactions: &[&InvestmentTransaction], holdings: &[&HoldingSnapshot], account_id: &str) -> Vec<CashFlow> {
    let cash = cash_securities(holdings, account_id);
    let mut by_security: IndexMap<&str, IndexMap<String, f64>> = IndexMap::new();
    for t in transactions {
        let Some(security_id) = is_asset_trade(t, account_id, &cash) else { continue };
        let amount = t.amount.unwrap_or(0.0);
        let signed = if t.is("buy") { amount } else { -amount.abs() };
        let by_date = by_security.entry(security_id).or_default();
        let day = t.day();
        let total = by_date.get(&day).copied().unwrap_or(0.0) + signed;
        by_date.insert(day, total);
    }
    let mut by_date: IndexMap<String, f64> = IndexMap::new();
    for flows in by_security.values() {
        let mut flows: Vec<CashFlow> = flows.iter().map(|(date, amount)| CashFlow { date: date.clone(), amount: *amount }).collect();
        sort_by_date(&mut flows);
        for flow in flows {
            let total = by_date.get(&flow.date).copied().unwrap_or(0.0) + flow.amount;
            by_date.insert(flow.date, total);
        }
    }
    let mut flows: Vec<CashFlow> = by_date.into_iter().map(|(date, amount)| CashFlow { date, amount }).collect();
    sort_by_date(&mut flows);
    flows
}

/// `yearsBetween`: days read as UTC midnight.
fn years_between(start: &str, end: &str) -> f64 {
    let (start, end) = (JsDate::parse(start).get_time(), JsDate::parse(end).get_time());
    let years = (end - start) / (1000.0 * 60.0 * 60.0 * 24.0 * 365.0);
    if years.is_nan() { f64::NAN } else { years.max(0.001) }
}

/// `computeMWR`: the yearly rate that makes the window's money in and out worth its end value.
pub fn money_weighted(flows: &[CashFlow], start_value: f64, end_value: f64, window_start: &str, window_end: &str) -> Rate {
    if start_value == 0.0 && end_value == 0.0 && flows.is_empty() {
        return Rate::none();
    }
    let years = years_between(window_start, window_end);
    let times: Vec<f64> = flows.iter().map(|flow| years_between(window_start, &flow.date)).collect();
    let npv = |rate: f64| {
        let mut total = -start_value;
        for (flow, time) in flows.iter().zip(&times) {
            total += -flow.amount / math_pow(1.0 + rate, *time);
        }
        total + end_value / math_pow(1.0 + rate, years)
    };
    let (mut low, mut high) = (-0.99, 10.0);
    if npv(low) * npv(high) >= 0.0 {
        return Rate::none();
    }
    for _ in 0..200 {
        let middle = (low + high) / 2.0;
        if npv(middle) * npv(low) <= 0.0 {
            high = middle;
        } else {
            low = middle;
        }
    }
    let annualized = (low + high) / 2.0;
    Rate { ok: true, annualized: Some(annualized), cumulative: Some(math_pow(1.0 + annualized, years) - 1.0) }
}

/// `computeTWR`: the growth of each stretch between money moving, chained.
pub fn time_weighted(flows: &[CashFlow], value_at: &mut dyn FnMut(&str) -> f64, window_start: &str, window_end: &str) -> Rate {
    let mut by_date: IndexMap<&str, f64> = IndexMap::new();
    for flow in flows {
        if flow.date.as_str() <= window_start || flow.date.as_str() > window_end {
            continue;
        }
        *by_date.entry(flow.date.as_str()).or_insert(0.0) += flow.amount;
    }
    let mut interior: Vec<&str> = by_date.keys().copied().filter(|date| *date < window_end).collect();
    interior.sort();
    let mut boundaries = vec![window_start];
    boundaries.extend(interior);
    boundaries.push(window_end);

    let mut product = 1.0;
    let mut counted = 0;
    for pair in boundaries.windows(2) {
        let base = value_at(pair[0]);
        if base <= 0.0 {
            continue;
        }
        let flow = by_date.get(pair[1]).copied().unwrap_or(0.0);
        let before_flow = value_at(pair[1]) - flow;
        if before_flow <= 0.0 {
            continue;
        }
        product *= before_flow / base;
        counted += 1;
    }
    if counted == 0 {
        return Rate::none();
    }
    let cumulative = product - 1.0;
    let years = years_between(window_start, window_end);
    Rate { ok: true, cumulative: Some(cumulative), annualized: Some(math_pow(1.0 + cumulative, 1.0 / years) - 1.0) }
}

/// `computeBenchmarkTWR`: `(cumulative, annualized)`.
fn benchmark_rate(price_start: f64, price_end: f64, window_start: &str, window_end: &str) -> (f64, f64) {
    let years = years_between(window_start, window_end);
    let cumulative = price_end / price_start - 1.0;
    (cumulative, math_pow(1.0 + cumulative, 1.0 / years) - 1.0)
}

/// `computeBenchmarkEndValue`: the start value and every flow put in the benchmark instead.
fn benchmark_end_value(start_value: f64, flows: &[CashFlow], price_at: &dyn Fn(&str) -> Option<f64>, window_start: &str, window_end: &str) -> Option<f64> {
    let price_start = price_at(window_start).filter(|price| *price > 0.0)?;
    let price_end = price_at(window_end).filter(|price| *price > 0.0)?;
    let mut value = start_value * (price_end / price_start);
    for flow in flows {
        let price = price_at(&flow.date).filter(|price| *price > 0.0)?;
        value += flow.amount * (price_end / price);
    }
    Some(value)
}

/// `txnDerivedQtyBySecurity`: shares held on `date`, from the last snapshot
/// on or before the window's start and the trades since.
fn quantities_from_trades(
    date: &str,
    window_start: &str,
    account_id: &str,
    holdings: &[&HoldingSnapshot],
    transactions: &[&InvestmentTransaction],
    cash: &IndexSet<String>,
) -> IndexMap<String, f64> {
    let mut quantities: IndexMap<String, f64> = IndexMap::new();
    let mut anchors: HashMap<&str, String> = HashMap::new();
    for snapshot in holdings.iter().filter(|h| h.account_id == account_id) {
        let day = super::portfolio::first_ten(&snapshot.date);
        if day.as_str() > window_start {
            continue;
        }
        if anchors.get(snapshot.security_id.as_str()).is_none_or(|current| current.is_empty() || day > *current) {
            anchors.insert(&snapshot.security_id, day);
            quantities.insert(snapshot.security_id.clone(), snapshot.quantity.unwrap_or(0.0));
        }
    }
    let signed = |t: &InvestmentTransaction| {
        let quantity = t.quantity.unwrap_or(0.0).abs();
        if t.share_movement_direction()
            == Some(crate::common::investment_transaction_shape::ShareMovementDirection::Buy)
        {
            quantity
        } else {
            -quantity
        }
    };
    for t in transactions {
        let Some(security_id) = is_asset_trade(t, account_id, cash) else { continue };
        let day = t.day();
        if day.as_str() <= window_start || day.as_str() > date {
            continue;
        }
        *quantities.entry(security_id.to_string()).or_insert(0.0) += signed(t);
    }
    for t in transactions {
        let Some(security_id) = is_asset_trade(t, account_id, cash) else { continue };
        if anchors.contains_key(security_id) || t.day().as_str() > window_start {
            continue;
        }
        *quantities.entry(security_id.to_string()).or_insert(0.0) += signed(t);
    }
    quantities
}

/// A price and the day it was recorded.
#[derive(Clone, Debug, PartialEq)]
struct Dated {
    date: String,
    price: f64,
}

/// `buildPriceIndex`: each security's closes and trade prices by day.
pub struct PriceIndex {
    by_security: IndexMap<String, Vec<Dated>>,
}

impl PriceIndex {
    pub fn new(security_snapshots: &[&SecuritySnapshot], transactions: &[&InvestmentTransaction]) -> PriceIndex {
        let mut by_security: IndexMap<String, Vec<Dated>> = IndexMap::new();
        for snapshot in security_snapshots {
            let Some(price) = snapshot.close_price else { continue };
            by_security.entry(snapshot.security_id.clone()).or_default().push(Dated { date: super::portfolio::first_ten(&snapshot.date), price });
        }
        for t in transactions {
            let Some(security_id) = t.security_id.as_deref() else { continue };
            if !t.is_trade() {
                continue;
            }
            let Some(price) = t.price.filter(|price| *price > 0.0) else { continue };
            by_security.entry(security_id.to_string()).or_default().push(Dated { date: t.day(), price });
        }
        for prices in by_security.values_mut() {
            // Stable: a close and a trade on one day keep the close first.
            prices.sort_by(|a, b| a.date.cmp(&b.date));
        }
        PriceIndex { by_security }
    }

    fn last_on_or_before<'a>(prices: &'a [Dated], date: &str) -> Option<&'a Dated> {
        let mut best = None;
        for entry in prices {
            if entry.date.as_str() <= date {
                best = Some(entry);
            } else {
                break;
            }
        }
        best
    }

    /// `priceEntryAt`: the last price on or before `date`, else the first one.
    fn entry_at(&self, security_id: &str, date: &str) -> Option<&Dated> {
        let prices = self.by_security.get(security_id).filter(|prices| !prices.is_empty())?;
        Self::last_on_or_before(prices, date).or(prices.first())
    }

    pub fn price_at(&self, security_id: &str, date: &str) -> Option<f64> {
        self.entry_at(security_id, date).map(|entry| entry.price)
    }

    fn earliest_on_or_after(&self, security_id: &str, date: &str) -> Option<&Dated> {
        self.by_security.get(security_id)?.iter().find(|entry| entry.date.as_str() >= date)
    }
}

/// `computeEffectiveWindowStart`: moved later to the first price of any held
/// security whose price history starts after the requested start.
fn effective_window_start(requested: &str, account_ids: &[String], holdings: &[&HoldingSnapshot], transactions: &[&InvestmentTransaction], index: &PriceIndex) -> String {
    let mut effective = requested.to_string();
    for account_id in account_ids {
        let cash = cash_securities(holdings, account_id);
        let mut relevant: IndexSet<&str> = IndexSet::new();
        for h in holdings.iter().filter(|h| h.account_id == *account_id && !cash.contains(&h.security_id)) {
            relevant.insert(&h.security_id);
        }
        for t in transactions.iter().filter(|t| t.account_id.as_deref() == Some(account_id.as_str())) {
            if let Some(security_id) = t.security_id.as_deref().filter(|id| !cash.contains(*id)) {
                relevant.insert(security_id);
            }
        }
        for security_id in relevant {
            let Some(entry) = index.entry_at(security_id, requested) else { continue };
            if entry.date == requested {
                continue;
            }
            let Some(next) = index.earliest_on_or_after(security_id, requested) else { continue };
            if next.date > effective {
                effective = next.date.clone();
            }
        }
    }
    effective
}

/// `valueAt`: shares from trades on `date` at their price then.
fn value_at(date: &str, window_start: &str, account_id: &str, holdings: &[&HoldingSnapshot], transactions: &[&InvestmentTransaction], index: &PriceIndex) -> f64 {
    let cash = cash_securities(holdings, account_id);
    let quantities = quantities_from_trades(date, window_start, account_id, holdings, transactions, &cash);
    let mut total = 0.0;
    for (security_id, quantity) in quantities {
        if cash.contains(&security_id) || quantity <= 0.0 {
            continue;
        }
        if let Some(price) = index.price_at(&security_id, date) {
            total += quantity * price;
        }
    }
    total
}

/// A security whose snapshot and trades disagree, and by how much.
#[derive(Clone, Debug, PartialEq)]
pub struct Divergent {
    pub security_id: String,
    pub delta_quantity: f64,
    pub delta_value: f64,
}

/// `QtyDivergence`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Divergence {
    pub excluded_value: f64,
    /// Held per the snapshots, missing from the trades.
    pub holding_excess: Vec<Divergent>,
    pub transaction_excess_value: f64,
    /// Bought per the trades, missing from the snapshots.
    pub transaction_excess: Vec<Divergent>,
}

/// `(a, b) => b.deltaValue - a.deltaValue`, stable.
fn sort_by_value_descending(entries: &mut [Divergent]) {
    entries.sort_by(|a, b| {
        let difference = b.delta_value - a.delta_value;
        if difference < 0.0 {
            std::cmp::Ordering::Less
        } else if difference > 0.0 {
            std::cmp::Ordering::Greater
        } else {
            std::cmp::Ordering::Equal
        }
    });
}

/// `computeQtyDivergence`.
fn quantity_divergence(date: &str, window_start: &str, account_id: &str, holdings: &[&HoldingSnapshot], transactions: &[&InvestmentTransaction], index: &PriceIndex) -> Divergence {
    let cash = cash_securities(holdings, account_id);
    let seen = quantities_from_trades(date, window_start, account_id, holdings, transactions, &cash);
    let mut owned: IndexMap<&str, f64> = IndexMap::new();
    let mut owned_date: HashMap<&str, String> = HashMap::new();
    for h in holdings.iter().filter(|h| h.account_id == account_id && !cash.contains(&h.security_id)) {
        let day = super::portfolio::first_ten(&h.date);
        if day.as_str() > date {
            continue;
        }
        if owned_date.get(h.security_id.as_str()).is_none_or(|current| current.is_empty() || day > *current) {
            owned_date.insert(&h.security_id, day);
            owned.insert(&h.security_id, h.quantity.unwrap_or(0.0));
        }
    }

    let mut result = Divergence::default();
    for (security_id, owned_quantity) in &owned {
        let surplus = owned_quantity - super::accounts::js_max(0.0, seen.get(*security_id).copied().unwrap_or(0.0));
        if surplus <= 0.0 || surplus <= owned_quantity.abs() * 1e-3 {
            continue;
        }
        let delta_value = index.price_at(security_id, date).map_or(0.0, |price| surplus * price);
        result.excluded_value += delta_value;
        result.holding_excess.push(Divergent { security_id: security_id.to_string(), delta_quantity: surplus, delta_value });
    }
    sort_by_value_descending(&mut result.holding_excess);

    for (security_id, seen_quantity) in &seen {
        if cash.contains(security_id) || *seen_quantity <= 0.0 {
            continue;
        }
        let excess = seen_quantity - owned.get(security_id.as_str()).copied().unwrap_or(0.0);
        if excess <= 0.0 || excess <= seen_quantity.abs() * 1e-3 {
            continue;
        }
        let delta_value = index.price_at(security_id, date).map_or(0.0, |price| excess * price);
        result.transaction_excess_value += delta_value;
        result.transaction_excess.push(Divergent { security_id: security_id.clone(), delta_quantity: excess, delta_value });
    }
    sort_by_value_descending(&mut result.transaction_excess);
    result
}

/// `earliestDataDate`: the account's first snapshot or trade day.
fn earliest_data_date(account_id: &str, holdings: &[&HoldingSnapshot], transactions: &[&InvestmentTransaction]) -> Option<String> {
    let mut earliest: Option<String> = None;
    let days = holdings
        .iter()
        .filter(|h| h.account_id == account_id)
        .map(|h| super::portfolio::first_ten(&h.date))
        .chain(transactions.iter().filter(|t| t.account_id.as_deref() == Some(account_id)).map(|t| t.day()));
    for day in days {
        if earliest.as_ref().is_none_or(|current| current.is_empty() || day < *current) {
            earliest = Some(day);
        }
    }
    earliest.filter(|day| !day.is_empty())
}

/// A row of the benchmark's daily closes.
#[derive(Clone, Debug, PartialEq)]
pub struct PriceRow {
    pub date: String,
    pub close: f64,
}

/// `parseVooHistory`: the CSV's `date,close,close_adjusted` rows with a date and a finite close, by date.
pub fn parse_price_history(text: &str) -> Vec<PriceRow> {
    let mut rows: Vec<PriceRow> = text
        .trim()
        .split('\n')
        .skip(1)
        .filter_map(|line| {
            let mut parts = line.split(',');
            let date = parts.next().unwrap_or_default();
            let close = to_number(parts.next().unwrap_or("undefined"));
            (!date.is_empty() && close.is_finite()).then(|| PriceRow { date: date.to_string(), close })
        })
        .collect();
    rows.sort_by(|a, b| a.date.cmp(&b.date));
    rows
}

/// The benchmark's committed daily closes (`src/client/public/static-data/voo_price_history.csv`).
pub static BENCHMARK_HISTORY: LazyLock<Vec<PriceRow>> =
    LazyLock::new(|| parse_price_history(include_str!("../../../client/public/static-data/voo_price_history.csv")));

/// `rowAtIn`: the last row on or before `date`.
fn row_at<'a>(rows: &'a [PriceRow], date: &str) -> Option<&'a PriceRow> {
    let count = rows.partition_point(|row| row.date.as_str() <= date);
    count.checked_sub(1).map(|index| &rows[index])
}

/// `buildBenchmarkPriceAt`: the later of the ticker's snapshot close and the history's close on or before a day.
fn benchmark_price_at<'a>(security_snapshots: &[&SecuritySnapshot], history: &'a [PriceRow]) -> impl Fn(&str) -> Option<f64> + 'a {
    let ticker = BENCHMARK_TICKER;
    let mut preferred: Option<&str> = None;
    let mut preferred_date: Option<&str> = None;
    for snapshot in security_snapshots.iter().filter(|s| s.ticker_symbol.as_deref() == Some(ticker)) {
        let date = snapshot.date.as_str();
        if preferred.is_none_or(str::is_empty) || (!date.is_empty() && preferred_date.is_none_or(|found| found.is_empty() || date > found)) {
            preferred = Some(&snapshot.security_id);
            preferred_date = Some(date);
        }
    }
    let mut by_date: IndexMap<String, (f64, bool)> = IndexMap::new();
    for snapshot in security_snapshots.iter().filter(|s| s.ticker_symbol.as_deref() == Some(ticker)) {
        let Some(close) = snapshot.close_price else { continue };
        let is_preferred = Some(snapshot.security_id.as_str()) == preferred;
        let date = super::portfolio::first_ten(&snapshot.date);
        match by_date.get(&date) {
            Some((_, existing_preferred)) if !(is_preferred && !existing_preferred) => {}
            _ => {
                by_date.insert(date, (close, is_preferred));
            }
        }
    }
    let mut snapshots: Vec<PriceRow> = by_date.into_iter().map(|(date, (close, _))| PriceRow { date, close }).collect();
    snapshots.sort_by(|a, b| a.date.cmp(&b.date));
    move |date: &str| {
        let snapshot = row_at(&snapshots, date);
        let from_history = row_at(history, date);
        match (snapshot, from_history) {
            (Some(snapshot), Some(from_history)) => Some(if from_history.date > snapshot.date { from_history.close } else { snapshot.close }),
            (one, other) => one.or(other).map(|row| row.close),
        }
    }
}

/// A price lookup by `YYYY-MM-DD`.
type PriceAt<'a> = Box<dyn Fn(&str) -> Option<f64> + 'a>;

/// The performance window: the last year, the last three, or all of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Window {
    OneYear,
    ThreeYears,
    All,
}

impl Window {
    pub fn parse(text: &str) -> Option<Window> {
        match text {
            "1Y" => Some(Window::OneYear),
            "3Y" => Some(Window::ThreeYears),
            "All" => Some(Window::All),
            _ => None,
        }
    }
}

/// `computePerformance`'s result: what the performance widget shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Performance {
    pub window_start: String,
    pub window_end: String,
    pub start_value: f64,
    pub end_value: f64,
    pub flow_count: usize,
    pub years_in_window: f64,
    pub money_weighted: Rate,
    pub money_weighted_gain: Option<f64>,
    pub time_weighted: Rate,
    /// `(cumulative, annualized)`.
    pub benchmark: Option<(f64, f64)>,
    pub benchmark_gain: Option<f64>,
    pub gap: Option<f64>,
    pub gap_annualized: Option<f64>,
    pub gap_dollars: Option<f64>,
    pub suppress_annualized: bool,
    pub is_clamped: bool,
    pub divergence: Divergence,
}

/// `computePerformance`: the accounts' returns over the window ending at
/// `view_end` (or `today`, if earlier), against the benchmark. `None` when
/// the accounts have no investment data or the window is empty.
pub fn performance(
    inputs: &PortfolioInputs,
    holding_snapshots: &IndexMap<String, HoldingSnapshot>,
    account_ids: &[String],
    window: Window,
    view_end: JsDate,
    today: JsDate,
    benchmark_history: Option<&[PriceRow]>,
) -> Option<Performance> {
    let mut ids: Vec<String> = account_ids.iter().filter(|id| !id.is_empty()).cloned().collect();
    ids.sort();
    let holdings: Vec<&HoldingSnapshot> = holding_snapshots.values().collect();
    let transactions: Vec<&InvestmentTransaction> = inputs.investment_transactions.values().collect();
    let security_snapshots: Vec<&SecuritySnapshot> = inputs.security_snapshots.values().collect();

    let mut earliest: Option<String> = None;
    for id in &ids {
        if let Some(day) = earliest_data_date(id, &holdings, &transactions) {
            if earliest.as_ref().is_none_or(|current| day < *current) {
                earliest = Some(day);
            }
        }
    }
    let earliest = earliest?;

    let effective_end = if view_end.get_time() > today.get_time() { today } else { view_end };
    let window_end = get_date_string(effective_end);
    let (requested, is_clamped) = match window {
        Window::All => (earliest.clone(), false),
        Window::OneYear | Window::ThreeYears => {
            let years = if window == Window::OneYear { 1 } else { 3 };
            let target = get_date_string(effective_end.set_full_year(effective_end.get_full_year() - years));
            if target < earliest { (earliest.clone(), true) } else { (target, false) }
        }
    };
    if window_end <= requested {
        return None;
    }

    let index = PriceIndex::new(&security_snapshots, &transactions);
    let window_start = effective_window_start(&requested, &ids, &holdings, &transactions, &index);
    if window_end <= window_start {
        return None;
    }
    let cache: RefCell<HashMap<String, f64>> = RefCell::new(HashMap::new());
    let mut value_of_all = |date: &str| {
        if let Some(value) = cache.borrow().get(date) {
            return *value;
        }
        let total = ids.iter().fold(0.0, |sum, id| sum + value_at(date, &window_start, id, &holdings, &transactions, &index));
        cache.borrow_mut().insert(date.to_string(), total);
        total
    };
    let start_value = value_of_all(&window_start);
    let end_value = value_of_all(&window_end);

    let mut by_date: IndexMap<String, f64> = IndexMap::new();
    for id in &ids {
        for flow in cash_flows(&transactions, &holdings, id) {
            *by_date.entry(flow.date).or_insert(0.0) += flow.amount;
        }
    }
    let mut flows: Vec<CashFlow> = by_date.into_iter().map(|(date, amount)| CashFlow { date, amount }).collect();
    sort_by_date(&mut flows);
    flows.retain(|flow| flow.date > window_start && flow.date <= window_end);

    let money_weighted = money_weighted(&flows, start_value, end_value, &window_start, &window_end);
    let time_weighted = time_weighted(&flows, &mut value_of_all, &window_start, &window_end);

    let empty: Vec<PriceRow> = Vec::new();
    let price_at = benchmark_price_at(&security_snapshots, benchmark_history.unwrap_or(&empty));
    let price_at: PriceAt = if benchmark_history.is_some() { Box::new(price_at) } else { Box::new(|_: &str| None) };
    let benchmark = match (price_at(&window_start), price_at(&window_end)) {
        (Some(start), Some(end)) if start != 0.0 && end != 0.0 => Some(benchmark_rate(start, end, &window_start, &window_end)),
        _ => None,
    };

    let years_in_window =
        (JsDate::parse(&window_end).get_time() - JsDate::parse(&window_start).get_time()) / (1000.0 * 60.0 * 60.0 * 24.0 * 365.0);
    let net_contributed = start_value + flows.iter().fold(0.0, |sum, flow| sum + flow.amount);
    let money_weighted_gain = money_weighted.ok.then_some(end_value - net_contributed);
    let benchmark_end = benchmark_end_value(start_value, &flows, &*price_at, &window_start, &window_end);
    let benchmark_gain = benchmark_end.map(|value| value - net_contributed);
    let gap = money_weighted.cumulative.zip(benchmark).map(|(mine, (theirs, _))| mine - theirs);
    let gap_annualized = money_weighted.annualized.zip(benchmark).map(|(mine, (_, theirs))| mine - theirs);
    let gap_dollars = money_weighted_gain.zip(benchmark_gain).map(|(mine, theirs)| mine - theirs);

    let mut divergence = Divergence::default();
    for id in &ids {
        let found = quantity_divergence(&window_end, &window_start, id, &holdings, &transactions, &index);
        divergence.excluded_value += found.excluded_value;
        divergence.transaction_excess_value += found.transaction_excess_value;
        divergence.holding_excess.extend(found.holding_excess);
        divergence.transaction_excess.extend(found.transaction_excess);
    }
    sort_by_value_descending(&mut divergence.holding_excess);
    sort_by_value_descending(&mut divergence.transaction_excess);

    Some(Performance {
        flow_count: flows.len(),
        window_start,
        window_end,
        start_value,
        end_value,
        years_in_window,
        money_weighted,
        money_weighted_gain,
        time_weighted,
        benchmark,
        benchmark_gain,
        gap,
        gap_annualized,
        gap_dollars,
        suppress_annualized: years_in_window < 0.5,
        is_clamped,
        divergence,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flow(date: &str, amount: f64) -> CashFlow {
        CashFlow { date: date.to_string(), amount }
    }

    #[test]
    fn a_year_doubling_with_no_flows_returns_one_hundred_percent() {
        let rate = money_weighted(&[], 100.0, 200.0, "2025-01-01", "2026-01-01");
        assert!(rate.ok);
        assert!((rate.annualized.unwrap() - 1.0).abs() < 1e-9);
        let mut value = |date: &str| if date == "2025-01-01" { 100.0 } else { 200.0 };
        let rate = time_weighted(&[], &mut value, "2025-01-01", "2026-01-01");
        assert!((rate.cumulative.unwrap() - 1.0).abs() < 1e-12);
    }

    #[test]
    fn a_deposit_is_not_counted_as_growth() {
        let mut value = |date: &str| match date {
            "2025-01-01" => 100.0,
            "2025-07-01" => 300.0,
            _ => 300.0,
        };
        let rate = time_weighted(&[flow("2025-07-01", 200.0)], &mut value, "2025-01-01", "2026-01-01");
        assert_eq!(rate.cumulative, Some(0.0));
    }

    #[test]
    fn the_benchmark_history_is_read_and_sorted() {
        let history = &*BENCHMARK_HISTORY;
        assert!(history.len() > 4000);
        assert!(history.windows(2).all(|pair| pair[0].date < pair[1].date));
        assert_eq!(history.last().unwrap().date, crate::common::constants::BENCHMARK_HISTORY_THROUGH);
    }

    #[test]
    fn a_csv_row_without_a_finite_close_is_skipped() {
        let rows = parse_price_history("date,close,close_adjusted\n2026-01-02,10,9\n2026-01-01,x,1\n,3,3\n2025-12-31,,1\n");
        assert_eq!(rows, vec![PriceRow { date: "2025-12-31".into(), close: 0.0 }, PriceRow { date: "2026-01-02".into(), close: 10.0 }]);
    }
}
