//! Alarms for server errors. Each goes to the monitor's event API first
//! (`MONITOR_EVENTS_URL`), and to the Discord webhook (`DISCORD_ALARM_WEBHOOK`)
//! when the monitor is not set up or cannot take it; the webhook keeps a
//! per-key cooldown and a global per-window ceiling.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use serde_json::json;
use tokio::sync::Semaphore;
use url::Url;

use crate::js::{js_slice_start, Json, JsDate, Obj};
use crate::server::logger;
use crate::server::validation::js_trim;

const COOLDOWN_MS: f64 = 60_000.0;

/// Ceiling on webhook POSTs per cooldown window across all keys.
pub const MAX_SENDS_PER_WINDOW: usize = 10;

/// Slots at the top of the ceiling that only single-shot sources (the crash handlers) may take.
pub const SINGLE_SHOT_RESERVE: usize = 2;

/// How long one push to the monitor may take.
const PUSH_TIMEOUT: Duration = Duration::from_secs(5);

/// The wait before the one retry of a push that got no answer or a 5xx.
const PUSH_RETRY_DELAY: Duration = Duration::from_secs(1);

/// A single-shot alarm's only push: short enough to leave the webhook time within [`CRASH_ALARM_TIMEOUT`].
const SINGLE_SHOT_PUSH_TIMEOUT: Duration = Duration::from_secs(2);

/// Pushes under way at once; an alarm past them goes to the webhook.
const MAX_PUSHES_IN_FLIGHT: usize = 32;

/// The back-off after a 429 whose `Retry-After` is not a number of seconds.
const DEFAULT_BACKOFF_MS: f64 = 1_000.0;

/// The longest back-off a 429's `Retry-After` is honoured for: a day, as the
/// monitor asks for at most until midnight UTC, when a source's daily cap ends.
const MAX_BACKOFF_MS: f64 = 86_400_000.0;

/// How often, at most, each kind of push that did not get through is logged.
const PUSH_LOG_EVERY_MS: f64 = 60_000.0;

/// The `threshold` that has the monitor alarm on every event of the alarm's key.
const EVERY_EVENT: &str = ">0";

// The monitor's limits on an event's text, in UTF-16 units. It cuts what is
// longer; cutting here too keeps a push under its 64 KiB whatever a client reports.
const TITLE_MAX: usize = 200;
const DETAIL_MAX: usize = 4_000;
const KEY_MAX: usize = 200;
const FIELD_VALUE_MAX: usize = 500;

struct State {
    last_alarm_at: HashMap<String, f64>,
    send_timestamps: Vec<f64>,
}

static STATE: LazyLock<Mutex<State>> =
    LazyLock::new(|| Mutex::new(State { last_alarm_at: HashMap::new(), send_timestamps: Vec::new() }));

/// The shared HTTP client for outbound calls. It honours `HTTPS_PROXY` and the
/// system certificate store (`SSL_CERT_FILE`). An error when no client can be
/// built: see [`build_client`].
pub fn http_client() -> anyhow::Result<&'static reqwest::Client> {
    static CLIENT: LazyLock<Result<reqwest::Client, String>> = LazyLock::new(|| build_client("shared", |builder| builder));
    CLIENT.as_ref().map_err(anyhow::Error::msg)
}

/// Builds the HTTP client `configure` sets up, on the system certificate store.
///
/// That fails when no CA certificate can be read: `SSL_CERT_FILE` names a file
/// the process cannot read, or the image has no `ca-certificates`. The client
/// then trusts no certificate, so every https call fails with a certificate
/// error, and plain http calls still work.
/// A client that cannot be built even so is the error every call answers with.
/// Either is logged here, once per client.
pub fn build_client(name: &str, configure: fn(reqwest::ClientBuilder) -> reqwest::ClientBuilder) -> Result<reqwest::Client, String> {
    let no_store = match configure(reqwest::Client::builder()).build() {
        Ok(client) => return Ok(client),
        Err(error) => anyhow::Error::new(error),
    };
    match configure(reqwest::Client::builder()).tls_certs_only([]).build() {
        Ok(client) => {
            logger::error(
                "The HTTP client has no CA certificates: every https call will fail",
                Some(&crate::ctx! { "client": name }),
                Some(&no_store),
            );
            Ok(client)
        }
        Err(error) => {
            let error = anyhow::Error::new(error);
            logger::error(
                "The HTTP client could not be built: every outbound call will fail",
                Some(&crate::ctx! { "client": name }),
                Some(&error),
            );
            Err(format!("The HTTP client could not be built: {error:#}"))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Warning,
    Error,
}

impl Severity {
    fn name(self) -> &'static str {
        match self {
            Severity::Warning => "warning",
            Severity::Error => "error",
        }
    }
}

/// One alarm: the event the monitor is pushed, and the embed the Discord
/// webhook is posted when the monitor cannot take it.
#[derive(Clone, Debug, PartialEq)]
pub struct Alarm {
    /// The event's `kind`: the alarm site, as a stable machine name.
    pub kind: &'static str,
    pub severity: Severity,
    /// One line: the event's title, and the embed's after its prefix.
    pub title: String,
    /// The event's detail, in plain text; none when empty.
    pub detail: String,
    /// The ids, codes and counts the alarm is about: the event's `fields`.
    pub fields: Obj,
    /// The embed's description, in Discord's markdown.
    pub description: String,
    /// The cooldown bucket, on the monitor and on the webhook; the title when `None`.
    pub key: Option<String>,
    /// A source that fires once and is never retried: it may take the
    /// webhook's reserved slots, and gets one short push.
    pub single_shot: bool,
    /// The event's `threshold`: when the monitor alarms on the events of its
    /// key. Every alarm here has `">0"`, so the monitor alarms on each one, as
    /// each was a Discord post before the monitor took them.
    pub threshold: &'static str,
}

impl Alarm {
    pub fn error(kind: &'static str, title: impl Into<String>) -> Self {
        Self::new(kind, Severity::Error, title.into())
    }

    pub fn warning(kind: &'static str, title: impl Into<String>) -> Self {
        Self::new(kind, Severity::Warning, title.into())
    }

    fn new(kind: &'static str, severity: Severity, title: String) -> Self {
        Alarm {
            kind,
            severity,
            title,
            detail: String::new(),
            fields: Obj::new(),
            description: String::new(),
            key: None,
            single_shot: false,
            threshold: EVERY_EVENT,
        }
    }

    /// The failure the alarm reports: the event's detail, and the embed's `**Error:**` line.
    pub fn with_error(self, error: impl std::fmt::Display) -> Self {
        let detail = error.to_string();
        Alarm { description: format!("**Error:** {detail}"), detail, ..self }
    }

    pub fn with_detail(self, detail: impl Into<String>) -> Self {
        Alarm { detail: detail.into(), ..self }
    }

    pub fn with_description(self, description: impl Into<String>) -> Self {
        Alarm { description: description.into(), ..self }
    }

    pub fn with_key(self, key: impl Into<String>) -> Self {
        Alarm { key: Some(key.into()), ..self }
    }

    pub fn with_field(mut self, name: &str, value: impl Into<Json>) -> Self {
        self.fields.insert(name.to_string(), value.into());
        self
    }

    fn cooldown_key(&self) -> &str {
        self.key.as_deref().unwrap_or(&self.title)
    }

    /// Whether the monitor alarms on each of the alarm's events: its threshold is `">0"`.
    fn alarms_on_every_event(&self) -> bool {
        self.threshold == EVERY_EVENT
    }
}

/// `text` cut to `max` UTF-16 units, an ellipsis marking the cut, as the monitor cuts it.
fn cut(text: &str, max: usize) -> String {
    let kept = js_slice_start(text, max);
    if kept.len() == text.len() {
        kept
    } else {
        format!("{}…", js_slice_start(text, max - 1))
    }
}

/// The event the monitor is pushed for `alarm`.
fn event_of(alarm: &Alarm, id: &str) -> Json {
    let mut event = crate::ctx! {
        "id": id,
        "kind": alarm.kind,
        "severity": alarm.severity.name(),
        "title": cut(&alarm.title, TITLE_MAX),
    };
    if !alarm.detail.is_empty() {
        event.insert("detail".into(), json!(cut(&alarm.detail, DETAIL_MAX)));
    }
    event.insert("key".into(), json!(cut(alarm.cooldown_key(), KEY_MAX)));
    if !alarm.fields.is_empty() {
        let fields = alarm.fields.iter().map(|(name, value)| match value {
            Json::String(text) => (name.clone(), json!(cut(text, FIELD_VALUE_MAX))),
            value => (name.clone(), value.clone()),
        });
        event.insert("fields".into(), Json::Object(fields.collect()));
    }
    event.insert("threshold".into(), json!(alarm.threshold));
    Json::Object(event)
}

/// The monitor's `POST /events`, and the token it knows this app by, which
/// is never logged.
struct EventApi {
    url: Url,
    token: String,
}

/// `MONITOR_EVENTS_URL` and `MONITOR_EVENTS_TOKEN`: `None` when both are
/// unset or empty, and what is wrong when only one is set or the URL is not
/// an http or https one.
fn parse_event_api(url: Option<String>, token: Option<String>) -> Result<Option<EventApi>, &'static str> {
    let non_empty = |value: Option<String>| value.map(|value| js_trim(&value).to_string()).filter(|value| !value.is_empty());
    match (non_empty(url), non_empty(token)) {
        (None, None) => Ok(None),
        (Some(_), None) => Err("MONITOR_EVENTS_TOKEN is not set"),
        (None, Some(_)) => Err("MONITOR_EVENTS_URL is not set"),
        (Some(url), Some(token)) => match Url::parse(&url) {
            Ok(url) if matches!(url.scheme(), "http" | "https") => Ok(Some(EventApi { url, token })),
            _ => Err("MONITOR_EVENTS_URL must be an http or https URL"),
        },
    }
}

static EVENT_API: LazyLock<Option<EventApi>> = LazyLock::new(|| {
    match parse_event_api(std::env::var("MONITOR_EVENTS_URL").ok(), std::env::var("MONITOR_EVENTS_TOKEN").ok()) {
        Ok(Some(api)) => {
            let url = format!("{}{}", api.url.origin().ascii_serialization(), api.url.path());
            logger::info(
                "Alarms go to the monitor, and to the Discord webhook when it cannot take them",
                Some(&crate::ctx! { "url": url }),
            );
            Some(api)
        }
        Ok(None) => None,
        Err(problem) => {
            logger::warn("Alarms go to the Discord webhook only", Some(&crate::ctx! { "reason": problem }), None);
            None
        }
    }
});

/// Reads the monitor's settings, and logs where alarms go.
pub fn initialize() {
    LazyLock::force(&EVENT_API);
}

/// What became of a push to the monitor.
enum Pushed {
    /// The monitor took the event (2xx).
    Taken,
    /// The monitor answered 429, now or within its `Retry-After`, so the
    /// event was not pushed: why, for the log.
    HeldBack(String),
    /// The monitor did not take the event: why, for the log.
    Failed(String),
}

/// A kind of push problem, logged at most once a minute, counting the ones in between.
#[derive(Default)]
struct Throttled {
    logged_at_ms: Option<f64>,
    unlogged: u64,
}

impl Throttled {
    /// Whether one more problem at `now` is logged, with how many went unlogged since the last line.
    fn log_now(&mut self, now: f64) -> Option<u64> {
        if self.logged_at_ms.is_some_and(|at| now - at < PUSH_LOG_EVERY_MS) {
            self.unlogged += 1;
            return None;
        }
        self.logged_at_ms = Some(now);
        Some(std::mem::take(&mut self.unlogged))
    }
}

#[derive(Default)]
struct PushState {
    /// No push before then (ms since the epoch): the monitor answered 429.
    backoff_until_ms: f64,
    failed: Throttled,
    held_back: Throttled,
    dropped: Throttled,
}

impl PushState {
    /// Holds pushes back until `until_ms`, or later if a 429 already asked for longer:
    /// a push answered after another, with a shorter `Retry-After`, never cuts the wait.
    fn back_off_until(&mut self, until_ms: f64) {
        self.backoff_until_ms = self.backoff_until_ms.max(until_ms);
    }
}

static PUSH_STATE: LazyLock<Mutex<PushState>> = LazyLock::new(Mutex::default);

static PUSHES_IN_FLIGHT: Semaphore = Semaphore::const_new(MAX_PUSHES_IN_FLIGHT);

/// How long a 429 asks to wait: its `Retry-After` in seconds, at most [`MAX_BACKOFF_MS`].
fn backoff_ms(retry_after: Option<&str>) -> f64 {
    retry_after
        .and_then(|seconds| seconds.trim().parse::<u64>().ok())
        .map_or(DEFAULT_BACKOFF_MS, |seconds| (seconds as f64 * 1_000.0).min(MAX_BACKOFF_MS))
}

/// Pushes the alarm's event, retrying once with the same id after no answer
/// or a 5xx. A 503's `Retry-After` is not waited for: the monitor sends one,
/// up to the end of the day, when it will not post the alarm.
async fn push(api: &EventApi, alarm: &Alarm) -> Pushed {
    let wait_ms = PUSH_STATE.lock().unwrap().backoff_until_ms - JsDate::now_ms();
    if wait_ms > 0.0 {
        return Pushed::HeldBack(format!("backing off for {wait_ms} ms more"));
    }
    let Ok(_permit) = PUSHES_IN_FLIGHT.try_acquire() else {
        return Pushed::Failed(format!("{MAX_PUSHES_IN_FLIGHT} pushes are already under way"));
    };
    let client = match http_client() {
        Ok(client) => client,
        Err(error) => return Pushed::Failed(format!("{error:#}")),
    };
    let event = event_of(alarm, &uuid::Uuid::new_v4().to_string());
    let (timeout, mut retries) = if alarm.single_shot { (SINGLE_SHOT_PUSH_TIMEOUT, 0) } else { (PUSH_TIMEOUT, 1) };
    loop {
        let sent = client.post(api.url.clone()).bearer_auth(&api.token).timeout(timeout).json(&event).send().await;
        let failure = match sent {
            Ok(response) if response.status().is_success() => return Pushed::Taken,
            Ok(response) if response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS => {
                let retry_after = response.headers().get(reqwest::header::RETRY_AFTER).and_then(|value| value.to_str().ok());
                let wait_ms = backoff_ms(retry_after);
                PUSH_STATE.lock().unwrap().back_off_until(JsDate::now_ms() + wait_ms);
                return Pushed::HeldBack(format!("status 429, backing off for {wait_ms} ms"));
            }
            Ok(response) if response.status().is_server_error() => format!("status {}", response.status().as_u16()),
            Ok(response) => return Pushed::Failed(format!("status {}", response.status().as_u16())),
            Err(error) => format!("{:#}", anyhow::Error::new(error)),
        };
        if retries == 0 {
            return Pushed::Failed(failure);
        }
        retries -= 1;
        tokio::time::sleep(PUSH_RETRY_DELAY).await;
    }
}

fn log_push_problem(message: &str, unlogged: Option<u64>, alarm: &Alarm, reason: &str) {
    let Some(unlogged) = unlogged else { return };
    logger::warn(message, Some(&push_problem_context(alarm, reason, unlogged)), None);
}

fn push_problem_context(alarm: &Alarm, reason: &str, unlogged: u64) -> logger::Context {
    let mut context = crate::ctx! { "kind": alarm.kind, "reason": reason };
    if unlogged > 0 {
        context.insert("unloggedSinceLastLine".into(), json!(unlogged));
    }
    context
}

/// Whether the alarm goes to the webhook after its push, and the log line
/// saying why, at most once a minute: when the monitor did not take it, or
/// asked to wait (429) and the alarm's threshold is `">0"`, so the monitor
/// would have alarmed on it. One with any other threshold is dropped then, as
/// the monitor reports a flood itself.
fn falls_back(alarm: &Alarm, pushed: Pushed) -> bool {
    let now = JsDate::now_ms();
    let mut state = PUSH_STATE.lock().unwrap();
    let (throttle, message, reason, falls_back) = match pushed {
        Pushed::Taken => return false,
        Pushed::HeldBack(reason) if alarm.alarms_on_every_event() => (
            &mut state.held_back,
            "Alarm not pushed: the monitor asked to slow down; posting it to the Discord webhook",
            reason,
            true,
        ),
        Pushed::HeldBack(reason) => (&mut state.dropped, "Alarm dropped: the monitor asked to slow down", reason, false),
        Pushed::Failed(reason) => (
            &mut state.failed,
            "Alarm push to the monitor failed; falling back to the Discord webhook",
            reason,
            true,
        ),
    };
    let unlogged = throttle.log_now(now);
    drop(state);
    log_push_problem(message, unlogged, alarm, &reason);
    falls_back
}

/// Sends an alarm: to the monitor when it is set up, and to the Discord
/// webhook when it is not or cannot take it. Never fails: a delivery failure
/// is logged.
pub async fn send_alarm(alarm: Alarm) {
    if let Some(api) = EVENT_API.as_ref() {
        let pushed = push(api, &alarm).await;
        if !falls_back(&alarm, pushed) {
            return;
        }
    }
    post_to_webhook(&alarm).await;
}

/// Posts the alarm's embed to the Discord webhook, under the per-key cooldown
/// and the global ceiling; nothing without `DISCORD_ALARM_WEBHOOK`.
async fn post_to_webhook(alarm: &Alarm) {
    let Some(webhook_url) = std::env::var("DISCORD_ALARM_WEBHOOK").ok().filter(|url| !url.is_empty()) else {
        return;
    };
    let (title, key, single_shot) = (alarm.title.as_str(), alarm.cooldown_key(), alarm.single_shot);
    let now = JsDate::now_ms();
    {
        let mut state = STATE.lock().unwrap();
        let cutoff = now - COOLDOWN_MS;
        state.last_alarm_at.retain(|_, at| *at > cutoff);
        state.send_timestamps.retain(|at| *at > cutoff);

        let last = state.last_alarm_at.get(key).copied().unwrap_or(0.0);
        if now - last < COOLDOWN_MS {
            return;
        }
        let ceiling = if single_shot { MAX_SENDS_PER_WINDOW } else { MAX_SENDS_PER_WINDOW - SINGLE_SHOT_RESERVE };
        if state.send_timestamps.len() >= ceiling {
            logger::warn(
                "Discord alarm dropped — global rate ceiling reached",
                Some(&crate::ctx! {
                    "key": key,
                    "title": title,
                    "lane": if single_shot { "single-shot" } else { "recurring" },
                    "ceiling": ceiling,
                    "windowSends": state.send_timestamps.len(),
                }),
                None,
            );
            return;
        }
        state.last_alarm_at.insert(key.to_string(), now);
        state.send_timestamps.push(now);
    }

    let body = json!({
        "embeds": [{
            "title": format!("🚨 Budget Server Error: {title}"),
            "description": js_slice_start(&alarm.description, 4000),
            "color": 0xff0000,
            "timestamp": JsDate::now().to_json(),
        }],
    });
    let sent = match http_client() {
        Ok(client) => client.post(&webhook_url).json(&body).send().await.map_err(anyhow::Error::new),
        Err(error) => Err(error),
    };
    match sent {
        Ok(response) if !response.status().is_success() => {
            logger::error(
                "Discord alarm rejected by webhook",
                Some(&crate::ctx! { "key": key, "title": title, "status": response.status().as_u16() }),
                None,
            );
        }
        Ok(_) => {}
        Err(error) => {
            logger::error(
                "Failed to send Discord alarm",
                Some(&crate::ctx! { "key": key, "title": title }),
                Some(&error),
            );
        }
    }
}

/// Max time a crash path waits for its alarm to reach the monitor or Discord before the process exits anyway.
pub const CRASH_ALARM_TIMEOUT: Duration = Duration::from_millis(5_000);

/// The alarm body for a crash: message plus a bounded stack.
pub fn format_crash_detail(message: &str, stack: &str) -> String {
    format!("**Message:** {}\n```\n{}\n```", message, js_slice_start(stack, 1000))
}

/// Sends a crash alarm in the single-shot lane and waits for it, bounded.
pub async fn deliver_crash_alarm(title: &str, message: &str, stack: &str) {
    let alarm = Alarm::error("crash", title)
        .with_detail(format!("{message}\n{stack}"))
        .with_description(format_crash_detail(message, stack));
    let _ = tokio::time::timeout(CRASH_ALARM_TIMEOUT, send_alarm(Alarm { single_shot: true, ..alarm })).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_client_that_cannot_be_built_is_an_error() {
        // No TLS version is both at least 1.3 and at most 1.2.
        let built = build_client("test", |builder| {
            builder.tls_version_min(reqwest::tls::Version::TLS_1_3).tls_version_max(reqwest::tls::Version::TLS_1_2)
        });
        assert_eq!(built.unwrap_err(), "The HTTP client could not be built: builder error: empty supported tls versions");
    }

    #[test]
    fn an_event_carries_the_alarm_and_a_threshold_that_alarms_on_each_event() {
        let alarm =
            Alarm::error("route.error", "Route Error: GET /x").with_error("boom").with_field("method", "GET").with_field("path", "/x");
        assert_eq!(
            event_of(&alarm, "id-1"),
            json!({
                "id": "id-1",
                "kind": "route.error",
                "severity": "error",
                "title": "Route Error: GET /x",
                "detail": "boom",
                "key": "Route Error: GET /x",
                "fields": { "method": "GET", "path": "/x" },
                "threshold": ">0",
            })
        );
        let warning = Alarm::warning("plaid.account_id_churn", "Account ID churn detected").with_key("account-id-churn:a:b");
        assert_eq!(
            event_of(&warning, "id-2"),
            json!({
                "id": "id-2",
                "kind": "plaid.account_id_churn",
                "severity": "warning",
                "title": "Account ID churn detected",
                "key": "account-id-churn:a:b",
                "threshold": ">0",
            })
        );
        let windowed = Alarm { threshold: ">20/1h", ..warning };
        assert_eq!(event_of(&windowed, "id-3")["threshold"], json!(">20/1h"));
    }

    #[test]
    fn after_a_push_the_webhook_takes_what_the_monitor_did_not_unless_it_asked_to_wait_for_an_alarm_not_on_every_event() {
        // Each severity at each threshold: the threshold decides, not the severity.
        let error = || Alarm::error("route.error", "Route Error: GET /x");
        let warning = || Alarm::warning("plaid.account_id_churn", "Account ID churn detected");
        let alarms = [error(), warning(), Alarm { threshold: ">20/1h", ..error() }, Alarm { threshold: ">20/1h", ..warning() }];
        let after = |pushed: fn(String) -> Pushed| alarms.each_ref().map(|alarm| falls_back(alarm, pushed("status 429".into())));
        assert_eq!(after(Pushed::HeldBack), [true, true, false, false]);
        assert_eq!(after(Pushed::Failed), [true, true, true, true]);
        assert_eq!(alarms.each_ref().map(|alarm| falls_back(alarm, Pushed::Taken)), [false, false, false, false]);
    }

    #[test]
    fn an_event_is_cut_to_the_monitors_limits() {
        let at_limits = Alarm::error("k", "t".repeat(200)).with_detail("d".repeat(4_000)).with_field("url", "u".repeat(500));
        let event = event_of(&at_limits, "id");
        assert_eq!(
            [&event["title"], &event["key"], &event["detail"], &event["fields"]["url"]],
            [&json!("t".repeat(200)), &json!("t".repeat(200)), &json!("d".repeat(4_000)), &json!("u".repeat(500))]
        );

        let over = Alarm::error("k", "t".repeat(201)).with_detail("d".repeat(4_001)).with_field("url", "u".repeat(501));
        let event = event_of(&over.with_field("count", 3), "id");
        let cut_title = json!(format!("{}…", "t".repeat(199)));
        assert_eq!(
            [&event["title"], &event["key"], &event["detail"]],
            [&cut_title, &cut_title, &json!(format!("{}…", "d".repeat(3_999)))]
        );
        assert_eq!(event["fields"], json!({ "url": format!("{}…", "u".repeat(499)), "count": 3 }));
    }

    #[test]
    fn the_monitor_settings_take_both_values_and_an_http_url() {
        let some = |value: &str| Some(value.to_string());
        let parsed = |url: Option<String>, token: Option<String>| {
            parse_event_api(url, token).map(|api| api.map(|api| (api.url.to_string(), api.token)))
        };
        assert_eq!(parsed(None, None), Ok(None));
        assert_eq!(parsed(some(" "), some("")), Ok(None));
        assert_eq!(
            parsed(some(" https://monitor.example.com/events "), some(" t0ken\n")),
            Ok(Some(("https://monitor.example.com/events".to_string(), "t0ken".to_string())))
        );
        assert_eq!(
            parsed(some("http://172.17.0.1:3001/events"), some("t0ken")),
            Ok(Some(("http://172.17.0.1:3001/events".to_string(), "t0ken".to_string())))
        );
        assert_eq!(parsed(some("https://monitor.example.com/events"), some(" ")), Err("MONITOR_EVENTS_TOKEN is not set"));
        assert_eq!(parsed(None, some("t0ken")), Err("MONITOR_EVENTS_URL is not set"));
        for url in ["monitor.example.com/events", "ftp://monitor.example.com/events", "https://"] {
            assert_eq!(parsed(some(url), some("t0ken")), Err("MONITOR_EVENTS_URL must be an http or https URL"), "{url}");
        }
    }

    #[test]
    fn a_429_backs_off_for_its_retry_after_within_bounds() {
        assert_eq!(backoff_ms(Some("3")), 3_000.0);
        assert_eq!(backoff_ms(Some(" 0 ")), 0.0);
        assert_eq!(backoff_ms(Some("3600")), 3_600_000.0);
        assert_eq!(backoff_ms(Some("86401")), MAX_BACKOFF_MS);
        assert_eq!(backoff_ms(None), DEFAULT_BACKOFF_MS);
        assert_eq!(backoff_ms(Some("Wed, 21 Oct 2026 07:28:00 GMT")), DEFAULT_BACKOFF_MS);
    }

    #[test]
    fn a_shorter_429_answered_later_does_not_cut_the_back_off() {
        let mut state = PushState::default();
        state.back_off_until(3_600_000.0);
        state.back_off_until(1_000.0);
        assert_eq!(state.backoff_until_ms, 3_600_000.0);
        state.back_off_until(7_200_000.0);
        assert_eq!(state.backoff_until_ms, 7_200_000.0);
    }

    #[test]
    fn a_push_problem_line_says_how_many_went_unlogged_since_the_last() {
        let alarm = Alarm::error("client.js_error", "Client JS Error");
        assert_eq!(
            Json::Object(push_problem_context(&alarm, "status 404", 0)),
            json!({ "kind": "client.js_error", "reason": "status 404" })
        );
        assert_eq!(
            Json::Object(push_problem_context(&alarm, "status 404", 3)),
            json!({ "kind": "client.js_error", "reason": "status 404", "unloggedSinceLastLine": 3 })
        );
    }

    #[test]
    fn a_push_problem_is_logged_at_most_once_a_minute_counting_the_rest() {
        let mut problems = Throttled::default();
        assert_eq!(problems.log_now(1_000.0), Some(0));
        assert_eq!(problems.log_now(2_000.0), None);
        assert_eq!(problems.log_now(60_999.0), None);
        assert_eq!(problems.log_now(61_000.0), Some(2));
        assert_eq!(problems.log_now(61_001.0), None);
    }

    /// Elsewhere the client verifies against the system's own trust store,
    /// which `SSL_CERT_FILE` does not replace.
    #[cfg(target_os = "linux")]
    mod without_ca_certificates {
        use super::*;
        use crate::server::polygon::fetch_with_retry;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        /// Set in the child process the test starts.
        const CHILD: &str = "BUDGET_TEST_NO_CA_CERTIFICATES";

        /// The process builds its client once, so this runs in a child process
        /// of its own: the test binary again, running this test alone, with
        /// `SSL_CERT_FILE` naming an empty file.
        #[test]
        fn outbound_calls_fail_instead_of_panicking() {
            if std::env::var_os(CHILD).is_some() {
                let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                return runtime.block_on(calls());
            }
            let store = std::env::temp_dir().join(format!("budget-no-ca-certificates-{}.pem", std::process::id()));
            std::fs::write(&store, "").unwrap();
            let (_crate, path) = module_path!().split_once("::").unwrap();
            let test = format!("{path}::outbound_calls_fail_instead_of_panicking");
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", &test, "--nocapture"]).env(CHILD, "1").env("SSL_CERT_FILE", &store).env_remove("SSL_CERT_DIR");
            // The calls go straight to the test's own listener.
            for proxy in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"] {
                child.env_remove(proxy);
            }
            let output = child.output().unwrap();
            std::fs::remove_file(&store).unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success() && stdout.contains("1 passed"), "{stdout}\n{stderr}");
            // Once, however many calls asked for the client.
            assert_eq!(stderr.matches("The HTTP client has no CA certificates").count(), 1, "{stderr}");
        }

        async fn calls() {
            // The store is what fails: no client can be built on it.
            let refused = anyhow::Error::new(reqwest::Client::builder().build().unwrap_err());
            assert!(format!("{refused:#}").contains("No CA certificates were loaded from the system"), "{refused:#}");

            // A listener that answers every connection with an empty HTTP response.
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            tokio::spawn(async move {
                while let Ok((mut socket, _)) = listener.accept().await {
                    let mut request = [0; 1024];
                    let _ = socket.read(&mut request).await;
                    let _ = socket.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n").await;
                }
            });

            // An https call is an error, not a panic (the listener does not speak TLS)...
            let https = format!("https://{address}/");
            assert!(http_client().unwrap().get(&https).send().await.is_err());
            assert!(fetch_with_retry(&https, 1, 0).await.is_err());
            // ...and plain http, which needs no certificate, still works.
            let http = http_client().unwrap().get(format!("http://{address}/")).send().await.unwrap();
            assert_eq!(http.status().as_u16(), 204);
        }
    }
}
