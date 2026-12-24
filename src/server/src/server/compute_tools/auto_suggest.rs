//! Category suggestions from each user's confirmed history.

use std::collections::{HashMap, HashSet};

use hoie_database_client::{col, days, now, val, KeyRange, Query, Type, Value};
use indexmap::IndexMap;
use serde_json::json;

use crate::filters;
use crate::js::{num, truthy, Json, JsDate, Obj};
use crate::server::logger;
use crate::server::database::client::{pool, to_value, Executor};
use crate::server::database::database::{
    live_in, shared_with_expr, AdditionalWhere, SearchFilters,
};
use crate::server::database::models::{
    category, rejected_category, section, split_transaction, transaction, user, UpdateArgs,
};

/// Compare-and-swap guard for both the transactions and split-transactions
/// UPDATEs. The engine must only overwrite a row that is STILL unlabeled
/// (`label_category_confidence IS NULL` and `label_category_id IS NULL`),
/// never one a user confirmed or previously assigned a category to.
pub fn cas_null_confidence() -> AdditionalWhere {
    AdditionalWhere::new("label_category_confidence", Json::Null)
}

pub fn cas_unlabeled() -> [AdditionalWhere; 2] {
    [
        cas_null_confidence(),
        AdditionalWhere::new("label_category_id", Json::Null),
    ]
}

/// pg_trgm similarity threshold for `merchant_name` / `name` matching.
/// 0.5 is a balanced default for short, dirty Plaid identifiers. A 4-byte
/// float, as pg_trgm's `similarity` answers.
const TEXT_SIMILARITY_THRESHOLD: f32 = 0.5;

/// Tolerance on the amount band: matches historical transactions whose
/// amount lies in (target * 0.8, target * 1.2). Sign-preserving: a negative
/// target only matches negative historicals in the same band.
const AMOUNT_BAND_TOLERANCE: f64 = 0.2;

/// ±3 days around the target's day of month. Captures most monthly
/// recurring patterns (rent, subscriptions, paychecks) without losing every
/// match when the date falls on a weekend or holiday.
const DAY_BAND_TOLERANCE: i64 = 3;

/// Per-feature weights for the per-row scoring expression, by each feature's
/// discriminative power, tuned against the prod-clone evaluation set:
///
///   - merchant_name: 100 — uniquely identifies a merchant; the single
///     strongest signal. Most user labels are merchant-driven.
///   - name: 50 — a near-duplicate of merchant_name in most cases, but
///     informative when they diverge.
///   - plaid_pfc_primary: 10 — coarse but Plaid-curated; a strong fallback
///     when the merchant is unseen.
///   - amount band: 5 — recurring-amount patterns (rent, subscriptions) and
///     amount classes ($5 vs $500 vs $5000).
///   - payment_channel, account_id, day band: 1 — little discriminative
///     power (3 channels, ~3 accounts, ±3 days covers 20% of the month);
///     they break ties between high-merchant categories.
///
/// A row matching merchant alone (100) beats a row matching all three weak
/// features (3) by 33×: category volume cannot drown out feature quality.
const W_MERCHANT_NAME: i64 = 100;
const W_NAME: i64 = 50;
const W_PFC: i64 = 10;
const W_AMOUNT: i64 = 5;
const W_PAYMENT_CHANNEL: i64 = 1;
const W_ACCOUNT: i64 = 1;
const W_DAY: i64 = 1;

/// Minimum per-row score for a historical confirmed row to count as a
/// meaningful match: at least one identity-like signal, e.g. merchant alone
/// (100), name alone (50), or PFC + amount + a weak feature (16). Rows that
/// ONLY matched the weak trio (amount + channel + day = 7, account only = 1)
/// are coincidences and would drown out real matches by volume.
///
/// 15 does NOT exclude every weak-only row: one matching all five
/// non-identity features (amount 5 + PFC 10 + channel 1 + account 1 + day 1)
/// scores 18 and clears it. That is deliberate, since the PFC fallback is how
/// unseen merchants get suggestions at all; `IDENTITY_SCORE_THRESHOLD` keeps
/// those rows from diluting merchant-driven suggestions.
pub const ROW_SCORE_THRESHOLD: i64 = 15;

/// Per-row score floor for the identity tier: only rows matching
/// `merchant_name` (100) or `name` (50) count. A row matching only the five
/// non-identity features scores at most 5 + 10 + 1 + 1 + 1 = 18, so 19 is
/// the tightest separator. The engine tries this tier first and falls back
/// to `ROW_SCORE_THRESHOLD` only when it yields no suggestion, so the PFC
/// fallback for unseen merchants is kept while a merchant with confirmed
/// history is judged on its identity matches alone.
pub const IDENTITY_SCORE_THRESHOLD: i64 = 19;

/// Minimum quality (average per-row score / maximum possible per row) before
/// the engine writes a suggestion: how strong the average match is, not how
/// many matches exist. A null-merchant target whose whole matching pool is
/// "name match + amount" averages ~50%; one with extensive merchant history
/// 80%+. 0.30 sits below the typical true-signal floor and above the
/// weak-coincidence ceiling.
const MIN_QUALITY: f64 = 0.30;

/// Lower bound of an engine-written confidence: a suggestion that barely
/// passes the gate ships at 0.5, a "weakly confident" signal.
const ENGINE_CONFIDENCE_FLOOR: f64 = 0.5;

/// Upper bound of an engine-written confidence: below the 0.99 reserved for
/// `/api/suggest-category` callers and well below the 1.0 of a user-confirmed
/// label. A perfect-match signal ships at 0.98.
const ENGINE_CONFIDENCE_CEIL: f64 = 0.98;

/// A target transaction's features, extracted for the per-row score.
/// A feature that is null doesn't contribute, so a target with no
/// `merchant_name` (some SimpleFin or manual rows) still scores on the other six.
#[derive(Clone, Debug, PartialEq)]
pub struct TargetFeatures {
    pub merchant_name: Json,
    pub name: Json,
    pub amount: f64,
    /// Lower bound of the amount band (sign-preserving).
    pub amount_lo: f64,
    /// Upper bound of the amount band (sign-preserving).
    pub amount_hi: f64,
    pub payment_channel: Json,
    pub account_id: Json,
    /// Plaid's `personal_finance_category.primary` from `transactions.raw`;
    /// null when the row came from SimpleFin or a manual entry.
    pub plaid_pfc_primary: Json,
    /// Day-of-month band. The lower bound may be below 1: a day of the
    /// month is only ever 1 to 31.
    pub day_lo: i64,
    pub day_hi: i64,
}

/// The best category for a target, and the numbers its gates judge.
#[derive(Clone, Debug, PartialEq)]
pub struct FeatureSignal {
    pub label_category_id: Json,
    /// The budget of the category's section, written as the label's budget
    /// too: the client's category picker lists the categories of the row's
    /// budget, and a category outside it would render blank.
    pub label_budget_id: Json,
    /// Sum of the per-row scores of the confirmed rows in the winning
    /// category that cleared the tier's threshold.
    pub accepted: f64,
    /// The same sum over the category's rejections (`rejected_categories` ⋈
    /// `transactions`), so the accept/reject gate compares two numbers from
    /// one formula.
    pub rejected: f64,
    /// How many confirmed rows cleared the threshold in the winning category.
    pub count_matched: f64,
    /// The highest per-row score the target could receive: the weights of
    /// the features it has. The quality metric divides `accepted` by
    /// `count_matched × max_per_row`, so it measures average match strength
    /// whatever the category's volume.
    pub max_per_row: f64,
}

/// `value ?? null`.
fn or_null(value: Option<&Json>) -> Json {
    value.cloned().unwrap_or(Json::Null)
}

/// A property of a value that may not be an object: `undefined` (`None`) unless it is one.
fn prop<'a>(value: Option<&'a Json>, key: &str) -> Option<&'a Json> {
    value.and_then(Json::as_object).and_then(|object| object.get(key))
}

/// `value || {}`: the value when truthy.
fn truthy_value(value: Option<&Json>) -> Option<&Json> {
    value.filter(|value| truthy(value))
}

pub fn features_from_row(row: &Obj) -> TargetFeatures {
    let amount = match row.get("amount") {
        None | Some(Json::Null) => 0.0,
        Some(value) => value.as_f64().unwrap_or(f64::NAN),
    };
    let lo = amount * (1.0 - AMOUNT_BAND_TOLERANCE);
    let hi = amount * (1.0 + AMOUNT_BAND_TOLERANCE);
    let date = match row.get("date") {
        None | Some(Json::Null) => JsDate::now(),
        Some(value) => JsDate::from_json(value),
    };
    let day = date.get_utc_date();
    let raw = truthy_value(row.get("raw"));
    let pfc = truthy_value(prop(raw, "personal_finance_category"));
    TargetFeatures {
        merchant_name: or_null(row.get("merchant_name")),
        name: or_null(row.get("name")),
        amount,
        amount_lo: lo.min(hi),
        amount_hi: lo.max(hi),
        payment_channel: or_null(row.get("payment_channel")),
        account_id: or_null(row.get("account_id")),
        plaid_pfc_primary: or_null(prop(pfc, "primary")),
        day_lo: day - DAY_BAND_TOLERANCE,
        day_hi: day + DAY_BAND_TOLERANCE,
    }
}

/// Sums the weights of the features the target has. A null feature can
/// never match, so its weight can never contribute: the quality denominator
/// leaves it out to keep the metric in [0, 1].
pub fn max_per_row_for(f: &TargetFeatures) -> f64 {
    let mut max = W_AMOUNT + W_ACCOUNT + W_DAY; // always-present features
    if truthy(&f.merchant_name) {
        max += W_MERCHANT_NAME;
    }
    if truthy(&f.name) {
        max += W_NAME;
    }
    if truthy(&f.payment_channel) {
        max += W_PAYMENT_CHANNEL;
    }
    if truthy(&f.plaid_pfc_primary) {
        max += W_PFC;
    }
    max as f64
}

struct UnlabeledTarget {
    id: String,
    features: TargetFeatures,
}

async fn fetch_unlabeled(user_id: &str) -> anyhow::Result<Vec<UnlabeledTarget>> {
    let rows = transaction::TABLE
        .query(
            filters! {
                "user_id" => user_id,
                "label_category_confidence" => Json::Null,
                "label_category_id" => Json::Null
            },
            SearchFilters::default(),
            None,
        )
        .await?;
    let now = JsDate::now();
    let one_week_ago = now.set_date(now.get_date() - 7);
    Ok(rows
        .iter()
        .filter(|row| JsDate::from_json(&or_null(row.get("date"))).get_time() > one_week_ago.get_time())
        .map(|row| UnlabeledTarget {
            id: row.get("transaction_id").and_then(Json::as_str).unwrap_or_default().to_string(),
            features: features_from_row(row),
        })
        .collect())
}

/// The label columns a suggestion writes.
fn label_update(label_category_id: &Json, label_budget_id: &Json, confidence: f64) -> Obj {
    let mut data = Obj::new();
    data.insert("label_category_id".into(), label_category_id.clone());
    data.insert("label_budget_id".into(), label_budget_id.clone());
    data.insert("label_category_confidence".into(), num(confidence));
    data
}

// Compare-and-swap: the UPDATE only matches rows that are STILL unlabeled
// (`label_category_confidence IS NULL` and `label_category_id IS NULL`).
// Between the unlabeled fetch and this per-row call, a user may have confirmed
// or assigned the row in the UI. Without the guard the engine would overwrite
// their chosen category and budget with its own sub-1.0 suggestion.
async fn apply_label(transaction_id: &str, user_id: &str, signal: &FeatureSignal, confidence: f64) -> anyhow::Result<()> {
    let data = label_update(&signal.label_category_id, &signal.label_budget_id, confidence);
    let guard = cas_unlabeled();
    transaction::TABLE
        .update(&json!(transaction_id), &data, UpdateArgs { user_id: Some(user_id.into()), extra_where: &guard, ..Default::default() })
        .await?;
    Ok(())
}

/// The user's unlabeled live splits whose live parent is dated within the
/// last week, each with its parent's features.
fn unlabeled_splits(user_id: &str) -> anyhow::Result<Query> {
    let owner = split_transaction::TABLE.value("user_id", &json!(user_id))?;
    // `t.date > NOW() - INTERVAL '1 week'`: a date is later than a moment
    // exactly when it is later than the moment's day (in UTC, the time zone
    // Postgres compared them in).
    let week_ago = (now() - days(7)).cast(Type::Date);
    let parent = Query::table(transaction::TABLE.name)
        .alias("t")
        .key([col("st.transaction_id")])
        .filter(
            col("t.user_id")
                .eq(col("st.user_id"))
                .and(live_in("t"))
                .and(col("t.date").gt(week_ago)),
        );
    let mut query = Query::table(split_transaction::TABLE.name)
        .alias("st")
        .index(
            "idx_split_transactions_user_id_updated",
            KeyRange::eq([val(owner)]),
        )
        .filter(
            col("st.label_category_confidence")
                .is_null()
                .and(col("st.label_category_id").is_null())
                .and(live_in("st")),
        )
        .join(parent)
        .select("split_transaction_id", col("st.split_transaction_id"));
    for column in [
        "merchant_name",
        "name",
        "amount",
        "payment_channel",
        "account_id",
        "raw",
        "date",
    ] {
        query = query.select(column, col(&format!("t.{column}")));
    }
    Ok(query)
}

// Splits have no merchant, name, amount or channel of their own: they take
// every feature from their parent transaction, the way a user thinks of a
// split's category.
async fn fetch_unlabeled_splits(user_id: &str) -> anyhow::Result<Vec<UnlabeledTarget>> {
    let result = pool().query(unlabeled_splits(user_id)?).await?;
    Ok(result
        .rows
        .iter()
        .map(|row| UnlabeledTarget {
            id: row.get("split_transaction_id").and_then(Json::as_str).unwrap_or_default().to_string(),
            features: features_from_row(row),
        })
        .collect())
}

// The same guard as `apply_label`: a split a user confirmed between the
// fetch and the apply keeps their label.
async fn apply_label_to_split(split_transaction_id: &str, user_id: &str, signal: &FeatureSignal, confidence: f64) -> anyhow::Result<()> {
    let data = label_update(&signal.label_category_id, &signal.label_budget_id, confidence);
    let guard = cas_unlabeled();
    split_transaction::TABLE
        .update(
            &json!(split_transaction_id),
            &data,
            UpdateArgs { user_id: Some(user_id.into()), extra_where: &guard, ..Default::default() },
        )
        .await?;
    Ok(())
}

/// Runs auto-suggestion for transaction categories from historical
/// multi-feature patterns.
///
/// - For each user, find the transactions with no category confidence
///   (never labeled) in the last 7 days.
/// - For each, score the user's confirmed history on seven features
///   (merchant_name fuzzy, name fuzzy, amount band, payment_channel,
///   account_id, Plaid `personal_finance_category` primary, day-of-month
///   band), each row's score the weighted sum of the features it matches.
/// - Only rows whose score clears the tier's threshold contribute;
///   SUM(score) per category picks the winner.
/// - Two tiers per target: the identity tier counts only rows
///   matching `merchant_name` or `name`; only when it yields no suggestion
///   does the engine fall back to the standard tier, which admits the
///   Plaid-PFC fallback for merchants with no history.
/// - The suggestion is applied when all three gates pass: `count_matched >=
///   3` (sample size), `rejected / (accepted + rejected) <= 0.1` (reject
///   rate), `accepted / (count_matched × max_per_row) >= MIN_QUALITY` (match
///   strength). The stored confidence is that quality, clamped to
///   [ENGINE_CONFIDENCE_FLOOR, ENGINE_CONFIDENCE_CEIL] = [0.5, 0.98].
///
/// The feature signal is scored here rather than in the database: the
/// database has no pg_trgm `similarity()`, so the rows' features are read
/// and `Scorer` scores them, with pg_trgm's measure computed as pg_trgm
/// does (`similarity_of`).
pub async fn run_auto_suggestions() -> anyhow::Result<()> {
    logger::info("Auto-suggestion job started", None);

    let mut total_users_processed: u64 = 0;
    let mut total_suggested: u64 = 0;

    match user::TABLE.query(filters! {}, SearchFilters::default(), None).await {
        Ok(users) => {
            let user_ids: Vec<String> =
                users.iter().map(|user| user.get("user_id").and_then(Json::as_str).unwrap_or_default().to_string()).collect();
            for user_id in user_ids {
                match process_user_suggestions(&user_id).await {
                    Ok(suggested) => {
                        total_suggested += suggested;
                        total_users_processed += 1;
                    }
                    Err(error) => {
                        logger::error("Auto-suggestion failed for user", Some(&crate::ctx! { "userId": user_id }), Some(&error))
                    }
                }
            }
        }
        Err(error) => logger::error("Auto-suggestion job failed to fetch users", Some(&Obj::new()), Some(&error)),
    }

    logger::info(
        "Auto-suggestion job completed",
        Some(&crate::ctx! { "usersProcessed": total_users_processed, "transactionsSuggested": total_suggested }),
    );
    Ok(())
}

/// Judges a signal by three gates:
///   1. Count: at least 3 confirmed rows in the winning category.
///   2. Reject rate: weighted rejections at most 10% of accepted + rejected.
///   3. Quality: the average per-row score at least `MIN_QUALITY` of the
///      maximum, guarding against weak-feature coincidences.
///
/// When all three pass, the confidence to store: the quality clamped to
/// [ENGINE_CONFIDENCE_FLOOR, ENGINE_CONFIDENCE_CEIL], so engine writes stay
/// below the 0.99 API reservation and the 1.0 of a user confirmation.
pub fn evaluate_signal(signal: &FeatureSignal) -> Option<f64> {
    if signal.count_matched < 3.0 {
        return None;
    }
    let total_labeled = signal.accepted + signal.rejected;
    if total_labeled > 0.0 && signal.rejected / total_labeled > 0.1 {
        return None;
    }
    let quality = signal.accepted / (signal.count_matched * signal.max_per_row);
    if quality < MIN_QUALITY {
        return None;
    }
    Some(ENGINE_CONFIDENCE_FLOOR.max(ENGINE_CONFIDENCE_CEIL.min(quality)))
}

#[derive(Clone, Copy)]
enum Target<'a> {
    Transaction(&'a str),
    Split(&'a str),
}

async fn process_user_suggestions(user_id: &str) -> anyhow::Result<u64> {
    let transactions = fetch_unlabeled(user_id).await?;
    let splits = fetch_unlabeled_splits(user_id).await?;
    if transactions.is_empty() && splits.is_empty() {
        return Ok(0);
    }
    // Read once for all the targets: a suggestion's confidence stays under 1,
    // so the labels this run applies never join the confirmed history.
    let history = pool().query(confirmed_history(user_id)?).await?.rows;
    let mut suggested: u64 = 0;

    // One signal per unlabeled target. The signal depends on the whole
    // feature set (two unlabeled transactions with the same merchant but
    // different amounts or channels get different signals), so a
    // per-merchant cache would predict wrongly. The 7-day window bounds the pool.

    // Pass 1: top-level transactions.
    for target in transactions {
        if try_suggest(user_id, &history, &target.features, Target::Transaction(&target.id)).await? {
            suggested += 1;
        }
    }

    // Pass 2: split transactions.
    for target in splits {
        if try_suggest(user_id, &history, &target.features, Target::Split(&target.id)).await? {
            suggested += 1;
        }
    }

    if suggested > 0 {
        logger::info("Auto-suggested categories for user", Some(&crate::ctx! { "userId": user_id, "suggested": suggested }));
    }

    Ok(suggested)
}

/// Tries to suggest a category for one unlabeled target, identity tier
/// first, standard tier as the fallback; true when a suggestion was applied.
///
/// The fallback runs whenever the identity tier yields no applicable
/// suggestion (no signal, or a signal that fails a gate), so anything the
/// standard tier suggests on its own, the engine still suggests.
async fn try_suggest(user_id: &str, history: &[Obj], features: &TargetFeatures, target: Target<'_>) -> anyhow::Result<bool> {
    for threshold in [IDENTITY_SCORE_THRESHOLD, ROW_SCORE_THRESHOLD] {
        let Some(signal) = get_feature_signal(user_id, history, features, threshold).await? else { continue };
        let Some(capped_confidence) = evaluate_signal(&signal) else { continue };
        match target {
            Target::Transaction(id) => apply_label(id, user_id, &signal, capped_confidence).await?,
            Target::Split(id) => apply_label_to_split(id, user_id, &signal, capped_confidence).await?,
        }
        return Ok(true);
    }
    Ok(false)
}

// ---------------------------------------------------------------------------
// pg_trgm's similarity
// ---------------------------------------------------------------------------

/// A text's trigrams, as pg_trgm keeps them: three bytes each.
type Trigrams = HashSet<[u8; 3]>;

/// pg_trgm 1.6's trigrams of a text (`generate_trgm`): the text is cut into
/// words at every character that is not a letter or a digit; each word is
/// lower-cased and padded with two blanks before it and one after; each run
/// of three characters of a padded word is a trigram. A run of three
/// one-byte characters is kept as its bytes, any other as three bytes of its
/// legacy CRC-32 (`compact_trigram`), so two runs are one trigram when those
/// bytes are. The trigrams are a set: repeats, word order and what separates
/// the words do not count.
///
/// pg_trgm asks the database's locale what a letter, a digit and a lower-case
/// letter are. ASCII is the same in every locale; beyond it, Unicode's
/// classes stand in (`char::is_alphanumeric`, the simple lower-case mapping).
fn trigrams(text: &str) -> Trigrams {
    let mut out = Trigrams::new();
    for word in text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
    {
        let lower = word.chars().map(|c| c.to_lowercase().next().unwrap_or(c));
        let padded: Vec<char> = [' ', ' '].into_iter().chain(lower).chain([' ']).collect();
        out.extend(padded.windows(3).map(trigram));
    }
    out
}

/// One trigram's three bytes (`compact_trigram`).
fn trigram(run: &[char]) -> [u8; 3] {
    let mut bytes = [0u8; 12];
    let mut length = 0;
    for c in run {
        length += c.encode_utf8(&mut bytes[length..]).len();
    }
    if length == 3 {
        return [bytes[0], bytes[1], bytes[2]];
    }
    // The first three bytes of the CRC as a little-endian machine stores it.
    let crc = legacy_crc32(&bytes[..length]).to_le_bytes();
    [crc[0], crc[1], crc[2]]
}

/// Postgres' legacy CRC-32 (`COMP_LEGACY_CRC32`): the Ethernet CRC's table,
/// indexed by the CRC's high byte and shifted left.
fn legacy_crc32(bytes: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for &byte in bytes {
        let index = ((crc >> 24) ^ u32::from(byte)) & 0xFF;
        crc = CRC32_TABLE[index as usize] ^ (crc << 8);
    }
    !crc
}

/// `pg_crc32_table`: the CRC-32 table of the Ethernet polynomial, reflected.
static CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 == 1 {
                0xEDB8_8320 ^ (crc >> 1)
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

/// pg_trgm's `similarity` (`cnt_sml`): the trigrams both texts have over the
/// trigrams either has, divided as 4-byte floats. A text without trigrams
/// is like nothing.
fn similarity_of(a: &Trigrams, b: &Trigrams) -> f32 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let shared = a.intersection(b).count();
    shared as f32 / (a.len() + b.len() - shared) as f32
}

/// Whether texts are alike a target text: a similarity of at least
/// `TEXT_SIMILARITY_THRESHOLD`. Each distinct text is judged once.
struct Alike {
    target: Option<Trigrams>,
    judged: HashMap<String, bool>,
}

impl Alike {
    fn new(target: Option<String>) -> Self {
        Alike {
            target: target.map(|text| trigrams(&text)),
            judged: HashMap::new(),
        }
    }

    /// False when either text is null.
    fn matches(&mut self, text: Option<&str>) -> bool {
        let (Some(target), Some(text)) = (&self.target, text) else {
            return false;
        };
        if let Some(alike) = self.judged.get(text) {
            return *alike;
        }
        let alike = similarity_of(target, &trigrams(text)) >= TEXT_SIMILARITY_THRESHOLD;
        self.judged.insert(text.to_string(), alike);
        alike
    }
}

// ---------------------------------------------------------------------------
// The feature signal
// ---------------------------------------------------------------------------

/// The columns the per-row score reads, of the `transactions` row aliased `t`.
fn select_features(query: Query, t: &str) -> Query {
    let column = |name: &str| col(&format!("{t}.{name}"));
    query
        .select("merchant_name", column("merchant_name"))
        .select("name", column("name"))
        .select("amount", column("amount"))
        .select("payment_channel", column("payment_channel"))
        .select("account_id", column("account_id"))
        // `raw->'personal_finance_category'->>'primary'`, so `raw` itself stays put.
        .select(
            "plaid_pfc_primary",
            column("raw").json_text(["personal_finance_category", "primary"]),
        )
        .select("date", column("date"))
}

fn text<'a>(row: &'a Obj, column: &str) -> Option<&'a str> {
    row.get(column).and_then(Json::as_str)
}

/// A row's features, as `select_features` reads them.
struct Candidate<'a> {
    merchant_name: Option<&'a str>,
    name: Option<&'a str>,
    amount: Option<f64>,
    payment_channel: Option<&'a str>,
    account_id: Option<&'a str>,
    plaid_pfc_primary: Option<&'a str>,
    /// The day of the month of its date (`YYYY-MM-DD`).
    day: Option<i64>,
}

impl<'a> Candidate<'a> {
    fn of(row: &'a Obj) -> Self {
        Candidate {
            merchant_name: text(row, "merchant_name"),
            name: text(row, "name"),
            amount: row.get("amount").and_then(Json::as_f64),
            payment_channel: text(row, "payment_channel"),
            account_id: text(row, "account_id"),
            plaid_pfc_primary: text(row, "plaid_pfc_primary"),
            day: text(row, "date")
                .and_then(|date| date.get(8..10))
                .and_then(|day| day.parse().ok()),
        }
    }
}

/// `value BETWEEN lo AND hi`; a bound that is not a number (a JSON `null`
/// once written) matches nothing.
fn between(value: Option<f64>, lo: f64, hi: f64) -> bool {
    lo.is_finite() && hi.is_finite() && value.is_some_and(|value| lo <= value && value <= hi)
}

/// -1, 0 or 1, as SQL's `SIGN`.
fn sign(value: f64) -> i8 {
    if value > 0.0 {
        1
    } else if value < 0.0 {
        -1
    } else {
        0
    }
}

/// `SIGN(target) = 0 OR SIGN(amount) = SIGN(target)`. False where SQL's was
/// NULL: a target amount that is not a number, a row without an amount.
fn same_direction(target: f64, amount: Option<f64>) -> bool {
    target.is_finite()
        && (sign(target) == 0 || amount.is_some_and(|amount| sign(amount) == sign(target)))
}

/// A target feature as the text it is compared as (`$n::text`); `None` for null.
fn text_of(feature: &Json) -> anyhow::Result<Option<String>> {
    Ok(match to_value(feature, Some(&Type::Text))? {
        Value::Text(text) => Some(text),
        _ => None,
    })
}

/// The per-row score against one target: each feature of a row adds its
/// weight when it matches the target's. Weighted multi-feature agreement
/// amplifies naturally: merchant + name + amount is 155, the weak trio
/// (channel + account + day) 3. A feature the target or the row does not
/// have (null) matches nothing.
///
/// The three identity-like features (merchant, name, PFC) also require the
/// row's amount to have the sign of the target's: the same merchant with
/// the opposite sign (a refund against a purchase, a payout against a
/// payment) is much more likely a different category. The amount band is
/// sign-preserving already, and the weak tiebreakers need no gate. A target
/// amount of 0 is sign-undefined and lets the identity features match rows
/// of either sign.
struct Scorer<'f> {
    features: &'f TargetFeatures,
    merchant_name: Alike,
    name: Alike,
    payment_channel: Option<String>,
    account_id: Option<String>,
    plaid_pfc_primary: Option<String>,
}

impl<'f> Scorer<'f> {
    fn new(features: &'f TargetFeatures) -> anyhow::Result<Self> {
        Ok(Scorer {
            features,
            merchant_name: Alike::new(text_of(&features.merchant_name)?),
            name: Alike::new(text_of(&features.name)?),
            payment_channel: text_of(&features.payment_channel)?,
            account_id: text_of(&features.account_id)?,
            plaid_pfc_primary: text_of(&features.plaid_pfc_primary)?,
        })
    }

    fn score(&mut self, row: &Candidate) -> i64 {
        let f = self.features;
        let same_direction = same_direction(f.amount, row.amount);
        let equal = |target: &Option<String>, value: Option<&str>| {
            target.is_some() && target.as_deref() == value
        };
        let mut score = 0;
        if same_direction && self.merchant_name.matches(row.merchant_name) {
            score += W_MERCHANT_NAME;
        }
        if same_direction && self.name.matches(row.name) {
            score += W_NAME;
        }
        if between(row.amount, f.amount_lo, f.amount_hi) {
            score += W_AMOUNT;
        }
        if equal(&self.payment_channel, row.payment_channel) {
            score += W_PAYMENT_CHANNEL;
        }
        if equal(&self.account_id, row.account_id) {
            score += W_ACCOUNT;
        }
        if same_direction && equal(&self.plaid_pfc_primary, row.plaid_pfc_primary) {
            score += W_PFC;
        }
        if row
            .day
            .is_some_and(|day| f.day_lo <= day && day <= f.day_hi)
        {
            score += W_DAY;
        }
        score
    }
}

/// The user's confirmed live transactions, with their category and the
/// features the score reads, in `transaction_id` order (the index's).
fn confirmed_history(user_id: &str) -> anyhow::Result<Query> {
    let owner = transaction::TABLE.value("user_id", &json!(user_id))?;
    let history = Query::table(transaction::TABLE.name)
        .alias("t")
        .index(
            "idx_transactions_user_id_transaction_id",
            KeyRange::eq([val(owner)]),
        )
        .filter(col("t.label_category_confidence").eq(1.0).and(live_in("t")))
        .select("label_category_id", col("t.label_category_id"));
    Ok(select_features(history, "t"))
}

/// The user's rejections of a category, each with the features of its
/// transaction, which must be the user's and live.
fn rejections_of(user_id: &str, category_id: &Json) -> anyhow::Result<Query> {
    let table = &rejected_category::TABLE;
    let transactions = Query::table(transaction::TABLE.name)
        .alias("t")
        .key([col("rc.transaction_id")])
        .filter(col("t.user_id").eq(col("rc.user_id")).and(live_in("t")));
    let rejections = Query::table(table.name)
        .alias("rc")
        .index(
            "idx_rejected_categories_user_id",
            KeyRange::eq([val(table.value("user_id", &json!(user_id))?)]),
        )
        .filter(col("rc.category_id").eq(val(table.value("category_id", category_id)?)))
        .join(transactions);
    Ok(select_features(rejections, "t"))
}

/// The budget of a category's section. Both are read within the user's
/// sharing group: a label can name anyone's category, and reading it
/// unscoped would read a stranger's section.
fn category_budget(user_id: &str, category_id: &Json) -> anyhow::Result<Query> {
    let section = Query::table(section::TABLE.name)
        .alias("s")
        .key([col("c.section_id")])
        .filter(shared_with_expr("s.user_id", user_id)?);
    Ok(Query::table(category::TABLE.name)
        .alias("c")
        .key([val(category::TABLE.value("category_id", category_id)?)])
        .filter(shared_with_expr("c.user_id", user_id)?)
        .join(section)
        .select("label_budget_id", col("s.budget_id")))
}

/// The category of the history that won: the highest sum of the scores
/// over the floor.
#[derive(Debug, PartialEq)]
struct Winner<'a> {
    label_category_id: Option<&'a str>,
    accepted: i64,
    count_matched: i64,
}

/// Scores each row of `history`, sums the scores over the floor per
/// category and takes the highest sum. Of equal sums the category that
/// cleared the floor first in the history's order wins (Postgres left that
/// tie to chance).
fn winning_category<'a>(
    history: &'a [Obj],
    scorer: &mut Scorer,
    row_score_threshold: i64,
) -> Option<Winner<'a>> {
    let mut categories: IndexMap<Option<&str>, (i64, i64)> = IndexMap::new();
    for row in history {
        let score = scorer.score(&Candidate::of(row));
        if score > row_score_threshold {
            let (accepted, count_matched) = categories
                .entry(text(row, "label_category_id"))
                .or_default();
            *accepted += score;
            *count_matched += 1;
        }
    }
    categories
        .into_iter()
        .min_by_key(|(_, (accepted, _))| std::cmp::Reverse(*accepted))
        .map(|(label_category_id, (accepted, count_matched))| Winner {
            label_category_id,
            accepted,
            count_matched,
        })
}

/// Per-row score = weighted sum of feature matches; SUM(score) per category,
/// the winner the highest total. The same score sums the user's rejections
/// of the winning category, so the accept/reject gate compares two numbers
/// from one formula.
///
/// Postgres answered this as one statement over two CTEs. Without
/// `similarity()` in the database, the scores are computed here: on
/// `history`, the user's `confirmed_history`, which the caller reads once
/// for all its targets, then on the winner's rejections, read after its
/// budget. The reads are moments apart rather than one.
async fn get_feature_signal(
    user_id: &str,
    history: &[Obj],
    f: &TargetFeatures,
    row_score_threshold: i64,
) -> anyhow::Result<Option<FeatureSignal>> {
    let mut scorer = Scorer::new(f)?;
    let Some(winner) = winning_category(history, &mut scorer, row_score_threshold) else {
        return Ok(None);
    };
    // Confirmed rows without a category join no category.
    let Some(category_id) = winner.label_category_id.map(|id| json!(id)) else {
        return Ok(None);
    };
    let Some(budget) = pool()
        .first(category_budget(user_id, &category_id)?.into())
        .await?
    else {
        return Ok(None);
    };
    let rejections = pool()
        .query(rejections_of(user_id, &category_id)?)
        .await?
        .rows;
    let rejected: i64 = rejections
        .iter()
        .map(|row| scorer.score(&Candidate::of(row)))
        .filter(|score| *score > row_score_threshold)
        .sum();
    Ok(Some(FeatureSignal {
        label_category_id: category_id,
        label_budget_id: or_null(budget.get("label_budget_id")),
        accepted: winner.accepted as f64,
        rejected: rejected as f64,
        count_matched: winner.count_matched as f64,
        max_per_row: max_per_row_for(f),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::js::math_round;
    use crate::server::database::client::test_database;
    use crate::server::database::models::{MaskedUser, Row, Table};
    use crate::server::database::repositories::rejected_categories::add_rejected_category;
    use crate::server::database::repositories::rejected_categories::testing::{
        new_category, new_section, new_transaction, new_user, obj, share,
    };

    /// `Math.round(value * 100) / 100`, to compare confidences.
    fn cents(value: f64) -> f64 {
        math_round(value * 100.0) / 100.0
    }

    /// `get_feature_signal` on the user's history as `process_user_suggestions` reads it.
    async fn signal_of(user_id: &str, f: &TargetFeatures, row_score_threshold: i64) -> Option<FeatureSignal> {
        let history = pool().query(confirmed_history(user_id).unwrap()).await.unwrap().rows;
        get_feature_signal(user_id, &history, f, row_score_threshold).await.unwrap()
    }

    /// The default target of these tests: merchant "Coffee Shop",
    /// amount 5, no name, channel or PFC, so `max_per_row` is
    /// 5 + 1 + 1 + 100 = 107.
    fn coffee() -> TargetFeatures {
        features_from_row(&obj(json!({
            "transaction_id": "txn-1",
            "account_id": "acc-1",
            "name": null,
            "merchant_name": "Coffee Shop",
            "amount": 5,
            "date": "2026-11-15",
            "payment_channel": null,
            "raw": null,
        })))
    }

    fn signal(accepted: f64, count_matched: f64, rejected: f64) -> FeatureSignal {
        FeatureSignal {
            label_category_id: json!("cat-1"),
            label_budget_id: json!("bud-1"),
            accepted,
            rejected,
            count_matched,
            max_per_row: max_per_row_for(&coffee()),
        }
    }

    // "runAutoSuggestions" gates

    #[test]
    fn fewer_than_three_matches_is_too_small_a_sample() {
        assert_eq!(evaluate_signal(&signal(200.0, 2.0, 0.0)), None);
    }

    #[test]
    fn a_reject_rate_above_a_tenth_blocks_the_suggestion() {
        assert_eq!(evaluate_signal(&signal(800.0, 8.0, 200.0)), None);
        // Exactly a tenth still passes.
        assert!(evaluate_signal(&signal(900.0, 9.0, 100.0)).is_some());
    }

    #[test]
    fn a_quality_below_the_minimum_blocks_the_suggestion() {
        // 30 / (3 × 107) ≈ 0.093.
        assert_eq!(evaluate_signal(&signal(30.0, 3.0, 0.0)), None);
    }

    #[test]
    fn the_confidence_is_the_quality_clamped_to_its_band() {
        // 750 / (10 × 107) ≈ 0.70.
        assert_eq!(evaluate_signal(&signal(750.0, 10.0, 0.0)).map(cents), Some(0.7));
        // A perfect match is capped at 0.98.
        assert_eq!(evaluate_signal(&signal(1070.0, 10.0, 0.0)), Some(0.98));
        // A borderline quality (≈ 0.31) ships at the 0.5 floor.
        assert_eq!(evaluate_signal(&signal(100.0, 3.0, 0.0)), Some(0.5));
    }

    #[test]
    fn the_identity_threshold_sits_above_the_weak_only_maximum() {
        let weak_max = W_AMOUNT + W_PFC + W_PAYMENT_CHANNEL + W_ACCOUNT + W_DAY;
        assert_eq!(weak_max, 18);
        assert!(IDENTITY_SCORE_THRESHOLD > weak_max);
        const { assert!(IDENTITY_SCORE_THRESHOLD < W_NAME) };
        const { assert!(ROW_SCORE_THRESHOLD < IDENTITY_SCORE_THRESHOLD) };
    }

    // Features

    #[test]
    fn features_come_from_the_row_with_bands_around_the_amount_and_the_day() {
        let f = features_from_row(&obj(json!({
            "transaction_id": "t",
            "account_id": "acc-1",
            "name": "SQ *COFFEE",
            "merchant_name": "Coffee",
            "amount": -10,
            "date": "2026-03-02",
            "payment_channel": "in store",
            "raw": { "personal_finance_category": { "primary": "FOOD_AND_DRINK" } },
        })));
        assert_eq!(
            f,
            TargetFeatures {
                merchant_name: json!("Coffee"),
                name: json!("SQ *COFFEE"),
                amount: -10.0,
                amount_lo: -12.0,
                amount_hi: -8.0,
                payment_channel: json!("in store"),
                account_id: json!("acc-1"),
                plaid_pfc_primary: json!("FOOD_AND_DRINK"),
                day_lo: -1,
                day_hi: 5,
            }
        );
        assert_eq!(max_per_row_for(&f), 168.0);
    }

    #[test]
    fn a_missing_amount_or_category_reads_as_zero_and_null() {
        for raw in [json!(null), json!("text"), json!([]), json!({}), json!({ "personal_finance_category": "x" })] {
            let f = features_from_row(&obj(json!({ "account_id": "a", "amount": null, "date": "2026-03-31", "raw": raw })));
            assert_eq!((f.amount, f.amount_lo, f.amount_hi, f.plaid_pfc_primary.clone()), (0.0, 0.0, 0.0, Json::Null));
            assert_eq!((f.day_lo, f.day_hi), (28, 34));
            assert_eq!(max_per_row_for(&f), 7.0);
        }
    }

    // pg_trgm's similarity. Each expected value is counted by hand from
    // pg_trgm's definition: a padded word "  w o r d " has one trigram per
    // letter plus one, and the answer is shared / (all of a + all of b - shared).

    fn similarity(a: &str, b: &str) -> f32 {
        similarity_of(&trigrams(a), &trigrams(b))
    }

    fn ascii_trigrams(runs: &[&str]) -> Trigrams {
        runs.iter()
            .map(|run| <[u8; 3]>::try_from(run.as_bytes()).unwrap())
            .collect()
    }

    #[test]
    fn a_word_is_lower_cased_and_padded_with_two_blanks_before_and_one_after() {
        assert_eq!(
            trigrams("Word"),
            ascii_trigrams(&["  w", " wo", "wor", "ord", "rd "])
        );
        assert_eq!(trigrams("a"), ascii_trigrams(&["  a", " a "]));
        // Anything but a letter or a digit only separates words, so a text
        // of nothing else has no trigram.
        assert_eq!(
            trigrams("x_1"),
            ascii_trigrams(&["  x", " x ", "  1", " 1 "])
        );
        assert!(trigrams("").is_empty() && trigrams(" -- _ ").is_empty());
    }

    #[test]
    fn the_similarity_is_the_shared_trigrams_over_all_of_them() {
        // "word" (5) and "two words": "  t", " tw", "two", "wo ", "  w",
        // " wo", "wor", "ord", "rds", "ds " (10); they share 4.
        assert_eq!(similarity("word", "two words"), 4.0 / 11.0);
        // pg_trgm divides as 4-byte floats, and answers one.
        assert_eq!(similarity("word", "two words"), 0.363_636_37);
        // "hello" and "hallo", 6 each, share "  h", "llo", "lo ".
        assert_eq!(similarity("hello", "hallo"), 3.0 / 9.0);
        // "starbucks" (10) against it plus "coffee" (7).
        assert_eq!(similarity("Starbucks", "Starbucks Coffee"), 10.0 / 17.0);
        // "store" adds 4 to "starbucks" ("  s" and " st" it has), "1234" 5.
        assert_eq!(similarity("Starbucks", "STARBUCKS STORE 1234"), 10.0 / 19.0);
        assert_eq!(
            similarity("STARBUCKS STORE 1234", "STARBUCKS STORE 0042"),
            14.0 / 24.0
        );
        // "netflix" (8) and "com" (4); "amazon" (7) and "prime" (6);
        // "shell" (6), "oil" (4) and "12345" (6).
        assert_eq!(similarity("Netflix", "Netflix.com"), 8.0 / 12.0);
        assert_eq!(similarity("Amazon", "Amazon Prime"), 7.0 / 13.0);
        assert_eq!(similarity("Shell", "Shell Oil 12345"), 6.0 / 16.0);
        assert_eq!(similarity("abc", "xyz"), 0.0);
        // The trigrams are a set: case, word order, separators and repeats do not count.
        for (a, b) in [
            ("Netflix", "NETFLIX"),
            ("two  words", "words,two"),
            ("aaaa", "aaa"),
            ("7-Eleven", "7 ELEVEN"),
            ("foo_bar", "bar foo"),
        ] {
            assert_eq!(similarity(a, b), 1.0, "{a} / {b}");
        }
        // Without a trigram on either side, nothing is alike.
        assert_eq!(similarity("", "abc"), 0.0);
        assert_eq!(similarity("--", "--"), 0.0);
        for (a, b) in [
            ("word", "two words"),
            ("Shell", "Shell Oil 12345"),
            ("", "abc"),
        ] {
            assert_eq!(similarity(a, b), similarity(b, a));
        }
    }

    #[test]
    fn half_the_trigrams_is_alike_and_less_is_not() {
        // "abcde" and "abcdx", 6 each, share "  a", " ab", "abc", "bcd": 4 / 8.
        assert_eq!(similarity("abcde", "abcdx"), 0.5);
        // "abcd" and "abce", 5 each, share 3: 3 / 7.
        assert_eq!(similarity("abcd", "abce"), 3.0 / 7.0);
        let mut alike = Alike::new(Some("abcde".to_string()));
        assert!(alike.matches(Some("abcdx")));
        assert!(!alike.matches(Some("vwxyz")));
        assert!(!alike.matches(None));
        assert!(!Alike::new(None).matches(Some("abcde")));
    }

    #[test]
    fn a_letter_beyond_ascii_is_a_letter_and_has_a_lower_case() {
        // "naïve" is one word of 6 trigrams; "na ve" is two of 3 each. They
        // share "  n", " na", "ve ": 3 / 9 (as two words, "naïve" would be "na ve").
        assert_eq!(similarity("naïve", "na ve"), 3.0 / 9.0);
        assert_eq!(similarity("CAFÉ", "café"), 1.0);
        // "afé" and "fé " are not "afe" and "fe ": 3 shared of 7.
        assert_eq!(similarity("café", "cafe"), 3.0 / 7.0);
        // The runs with a two-byte letter in them are kept as CRC bytes. These
        // are not counted by hand: they are what `show_trgm` answers for the
        // two words on Postgres 16 (pg_trgm 1.6), 0xb96f40 being [0xb9, 0x6f, 0x40].
        let crc = |values: &[u32]| -> Trigrams {
            values
                .iter()
                .map(|v| [(v >> 16) as u8, (v >> 8) as u8, *v as u8])
                .collect()
        };
        assert_eq!(
            trigrams("naïve"),
            &ascii_trigrams(&["  n", " na", "ve "]) | &crc(&[0xb96f40, 0xd8acd7, 0x59a8da])
        );
        assert_eq!(
            trigrams("café"),
            &ascii_trigrams(&["  c", " ca", "caf"]) | &crc(&[0xef5960, 0x544980])
        );
    }

    #[test]
    fn a_run_with_a_multibyte_character_is_kept_as_three_bytes_of_its_legacy_crc() {
        // `pg_crc32_table` as pg_crc.c lists it.
        assert_eq!(
            [
                CRC32_TABLE[0],
                CRC32_TABLE[1],
                CRC32_TABLE[2],
                CRC32_TABLE[255]
            ],
            [0, 0x7707_3096, 0xEE0E_612C, 0x2D02_EF8D]
        );
        // By hand: 0xFFFFFFFF; index (0xFF ^ 0x00) = 255; table[255] ^ 0xFFFFFF00 = 0xD2FD108D; inverted.
        assert_eq!(legacy_crc32(&[0x00]), 0x2D02_EF72);
        assert_eq!(legacy_crc32(&[]), 0);
        let bytes = legacy_crc32("afé".as_bytes()).to_le_bytes();
        assert_eq!(trigram(&['a', 'f', 'é']), [bytes[0], bytes[1], bytes[2]]);
        assert_eq!(trigram(&['a', 'f', 'e']), *b"afe");
    }

    // The per-row score

    /// A Starbucks coffee of 5.75 in store, on the 13th: every feature present.
    fn starbucks() -> TargetFeatures {
        features_from_row(&obj(json!({
            "account_id": "acc-1",
            "name": "STARBUCKS STORE 1234",
            "merchant_name": "Starbucks",
            "amount": 5.75,
            "date": "2026-11-13",
            "payment_channel": "in store",
            "raw": { "personal_finance_category": { "primary": "FOOD_AND_DRINK" } },
        })))
    }

    /// A row as `select_features` reads it, with its category.
    #[allow(clippy::too_many_arguments)]
    fn history_row(
        category: Option<&str>,
        merchant_name: Option<&str>,
        name: Option<&str>,
        amount: f64,
        channel: Option<&str>,
        account_id: &str,
        pfc: Option<&str>,
        date: &str,
    ) -> Obj {
        obj(json!({
            "label_category_id": category, "merchant_name": merchant_name, "name": name, "amount": amount,
            "payment_channel": channel, "account_id": account_id, "plaid_pfc_primary": pfc, "date": date,
        }))
    }

    /// The scores of these rows against `target`:
    ///   h1 merchant 100, name 50, amount 5, channel 1, account 1, PFC 10, day 1
    ///   h2 merchant 100, name 50, PFC 10
    ///   h3 amount 5, channel 1, account 1, day 1 (another merchant)
    ///   h4 channel 1, account 1, day 1 (the same merchant, but money in)
    ///   h5 amount 5, account 1, day 1 (nothing else to compare: all null)
    ///   h6 merchant 100
    fn history() -> Vec<Obj> {
        let food = Some("FOOD_AND_DRINK");
        vec![
            history_row(
                Some("coffee"),
                Some("Starbucks Coffee"),
                Some("STARBUCKS STORE 0042"),
                5.25,
                Some("in store"),
                "acc-1",
                food,
                "2026-10-12",
            ),
            history_row(
                Some("coffee"),
                Some("Starbucks"),
                Some("Starbucks"),
                20.0,
                Some("online"),
                "acc-2",
                food,
                "2026-09-25",
            ),
            history_row(
                Some("fuel"),
                Some("Shell"),
                Some("SHELL OIL"),
                5.5,
                Some("in store"),
                "acc-1",
                Some("TRANSPORTATION"),
                "2026-10-14",
            ),
            history_row(
                Some("refunds"),
                Some("Starbucks"),
                None,
                -5.75,
                Some("in store"),
                "acc-1",
                food,
                "2026-08-13",
            ),
            history_row(
                Some("misc"),
                None,
                None,
                6.0,
                None,
                "acc-1",
                None,
                "2026-10-11",
            ),
            history_row(
                Some("treats"),
                Some("Starbucks Reserve"),
                Some("RESERVE ROASTERY"),
                30.0,
                Some("online"),
                "acc-3",
                Some("GENERAL_MERCHANDISE"),
                "2026-10-02",
            ),
        ]
    }

    fn scores(target: &TargetFeatures, rows: &[Obj]) -> Vec<i64> {
        let mut scorer = Scorer::new(target).unwrap();
        rows.iter()
            .map(|row| scorer.score(&Candidate::of(row)))
            .collect()
    }

    #[test]
    fn the_score_sums_the_weights_of_the_features_a_row_shares_with_the_target() {
        assert_eq!(scores(&starbucks(), &history()), [168, 160, 8, 3, 7, 100]);
    }

    #[test]
    fn the_identity_features_need_the_targets_sign_unless_it_has_none() {
        // A target of amount zero has no direction: the refund is the same merchant and PFC.
        let directionless = TargetFeatures {
            amount: 0.0,
            ..starbucks()
        };
        assert_eq!(scores(&directionless, &history())[3], 113);
        // A row without an amount has no direction either: only a directionless target matches it.
        let no_amount = obj(
            json!({ "merchant_name": "Starbucks", "amount": null, "account_id": "acc-9", "date": "2026-10-01" }),
        );
        assert_eq!(scores(&starbucks(), std::slice::from_ref(&no_amount)), [0]);
        assert_eq!(scores(&directionless, &[no_amount]), [100]);
    }

    #[test]
    fn a_feature_the_target_lacks_scores_nothing() {
        let bare = TargetFeatures {
            merchant_name: Json::Null,
            name: Json::Null,
            payment_channel: Json::Null,
            plaid_pfc_primary: Json::Null,
            ..starbucks()
        };
        assert_eq!(scores(&bare, &history()), [7, 0, 7, 2, 7, 0]);
        // Null matches no null: a row without a channel or an account is not the target's.
        let nothing = TargetFeatures {
            account_id: Json::Null,
            ..bare
        };
        let row = obj(
            json!({ "amount": 100, "payment_channel": null, "account_id": null, "date": "2026-10-01" }),
        );
        assert_eq!(scores(&nothing, &[row]), [0]);
    }

    #[test]
    fn the_winner_is_the_highest_sum_of_the_scores_over_the_floor() {
        let (target, rows) = (starbucks(), history());
        let mut scorer = Scorer::new(&target).unwrap();
        let mut winner = |floor| winning_category(&rows, &mut scorer, floor);
        // Above 19: coffee twice (168 + 160), treats once (100).
        assert_eq!(
            winner(19),
            Some(Winner {
                label_category_id: Some("coffee"),
                accepted: 328,
                count_matched: 2
            })
        );
        assert_eq!(winner(15), winner(19));
        // A floor between the two coffee rows leaves one; above them all, none.
        assert_eq!(
            winner(165),
            Some(Winner {
                label_category_id: Some("coffee"),
                accepted: 168,
                count_matched: 1
            })
        );
        assert_eq!(winner(168), None);
    }

    #[test]
    fn of_equal_sums_the_category_first_over_the_floor_wins_and_a_null_category_can_win() {
        let target = starbucks();
        let mut scorer = Scorer::new(&target).unwrap();
        // h6 scores 100; a copy of it in another category ties with it.
        let treats = history().remove(5);
        let mut other = treats.clone();
        other.insert("label_category_id".into(), json!("other"));
        let mut winner = |rows: &[Obj]| {
            winning_category(rows, &mut scorer, 99)
                .map(|winner| winner.label_category_id.map(str::to_string))
        };
        assert_eq!(
            winner(&[treats.clone(), other.clone()]),
            Some(Some("treats".to_string()))
        );
        assert_eq!(
            winner(&[other, treats.clone()]),
            Some(Some("other".to_string()))
        );
        let mut uncategorized = treats;
        uncategorized.insert("label_category_id".into(), Json::Null);
        assert_eq!(winner(&[uncategorized]), Some(None));
    }

    // The feature signal, against the database

    fn days_ago(n: i64) -> String {
        (chrono::Utc::now().date_naive() - chrono::Duration::days(n))
            .format("%Y-%m-%d")
            .to_string()
    }

    #[test]
    fn the_signal_scores_the_users_confirmed_history_and_the_rejections_of_the_winner() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            // Ann and Bob share data; the budget is Bob's, and Ann labels with
            // it through the group. Fuel is a category of Cy's, outside it.
            let (ann, bob, cy) = (
                new_user("ann").await,
                new_user("bob").await,
                new_user("cy").await,
            );
            share(&[&ann, &bob]).await;
            let (budget, section) = new_section(&bob).await;
            let (_, cys_section) = new_section(&cy).await;
            let mut categories = std::collections::HashMap::new();
            for name in ["coffee", "treats", "refunds", "misc"] {
                categories.insert(name, new_category(&bob, &section).await);
            }
            categories.insert("fuel", new_category(&cy, &cys_section).await);

            let pfc =
                |primary: &str| json!({ "personal_finance_category": { "primary": primary } });
            let confirmed = |row: &Obj, confidence: f64| {
                let mut row = row.clone();
                let category = row.shift_remove("label_category_id").unwrap();
                row.insert(
                    "label_category_id".into(),
                    json!(categories[category.as_str().unwrap()]),
                );
                row.insert("label_category_confidence".into(), json!(confidence));
                row.insert(
                    "raw".into(),
                    row.get("plaid_pfc_primary")
                        .and_then(Json::as_str)
                        .map(pfc)
                        .unwrap_or(Json::Null),
                );
                row.shift_remove("plaid_pfc_primary");
                Json::Object(row)
            };
            let rows = history();
            for row in &rows {
                new_transaction(&ann, confirmed(row, 1.0)).await;
            }
            // Not evidence: a mere suggestion, a deleted row, another user's.
            let mut h1_as_treats = rows[0].clone();
            h1_as_treats.insert("label_category_id".into(), json!("treats"));
            new_transaction(&ann, confirmed(&h1_as_treats, 0.7)).await;
            let deleted = new_transaction(&ann, confirmed(&h1_as_treats, 1.0)).await;
            assert!(transaction::TABLE
                .soft_delete(&json!(deleted), None)
                .await
                .unwrap());
            let mut bobs = rows[1].clone();
            bobs.insert("label_category_id".into(), json!("treats"));
            for (column, value) in [
                ("amount", json!(5.25)),
                ("payment_channel", json!("in store")),
                ("account_id", json!("acc-1")),
                ("date", json!("2026-10-12")),
            ] {
                bobs.insert(column.into(), value);
            }
            new_transaction(&bob, confirmed(&bobs, 1.0)).await;

            // Rejections are scored on their transactions (105 for these: merchant and amount).
            let rejected = json!({ "merchant_name": "Starbucks", "amount": 5.6, "account_id": "acc-9", "date": "2026-10-20" });
            let shell = json!({ "merchant_name": "Shell", "amount": 5.6, "account_id": "acc-9", "date": "2026-10-20" });
            for (owner, columns, category, delete) in [
                (&ann, &rejected, "coffee", false),
                (&ann, &rejected, "coffee", true),
                (&ann, &shell, "coffee", false),
                (&ann, &rejected, "treats", false),
                (&bob, &rejected, "coffee", false),
            ] {
                let tx = new_transaction(owner, columns.clone()).await;
                add_rejected_category(owner, &tx, &categories[category])
                    .await
                    .unwrap()
                    .unwrap();
                if delete {
                    assert!(transaction::TABLE
                        .soft_delete(&json!(tx), None)
                        .await
                        .unwrap());
                }
            }

            let target = starbucks();
            let max = max_per_row_for(&target);
            let expected = |category: &str, accepted: f64, count_matched: f64, rejected: f64| {
                Some(FeatureSignal {
                    label_category_id: json!(categories[category]),
                    label_budget_id: json!(budget),
                    accepted,
                    rejected,
                    count_matched,
                    max_per_row: max,
                })
            };
            assert_eq!(
                signal_of(&ann.user_id, &target, 19).await,
                expected("coffee", 328.0, 2.0, 105.0)
            );
            assert_eq!(
                signal_of(&ann.user_id, &target, 15).await,
                expected("coffee", 328.0, 2.0, 105.0)
            );
            // No rejection scores over 165.
            assert_eq!(
                signal_of(&ann.user_id, &target, 165).await,
                expected("coffee", 168.0, 1.0, 0.0)
            );
            assert_eq!(
                signal_of(&ann.user_id, &target, 400).await,
                None
            );
            // Each user's history is their own, and so are their rejections:
            // Bob's one confirmed row decides for Bob. Cy has no history.
            assert_eq!(
                signal_of(&bob.user_id, &target, 19).await,
                expected("treats", 168.0, 1.0, 0.0)
            );
            assert_eq!(
                signal_of(&cy.user_id, &target, 19).await,
                None
            );

            // The winner must be a category of the group: fuel wins a tank of
            // petrol (101: merchant and day), but it is Cy's.
            let petrol = TargetFeatures {
                merchant_name: json!("Shell"),
                name: Json::Null,
                amount: 40.0,
                amount_lo: 30.0,
                amount_hi: 50.0,
                payment_channel: Json::Null,
                account_id: json!("acc-x"),
                plaid_pfc_primary: Json::Null,
                day_lo: -2,
                day_hi: 40,
            };
            let history = pool()
                .query(confirmed_history(&ann.user_id).unwrap())
                .await
                .unwrap()
                .rows;
            let winner =
                winning_category(&history, &mut Scorer::new(&petrol).unwrap(), 19).unwrap();
            assert_eq!(
                (winner.label_category_id, winner.accepted),
                (Some(categories["fuel"].as_str()), 101)
            );
            assert_eq!(
                signal_of(&ann.user_id, &petrol, 19).await,
                None
            );
        })
    }

    /// A new split of `owner`'s of the transaction: an account and a date, then `columns`.
    async fn new_split(owner: &MaskedUser, transaction_id: &str, columns: Json) -> String {
        let mut row = obj(
            json!({ "user_id": owner.user_id, "transaction_id": transaction_id, "account_id": "acc-1", "date": "2026-03-05" }),
        );
        row.extend(obj(columns));
        let inserted = split_transaction::TABLE
            .insert(&row, Some(&["split_transaction_id"]), false)
            .await
            .unwrap()
            .unwrap();
        inserted["split_transaction_id"]
            .as_str()
            .unwrap()
            .to_string()
    }

    #[test]
    fn the_unlabeled_splits_are_the_live_ones_of_a_live_parent_of_the_last_week() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (ann, bob) = (new_user("ann").await, new_user("bob").await);
            let parent = |date: String| {
                json!({
                    "merchant_name": "Corner Shop", "name": "CORNER SHOP", "amount": 12.5, "payment_channel": "in store",
                    "date": date, "raw": { "personal_finance_category": { "primary": "FOOD_AND_DRINK" } },
                })
            };
            let recent = new_transaction(&ann, parent(days_ago(1))).await;
            let six_days = new_transaction(&ann, parent(days_ago(6))).await;
            let eight_days = new_transaction(&ann, parent(days_ago(8))).await;
            let deleted = new_transaction(&ann, parent(days_ago(1))).await;
            assert!(transaction::TABLE
                .soft_delete(&json!(deleted), None)
                .await
                .unwrap());
            let bobs = new_transaction(&bob, parent(days_ago(1))).await;

            let wanted = [
                new_split(&ann, &recent, json!({})).await,
                new_split(&ann, &six_days, json!({})).await,
            ];
            let (_, section) = new_section(&ann).await;
            let assigned = new_category(&ann, &section).await;
            new_split(&ann, &recent, json!({ "label_category_confidence": 1 })).await;
            new_split(&ann, &recent, json!({ "label_category_confidence": 0 })).await;
            new_split(&ann, &recent, json!({ "label_category_id": assigned })).await;
            let deleted_split = new_split(&ann, &recent, json!({})).await;
            assert!(split_transaction::TABLE
                .soft_delete(&json!(deleted_split), None)
                .await
                .unwrap());
            new_split(&ann, &eight_days, json!({})).await;
            new_split(&ann, &deleted, json!({})).await;
            // A split of someone else's transaction, and someone else's split.
            new_split(&ann, &bobs, json!({})).await;
            new_split(&bob, &bobs, json!({})).await;

            let mut found = fetch_unlabeled_splits(&ann.user_id).await.unwrap();
            found.sort_by_key(|target| wanted.iter().position(|id| *id == target.id));
            assert_eq!(
                found
                    .iter()
                    .map(|target| target.id.clone())
                    .collect::<Vec<_>>(),
                wanted
            );
            // Every feature comes from the parent.
            let mut expected = obj(parent(days_ago(1)));
            expected.insert("account_id".into(), json!("acc-1"));
            assert_eq!(found[0].features, features_from_row(&expected));
        })
    }

    async fn label_of(table: &Table, id: &str) -> Row {
        let rows = table
            .query(
                vec![(table.primary_key.to_string(), id.into())],
                SearchFilters::default(),
                None,
            )
            .await
            .unwrap();
        rows.into_iter().next().unwrap()
    }

    fn label(row: &Row) -> (Json, Json, Json) {
        (
            row["label_category_id"].clone(),
            row["label_budget_id"].clone(),
            row["label_category_confidence"].clone(),
        )
    }

    #[test]
    fn a_suggestion_is_written_only_while_the_row_is_still_unlabeled() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let ann = new_user("ann").await;
            let (budget, section) = new_section(&ann).await;
            let (suggested, confirmed) = (
                new_category(&ann, &section).await,
                new_category(&ann, &section).await,
            );
            let signal = FeatureSignal {
                label_category_id: json!(suggested),
                label_budget_id: json!(budget),
                accepted: 0.0,
                rejected: 0.0,
                count_matched: 0.0,
                max_per_row: 0.0,
            };
            let labeled = json!({ "label_category_id": confirmed, "label_budget_id": budget, "label_category_confidence": 1 });
            let legacy_labeled = json!({ "label_category_id": confirmed, "label_budget_id": budget, "date": days_ago(1) });
            let (unlabeled_tx, labeled_tx, legacy_tx) = (
                new_transaction(&ann, json!({})).await,
                new_transaction(&ann, labeled.clone()).await,
                new_transaction(&ann, legacy_labeled).await,
            );
            let (unlabeled_split, labeled_split, legacy_split) = (
                new_split(&ann, &unlabeled_tx, json!({})).await,
                new_split(&ann, &unlabeled_tx, labeled).await,
                new_split(&ann, &unlabeled_tx, json!({ "label_category_id": confirmed, "label_budget_id": budget })).await,
            );

            assert!(!fetch_unlabeled(&ann.user_id)
                .await
                .unwrap()
                .iter()
                .any(|target| target.id == legacy_tx));

            apply_label(&unlabeled_tx, &ann.user_id, &signal, 0.7)
                .await
                .unwrap();
            apply_label(&labeled_tx, &ann.user_id, &signal, 0.7)
                .await
                .unwrap();
            apply_label(&legacy_tx, &ann.user_id, &signal, 0.7)
                .await
                .unwrap();
            apply_label_to_split(&unlabeled_split, &ann.user_id, &signal, 0.7)
                .await
                .unwrap();
            apply_label_to_split(&labeled_split, &ann.user_id, &signal, 0.7)
                .await
                .unwrap();
            apply_label_to_split(&legacy_split, &ann.user_id, &signal, 0.7)
                .await
                .unwrap();

            let written = (json!(suggested), json!(budget), json!(0.7));
            let kept = (json!(confirmed), json!(budget), json!(1));
            let kept_legacy = (json!(confirmed), json!(budget), Json::Null);
            assert_eq!(
                label(&label_of(&transaction::TABLE, &unlabeled_tx).await),
                written
            );
            assert_eq!(
                label(&label_of(&transaction::TABLE, &labeled_tx).await),
                kept
            );
            assert_eq!(
                label(&label_of(&transaction::TABLE, &legacy_tx).await),
                kept_legacy
            );
            assert_eq!(
                label(&label_of(&split_transaction::TABLE, &unlabeled_split).await),
                written
            );
            assert_eq!(
                label(&label_of(&split_transaction::TABLE, &labeled_split).await),
                kept
            );
            assert_eq!(
                label(&label_of(&split_transaction::TABLE, &legacy_split).await),
                kept_legacy
            );
        })
    }

    #[test]
    fn a_user_with_enough_confirmed_history_gets_a_suggestion_for_a_recent_transaction_and_its_split(
    ) {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let ann = new_user("ann").await;
            let (budget, section) = new_section(&ann).await;
            let coffee = new_category(&ann, &section).await;
            let yesterday = days_ago(1);
            let day = &yesterday[8..10];
            // Three confirmed rows that match everything the target has:
            // merchant, amount, account and day (107 each, the most there is).
            for _ in 0..3 {
                let row = json!({
                    "merchant_name": "Blue Bottle", "amount": 5, "date": format!("2025-01-{day}"),
                    "label_category_id": coffee, "label_budget_id": budget, "label_category_confidence": 1,
                });
                new_transaction(&ann, row).await;
            }
            let target = new_transaction(
                &ann,
                json!({ "merchant_name": "Blue Bottle", "amount": 5, "date": yesterday }),
            )
            .await;
            let split = new_split(&ann, &target, json!({})).await;

            assert_eq!(process_user_suggestions(&ann.user_id).await.unwrap(), 2);
            // A perfect quality ships at the 0.98 ceiling.
            let suggested = (json!(coffee), json!(budget), json!(0.98));
            assert_eq!(
                label(&label_of(&transaction::TABLE, &target).await),
                suggested
            );
            assert_eq!(
                label(&label_of(&split_transaction::TABLE, &split).await),
                suggested
            );
            // Labeled now: nothing is left to suggest.
            assert_eq!(process_user_suggestions(&ann.user_id).await.unwrap(), 0);
        })
    }
}
