//! Finds recurring bills and income in settled transactions, and keeps
//! confirmed recurrings collecting their new charges.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use hoie_database_client::{
    all, coalesce, col, exists, now, val, Expr, Insert, KeyRange, Query, Type, Update,
};
use indexmap::{IndexMap, IndexSet};
use regex::Regex;
use serde_json::json;

use crate::common::constants::{ACCOUNTS, RECURRINGS, TRANSACTIONS, TRANSACTION_PAIRS};
use crate::ctx;
use crate::filters;
use crate::js::{math_round, truthy_opt, Json, JsDate, Obj};
use crate::server::logger;
use crate::server::database::client::{with_transaction, Executor};
use crate::server::database::database::{live_in, SearchFilters};
use crate::server::database::models::base::str_of;
use crate::server::database::models::common::{
    CADENCE, EXCLUDED_TRANSACTION_IDS, IS_DELETED, IS_INCOME, MERCHANT_KEY, MERCHANT_NAME, RECURRING_ID,
    STATUS, TRANSACTION_ID, TRANSACTION_IDS, UPDATED, USER_ID,
};
use crate::server::database::models::{recurring, transaction, user, Row};
use crate::server::database::repositories::recurrings::label_confirmed_recurring;

/// Minimum settled occurrences in a run before it counts as a recurring.
const MIN_OCCURRENCES: usize = 3;
/// A run that starts after the merchant's first charge needs one more:
/// three roughly monthly visits to a shop with an irregular history are more
/// likely chance than a bill.
const MIN_OCCURRENCES_AFTER_EARLIER_CHARGES: usize = 4;
/// Every charge in a run must land within ±25% of the run's median amount.
/// Bills like utilities legitimately vary; tighter than this drops real
/// recurrings, looser admits coincidental same-merchant spending.
const AMOUNT_TOLERANCE_RATIO: f64 = 0.25;
/// A group whose most recent occurrence is older than 2× its cadence is
/// treated as lapsed (cancelled subscription, switched provider, …) and
/// excluded: the surface is "what recurs now", not history.
const LAPSED_CADENCE_MULTIPLE: f64 = 2.0;
/// A merchant's charges split into amount clusters wherever two neighbours
/// (sorted by amount) differ by more than this ratio, so a fee or a second
/// plan billed under the same merchant can't break the main bill's run. It is
/// the widest gap a set within ±25% of its median can contain, so any run that
/// passes the amount check sits inside one cluster.
const MAX_CLUSTER_STEP: f64 = (1.0 + AMOUNT_TOLERANCE_RATIO) / (1.0 - AMOUNT_TOLERANCE_RATIO);
/// How far a confirmed recurring's next charge may move from its latest
/// amount and still count as the same bill at a new price ($10 → $20 or $5).
/// Wider starts admitting unrelated purchases at store-like merchants; a
/// bigger jump up (an intro price ending) takes one manual "add to recurring",
/// after which the ±25% rule tracks the new price. A drop to under half takes
/// two, so a fee put in by hand doesn't become the bill (`bill_members`).
const REPRICE_MAX_FACTOR: f64 = 2.0;

/// One cadence the detector recognizes: its period in days and how far an
/// interval may stray from it.
#[derive(Debug, PartialEq)]
pub struct CadenceSpec {
    /// A `RecurringCadence`.
    pub cadence: &'static str,
    pub days: f64,
    pub tolerance_days: f64,
}

pub static CADENCE_SPECS: [CadenceSpec; 6] = [
    CadenceSpec { cadence: "weekly", days: 7.0, tolerance_days: 2.0 },
    CadenceSpec { cadence: "biweekly", days: 14.0, tolerance_days: 3.0 },
    CadenceSpec { cadence: "monthly", days: 30.44, tolerance_days: 5.0 },
    CadenceSpec { cadence: "quarterly", days: 91.31, tolerance_days: 10.0 },
    CadenceSpec { cadence: "semiannual", days: 182.62, tolerance_days: 15.0 },
    CadenceSpec { cadence: "annual", days: 365.25, tolerance_days: 30.0 },
];

/// Domain-suffix tokens Plaid appends to web-billed merchants ("NETFLIX.COM"
/// vs "Netflix"). Stripped only in trailing position, so a merchant genuinely
/// named e.g. "Comcast" (leading token) is untouched.
const DOMAIN_SUFFIX_TOKENS: [&str; 3] = ["com", "net", "org"];

/// A zero-padded MM/DD or MM/DD/YY(YY) date that banks append to names. Word
/// boundaries and digits are ASCII, as in a JavaScript pattern without `u`.
static NAME_DATE_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?-u:\b)(?:0[1-9]|1[0-2])/(?:0[1-9]|[12][0-9]|3[01])(?:/[0-9]{2}(?:[0-9]{2})?)?(?-u:\b)").unwrap()
});

/// What JavaScript's `\s` matches: white space, line terminators and the BOM.
const JS_WHITE_SPACE: &str = r"\t\n\x0B\x0C\r \u{A0}\u{1680}\u{2000}-\u{200A}\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}\u{FEFF}";

/// Anything but a letter, a digit or white space.
static PUNCTUATION: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r"[^\p{{L}}\p{{N}}{JS_WHITE_SPACE}]")).unwrap());

static WHITE_SPACE_RUN: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!("[{JS_WHITE_SPACE}]+")).unwrap());

static LONG_DIGIT_RUN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9]{5,}$").unwrap());

/// Normalize a merchant display string into a grouping key. Plaid merchant
/// names carry per-charge noise (domain suffixes "NETFLIX.COM", phone-number
/// suffixes "Netflix 8665795717", posting dates "Manual DB-Bkrg 07/03",
/// punctuation, case drift), so the key drops dates, lowercases, drops
/// punctuation, drops long digit runs (reference/phone numbers) while keeping
/// short ones ("7-Eleven" keeps its 7), and drops trailing domain-suffix
/// tokens.
pub fn normalize_merchant_name(raw: &str) -> String {
    let without_dates = NAME_DATE_PATTERN.replace_all(raw, " ");
    let lowered = without_dates.to_lowercase();
    let cleaned = PUNCTUATION.replace_all(&lowered, " ");
    let mut tokens: Vec<&str> =
        WHITE_SPACE_RUN.split(&cleaned).filter(|token| !token.is_empty() && !LONG_DIGIT_RUN.is_match(token)).collect();
    while tokens.len() > 1 && tokens.last().is_some_and(|token| DOMAIN_SUFFIX_TOKENS.contains(token)) {
        tokens.pop();
    }
    tokens.join(" ")
}

/// Whether `key` holds all of `part`, another merchant key, word for word.
fn key_holds(key: &str, part: &str) -> bool {
    format!(" {key} ").contains(&format!(" {part} "))
}

/// Whether a bank description contains the whole merchant key, word for word.
fn description_names(name: &str, key: &str) -> bool {
    key_holds(&normalize_merchant_name(name), key)
}

/// One settled transaction the detector considers. A recurring's members
/// take the same shape, with no `name`.
#[derive(Clone, Debug, PartialEq)]
pub struct RecurringCandidate {
    pub transaction_id: String,
    /// Plaid sign convention: positive = money out, negative = money in.
    pub amount: f64,
    /// YYYY-MM-DD (the transaction's effective date).
    pub date: String,
    pub merchant_name: Option<String>,
    pub name: Option<String>,
}

impl RecurringCandidate {
    /// `merchant_name || name`: the first of them that is not empty.
    fn display_name(&self) -> Option<&str> {
        [&self.merchant_name, &self.name].into_iter().flatten().map(String::as_str).find(|text| !text.is_empty())
    }

    /// The merchant group it keys into.
    fn merchant_key(&self) -> String {
        normalize_merchant_name(self.display_name().unwrap_or(""))
    }
}

/// A merchant and direction found recurring.
#[derive(Clone, Debug, PartialEq)]
pub struct DetectedRecurringGroup {
    pub merchant_key: String,
    pub merchant_name: String,
    /// A `RecurringCadence`.
    pub cadence: &'static str,
    pub is_income: bool,
    /// transaction_ids, oldest first.
    pub transaction_ids: Vec<String>,
}

fn median_of_sorted(sorted: &[f64]) -> f64 {
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        sorted[mid]
    } else {
        (sorted[mid - 1] + sorted[mid]) / 2.0
    }
}

/// `new Date(date + "T00:00:00")`: local midnight of a `YYYY-MM-DD`.
fn local_midnight(date: &str) -> JsDate {
    JsDate::parse(&format!("{date}T00:00:00"))
}

fn days_between(a: &str, b: &str) -> f64 {
    math_round((local_midnight(b).get_time() - local_midnight(a).get_time()) / 86_400_000.0)
}

fn is_valid_date(date: &str) -> bool {
    local_midnight(date).is_valid()
}

/// Is `amount` within `ratio` of `reference`, by magnitude?
fn amount_within(amount: f64, reference: f64, ratio: f64) -> bool {
    (amount.abs() - reference.abs()).abs() <= reference.abs() * ratio
}

/// `!amount`: zero and NaN are falsy.
fn is_zero(amount: f64) -> bool {
    amount == 0.0 || amount.is_nan()
}

fn most_common(values: &[&str]) -> String {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    let mut best = values.first().copied().unwrap_or("");
    let mut best_count = 0;
    for value in values {
        let count = counts.entry(value).or_insert(0);
        *count += 1;
        if *count > best_count {
            best_count = *count;
            best = value;
        }
    }
    best.to_string()
}

/// Sorts oldest first, keeping same-day entries in their order.
fn sort_by_date(list: &mut [&RecurringCandidate]) {
    list.sort_by(|a, b| a.date.cmp(&b.date));
}

struct QualifyingRun<'a> {
    spec: &'static CadenceSpec,
    /// Oldest first.
    occurrences: Vec<&'a RecurringCandidate>,
    median_amount: f64,
}

/// Split one merchant's occurrences into amount clusters: sorted by
/// magnitude, a new cluster starts wherever a neighbour is more than
/// `MAX_CLUSTER_STEP` larger.
fn cluster_by_amount<'a>(occurrences: &[&'a RecurringCandidate]) -> Vec<Vec<&'a RecurringCandidate>> {
    let mut by_amount = occurrences.to_vec();
    by_amount.sort_by(|a, b| a.amount.abs().partial_cmp(&b.amount.abs()).unwrap_or(std::cmp::Ordering::Equal));
    let mut clusters = Vec::new();
    let mut current: Vec<&RecurringCandidate> = Vec::new();
    for o in by_amount {
        if let Some(previous) = current.last() {
            if o.amount.abs() > previous.amount.abs() * MAX_CLUSTER_STEP {
                clusters.push(std::mem::take(&mut current));
            }
        }
        current.push(o);
    }
    if !current.is_empty() {
        clusters.push(current);
    }
    clusters
}

/// The longest run of a cluster's most recent occurrences that qualifies as a
/// recurring, or `None`. A run ends at the latest occurrence, has ≥3
/// occurrences (≥4 when the merchant has older charges at any price), every
/// consecutive interval within tolerance of one cadence, every amount within
/// ±25% of the run's median, and its latest occurrence within 2× the cadence
/// of `today`. Anything older than the run (a gap, a price that has since
/// changed, a mislabelled charge) is left out rather than disqualifying the
/// merchant.
fn latest_qualifying_run<'a>(sorted_by_date: &[&'a RecurringCandidate], merchant_first_date: &str, today: &str) -> Option<QualifyingRun<'a>> {
    let len = sorted_by_date.len();
    let last = sorted_by_date.last()?;
    if len < MIN_OCCURRENCES {
        return None;
    }
    let mut best: Option<QualifyingRun<'a>> = None;
    for spec in &CADENCE_SPECS {
        if days_between(&last.date, today) > spec.days * LAPSED_CADENCE_MULTIPLE {
            continue;
        }
        let mut start = len - 1;
        while start > 0
            && (days_between(&sorted_by_date[start - 1].date, &sorted_by_date[start].date) - spec.days).abs() <= spec.tolerance_days
        {
            start -= 1;
        }
        let minimum_at = |from: usize| {
            if sorted_by_date[from].date.as_str() > merchant_first_date {
                MIN_OCCURRENCES_AFTER_EARLIER_CHARGES
            } else {
                MIN_OCCURRENCES
            }
        };
        let mut from = start;
        while len - from >= minimum_at(from) {
            if best.as_ref().is_some_and(|best| len - from <= best.occurrences.len()) {
                break;
            }
            let occurrences = sorted_by_date[from..].to_vec();
            let abs_amounts: Vec<f64> = occurrences.iter().map(|o| o.amount.abs()).collect();
            let mut sorted_amounts = abs_amounts.clone();
            sorted_amounts.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let median_amount = median_of_sorted(&sorted_amounts);
            if abs_amounts.iter().all(|a| amount_within(*a, median_amount, AMOUNT_TOLERANCE_RATIO)) {
                best = Some(QualifyingRun { spec, occurrences, median_amount });
                break;
            }
            from += 1;
        }
    }
    best
}

/// Group candidate transactions into recurring groups. Pure: the caller owns
/// candidate selection (pending/zero-amount/hidden-account/confirmed-transfer
/// filtering); this only groups and qualifies.
///
/// Occurrences group by merchant and direction (income and expense of the
/// same merchant are separate), then split into amount clusters. A merchant
/// becomes a recurring when one of its clusters has a qualifying run (see
/// `latest_qualifying_run`); the group holds that run's occurrences. When
/// several clusters qualify, the larger amount wins, so a monthly fee billed
/// beside the rent never displaces it: one merchant and direction holds at
/// most one recurring.
///
/// `now` decides the recency check; "today" is its UTC calendar day.
pub fn detect_recurring_groups(candidates: &[RecurringCandidate], now: JsDate) -> Vec<DetectedRecurringGroup> {
    let today: String = now.to_iso_string().unwrap_or_default().chars().take(10).collect();
    let mut groups: IndexMap<String, Vec<&RecurringCandidate>> = IndexMap::new();
    for t in candidates {
        if is_zero(t.amount) {
            continue;
        }
        let key = t.merchant_key();
        if key.is_empty() {
            continue;
        }
        if !is_valid_date(&t.date) {
            continue;
        }
        // Direction split: the same merchant can bill and pay (marketplace
        // payouts vs. purchases), and those are different recurrings.
        let group_key = format!("{key}::{}", if t.amount < 0.0 { "in" } else { "out" });
        groups.entry(group_key).or_default().push(t);
    }

    let mut result = Vec::new();
    for occurrences in groups.values() {
        if occurrences.len() < MIN_OCCURRENCES {
            continue;
        }

        let merchant_first_date =
            occurrences.iter().fold(occurrences[0].date.as_str(), |first, o| if o.date.as_str() < first { &o.date } else { first });
        let mut best: Option<QualifyingRun> = None;
        for mut cluster in cluster_by_amount(occurrences) {
            sort_by_date(&mut cluster);
            if let Some(run) = latest_qualifying_run(&cluster, merchant_first_date, &today) {
                if best.as_ref().is_none_or(|best| run.median_amount > best.median_amount) {
                    best = Some(run);
                }
            }
        }
        let Some(best) = best else { continue };

        let first = best.occurrences[0];
        let names: Vec<&str> = best.occurrences.iter().map(|o| o.display_name().unwrap_or("")).collect();
        result.push(DetectedRecurringGroup {
            merchant_key: first.merchant_key(),
            merchant_name: most_common(&names),
            cadence: best.spec.cadence,
            is_income: first.amount < 0.0,
            transaction_ids: best.occurrences.iter().map(|o| o.transaction_id.clone()).collect(),
        });
    }

    result
}

/// A confirmed recurring as `select_confirmed_attachments` sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct ConfirmedRecurringSnapshot {
    pub merchant_key: String,
    pub is_income: bool,
    /// A `RecurringCadence`, as stored.
    pub cadence: String,
    /// The recurring's live member transactions, any order. Only their id,
    /// amount, date and merchant name are read.
    pub members: Vec<RecurringCandidate>,
    /// The transactions the user took out of it: never collected again.
    pub excluded: Vec<String>,
}

/// The cadence a recurring actually bills on: measured from its members'
/// median interval when that lands on a known cadence, else the stored one.
/// A manual recurring stores a monthly default until it has two members.
fn measured_spec(members: &[&RecurringCandidate], stored: &str) -> Option<&'static CadenceSpec> {
    if members.len() >= 2 {
        let mut intervals: Vec<f64> = members.windows(2).map(|pair| days_between(&pair[0].date, &pair[1].date)).collect();
        intervals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let median = median_of_sorted(&intervals);
        if let Some(measured) = CADENCE_SPECS.iter().find(|s| (median - s.days).abs() <= s.tolerance_days) {
            return Some(measured);
        }
    }
    CADENCE_SPECS.iter().find(|s| s.cadence == stored)
}

/// The local day `days` (rounded) after `date`, as `YYYY-MM-DD`.
fn add_days(date: &str, days: f64) -> String {
    let d = local_midnight(date);
    let d = d.set_date(d.get_date() + math_round(days) as i64);
    if !d.is_valid() {
        return "NaN-NaN-NaN".to_string();
    }
    format!("{}-{:02}-{:02}", d.get_full_year(), d.get_month() + 1, d.get_date())
}

/// A confirmed recurring's members less any charge put in by hand beside the
/// bill, like a fee beside the rent: one at a price no other member shares and
/// under half the latest price two members share. Auto-attach never takes such
/// a charge (`REPRICE_MAX_FACTOR`), and it tells nothing of the bill's price or
/// schedule, so the walk neither starts from it nor measures the cadence with
/// it: starting from it, no later bill would look like the latest member, and
/// counted, it would cut an interval in two. A jump up (an intro price ending)
/// still leads once added. Order is kept.
fn bill_members<'a>(members: &[&'a RecurringCandidate]) -> Vec<&'a RecurringCandidate> {
    let shared = |m: &RecurringCandidate| {
        members
            .iter()
            .any(|other| other.transaction_id != m.transaction_id && amount_within(other.amount, m.amount, AMOUNT_TOLERANCE_RATIO))
    };
    let Some(bill) = members.iter().rev().copied().find(|m| shared(m)) else { return members.to_vec() };
    members.iter().copied().filter(|m| shared(m) || m.amount.abs() * REPRICE_MAX_FACTOR >= bill.amount.abs()).collect()
}

/// Where a charge falls on a recurring's schedule.
#[derive(Clone, Copy)]
struct Timing {
    periods: f64,
    offset: f64,
    spec: &'static CadenceSpec,
}

/// Pick the charges a confirmed recurring collects this run. Pure: the caller
/// resolves the members, `claimed` (transaction ids already in any active
/// recurring, this one included), and `group`, the transaction ids of this
/// merchant's detection group (its latest qualifying run) when it has one.
/// The recurring's `excluded` charges are never picked, from either source.
///
/// Two sources, returned together, oldest first:
///
/// 1. The qualifying group, when it holds one of the recurring's members;
///    otherwise it is another stream the merchant bills, at another price.
///    Every unclaimed charge in it joins, whatever its date: detection has
///    already checked the intervals and amounts. This is how a recurring
///    created from one recent charge picks up its history, and how a charge
///    that syncs late with an earlier date still lands.
///
/// 2. New charges after the latest member, for when no qualifying group holds
///    one (one late charge, a price change, a stray purchase). Walking forward
///    one billing cycle at a time from that member (the latest bill, past any
///    small charge put in by hand: see `bill_members`), a charge joins when it
///    is due on the schedule and looks like the bill:
///    - Due: a whole number of periods after the last due date, no more than
///      the cadence's tolerance early and at most half a period late. A late
///      charge moves the schedule to its due date, not its own, so the next
///      on-time charge still fits. Among several due charges in a cycle, the
///      one closest to the due date wins, so a same-priced purchase a few
///      days off can't push the real charge out.
///    - Bill-like: within ±25% of the member the walk is at, or the same bill
///      at a new price (within 2×, on time, and repeated one period later at
///      ±25%, so the first new-price charge joins a cycle late).
///
///    A recurring with a single member has no measured cadence yet, so its
///    next charge joins when it lands one period of any cadence later (on
///    time); after that the measured schedule applies.
pub fn select_confirmed_attachments(
    recurring: &ConfirmedRecurringSnapshot,
    candidates: &[RecurringCandidate],
    claimed: &HashSet<String>,
    group: Option<&[String]>,
    active_keys: &HashSet<String>,
) -> Vec<String> {
    let key = recurring.merchant_key.as_str();
    // Enrichment can name a merchant something else, or nothing, from one
    // charge to the next, so a bank description that names this merchant also
    // counts. Only for a key that came from a merchant name and has more than
    // one word: a key formed from a description, or a single word, also
    // matches whatever else bills through it. A key formed from a description
    // still takes a charge whose description is exactly the key once
    // enrichment names its merchant, if that name is part of the description:
    // the merchant it already named, not something else billed through it. A
    // charge whose own key is another active recurring's stays with that one.
    let describable = key.contains(' ')
        && recurring.members.iter().any(|m| {
            m.merchant_name.as_deref().is_some_and(|name| !name.is_empty() && normalize_merchant_name(name) == key)
        });
    let belongs = |c: &RecurringCandidate| {
        let own = c.merchant_key();
        if own == key {
            return true;
        }
        let Some(name) = c.name.as_deref().filter(|name| !name.is_empty()) else { return false };
        if active_keys.contains(&own) {
            return false;
        }
        if describable {
            description_names(name, key)
        } else {
            normalize_merchant_name(name) == key && key_holds(key, &own)
        }
    };
    let candidate_by_id: HashMap<&str, &RecurringCandidate> = candidates.iter().map(|c| (c.transaction_id.as_str(), c)).collect();
    let member_ids: HashSet<&str> = recurring.members.iter().map(|m| m.transaction_id.as_str()).collect();
    let group_ids: &[String] = group.unwrap_or(&[]);
    let same_stream = group_ids.iter().any(|id| member_ids.contains(id.as_str()));
    let mut taken: HashSet<&str> = claimed.iter().map(String::as_str).collect();
    taken.extend(recurring.excluded.iter().map(String::as_str));
    let from_group: Vec<&RecurringCandidate> = if same_stream {
        group_ids.iter().filter(|id| !taken.contains(id.as_str())).filter_map(|id| candidate_by_id.get(id.as_str()).copied()).collect()
    } else {
        Vec::new()
    };
    taken.extend(from_group.iter().map(|c| c.transaction_id.as_str()));
    let mut members: Vec<&RecurringCandidate> = recurring
        .members
        .iter()
        .chain(from_group.iter().copied())
        .filter(|m| !is_zero(m.amount) && is_valid_date(&m.date))
        .collect();
    sort_by_date(&mut members);
    let bills = bill_members(&members);
    let Some(mut most_recent) = bills.last().copied() else { return Vec::new() };

    let mut eligible: Vec<&RecurringCandidate> = candidates
        .iter()
        .filter(|c| {
            !is_zero(c.amount)
                && (c.amount < 0.0) == recurring.is_income
                && !taken.contains(c.transaction_id.as_str())
                && is_valid_date(&c.date)
                && c.date > most_recent.date
                && belongs(c)
        })
        .collect();
    sort_by_date(&mut eligible);

    let mut attached: Vec<&RecurringCandidate> = Vec::new();
    let mut schedule = most_recent.date.clone();
    loop {
        let known: Vec<&RecurringCandidate> = bills.iter().chain(attached.iter()).copied().collect();
        let measured = if known.len() >= 2 { measured_spec(&known, &recurring.cadence) } else { None };
        if known.len() >= 2 && measured.is_none() {
            break;
        }

        // Where `date` falls on the schedule from `from`, or `None` if it isn't
        // due: at most `late` days late, never more than tolerance early.
        let due = |from: &str, date: &str, late: f64| -> Option<Timing> {
            let gap = days_between(from, date);
            if let Some(measured) = measured {
                let periods = math_round(gap / measured.days).max(1.0);
                let offset = gap - periods * measured.days;
                return (offset >= -measured.tolerance_days && offset <= late).then_some(Timing {
                    periods,
                    offset,
                    spec: measured,
                });
            }
            // One member: no cadence to go by yet, so take a charge one period
            // of any cadence later.
            CADENCE_SPECS.iter().find_map(|spec| {
                let offset = gap - spec.days;
                (offset.abs() <= spec.tolerance_days).then_some(Timing { periods: 1.0, offset, spec })
            })
        };
        let late_allowance = measured.map(|measured| measured.tolerance_days.max(measured.days / 2.0)).unwrap_or(0.0);

        let mut best: Option<(&RecurringCandidate, Timing)> = None;
        for (i, c) in eligible.iter().enumerate() {
            if c.date <= most_recent.date {
                continue;
            }
            let Some(timing) = due(&schedule, &c.date, late_allowance) else { continue };
            let on_time = timing.offset.abs() <= timing.spec.tolerance_days;
            let same_bill = amount_within(c.amount, most_recent.amount, AMOUNT_TOLERANCE_RATIO);
            let factor = c.amount.abs() / most_recent.amount.abs();
            let repriced = !same_bill
                && on_time
                && (1.0 / REPRICE_MAX_FACTOR..=REPRICE_MAX_FACTOR).contains(&factor)
                && eligible[i + 1..].iter().any(|next| {
                    let gap = days_between(&c.date, &next.date);
                    (gap - timing.spec.days).abs() <= timing.spec.tolerance_days
                        && amount_within(next.amount, c.amount, AMOUNT_TOLERANCE_RATIO)
                });
            if !same_bill && !repriced {
                continue;
            }
            let better = match &best {
                None => true,
                Some((_, held)) => {
                    timing.periods < held.periods || (timing.periods == held.periods && timing.offset.abs() < held.offset.abs())
                }
            };
            if better {
                best = Some((c, timing));
            }
        }
        let Some((charge, timing)) = best else { break };
        attached.push(charge);
        most_recent = charge;
        // A late charge keeps the schedule on its due date, so the next
        // on-time charge still fits.
        schedule = if timing.offset.abs() > timing.spec.tolerance_days {
            add_days(&schedule, timing.periods * timing.spec.days)
        } else {
            charge.date.clone()
        };
    }

    let mut picked: Vec<&RecurringCandidate> = from_group.into_iter().chain(attached).collect();
    sort_by_date(&mut picked);
    picked.into_iter().map(|c| c.transaction_id.clone()).collect()
}

/// `Number(value)` for a column value.
pub(super) fn number_of(value: Option<&Json>) -> f64 {
    match value {
        None => f64::NAN,
        Some(Json::Null) => 0.0,
        Some(Json::Bool(b)) => f64::from(u8::from(*b)),
        Some(Json::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Json::String(s)) => crate::js::to_number(s),
        Some(_) => f64::NAN,
    }
}

/// A text column, `None` when null.
fn text_of(row: &Obj, column: &str) -> Option<String> {
    row.get(column).and_then(|value| value.as_str()).map(str::to_string)
}

/// `(row.date as string).slice(0, 10)`.
fn date_of(row: &Obj) -> String {
    str_of(row, "date").chars().take(10).collect()
}

/// Whether a confirmed, live transfer pair of the transaction's owner names
/// it on either side. An `OR` over the two columns has no single index, so
/// each side is probed through its own.
fn half_of_a_confirmed_transfer() -> Expr {
    let side = |index: &str| {
        exists(
            Query::table(TRANSACTION_PAIRS)
                .alias("tp")
                .index(index, KeyRange::eq([col("t.transaction_id")]))
                .filter(all([
                    col("tp.user_id").eq(col("t.user_id")),
                    live_in("tp"),
                    col("tp.status").eq("confirmed"),
                ])),
        )
    };
    side("idx_transaction_pairs_transaction_id_a")
        .or(side("idx_transaction_pairs_transaction_id_b"))
}

async fn fetch_candidates(
    user_id: &str,
    executor: &dyn Executor,
) -> anyhow::Result<Vec<RecurringCandidate>> {
    // Mirrors the transfer engine's candidate hygiene: hidden accounts are
    // duplicate-data views (their transactions mirror a visible account), and
    // confirmed transfer halves are inter-account money movement, not bills or
    // income: a monthly savings transfer would otherwise read as a recurring
    // "bill". The join to accounts has no owner or soft-delete condition, on
    // purpose. Ids are ordered by their bytes, the order the database keeps
    // text in.
    let owner = transaction::TABLE.value(USER_ID, &json!(user_id))?;
    let candidates = Query::table(TRANSACTIONS)
        .alias("t")
        .index(
            "idx_transactions_user_id_transaction_id",
            KeyRange::eq([val(owner)]),
        )
        .join(Query::table(ACCOUNTS).alias("a").key([col("t.account_id")]))
        .filter(all([
            live_in("t"),
            coalesce([col("t.pending"), val(false)]).eq(false),
            col("t.amount").ne(0),
            coalesce([col("a.hide"), val(false)]).eq(false),
            half_of_a_confirmed_transfer().not(),
        ]))
        .select("transaction_id", col("t.transaction_id"))
        .select("amount", col("t.amount"))
        .select("date", col("t.date").cast(Type::Text))
        .select("merchant_name", col("t.merchant_name"))
        .select("name", col("t.name"))
        .order_by(col("t.transaction_id"));
    let result = executor.query(candidates).await?;
    Ok(result
        .rows
        .iter()
        .map(|row| RecurringCandidate {
            transaction_id: str_of(row, "transaction_id").to_string(),
            amount: number_of(row.get("amount")),
            date: date_of(row),
            merchant_name: text_of(row, "merchant_name"),
            name: text_of(row, "name"),
        })
        .collect())
}

/// Resolve recurring members straight from transactions rather than from the
/// candidate list: a member added by hand can sit outside candidacy (hidden
/// account, later paired as a transfer) and still marks how far the recurring
/// has collected.
async fn fetch_members(
    user_id: &str,
    transaction_ids: &[String],
    executor: &dyn Executor,
) -> anyhow::Result<Vec<RecurringCandidate>> {
    let table = &transaction::TABLE;
    // Each id once, as `= ANY($2)` matched each row once.
    let ids: IndexSet<&String> = transaction_ids.iter().collect();
    let keys = ids
        .into_iter()
        .map(|id| Ok([val(table.value(TRANSACTION_ID, &json!(id))?)]))
        .collect::<anyhow::Result<Vec<_>>>()?;
    let members = Query::table(TRANSACTIONS)
        .alias("t")
        .keys(keys)
        .filter(
            col("t.user_id")
                .eq(val(table.value(USER_ID, &json!(user_id))?))
                .and(live_in("t")),
        )
        .select("transaction_id", col("t.transaction_id"))
        .select("amount", col("t.amount"))
        .select("date", col("t.date").cast(Type::Text))
        .select("merchant_name", col("t.merchant_name"));
    let result = executor.query(members).await?;
    Ok(result
        .rows
        .iter()
        .map(|row| RecurringCandidate {
            transaction_id: str_of(row, "transaction_id").to_string(),
            amount: number_of(row.get("amount")),
            date: date_of(row),
            merchant_name: text_of(row, "merchant_name"),
            name: None,
        })
        .collect())
}

fn same_id_set(a: &[String], b: &[String]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let set_b: HashSet<&str> = b.iter().map(String::as_str).collect();
    a.iter().all(|id| set_b.contains(id.as_str()))
}

/// The ids a recurring's list `column` holds.
fn ids_of(row: &Row, column: &str) -> Vec<String> {
    row.get(column)
        .and_then(|ids| ids.as_array())
        .map(|ids| ids.iter().filter_map(|id| id.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

/// `recurring.transaction_ids`.
fn transaction_ids_of(row: &Row) -> Vec<String> {
    ids_of(row, TRANSACTION_IDS)
}

/// `recurring.excluded_transaction_ids`: the charges the user took out of it.
fn excluded_ids_of(row: &Row) -> Vec<String> {
    ids_of(row, EXCLUDED_TRANSACTION_IDS)
}

/// `${merchant_key}::${is_income}`.
fn reconcile_key(merchant_key: &str, is_income: bool) -> String {
    format!("{merchant_key}::{is_income}")
}

fn row_key(row: &Row) -> String {
    reconcile_key(str_of(row, MERCHANT_KEY), row.get(IS_INCOME) == Some(&Json::Bool(true)))
}

/// What one user's run did.
struct UserRun {
    suggested: i64,
    attached: i64,
    groups_detected: usize,
}

/// The user's live recurrings none of whose members is a live transaction of
/// theirs: ghosts, all of their members soft-deleted.
fn stale_recurrings(user_id: &str) -> anyhow::Result<Query> {
    let owner = recurring::TABLE.value(USER_ID, &json!(user_id))?;
    // No way in named: the server looks each member up by primary key (the
    // list is the same for every row the subquery reads), where naming the
    // owner's index would read all of the user's transactions per recurring.
    let a_live_member = exists(
        Query::table(TRANSACTIONS)
            .alias("t")
            .planned()
            .filter(all([
                col("t.user_id").eq(val(owner.clone())),
                col("t.transaction_id").in_list(col(&format!("r.{TRANSACTION_IDS}"))),
                live_in("t"),
            ])),
    );
    Ok(Query::table(RECURRINGS)
        .alias("r")
        .index("idx_recurrings_user_id_updated", KeyRange::eq([val(owner)]))
        .filter(live_in("r").and(a_live_member.not())))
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

/// One user's run, inside the exclusive transaction the caller opened: the
/// database's only writer, so a manual `create_recurring` or another run
/// cannot interleave with it.
async fn detect_for_user(client: &dyn Executor, user_id: &str) -> anyhow::Result<UserRun> {
    // Stale cleanup: a recurring whose members are ALL soft-deleted is a
    // ghost; soft-delete it so it stops rendering and stops claiming nothing.
    let stale_cleanup = client
        .update(
            Update::rows(stale_recurrings(user_id)?)
                .set(IS_DELETED, true)
                .set(UPDATED, now()),
        )
        .await?;
    let cleaned = stale_cleanup.row_count.unwrap_or(0);
    if cleaned > 0 {
        logger::info("Cleaned stale recurrings", Some(&ctx! { "userId": user_id, "count": cleaned }));
    }

    let candidates = fetch_candidates(user_id, client).await?;
    let groups = detect_recurring_groups(&candidates, JsDate::now());

    let rows = recurring::TABLE
        .query(filters! { USER_ID => user_id }, SearchFilters { exclude_deleted: Some(false), ..Default::default() }, Some(client))
        .await?;
    let existing: Vec<&Row> = rows.iter().filter(|r| !truthy_opt(r.get(IS_DELETED))).collect();
    let existing_by_key: HashMap<String, &Row> = existing.iter().map(|r| (row_key(r), *r)).collect();
    let deleted_by_key: HashMap<String, &Row> =
        rows.iter().filter(|r| truthy_opt(r.get(IS_DELETED))).map(|r| (row_key(r), r)).collect();

    // Charges already in an active recurring, and those recurrings' keys.
    let active: Vec<&Row> = existing.iter().copied().filter(|r| str_of(r, STATUS) != "dismissed").collect();
    let mut claimed: HashSet<String> = active.iter().flat_map(|r| transaction_ids_of(r)).collect();
    let active_keys: HashSet<String> = active.iter().map(|r| str_of(r, MERCHANT_KEY).to_string()).collect();

    let mut suggested = 0;
    let mut attached = 0;
    // Confirmed: attach each new charge. Runs per row rather than per group,
    // so a merchant whose history no longer qualifies (one late charge, a
    // price change, a stray purchase), or a manual recurring that never did,
    // keeps collecting. Runs before the groups are reconciled, so a charge it
    // collects under another merchant key, one its description names, isn't
    // first taken by a new suggestion for that key. A row revived below isn't
    // in `existing`; it takes only the charges left, and collects from the
    // next run on.
    let confirmed: Vec<&Row> = existing.iter().copied().filter(|r| str_of(r, STATUS) == "confirmed").collect();
    if !confirmed.is_empty() {
        let all_member_ids: Vec<String> = confirmed.iter().flat_map(|r| transaction_ids_of(r)).collect();
        let members = fetch_members(user_id, &all_member_ids, client).await?;
        let member_by_id: HashMap<&str, &RecurringCandidate> = members.iter().map(|m| (m.transaction_id.as_str(), m)).collect();
        let group_by_key: HashMap<String, &DetectedRecurringGroup> =
            groups.iter().map(|g| (reconcile_key(&g.merchant_key, g.is_income), g)).collect();
        for row in confirmed {
            let is_income = row.get(IS_INCOME) == Some(&Json::Bool(true));
            let snapshot = ConfirmedRecurringSnapshot {
                merchant_key: str_of(row, MERCHANT_KEY).to_string(),
                is_income,
                cadence: str_of(row, CADENCE).to_string(),
                members: transaction_ids_of(row).iter().filter_map(|id| member_by_id.get(id.as_str()).map(|m| (*m).clone())).collect(),
                excluded: excluded_ids_of(row),
            };
            let group = group_by_key.get(&row_key(row)).map(|g| g.transaction_ids.as_slice());
            let fresh = select_confirmed_attachments(&snapshot, &candidates, &claimed, group, &active_keys);
            if fresh.is_empty() {
                continue;
            }
            let recurring_id = str_of(row, RECURRING_ID);
            // Appended as they are, without looking: `||` keeps an id that is
            // already there a second time.
            let table = &recurring::TABLE;
            let append = Update::table(RECURRINGS)
                .key([val(table.value(RECURRING_ID, &json!(recurring_id))?)])
                .set(
                    TRANSACTION_IDS,
                    col(TRANSACTION_IDS)
                        .list_concat(val(table.value(TRANSACTION_IDS, &json!(fresh))?)),
                )
                .set(UPDATED, now());
            client.update(append).await?;
            // New charges take the recurring's default label.
            label_confirmed_recurring(client, user_id, recurring_id, Some(fresh.as_slice())).await?;
            attached += fresh.len() as i64;
            claimed.extend(fresh);
        }
    }

    for group in &groups {
        let key = reconcile_key(&group.merchant_key, group.is_income);

        let Some(row) = existing_by_key.get(&key) else {
            // The unique key also covers soft-deleted rows: a merchant whose
            // recurring was cascade-deleted revives that row with the new
            // charges and its status, name and default label as they were, so
            // a dismissal still holds and a confirmed recurring carries on.
            // Either way it takes only charges no active recurring holds, as
            // attaching does, and a suggestion still needs enough of them.
            let revives_confirmed = deleted_by_key.get(&key).is_some_and(|row| str_of(row, STATUS) == "confirmed");
            let excluded = deleted_by_key.get(&key).map(|row| excluded_ids_of(row)).unwrap_or_default();
            let ids: Vec<String> =
                group.transaction_ids.iter().filter(|id| !claimed.contains(*id) && !excluded.contains(id)).cloned().collect();
            if ids.is_empty() || (!revives_confirmed && ids.len() < MIN_OCCURRENCES) {
                continue;
            }
            // A row already there for the merchant is touched only if it is a
            // tombstone, revived with its old status; otherwise the condition
            // declines the update and nothing comes back.
            let table = &recurring::TABLE;
            let value = |column: &str, value: Json| table.value(column, &value);
            let suggestion = Insert::into(RECURRINGS)
                .set(
                    RECURRING_ID,
                    val(value(
                        RECURRING_ID,
                        json!(uuid::Uuid::new_v4().to_string()),
                    )?),
                )
                .set(USER_ID, val(value(USER_ID, json!(user_id))?))
                .set(
                    MERCHANT_KEY,
                    val(value(MERCHANT_KEY, json!(group.merchant_key))?),
                )
                .set(
                    MERCHANT_NAME,
                    val(value(MERCHANT_NAME, json!(group.merchant_name))?),
                )
                .set(CADENCE, val(value(CADENCE, json!(group.cadence))?))
                .set(IS_INCOME, val(value(IS_INCOME, json!(group.is_income))?))
                .set(STATUS, "suggested")
                .set(TRANSACTION_IDS, val(value(TRANSACTION_IDS, json!(ids))?))
                .on_conflict_update(&merchant_direction_key()?)
                .update_excluded([CADENCE, TRANSACTION_IDS])
                .update(IS_DELETED, false)
                .update(UPDATED, now())
                .update_where(col(IS_DELETED).eq(true))
                .returning([RECURRING_ID, STATUS]);
            let inserted = client.insert(suggestion).await?;
            if let Some(revived) = inserted.rows.first() {
                let status = str_of(revived, STATUS);
                if status != "dismissed" {
                    claimed.extend(ids.iter().cloned());
                }
                if status == "suggested" {
                    suggested += 1;
                }
                if status == "confirmed" {
                    label_confirmed_recurring(client, user_id, str_of(revived, RECURRING_ID), Some(ids.as_slice())).await?;
                    attached += ids.len() as i64;
                }
            }
            continue;
        };

        let status = str_of(row, STATUS);
        if status == "dismissed" {
            continue;
        }

        if status == "suggested" {
            // Refresh membership when the detected set changed (new charges
            // arrived, or deleted ones fell out of candidacy). No UPDATE when
            // identical: that avoids `updated` churn that would spam delta
            // syncs with no-op bumps. The name is left alone: the user may
            // have renamed the suggestion. A charge another active recurring
            // holds stays there, and one the user took out stays out.
            let held = transaction_ids_of(row);
            let excluded = excluded_ids_of(row);
            let ids: Vec<String> = group
                .transaction_ids
                .iter()
                .filter(|id| (!claimed.contains(*id) || held.contains(id)) && !excluded.contains(id))
                .cloned()
                .collect();
            if !same_id_set(&held, &ids) {
                let table = &recurring::TABLE;
                let refresh = Update::table(RECURRINGS)
                    .key([val(
                        table.value(RECURRING_ID, &json!(str_of(row, RECURRING_ID)))?
                    )])
                    .set(
                        TRANSACTION_IDS,
                        val(table.value(TRANSACTION_IDS, &json!(ids))?),
                    )
                    .set(CADENCE, val(table.value(CADENCE, &json!(group.cadence))?))
                    .set(UPDATED, now());
                client.update(refresh).await?;
            }
            claimed.extend(ids);
            continue;
        }
    }

    Ok(UserRun {
        suggested,
        attached,
        groups_detected: groups.len(),
    })
}

/// Background job that scans settled transactions and suggests recurrings.
///
/// Per user (in an exclusive transaction, which serializes it against manual
/// `create_recurring` calls and concurrent detection runs):
///   1. Cascade-soft-delete recurrings whose members are all soft-deleted
///      (mirrors the transfer engine's stale-pair cleanup).
///   2. Group candidates with `detect_recurring_groups`.
///   3. For each confirmed recurring, append the charges
///      `select_confirmed_attachments` picks: its merchant's detected group
///      when that holds one of its members, plus new charges due on its
///      schedule. This is how a confirmed recurring collects each new charge.
///   4. For each group, reconcile against the existing row for
///      (merchant_key, is_income), with the charges step 3 left:
///        - none → INSERT a suggestion, or revive the key's soft-deleted row
///          keeping its status (a confirmed one takes only unclaimed charges)
///        - dismissed → skip (the denylist: the user said "no" to this
///          merchant group, not "these transactions can never recur")
///        - suggested → refresh transaction_ids when the set changed
///        - confirmed → done in step 3
pub async fn run_recurring_detection() -> anyhow::Result<()> {
    logger::info("Recurring-detection job started", None);

    let mut total_users = 0i64;
    let mut total_suggested = 0i64;
    let mut total_attached = 0i64;

    match user::TABLE.query(Vec::new(), SearchFilters::default(), None).await {
        Ok(users) => {
            for user in &users {
                let user_id = str_of(user, USER_ID).to_string();
                let run = {
                    let user_id = user_id.clone();
                    with_transaction(|client| {
                        Box::pin(async move { detect_for_user(client, &user_id).await })
                    })
                    .await
                };
                match run {
                    Ok(run) => {
                        total_users += 1;
                        total_suggested += run.suggested;
                        total_attached += run.attached;
                        if run.suggested > 0 || run.attached > 0 {
                            logger::info(
                                "Updated recurrings for user",
                                Some(&ctx! {
                                    "userId": user_id,
                                    "suggested": run.suggested,
                                    "attached": run.attached,
                                    "groupsDetected": run.groups_detected,
                                }),
                            );
                        }
                    }
                    Err(error) => {
                        logger::error(
                            "Recurring detection failed for user",
                            Some(&ctx! { "userId": user_id }),
                            Some(&error),
                        );
                    }
                }
            }
        }
        Err(error) => {
            logger::error("Recurring-detection job failed to fetch users", None, Some(&error));
        }
    }

    logger::info(
        "Recurring-detection job completed",
        Some(&ctx! {
            "usersProcessed": total_users,
            "recurringsSuggested": total_suggested,
            "chargesAttached": total_attached,
        }),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> JsDate {
        JsDate::parse("2026-10-15T12:00:00Z")
    }

    fn txn(id: &str, date: &str, amount: f64, merchant: Option<&str>, name: &str) -> RecurringCandidate {
        RecurringCandidate {
            transaction_id: id.to_string(),
            amount,
            date: date.to_string(),
            merchant_name: merchant.map(str::to_string),
            name: Some(name.to_string()),
        }
    }

    /// A charge named `merchant` both ways.
    fn charge(id: &str, date: &str, amount: f64, merchant: &str) -> RecurringCandidate {
        txn(id, date, amount, Some(merchant), merchant)
    }

    /// Monthly charges on the 15th, `count` of them ending Sep 2026, newest first.
    fn monthly(merchant: &str, count: usize, amount: f64) -> Vec<RecurringCandidate> {
        (0..count)
            .map(|i| {
                let month = 9 - i as i64;
                let (year, month) = if month >= 1 { (2026, month) } else { (2025, month + 12) };
                charge(&format!("{merchant}-{i}"), &format!("{year}-{month:02}-15"), amount, merchant)
            })
            .collect()
    }

    fn ids(groups: &[DetectedRecurringGroup]) -> Vec<Vec<String>> {
        groups.iter().map(|g| g.transaction_ids.clone()).collect()
    }

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn normalizes_merchant_names() {
        assert_eq!(normalize_merchant_name("NETFLIX.COM"), "netflix");
        assert_eq!(normalize_merchant_name("Netflix 8665795717"), "netflix");
        assert_eq!(normalize_merchant_name("7-Eleven"), "7 eleven");
        assert_eq!(normalize_merchant_name("Comcast"), "comcast");
        assert_eq!(normalize_merchant_name("Hulu LLC"), "hulu llc");
        assert_eq!(normalize_merchant_name("Manual DB-Bkrg 07/03"), "manual db bkrg");
        assert_eq!(normalize_merchant_name("Manual DB-Bkrg 10/03"), "manual db bkrg");
        assert_eq!(normalize_merchant_name("Utility 03/15/26"), "utility");
        assert_eq!(normalize_merchant_name("24/7 Fitness"), "24 7 fitness");
        assert_eq!(normalize_merchant_name("Shop 13/40"), "shop 13 40");
        assert_eq!(normalize_merchant_name("Shop 1/2"), "shop 1 2");
    }

    #[test]
    fn normalizes_the_way_javascript_patterns_do() {
        // Only ASCII digits make a date or a long digit run.
        assert_eq!(normalize_merchant_name("Café ٠١٢٣٤٥"), "café ٠١٢٣٤٥");
        assert_eq!(normalize_merchant_name("Shop 123456 net"), "shop");
        // A date glued to a letter has no word boundary before it.
        assert_eq!(normalize_merchant_name("x07/03"), "x07 03");
        // The BOM and the no-break space are white space; the next-line control is not.
        assert_eq!(normalize_merchant_name("a\u{FEFF}b\u{A0}c\u{85}d"), "a b c d");
        assert_eq!(normalize_merchant_name("COM"), "com");
        assert_eq!(normalize_merchant_name("..."), "");
        // Lowercasing is Unicode's: a final sigma, and a dotted capital I's combining dot as punctuation.
        assert_eq!(normalize_merchant_name("ΣΑΣ"), "σας");
        assert_eq!(normalize_merchant_name("İstanbul"), "i stanbul");
        // A partial year leaves the month and day as the date; an underscore is a word character.
        assert_eq!(normalize_merchant_name("07/03/202 x"), "202 x");
        assert_eq!(normalize_merchant_name("12/31/2026"), "");
        assert_eq!(normalize_merchant_name("a_07/03"), "a 07 03");
    }

    #[test]
    fn detects_a_monthly_bill() {
        let groups = detect_recurring_groups(&monthly("Netflix", 4, 15.99), now());
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].merchant_key, "netflix");
        assert_eq!(groups[0].merchant_name, "Netflix");
        assert_eq!(groups[0].cadence, "monthly");
        assert!(!groups[0].is_income);
        assert_eq!(groups[0].transaction_ids.len(), 4);
    }

    #[test]
    fn requires_at_least_three_occurrences() {
        assert!(detect_recurring_groups(&monthly("Netflix", 2, 15.99), now()).is_empty());
    }

    #[test]
    fn detects_income_separately_from_expenses() {
        let mut candidates: Vec<RecurringCandidate> = monthly("Employer", 4, -3000.0)
            .into_iter()
            .map(|t| RecurringCandidate { merchant_name: Some("Employer Inc".into()), name: Some("Employer Inc".into()), ..t })
            .collect();
        candidates.extend(monthly("Netflix", 4, 15.99));
        let groups = detect_recurring_groups(&candidates, now());
        assert_eq!(groups.len(), 2);
        assert_eq!(groups.iter().find(|g| g.is_income).map(|g| g.merchant_key.as_str()), Some("employer inc"));
        assert_eq!(groups.iter().find(|g| !g.is_income).map(|g| g.merchant_key.as_str()), Some("netflix"));
    }

    #[test]
    fn groups_noisy_merchant_name_variants() {
        let candidates: Vec<RecurringCandidate> = monthly("Netflix", 4, 15.99)
            .into_iter()
            .enumerate()
            .map(|(i, t)| RecurringCandidate {
                merchant_name: Some(if i == 3 { "Netflix 8665795717" } else { "NETFLIX.COM" }.into()),
                ..t
            })
            .collect();
        let groups = detect_recurring_groups(&candidates, now());
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].merchant_name, "NETFLIX.COM");
    }

    #[test]
    fn rejects_irregular_intervals() {
        let candidates = [
            charge("a", "2026-09-15", 15.99, "Netflix"),
            charge("b", "2026-09-20", 15.99, "Netflix"),
            charge("c", "2026-10-15", 15.99, "Netflix"),
        ];
        assert!(detect_recurring_groups(&candidates, now()).is_empty());
    }

    fn with_amounts(mut candidates: Vec<RecurringCandidate>, amounts: &[f64]) -> Vec<RecurringCandidate> {
        for (t, amount) in candidates.iter_mut().zip(amounts) {
            t.amount = *amount;
        }
        candidates
    }

    #[test]
    fn rejects_amounts_outside_a_quarter_of_the_median_and_tolerates_those_inside() {
        assert!(detect_recurring_groups(&with_amounts(monthly("Utility", 4, 1.0), &[50.0, 70.0, 36.0, 60.0]), now()).is_empty());
        assert_eq!(detect_recurring_groups(&with_amounts(monthly("Utility", 4, 1.0), &[50.0, 55.0, 48.0, 60.0]), now()).len(), 1);
    }

    #[test]
    fn leaves_a_one_off_charge_at_another_price_out_of_the_bill() {
        let candidates = with_amounts(monthly("Utility", 5, 15.99), &[15.99, 15.99, 15.99, 15.99, 100.0]);
        assert_eq!(
            ids(&detect_recurring_groups(&candidates, now())),
            vec![strings(&["Utility-3", "Utility-2", "Utility-1", "Utility-0"])]
        );
    }

    #[test]
    fn an_old_gap_or_mislabelled_charge_does_not_disqualify_the_recent_run() {
        let mut candidates: Vec<RecurringCandidate> = ["2025-03-16", "2025-04-14", "2025-05-16", "2025-06-16"]
            .iter()
            .enumerate()
            .map(|(i, date)| txn(&format!("old-{i}"), date, 2.99, Some("YouTube Premium"), "Netflix"))
            .collect();
        candidates.extend(
            ["2025-07-22", "2025-08-22", "2025-09-22", "2025-10-22", "2025-11-22"]
                .iter()
                .enumerate()
                .map(|(i, date)| txn(&format!("old-premium-{i}"), date, 22.99, Some("YouTube Premium"), "Netflix")),
        );
        candidates.extend(monthly("YouTube Premium", 4, 22.99));
        let groups = detect_recurring_groups(&candidates, now());
        assert_eq!(groups.iter().map(|g| g.cadence).collect::<Vec<_>>(), vec!["monthly"]);
        assert_eq!(
            ids(&groups),
            vec![strings(&["YouTube Premium-3", "YouTube Premium-2", "YouTube Premium-1", "YouTube Premium-0"])]
        );
    }

    #[test]
    fn a_run_that_leaves_earlier_charges_out_needs_four_occurrences() {
        let irregular: Vec<RecurringCandidate> = ["2026-01-03", "2026-01-20", "2026-03-02"]
            .iter()
            .enumerate()
            .map(|(i, date)| charge(&format!("early-{i}"), date, 20.0, "Corner Shop"))
            .collect();
        let run: Vec<RecurringCandidate> = ["2026-07-15", "2026-08-15", "2026-09-15"]
            .iter()
            .enumerate()
            .map(|(i, date)| charge(&format!("m-{i}"), date, 20.0, "Corner Shop"))
            .collect();
        assert!(detect_recurring_groups(&[irregular.clone(), run.clone()].concat(), now()).is_empty());
        assert_eq!(detect_recurring_groups(&run, now()).len(), 1);
        let fourth = charge("m-3", "2026-06-15", 20.0, "Corner Shop");
        let groups = detect_recurring_groups(&[irregular, vec![fourth], run].concat(), now());
        assert_eq!(ids(&groups), vec![strings(&["m-3", "m-0", "m-1", "m-2"])]);
    }

    #[test]
    fn a_price_rise_does_not_disqualify_the_bill() {
        let candidates: Vec<RecurringCandidate> = ["03", "04", "05", "06", "07", "08", "09"]
            .iter()
            .enumerate()
            .map(|(i, month)| charge(&format!("s-{month}"), &format!("2026-{month}-15"), if i < 4 { 10.0 } else { 15.0 }, "Streaming"))
            .collect();
        assert_eq!(
            ids(&detect_recurring_groups(&candidates, now())),
            vec![strings(&["s-04", "s-05", "s-06", "s-07", "s-08", "s-09"])]
        );
    }

    #[test]
    fn a_fee_keeps_losing_to_the_rent_when_the_rents_run_is_shorter() {
        let months = ["01", "02", "03", "04", "05", "06", "07", "08", "09"];
        let rent: Vec<RecurringCandidate> = months
            .iter()
            .map(|m| charge(&format!("rent-{m}"), &format!("2026-{m}-{}", if *m == "03" { "10" } else { "02" }), 3900.0, "Housing"))
            .collect();
        let fee: Vec<RecurringCandidate> =
            months.iter().map(|m| charge(&format!("fee-{m}"), &format!("2026-{m}-02"), 2.49, "Housing")).collect();
        assert_eq!(
            ids(&detect_recurring_groups(&[fee, rent].concat(), now())),
            vec![strings(&["rent-04", "rent-05", "rent-06", "rent-07", "rent-08", "rent-09"])]
        );
    }

    #[test]
    fn a_second_plan_at_twice_the_price_is_its_own_stream() {
        let months = ["06", "07", "08", "09"];
        let basic: Vec<RecurringCandidate> =
            months.iter().map(|m| charge(&format!("basic-{m}"), &format!("2026-{m}-01"), 10.0, "Phone")).collect();
        let family: Vec<RecurringCandidate> =
            months.iter().map(|m| charge(&format!("family-{m}"), &format!("2026-{m}-15"), 20.0, "Phone")).collect();
        assert_eq!(
            ids(&detect_recurring_groups(&[basic, family].concat(), now())),
            vec![strings(&["family-06", "family-07", "family-08", "family-09"])]
        );
    }

    #[test]
    fn earlier_charges_at_other_prices_also_call_for_a_fourth_occurrence() {
        let irregular: Vec<RecurringCandidate> = [("2026-01-03", 80.0), ("2026-02-20", 95.0), ("2026-04-09", 8.0), ("2026-05-01", 9.0)]
            .iter()
            .enumerate()
            .map(|(i, (date, amount))| charge(&format!("odd-{i}"), date, *amount, "Corner Shop"))
            .collect();
        let run: Vec<RecurringCandidate> = ["2026-07-15", "2026-08-15", "2026-09-15"]
            .iter()
            .enumerate()
            .map(|(i, date)| charge(&format!("m-{i}"), date, 25.0, "Corner Shop"))
            .collect();
        assert!(detect_recurring_groups(&[irregular, run].concat(), now()).is_empty());
    }

    #[test]
    fn a_fee_billed_beside_the_rent_never_displaces_it() {
        let rent = monthly("Housing", 4, 3900.0);
        let fee: Vec<RecurringCandidate> = monthly("Housing", 4, 2.49)
            .into_iter()
            .map(|t| RecurringCandidate { transaction_id: format!("fee-{}", t.transaction_id), ..t })
            .collect();
        assert_eq!(
            ids(&detect_recurring_groups(&[fee, rent].concat(), now())),
            vec![strings(&["Housing-3", "Housing-2", "Housing-1", "Housing-0"])]
        );
    }

    #[test]
    fn a_bonus_paid_on_payday_stays_out_of_the_paycheck_run() {
        let dates = ["2026-10-09", "2026-09-25", "2026-09-11", "2026-08-28"];
        let mut candidates: Vec<RecurringCandidate> =
            dates.iter().enumerate().map(|(i, date)| charge(&format!("pay-{i}"), date, -2500.0, "Employer Payroll")).collect();
        candidates.push(charge("bonus", dates[1], -11000.0, "Employer Payroll"));
        let groups = detect_recurring_groups(&candidates, now());
        assert_eq!(groups.iter().map(|g| (g.cadence, g.is_income)).collect::<Vec<_>>(), vec![("biweekly", true)]);
        assert_eq!(ids(&groups), vec![strings(&["pay-3", "pay-2", "pay-1", "pay-0"])]);
    }

    #[test]
    fn monthly_charges_keyed_with_their_posting_dates_group_as_one_merchant() {
        let candidates: Vec<RecurringCandidate> = monthly("x", 4, 15.99)
            .into_iter()
            .map(|t| {
                let name = format!("Manual DB-Bkrg {}/{}", &t.date[5..7], &t.date[8..10]);
                RecurringCandidate { merchant_name: None, name: Some(name), ..t }
            })
            .collect();
        let groups = detect_recurring_groups(&candidates, now());
        assert_eq!(
            groups.iter().map(|g| (g.merchant_key.as_str(), g.cadence, g.transaction_ids.len())).collect::<Vec<_>>(),
            vec![("manual db bkrg", "monthly", 4)]
        );
    }

    #[test]
    fn excludes_lapsed_groups() {
        let candidates: Vec<RecurringCandidate> = ["2026-04-15", "2026-03-15", "2026-02-15", "2026-01-15"]
            .iter()
            .enumerate()
            .map(|(i, date)| charge(&format!("old-{i}"), date, 15.99, "Netflix"))
            .collect();
        assert!(detect_recurring_groups(&candidates, now()).is_empty());
    }

    #[test]
    fn detects_weekly_cadence() {
        let candidates: Vec<RecurringCandidate> = ["2026-10-15", "2026-10-08", "2026-10-01", "2026-09-24"]
            .iter()
            .enumerate()
            .map(|(i, date)| charge(&format!("w-{i}"), date, 15.99, "Gym"))
            .collect();
        let groups = detect_recurring_groups(&candidates, now());
        assert_eq!(groups.iter().map(|g| g.cadence).collect::<Vec<_>>(), vec!["weekly"]);
    }

    #[test]
    fn skips_zero_amount_and_dateless_candidates_and_orders_oldest_first() {
        let mut candidates = monthly("Netflix", 3, 15.99);
        candidates.push(charge("z", "2026-09-15", 0.0, "Netflix"));
        candidates.push(charge("d", "not-a-date", 15.99, "Netflix"));
        let groups = detect_recurring_groups(&candidates, now());
        assert_eq!(ids(&groups), vec![strings(&["Netflix-2", "Netflix-1", "Netflix-0"])]);
    }

    #[test]
    fn today_is_the_utc_day_of_now() {
        // Weekly, last charge 2026-10-01: 14 days before the 15th still recurs, 15 days does not.
        let candidates: Vec<RecurringCandidate> = ["2026-10-01", "2026-09-24", "2026-09-17"]
            .iter()
            .enumerate()
            .map(|(i, date)| charge(&format!("w-{i}"), date, 9.0, "Gym"))
            .collect();
        let cadences = |groups: Vec<DetectedRecurringGroup>| groups.iter().map(|g| g.cadence).collect::<Vec<_>>();
        assert_eq!(cadences(detect_recurring_groups(&candidates, JsDate::parse("2026-10-15T23:59:00Z"))), vec!["weekly"]);
        assert_eq!(cadences(detect_recurring_groups(&candidates, JsDate::parse("2026-10-16T00:00:00Z"))), Vec::<&str>::new());
    }

    fn confirmed(members: Vec<RecurringCandidate>, merchant_key: &str, is_income: bool) -> ConfirmedRecurringSnapshot {
        ConfirmedRecurringSnapshot { merchant_key: merchant_key.into(), is_income, cadence: "monthly".into(), members, excluded: Vec::new() }
    }

    fn netflix(members: Vec<RecurringCandidate>) -> ConfirmedRecurringSnapshot {
        confirmed(members, "netflix", false)
    }

    fn nf(id: &str, date: &str) -> RecurringCandidate {
        charge(id, date, 15.99, "Netflix")
    }

    fn history() -> Vec<RecurringCandidate> {
        vec![nf("jul", "2026-07-15"), nf("aug", "2026-08-15"), nf("sep", "2026-09-15")]
    }

    fn claimed_by(recurrings: &[&ConfirmedRecurringSnapshot]) -> HashSet<String> {
        recurrings.iter().flat_map(|r| r.members.iter().map(|m| m.transaction_id.clone())).collect()
    }

    fn select(recurring: &ConfirmedRecurringSnapshot, candidates: &[RecurringCandidate]) -> Vec<String> {
        select_confirmed_attachments(recurring, candidates, &claimed_by(&[recurring]), None, &HashSet::new())
    }

    fn select_with_group(recurring: &ConfirmedRecurringSnapshot, candidates: &[RecurringCandidate], group: &[&str]) -> Vec<String> {
        select_confirmed_attachments(recurring, candidates, &claimed_by(&[recurring]), Some(&strings(group)), &HashSet::new())
    }

    /// Feeds charges in one per run, as the hourly job sees them settle.
    fn run_incrementally(recurring: &ConfirmedRecurringSnapshot, charges: &[RecurringCandidate]) -> Vec<String> {
        let mut members = recurring.members.clone();
        let mut pool: Vec<RecurringCandidate> = Vec::new();
        for c in charges {
            pool.push(c.clone());
            let current = ConfirmedRecurringSnapshot { members: members.clone(), ..recurring.clone() };
            let picked = select(&current, &pool);
            members.extend(pool.iter().filter(|p| picked.contains(&p.transaction_id)).cloned());
        }
        members
            .iter()
            .map(|m| m.transaction_id.clone())
            .filter(|id| !recurring.members.iter().any(|m| m.transaction_id == *id))
            .collect()
    }

    #[test]
    fn attaches_the_next_on_schedule_charge() {
        let recurring = netflix(history());
        assert_eq!(select(&recurring, &[history(), vec![nf("oct", "2026-10-15")]].concat()), strings(&["oct"]));
    }

    #[test]
    fn attaches_a_late_charge_and_the_on_time_one_after_it() {
        let recurring = netflix(history());
        assert_eq!(select(&recurring, &[nf("oct-late", "2026-10-27"), nf("nov", "2026-11-15")]), strings(&["oct-late", "nov"]));
    }

    #[test]
    fn attaches_the_charge_after_a_skipped_cycle() {
        assert_eq!(select(&netflix(history()), &[nf("nov", "2026-11-15")]), strings(&["nov"]));
    }

    #[test]
    fn attaches_a_price_change_once_the_new_price_repeats() {
        let recurring = netflix(history());
        let repriced = [charge("oct", "2026-10-15", 22.99, "Netflix"), charge("nov", "2026-11-15", 22.99, "Netflix")];
        assert_eq!(select(&recurring, &repriced[..1]), Vec::<String>::new());
        assert_eq!(select(&recurring, &repriced), strings(&["oct", "nov"]));
        let charges = [repriced.to_vec(), vec![charge("dec", "2026-12-15", 22.99, "Netflix")]].concat();
        assert_eq!(run_incrementally(&recurring, &charges), strings(&["oct", "nov", "dec"]));
    }

    #[test]
    fn leaves_late_or_too_large_repricings_for_a_manual_add() {
        let recurring = netflix(history());
        let late = [charge("oct-late", "2026-10-27", 22.99, "Netflix"), charge("nov-late", "2026-11-27", 22.99, "Netflix")];
        assert_eq!(select(&recurring, &late), Vec::<String>::new());
        let jump = [charge("oct", "2026-10-15", 39.99, "Netflix"), charge("nov", "2026-11-15", 39.99, "Netflix")];
        assert_eq!(select(&recurring, &jump), Vec::<String>::new());
    }

    #[test]
    fn skips_one_off_purchases_at_the_same_merchant() {
        let icloud = |id: &str, date: &str, amount: f64| charge(id, date, amount, "APPLE.COM");
        let recurring = confirmed(vec![icloud("aug", "2026-08-15", 2.99), icloud("sep", "2026-09-15", 2.99)], "apple", false);
        let candidates = [
            icloud("app", "2026-10-02", 49.99),
            icloud("movie", "2026-10-14", 5.49),
            icloud("oct", "2026-10-15", 2.99),
            icloud("app-again", "2026-11-03", 49.99),
        ];
        assert_eq!(select(&recurring, &candidates), strings(&["oct"]));
    }

    fn prime(id: &str, date: &str, amount: f64) -> RecurringCandidate {
        charge(id, date, amount, "Amazon")
    }

    #[test]
    fn a_same_priced_purchase_mid_cycle_neither_joins_nor_blocks_the_next_charge() {
        let recurring = confirmed(vec![prime("sep", "2026-09-01", 14.99)], "amazon", false);
        let candidates = [prime("order", "2026-09-20", 13.0), prime("oct", "2026-10-01", 14.99)];
        assert_eq!(run_incrementally(&recurring, &candidates), strings(&["oct"]));
    }

    #[test]
    fn off_schedule_purchases_stay_out_and_the_closest_to_the_due_date_wins() {
        let recurring = confirmed(vec![prime("aug", "2026-08-01", 14.99), prime("sep", "2026-09-01", 14.99)], "amazon", false);
        let candidates = [
            prime("book", "2026-09-12", 12.5),
            prime("charger", "2026-09-24", 17.0),
            prime("oct", "2026-10-01", 14.99),
            prime("cable", "2026-10-18", 15.0),
            prime("nov", "2026-11-01", 14.99),
        ];
        assert_eq!(select(&recurring, &candidates), strings(&["oct", "nov"]));
        assert_eq!(select(&recurring, &[prime("order", "2026-09-28", 14.0), prime("oct", "2026-10-01", 14.99)]), strings(&["oct"]));
        let drift = [
            prime("a", "2026-09-10", 18.0),
            prime("b", "2026-09-17", 22.0),
            prime("c", "2026-09-24", 27.0),
            prime("oct", "2026-10-01", 14.99),
        ];
        assert_eq!(select(&recurring, &drift), strings(&["oct"]));
    }

    #[test]
    fn a_qualifying_group_brings_in_history_and_late_synced_charges() {
        let recurring = netflix(vec![nf("oct", "2026-10-15")]);
        let candidates = [history(), vec![nf("oct", "2026-10-15")]].concat();
        let group = ["jul", "aug", "sep", "oct"];
        assert_eq!(select_with_group(&recurring, &candidates, &group), strings(&["jul", "aug", "sep"]));

        let h = history();
        let recurring = netflix(vec![h[0].clone(), h[2].clone(), nf("oct", "2026-10-15")]);
        assert_eq!(select_with_group(&recurring, &candidates, &group), strings(&["aug"]));

        let claimed: HashSet<String> = ["oct", "aug"].iter().map(|s| s.to_string()).collect();
        let recurring = netflix(vec![nf("oct", "2026-10-15")]);
        assert_eq!(
            select_confirmed_attachments(&recurring, &candidates, &claimed, Some(&strings(&group)), &HashSet::new()),
            strings(&["jul", "sep"])
        );
    }

    #[test]
    fn a_charge_taken_out_of_the_recurring_is_never_collected_again() {
        let excluding = |members: Vec<RecurringCandidate>, excluded: &[&str]| ConfirmedRecurringSnapshot {
            excluded: strings(excluded),
            ..netflix(members)
        };
        // Neither from its merchant's group…
        let recurring = excluding(vec![nf("oct", "2026-10-15")], &["aug"]);
        let candidates = [history(), vec![nf("oct", "2026-10-15")]].concat();
        assert_eq!(select_with_group(&recurring, &candidates, &["jul", "aug", "sep", "oct"]), strings(&["jul", "sep"]));
        // …nor on its schedule: the next charge after it still joins.
        let recurring = excluding(history(), &["oct"]);
        let charges = [nf("oct", "2026-10-15"), nf("nov", "2026-11-15")];
        assert_eq!(select(&recurring, &charges), strings(&["nov"]));
        assert_eq!(run_incrementally(&recurring, &charges), strings(&["nov"]));
        // Taken out of the latest place, it doesn't count as the latest member.
        let recurring = excluding(history()[..2].to_vec(), &["sep"]);
        assert_eq!(select(&recurring, &[nf("sep", "2026-09-15"), nf("oct", "2026-10-15")]), strings(&["oct"]));
    }

    #[test]
    fn a_group_billed_at_another_price_does_not_join() {
        let members = vec![
            charge("jul", "2026-07-15", 2.99, "Netflix"),
            charge("aug", "2026-08-15", 2.99, "Netflix"),
            charge("sep", "2026-09-15", 2.99, "Netflix"),
        ];
        let recurring = netflix(members.clone());
        let other: Vec<RecurringCandidate> =
            ["06", "07", "08", "09"].iter().map(|m| charge(&format!("plus-{m}"), &format!("2026-{m}-20"), 10.99, "Netflix")).collect();
        let candidates = [members, other].concat();
        let groups = detect_recurring_groups(&candidates, now());
        assert_eq!(ids(&groups), vec![strings(&["plus-06", "plus-07", "plus-08", "plus-09"])]);
        assert_eq!(
            select_confirmed_attachments(
                &recurring,
                &candidates,
                &claimed_by(&[&recurring]),
                Some(&groups[0].transaction_ids),
                &HashSet::new()
            ),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_single_transaction_manual_recurring_collects_later_charges() {
        let gym = |id: &str, date: &str| charge(id, date, 25.0, "Gym");
        let recurring = confirmed(vec![gym("w0", "2026-09-01")], "gym", false);
        let candidates = [gym("w1", "2026-09-08"), gym("w2", "2026-09-15"), gym("w3", "2026-09-22")];
        assert_eq!(select(&recurring, &candidates), strings(&["w1", "w2", "w3"]));
    }

    #[test]
    fn only_takes_unclaimed_same_merchant_same_direction_charges_after_the_latest_member() {
        let recurring = netflix(history());
        let other = confirmed(vec![nf("elsewhere", "2026-10-20")], "something else", false);
        let candidates = [
            history(),
            vec![
                nf("before", "2026-09-01"),
                nf("same-day", "2026-09-15"),
                charge("refund", "2026-10-01", -15.99, "Netflix"),
                charge("hulu", "2026-10-15", 15.99, "Hulu"),
                nf("elsewhere", "2026-10-20"),
                charge("noisy", "2026-10-15", 15.99, "NETFLIX.COM"),
            ],
        ]
        .concat();
        assert_eq!(
            select_confirmed_attachments(&recurring, &candidates, &claimed_by(&[&recurring, &other]), None, &HashSet::new()),
            strings(&["noisy"])
        );
    }

    fn bakery(id: &str, date: &str, merchant: Option<&str>, amount: f64) -> RecurringCandidate {
        txn(id, date, amount, merchant, &format!("POS PURCHASE 0412 CORNER BAKERY ANYTOWN {}", date[5..].replace('-', "/")))
    }

    fn weekly_bakery() -> ConfirmedRecurringSnapshot {
        ConfirmedRecurringSnapshot {
            merchant_key: "corner bakery".into(),
            is_income: false,
            cadence: "weekly".into(),
            members: vec![
                bakery("w1", "2026-09-21", Some("Corner Bakery"), 12.0),
                bakery("w2", "2026-09-28", Some("Corner Bakery"), 12.0),
                bakery("w3", "2026-10-05", Some("Corner Bakery"), 12.0),
            ],
            excluded: Vec::new(),
        }
    }

    #[test]
    fn a_charge_enrichment_renamed_joins_by_its_description() {
        let recurring = weekly_bakery();
        let renamed = bakery("w4", "2026-10-12", Some("Bakery Holdings Inc."), 12.0);
        assert_eq!(select(&recurring, &[recurring.members.clone(), vec![renamed.clone()]].concat()), strings(&["w4"]));
        let unnamed = bakery("w4", "2026-10-12", None, 12.0);
        assert_eq!(select(&recurring, &[unnamed]), strings(&["w4"]));
        let off_schedule = bakery("mid", "2026-10-08", Some("Bakery Holdings Inc."), 12.0);
        let other_bill = bakery("big", "2026-10-12", Some("Bakery Holdings Inc."), 80.0);
        assert_eq!(select(&recurring, &[off_schedule, other_bill]), Vec::<String>::new());
        let active: HashSet<String> = ["corner bakery", "bakery holdings inc"].iter().map(|s| s.to_string()).collect();
        assert_eq!(
            select_confirmed_attachments(&recurring, &[renamed], &claimed_by(&[&recurring]), None, &active),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_description_must_hold_the_whole_key_word_for_word() {
        let recurring = weekly_bakery();
        let described = |name: &str| txn(name, "2026-10-12", 12.0, Some("Bakery Holdings Inc."), name);
        assert_eq!(
            select(
                &recurring,
                &[
                    described("POS PURCHASE 0412 CORNER BAKERYSHOP ANYTOWN"),
                    described("POS THECORNER BAKERY ANYTOWN"),
                    described("POS CORNER STREET BAKERY ANYTOWN"),
                ]
            ),
            Vec::<String>::new()
        );
    }

    #[test]
    fn descriptions_bring_no_other_merchant_into_a_descriptor_key_or_a_one_word_key() {
        let descriptor = "APPLE.COM/BILL 866-712-7753 CA";
        let billed = |id: &str, date: &str, merchant: Option<&str>| txn(id, date, 9.99, merchant, descriptor);
        let recurring = ConfirmedRecurringSnapshot {
            merchant_key: normalize_merchant_name(descriptor),
            is_income: false,
            cadence: "monthly".into(),
            members: vec![billed("a1", "2026-07-15", None), billed("a2", "2026-08-15", None), billed("a3", "2026-09-15", None)],
            excluded: Vec::new(),
        };
        assert_eq!(select(&recurring, &[billed("music", "2026-10-15", Some("Apple Music"))]), Vec::<String>::new());
        let renamed = txn("oct", "2026-10-15", 15.99, Some("Streaming Co"), "RECURRING NETFLIX 0412");
        assert_eq!(select(&netflix(history()), &[renamed]), Vec::<String>::new());
    }

    fn housing(id: &str, date: &str, merchant: Option<&str>, amount: f64) -> RecurringCandidate {
        txn(id, date, amount, merchant, "Acme Housing Payment")
    }

    /// Keyed on its description: its charges had no merchant name.
    fn monthly_housing() -> ConfirmedRecurringSnapshot {
        let members = vec![
            housing("aug", "2026-08-02", None, 1200.0),
            housing("sep", "2026-09-02", None, 1210.0),
            housing("oct", "2026-10-02", None, 1205.0),
        ];
        confirmed(members, "acme housing payment", false)
    }

    #[test]
    fn a_description_key_keeps_its_charges_once_enrichment_names_their_merchant() {
        let recurring = monthly_housing();
        let named = |merchant: &str| housing("nov", "2026-11-02", Some(merchant), 1208.0);
        assert_eq!(select(&recurring, &[named("Acme")]), strings(&["nov"]));
        assert_eq!(select(&recurring, &[named("ACME HOUSING")]), strings(&["nov"]));
        assert_eq!(select(&recurring, &[named("Acme Rewards")]), Vec::<String>::new());
        assert_eq!(select(&recurring, &[named("Housing Acme")]), Vec::<String>::new());
        assert_eq!(select(&recurring, &[named("Pay")]), Vec::<String>::new());
        let longer = txn("nov", "2026-11-02", 1208.0, Some("Acme"), "Acme Housing Payment Protection");
        assert_eq!(select(&recurring, &[longer]), Vec::<String>::new());
        let off_schedule = housing("mid", "2026-10-20", Some("Acme"), 1208.0);
        let other_bill = housing("big", "2026-11-02", Some("Acme"), 5000.0);
        assert_eq!(select(&recurring, &[off_schedule, other_bill]), Vec::<String>::new());
        let active: HashSet<String> = ["acme housing payment", "acme"].iter().map(|s| s.to_string()).collect();
        assert_eq!(
            select_confirmed_attachments(&recurring, &[named("Acme")], &claimed_by(&[&recurring]), None, &active),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_small_charge_put_in_by_hand_does_not_stop_the_bill() {
        let fee = |id: &str, date: &str| housing(id, date, Some("Acme"), 2.5);
        let charges = [
            housing("nov", "2026-11-02", Some("Acme"), 1208.0),
            fee("dec-fee", "2026-12-02"),
            housing("dec", "2026-12-02", Some("Acme"), 1210.0),
        ];
        // Put in on the day the next bill lands, the bill that day still joins.
        let mut recurring = monthly_housing();
        recurring.members.push(fee("fee", "2026-11-02"));
        assert_eq!(select(&recurring, &charges), strings(&["nov", "dec"]));
        assert_eq!(run_incrementally(&recurring, &charges), strings(&["nov", "dec"]));
        // Put in mid-cycle, the schedule still runs from the bill.
        let mut recurring = monthly_housing();
        recurring.members.push(fee("fee", "2026-10-20"));
        assert_eq!(select(&recurring, &charges), strings(&["nov", "dec"]));
    }

    #[test]
    fn a_small_charge_put_in_by_hand_does_not_count_in_the_cadence() {
        // Monthly, with a fee halfway through a cycle: counted, it would make
        // the intervals look biweekly once the next bill joins.
        let rent = |id: &str, date: &str| housing(id, date, None, 1200.0);
        let fee = housing("fee", "2026-10-17", Some("Acme"), 2.5);
        let recurring = confirmed(vec![rent("sep", "2026-09-02"), rent("oct", "2026-10-02"), fee], "acme housing payment", false);
        let charges = [rent("nov", "2026-11-02"), rent("mid", "2026-11-16"), rent("dec", "2026-12-07")];
        assert_eq!(select(&recurring, &charges), strings(&["nov", "dec"]));
        assert_eq!(run_incrementally(&recurring, &charges), strings(&["nov", "dec"]));

        // Biweekly, stored monthly as a manual recurring is: counted, the fee
        // would leave the intervals on no cadence, and the stored one would
        // take over.
        let lesson = |id: &str, date: &str| charge(id, date, 100.0, "Acme Lessons");
        let members = vec![
            lesson("w1", "2026-09-01"),
            lesson("w2", "2026-09-15"),
            lesson("w3", "2026-09-29"),
            charge("fee", "2026-10-06", 2.5, "Acme Lessons"),
        ];
        let recurring = confirmed(members, "acme lessons", false);
        let charges = [lesson("w4", "2026-10-13"), lesson("w5", "2026-10-27")];
        assert_eq!(select(&recurring, &charges), strings(&["w4", "w5"]));
        assert_eq!(run_incrementally(&recurring, &charges), strings(&["w4", "w5"]));
    }

    #[test]
    fn a_price_put_in_by_hand_leads_when_higher_and_once_repeated_when_under_half() {
        let at = |id: &str, date: &str, amount: f64| charge(id, date, amount, "Netflix");
        let mut recurring = netflix(history());
        recurring.members.push(at("oct", "2026-10-15", 39.99));
        assert_eq!(select(&recurring, &[nf("nov-old", "2026-11-15"), at("nov", "2026-11-15", 39.99)]), strings(&["nov"]));

        let mut recurring = netflix(history());
        recurring.members.push(at("oct", "2026-10-15", 4.99));
        assert_eq!(select(&recurring, &[at("nov", "2026-11-15", 4.99)]), Vec::<String>::new());
        recurring.members.push(at("nov", "2026-11-15", 4.99));
        assert_eq!(select(&recurring, &[at("dec", "2026-12-15", 4.99)]), strings(&["dec"]));

        // Half the price is a new price, as auto-attach would take it.
        let recurring = netflix(vec![at("aug", "2026-08-15", 10.0), at("sep", "2026-09-15", 10.0), at("oct", "2026-10-15", 5.0)]);
        assert_eq!(select(&recurring, &[at("nov", "2026-11-15", 5.0)]), strings(&["nov"]));
    }

    #[test]
    fn every_repeated_price_counts_and_the_latest_is_the_bill() {
        // An intro price, then the full price put in by hand twice, a cycle
        // missed between: the intro charges still count in the cadence.
        let lesson = |id: &str, date: &str, amount: f64| charge(id, date, amount, "Acme Lessons");
        let members = vec![
            lesson("w1", "2026-08-04", 10.0),
            lesson("w2", "2026-08-18", 10.0),
            lesson("w3", "2026-09-01", 10.0),
            lesson("w4", "2026-09-15", 10.0),
            lesson("w5", "2026-09-29", 40.0),
            lesson("w7", "2026-10-27", 40.0),
        ];
        let recurring = confirmed(members, "acme lessons", false);
        assert_eq!(select(&recurring, &[lesson("w8", "2026-11-10", 40.0)]), strings(&["w8"]));

        // Two prices repeated, then a fee: it is under half the later price,
        // so it was put in by hand, though not under half the earlier one.
        let at = |id: &str, date: &str, amount: f64| charge(id, date, amount, "Netflix");
        let recurring = netflix(vec![
            at("jun", "2026-06-15", 15.99),
            at("jul", "2026-07-15", 15.99),
            at("aug", "2026-08-15", 39.99),
            at("sep", "2026-09-15", 39.99),
            at("fee", "2026-10-01", 10.0),
        ]);
        assert_eq!(select(&recurring, &[at("oct", "2026-10-15", 39.99)]), strings(&["oct"]));
    }

    #[test]
    fn matches_income_by_direction() {
        let pay = |id: &str, date: &str, amount: f64| charge(id, date, amount, "Employer Inc");
        let recurring = confirmed(vec![pay("sep", "2026-09-30", -3000.0)], "employer inc", true);
        assert_eq!(select(&recurring, &[pay("expense", "2026-10-15", 3000.0), pay("oct", "2026-10-31", -3000.0)]), strings(&["oct"]));
    }

    #[test]
    fn attaches_nothing_without_a_live_member_to_measure_from() {
        assert_eq!(
            select_confirmed_attachments(&netflix(Vec::new()), &[nf("oct", "2026-10-15")], &HashSet::new(), None, &HashSet::new()),
            Vec::<String>::new()
        );
    }

    #[test]
    fn an_unknown_stored_cadence_stops_collecting_once_measuring_fails() {
        // Two members whose interval matches no cadence: the stored cadence is the fallback, and an unknown one ends the walk.
        let mut recurring = netflix(vec![nf("a", "2026-08-01"), nf("b", "2026-08-25")]);
        recurring.cadence = "daily".into();
        assert_eq!(select(&recurring, &[nf("c", "2026-09-25")]), Vec::<String>::new());
        recurring.cadence = "monthly".into();
        assert_eq!(select(&recurring, &[nf("c", "2026-09-25")]), strings(&["c"]));
    }

    #[test]
    fn days_are_counted_and_added_in_local_time() {
        assert_eq!(add_days("2026-01-31", 30.44), "2026-03-02");
        assert_eq!(add_days("2026-12-25", 7.0), "2027-01-01");
        assert_eq!(days_between("2026-03-01", "2026-04-01"), 31.0);
        assert!(!is_valid_date("not-a-date"));
    }

    #[test]
    fn column_values_read_as_javascript_number_does() {
        assert_eq!(number_of(Some(&json!(3))), 3.0);
        assert_eq!(number_of(Some(&Json::Null)), 0.0);
        assert_eq!(number_of(Some(&json!("4.5"))), 4.5);
        assert!(number_of(None).is_nan());
    }

    // Against a real database (see `client::test_database`; skipped, passing,
    // without `TEST_DATABASE_URL`). Every test makes a user, accounts and
    // charges of its own, dated back from today, as a run reads the clock.

    use crate::server::database::client::{pool, test_database};
    use crate::server::database::models::common::{
        LABEL_BUDGET_ID, LABEL_CATEGORY_CONFIDENCE, LABEL_CATEGORY_ID,
    };
    use crate::server::database::models::{account, transaction_pair};

    /// The object a `json!` literal wrote.
    fn obj(value: Json) -> Obj {
        match value {
            Json::Object(map) => map,
            other => panic!("not an object: {other}"),
        }
    }

    fn new_id(prefix: &str) -> String {
        format!("{prefix}-{}", uuid::Uuid::new_v4().simple())
    }

    fn new_uuid() -> Json {
        json!(uuid::Uuid::new_v4().to_string())
    }

    /// The day `days` before today (UTC), as `YYYY-MM-DD`.
    fn days_ago(days: f64) -> String {
        let today: String = JsDate::now()
            .to_iso_string()
            .unwrap_or_default()
            .chars()
            .take(10)
            .collect();
        add_days(&today, -days)
    }

    async fn new_user() -> String {
        let row = user::TABLE
            .insert(
                &obj(json!({ "username": new_id("detect") })),
                Some(&[USER_ID]),
                false,
            )
            .await
            .unwrap()
            .unwrap();
        row[USER_ID].as_str().unwrap().to_string()
    }

    async fn new_account(owner: &str, hide: Json) -> String {
        let row = obj(json!({
            "account_id": new_id("acc"),
            "user_id": owner,
            "item_id": "item-1",
            "institution_id": "ins-1",
            "hide": hide,
        }));
        let inserted = account::TABLE
            .insert(&row, None, false)
            .await
            .unwrap()
            .unwrap();
        inserted["account_id"].as_str().unwrap().to_string()
    }

    /// A settled $15.99 Streamly charge of `owner` five days ago, `fields` over that.
    async fn new_charge(owner: &str, account_id: &str, fields: Json) -> String {
        let mut row = obj(json!({
            "transaction_id": new_id("tx"),
            "user_id": owner,
            "account_id": account_id,
            "amount": 15.99,
            "date": days_ago(5.0),
            "pending": false,
            "merchant_name": "Streamly",
            "name": "STREAMLY",
        }));
        row.extend(obj(fields));
        let inserted = transaction::TABLE
            .insert(&row, None, false)
            .await
            .unwrap()
            .unwrap();
        inserted[TRANSACTION_ID].as_str().unwrap().to_string()
    }

    /// Monthly Streamly charges `days` days ago, in that order.
    async fn new_charges(owner: &str, account_id: &str, days: &[f64]) -> Vec<String> {
        let mut ids = Vec::new();
        for day in days {
            ids.push(new_charge(owner, account_id, json!({ "date": days_ago(*day) })).await);
        }
        ids
    }

    async fn new_pair(owner: &str, a: &str, b: &str, status: &str, is_deleted: bool) {
        let row = obj(json!({
            "pair_id": new_uuid(),
            "user_id": owner,
            "transaction_id_a": a,
            "transaction_id_b": b,
            "status": status,
            "is_deleted": is_deleted,
        }));
        transaction_pair::TABLE
            .insert(&row, None, false)
            .await
            .unwrap();
    }

    /// A confirmed monthly recurring of `owner` with no members, `fields` over that.
    async fn new_recurring(owner: &str, fields: Json) -> String {
        let mut row = obj(json!({
            "recurring_id": new_uuid(),
            "user_id": owner,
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

    fn with_deleted() -> SearchFilters {
        SearchFilters {
            exclude_deleted: Some(false),
            ..Default::default()
        }
    }

    /// A recurring as stored, deleted or not.
    async fn stored(recurring_id: &str) -> Row {
        let rows = recurring::TABLE
            .query(
                filters! { RECURRING_ID => recurring_id },
                with_deleted(),
                None,
            )
            .await
            .unwrap();
        rows.into_iter()
            .next()
            .unwrap_or_else(|| panic!("no recurring {recurring_id}"))
    }

    /// Moves a recurring's `updated` into the past, so the test can tell whether a
    /// later write stamps it however soon after the last one that write comes.
    async fn backdate(recurring_id: &str) {
        let table = &recurring::TABLE;
        let key = val(table.value(table.primary_key, &json!(recurring_id)).unwrap());
        let at = val(table.value(UPDATED, &json!("2001-01-01T00:00:00.000Z")).unwrap());
        pool()
            .update(Update::table(table.name).key([key]).set(UPDATED, at))
            .await
            .unwrap();
    }

    /// The user's recurrings, deleted or not, by merchant key.
    async fn recurrings_of(owner: &str) -> HashMap<String, Row> {
        let rows = recurring::TABLE
            .query(filters! { USER_ID => owner }, with_deleted(), None)
            .await
            .unwrap();
        rows.into_iter()
            .map(|row| (str_of(&row, MERCHANT_KEY).to_string(), row))
            .collect()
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

    /// One run for `owner` as the job makes it: `(suggested, attached, groups detected)`.
    async fn detect_for(owner: &str) -> (i64, i64, usize) {
        let owner = owner.to_string();
        let run = with_transaction(|client| {
            Box::pin(async move { detect_for_user(client, &owner).await })
        })
        .await
        .unwrap();
        (run.suggested, run.attached, run.groups_detected)
    }

    #[test]
    fn candidates_are_the_owners_settled_visible_charges_that_are_not_confirmed_transfers() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (ann, bob) = (new_user().await, new_user().await);
            let (shown, unset, hidden) = (
                new_account(&ann, json!(false)).await,
                new_account(&ann, Json::Null).await,
                new_account(&ann, json!(true)).await,
            );
            let charge = new_charge(
                &ann,
                &shown,
                json!({ "date": "2026-03-05", "name": "STREAMLY 123" }),
            )
            .await;
            let mut kept = vec![
                charge.clone(),
                new_charge(
                    &ann,
                    &unset,
                    json!({ "pending": null, "merchant_name": null }),
                )
                .await,
                new_charge(&ann, &shown, json!({ "amount": -4.5 })).await,
            ];
            new_charge(&ann, &shown, json!({ "pending": true })).await;
            new_charge(&ann, &shown, json!({ "amount": 0 })).await;
            new_charge(&ann, &shown, json!({ "is_deleted": true })).await;
            new_charge(&ann, &hidden, json!({})).await;
            new_charge(&ann, &new_id("acc"), json!({})).await;
            new_charge(&bob, &shown, json!({})).await;
            // A live confirmed pair of hers takes both halves out; one that is
            // only suggested, deleted or someone else's does not.
            for (owner, status, is_deleted, out) in [
                (&ann, "confirmed", false, true),
                (&ann, "suggested", false, false),
                (&ann, "confirmed", true, false),
                (&bob, "confirmed", false, false),
            ] {
                let (a, b) = (
                    new_charge(&ann, &shown, json!({})).await,
                    new_charge(&ann, &shown, json!({ "amount": -15.99 })).await,
                );
                new_pair(owner, &a, &b, status, is_deleted).await;
                if !out {
                    kept.extend([a, b]);
                }
            }

            let candidates = fetch_candidates(&ann, pool()).await.unwrap();
            kept.sort();
            assert_eq!(
                candidates
                    .iter()
                    .map(|c| c.transaction_id.clone())
                    .collect::<Vec<_>>(),
                kept
            );
            let first = candidates
                .iter()
                .find(|c| c.transaction_id == charge)
                .unwrap();
            assert_eq!(
                (
                    first.amount,
                    first.date.as_str(),
                    first.merchant_name.as_deref(),
                    first.name.as_deref()
                ),
                (15.99, "2026-03-05", Some("Streamly"), Some("STREAMLY 123"))
            );
        })
    }

    #[test]
    fn a_run_retires_the_recurrings_none_of_whose_members_is_live() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (ann, bob) = (new_user().await, new_user().await);
            let account = new_account(&ann, json!(false)).await;
            let live = new_charge(&ann, &account, json!({})).await;
            let gone = new_charge(&ann, &account, json!({ "is_deleted": true })).await;
            let bobs = new_charge(&bob, &account, json!({})).await;
            let kept = new_recurring(&ann, json!({ "transaction_ids": [gone, live] })).await;
            // Stored as updated long ago, so a ghost the run retires shows it
            // was stamped, and one it skips shows it was not.
            let long_ago = "2001-01-01T00:00:00.000Z";
            let ghosts = [
                new_recurring(&ann, json!({ "transaction_ids": [gone], "updated": long_ago })).await,
                new_recurring(&ann, json!({ "status": "dismissed", "updated": long_ago })).await,
                new_recurring(
                    &ann,
                    json!({ "status": "suggested", "transaction_ids": [bobs], "updated": long_ago }),
                )
                .await,
            ];
            let retired = new_recurring(&ann, json!({ "transaction_ids": [gone], "is_deleted": true, "updated": long_ago })).await;
            let bobs_ghost = new_recurring(&bob, json!({ "transaction_ids": [gone] })).await;

            assert_eq!(detect_for(&ann).await, (0, 0, 0));
            for recurring in [&kept, &bobs_ghost] {
                assert_eq!(stored(recurring).await[IS_DELETED], json!(false));
            }
            for ghost in &ghosts {
                let row = stored(ghost).await;
                assert_eq!(row[IS_DELETED], json!(true));
                assert_ne!(row[UPDATED], json!(long_ago));
            }
            assert_eq!(stored(&retired).await[UPDATED], json!(long_ago));
        })
    }

    #[test]
    fn a_run_suggests_a_detected_bill_and_refreshes_it_as_charges_arrive() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let ann = new_user().await;
            let account = new_account(&ann, json!(false)).await;
            let mut charges = new_charges(&ann, &account, &[95.0, 65.0, 35.0]).await;
            assert_eq!(detect_for(&ann).await, (1, 0, 1));
            let row = recurrings_of(&ann).await.remove("streamly").unwrap();
            assert_eq!(
                [
                    &row[MERCHANT_NAME],
                    &row[CADENCE],
                    &row[IS_INCOME],
                    &row[STATUS],
                    &row[TRANSACTION_IDS]
                ],
                [
                    &json!("Streamly"),
                    &json!("monthly"),
                    &json!(false),
                    &json!("suggested"),
                    &json!(charges)
                ]
            );
            // `updated` is kept in whole milliseconds: from long ago, a run's
            // write can't share the insert's millisecond and go unseen.
            backdate(str_of(&row, RECURRING_ID)).await;
            let row = stored(str_of(&row, RECURRING_ID)).await;
            assert_eq!(row[UPDATED], json!("2001-01-01T00:00:00.000Z"));

            // Nothing new: the row is left alone, `updated` included.
            assert_eq!(detect_for(&ann).await, (0, 0, 1));
            assert_eq!(stored(str_of(&row, RECURRING_ID)).await, row);

            charges.push(new_charge(&ann, &account, json!({ "date": days_ago(5.0) })).await);
            assert_eq!(detect_for(&ann).await, (0, 0, 1));
            let refreshed = stored(str_of(&row, RECURRING_ID)).await;
            assert_eq!(refreshed[TRANSACTION_IDS], json!(charges));
            assert_ne!(refreshed[UPDATED], row[UPDATED]);
        })
    }

    #[test]
    fn a_run_revives_a_merchants_deleted_recurring_as_it_was() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let ann = new_user().await;
            let account = new_account(&ann, json!(false)).await;
            let (budget, category) = (new_uuid(), new_uuid());
            let confirmed = new_recurring(
                &ann,
                json!({
                    "merchant_key": "streamly",
                    "cadence": "weekly",
                    "transaction_ids": ["tx-gone"],
                    "label_budget_id": budget,
                    "label_category_id": category,
                    "is_deleted": true,
                }),
            )
            .await;
            let dismissed = new_recurring(
                &ann,
                json!({ "merchant_key": "gymnasia", "status": "dismissed", "is_deleted": true }),
            )
            .await;
            let streamly = new_charges(&ann, &account, &[95.0, 65.0, 35.0]).await;
            let mut gymnasia = Vec::new();
            for day in [90.0, 60.0, 30.0] {
                gymnasia.push(
                    new_charge(
                        &ann,
                        &account,
                        json!({ "date": days_ago(day), "merchant_name": "Gymnasia", "amount": 40 }),
                    )
                    .await,
                );
            }

            // Neither counts as a suggestion; the confirmed one's charges are attached.
            assert_eq!(detect_for(&ann).await, (0, 3, 2));
            let row = stored(&confirmed).await;
            assert_eq!(
                [
                    &row[IS_DELETED],
                    &row[STATUS],
                    &row[MERCHANT_NAME],
                    &row[CADENCE],
                    &row[TRANSACTION_IDS]
                ],
                [
                    &json!(false),
                    &json!("confirmed"),
                    &json!("Netflix"),
                    &json!("monthly"),
                    &json!(streamly)
                ]
            );
            for charge in &streamly {
                assert_eq!(
                    label_of(charge).await,
                    (budget.clone(), category.clone(), json!(1))
                );
            }
            let row = stored(&dismissed).await;
            assert_eq!(
                [&row[IS_DELETED], &row[STATUS], &row[TRANSACTION_IDS]],
                [&json!(false), &json!("dismissed"), &json!(gymnasia)]
            );
            assert_eq!(
                label_of(&gymnasia[0]).await,
                (Json::Null, Json::Null, Json::Null)
            );
        })
    }

    #[test]
    fn a_confirmed_recurring_collects_the_next_charge_and_labels_it() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let ann = new_user().await;
            let account = new_account(&ann, json!(false)).await;
            let (budget, category) = (new_uuid(), new_uuid());
            let mut members = new_charges(&ann, &account, &[95.0, 65.0, 35.0]).await;
            let recurring = new_recurring(
                &ann,
                json!({ "merchant_key": "streamly", "transaction_ids": members, "label_budget_id": budget, "label_category_id": category }),
            )
            .await;
            let next = new_charge(&ann, &account, json!({})).await;

            assert_eq!(detect_for(&ann).await, (0, 1, 1));
            members.push(next.clone());
            assert_eq!(stored(&recurring).await[TRANSACTION_IDS], json!(members));
            assert_eq!(label_of(&next).await, (budget, category, json!(1)));
            // Only the new charge takes the default.
            assert_eq!(
                label_of(&members[0]).await,
                (Json::Null, Json::Null, Json::Null)
            );

            assert_eq!(detect_for(&ann).await, (0, 0, 1));
            assert_eq!(stored(&recurring).await[TRANSACTION_IDS], json!(members));
        })
    }

    #[test]
    fn a_run_leaves_out_the_charges_the_user_took_out_of_a_recurring() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let ann = new_user().await;
            let account = new_account(&ann, json!(false)).await;

            // Confirmed: the group's other charges and the next one join, the
            // excluded one doesn't.
            let charges = new_charges(&ann, &account, &[125.0, 95.0, 65.0, 35.0]).await;
            let confirmed = new_recurring(
                &ann,
                json!({ "merchant_key": "streamly", "transaction_ids": [charges[3]], "excluded_transaction_ids": [charges[1]] }),
            )
            .await;
            let next = new_charge(&ann, &account, json!({})).await;
            assert_eq!(detect_for(&ann).await, (0, 3, 1));
            assert_eq!(stored(&confirmed).await[TRANSACTION_IDS], json!([charges[3], charges[0], charges[2], next]));
            assert_eq!(detect_for(&ann).await, (0, 0, 1));
            assert_eq!(stored(&confirmed).await[TRANSACTION_IDS], json!([charges[3], charges[0], charges[2], next]));

            // A suggestion's refresh keeps it out.
            let bob = new_user().await;
            let account = new_account(&bob, json!(false)).await;
            let charges = new_charges(&bob, &account, &[125.0, 95.0, 65.0, 35.0]).await;
            let suggested = new_recurring(
                &bob,
                json!({ "merchant_key": "streamly", "status": "suggested", "transaction_ids": [charges[0], charges[2], charges[3]], "excluded_transaction_ids": [charges[1]] }),
            )
            .await;
            let before = stored(&suggested).await;
            assert_eq!(detect_for(&bob).await, (0, 0, 1));
            assert_eq!(stored(&suggested).await, before);

            // And so does reviving a deleted one.
            let cam = new_user().await;
            let account = new_account(&cam, json!(false)).await;
            let charges = new_charges(&cam, &account, &[125.0, 95.0, 65.0, 35.0]).await;
            let revived = new_recurring(
                &cam,
                json!({ "merchant_key": "streamly", "is_deleted": true, "excluded_transaction_ids": [charges[1]] }),
            )
            .await;
            assert_eq!(detect_for(&cam).await, (0, 3, 1));
            let row = stored(&revived).await;
            assert_eq!(
                [&row[IS_DELETED], &row[STATUS], &row[TRANSACTION_IDS]],
                [&json!(false), &json!("confirmed"), &json!([charges[0], charges[2], charges[3]])]
            );
        })
    }
}
