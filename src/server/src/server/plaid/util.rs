//! The Plaid API client.
//!
//! Each call POSTs a JSON body to `<base path>/<endpoint>` with the
//! credentials in headers, the request Plaid's `plaid` SDK makes through
//! axios. A failure is reported the way axios reports it (see
//! [`PlaidError`]), since callers branch on the `error_code` of the answer.

use std::sync::{Arc, LazyLock, OnceLock};
use std::time::Duration;

use futures::future::BoxFuture;

use crate::common::queue::Queue;
use crate::js::{json_parse, json_stringify, Json};
use crate::server::alarm::http_client;
use crate::server::logger;
use crate::server::postgres::models::MaskedUser;

/// `PlaidEnvironments.production`.
pub const PLAID_PRODUCTION: &str = "https://production.plaid.com";
/// `PlaidEnvironments.sandbox`.
pub const PLAID_SANDBOX: &str = "https://sandbox.plaid.com";

/// The headers the SDK adds to every request beside the credentials.
const SDK_USER_AGENT: &str = "Plaid Node v31.1.0";
const PLAID_VERSION: &str = "2020-09-14";

/// The Plaid settings of the environment, read once.
struct PlaidEnv {
    client_id: Option<String>,
    secret_production: Option<String>,
    secret_development: Option<String>,
    secret_sandbox: Option<String>,
}

static ENV: LazyLock<PlaidEnv> = LazyLock::new(|| PlaidEnv {
    client_id: std::env::var("PLAID_CLIENT_ID").ok(),
    secret_production: std::env::var("PLAID_SECRET_PRODUCTION").ok(),
    secret_development: std::env::var("PLAID_SECRET_DEVELOPMENT").ok(),
    secret_sandbox: std::env::var("PLAID_SECRET_SANDBOX").ok(),
});

/// A set environment variable with something in it: what `!!process.env.X` tests.
fn present(value: &Option<String>) -> bool {
    value.as_deref().is_some_and(|value| !value.is_empty())
}

/// Whether the client id, a production or development secret, and the
/// sandbox secret are all set.
pub fn is_plaid_configured() -> bool {
    let env = &*ENV;
    present(&env.client_id)
        && (present(&env.secret_production) || present(&env.secret_development))
        && present(&env.secret_sandbox)
}

/// Warns at start-up when Plaid is not configured.
pub fn warn_if_not_configured() {
    if !is_plaid_configured() {
        logger::warn("Plaid is not configured. Check env vars.", None, None);
    }
}

/// Every call made with a [`get_client`] client holds a [`PLAID_QUEUE`] slot
/// until it settles, so one stalled connection would hold a shared slot
/// forever. 30 s leaves room for a large `transactionsSync` page while still
/// handing a stuck slot back.
pub const PLAID_REQUEST_TIMEOUT_MS: u64 = 30_000;

/// Every Plaid call made with a [`get_client`] client is metered against one
/// app-level credential shared by every user of the deployment, so their
/// concurrency is one process-wide budget. Webhook verification, on the
/// [`get_production_client`] client, stays outside it: Plaid waits on the
/// webhook's answer meanwhile, and it has a cap of its own.
pub const PLAID_MAX_INFLIGHT: usize = 8;
static PLAID_QUEUE: LazyLock<Queue> =
    LazyLock::new(|| Queue::new(|| 0, 60_000.0).with_max_inflight(PLAID_MAX_INFLIGHT));

/// How long a call made while someone waits on the HTTP response may queue
/// for a [`PLAID_QUEUE`] slot before it fails with `QueueWaitTimeoutError`.
///
/// Only the route knows whether shedding is safe, so it passes this, and only
/// on a request's first Plaid call: once a call has created state at Plaid,
/// the calls after it must finish late rather than not at all.
pub const PLAID_FOREGROUND_WAIT_MS: f64 = 5_000.0;

/// Message for a foreground call shed by [`PLAID_FOREGROUND_WAIT_MS`].
/// Shedding is expected under load, so routes answer it with a 503 and a warn
/// log, never an alarm.
pub const PLAID_BUSY_MESSAGE: &str =
    "The bank connection service is busy. Please try again shortly.";

/// Whether `error` is a Plaid call that could not get a [`PLAID_QUEUE`] slot
/// within its wait bound.
pub fn is_queue_wait_timeout(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<crate::common::queue::QueueWaitTimeoutError>()
        .is_some()
}

const NOT_CONFIGURED: &str = "Plaid is not configured — refusing to make Plaid API calls";

/// How a Plaid call failed, as axios reports it: `message` is the error's
/// message (`Request failed with status code 400` for a non-2xx answer, the
/// transport's own words otherwise) and `response_data` is
/// `error.response.data`, the answer's body (parsed when it is JSON), absent
/// when no answer came back.
#[derive(Clone, Debug, PartialEq)]
pub struct PlaidError {
    pub message: String,
    pub status: Option<u16>,
    pub response_data: Option<Json>,
}

impl std::fmt::Display for PlaidError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for PlaidError {}

impl PlaidError {
    /// A non-2xx answer with this body.
    pub fn from_response(status: u16, response_data: Json) -> Self {
        PlaidError {
            message: format!("Request failed with status code {status}"),
            status: Some(status),
            response_data: Some(response_data),
        }
    }

    /// A failure with no answer: the host was unreachable or the connection broke.
    pub fn transport(message: impl Into<String>) -> Self {
        PlaidError {
            message: message.into(),
            status: None,
            response_data: None,
        }
    }

    /// `error.response.data.error_code`.
    pub fn error_code(&self) -> Option<&Json> {
        self.response_data
            .as_ref()
            .and_then(|data| data.get("error_code"))
    }
}

/// `(error as { response?: { data?: PlaidError } })?.response?.data`: the body
/// of the answer when `error` is a failed Plaid call that got one.
pub fn plaid_error_of(error: &anyhow::Error) -> Option<&Json> {
    error
        .downcast_ref::<PlaidError>()
        .and_then(|error| error.response_data.as_ref())
}

/// `plaidError?.error_code` as text, when it is a string.
pub fn error_code_of(plaid_error: Option<&Json>) -> Option<&str> {
    plaid_error
        .and_then(|data| data.get("error_code"))
        .and_then(Json::as_str)
}

/// `plaidError.error_type === PlaidErrorType.ItemError`.
pub fn is_item_error(plaid_error: Option<&Json>) -> bool {
    plaid_error
        .and_then(|data| data.get("error_type"))
        .and_then(Json::as_str)
        == Some("ITEM_ERROR")
}

/// What a fake transport answers one call with: `(endpoint, body)` to the
/// answer's data or the failure.
pub type FakeTransport =
    Arc<dyn Fn(&str, &Json) -> BoxFuture<'static, Result<Json, PlaidError>> + Send + Sync>;

#[derive(Clone)]
enum Transport {
    Http,
    Fake(FakeTransport),
}

/// A Plaid API client bound to one environment and secret: `PlaidApi`.
#[derive(Clone)]
pub struct PlaidClient {
    base_path: &'static str,
    client_id: Option<String>,
    secret: Option<String>,
    transport: Transport,
    /// The gate its calls go through, each with a [`PLAID_REQUEST_TIMEOUT_MS`]
    /// timeout: [`PLAID_QUEUE`] for every client but the one that verifies
    /// webhooks, which has none.
    gate: Option<&'static Queue>,
}

impl std::fmt::Debug for PlaidClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlaidClient")
            .field("base_path", &self.base_path)
            .finish_non_exhaustive()
    }
}

impl PlaidClient {
    /// A client that answers from `transport` instead of the network, for
    /// tests. Its calls go through the shared gate, as real ones do.
    pub fn fake(transport: FakeTransport) -> Self {
        PlaidClient {
            base_path: PLAID_PRODUCTION,
            client_id: None,
            secret: None,
            transport: Transport::Fake(transport),
            gate: Some(&PLAID_QUEUE),
        }
    }

    /// A fake client whose every call is answered at once by `answer`.
    pub fn answering<F>(answer: F) -> Self
    where
        F: Fn(&str, &Json) -> Result<Json, PlaidError> + Send + Sync + 'static,
    {
        let transport: FakeTransport = Arc::new(move |endpoint: &str, body: &Json| {
            let answer = answer(endpoint, body);
            Box::pin(async move { answer })
        });
        Self::fake(transport)
    }

    /// The environment this client calls.
    pub fn base_path(&self) -> &'static str {
        self.base_path
    }

    /// POSTs `body` to `endpoint` (`/link/token/create`) and answers with the
    /// response's data: its parsed JSON, or its text when it is not JSON.
    /// Outside the shared gate: what [`PlaidClient::call`] does once it has a slot.
    pub async fn request(&self, endpoint: &str, body: &Json) -> Result<Json, PlaidError> {
        let _turn = take_turn().await;
        self.send(endpoint, body).await
    }

    async fn send(&self, endpoint: &str, body: &Json) -> Result<Json, PlaidError> {
        if let Transport::Fake(transport) = &self.transport {
            return transport(endpoint, body).await;
        }
        let mut request = http_client()
            .map_err(|error| PlaidError::transport(error.to_string()))?
            .post(format!("{}{}", self.base_path, endpoint))
            .header("Accept", "application/json, text/plain, */*")
            .header("Content-Type", "application/json")
            .header("User-Agent", SDK_USER_AGENT)
            .header("Plaid-Version", PLAID_VERSION);
        if let Some(client_id) = &self.client_id {
            request = request.header("PLAID-CLIENT-ID", client_id);
        }
        if let Some(secret) = &self.secret {
            request = request.header("PLAID-SECRET", secret);
        }
        if self.gate.is_some() {
            request = request.timeout(Duration::from_millis(PLAID_REQUEST_TIMEOUT_MS));
        }
        let response = request
            .body(json_stringify(body))
            .send()
            .await
            .map_err(transport_error)?;
        let status = response.status().as_u16();
        let text = response.text().await.map_err(transport_error)?;
        // A JSON answer is parsed, and anything else is left as text.
        let data = json_parse(&text).unwrap_or(Json::String(text));
        if (200..300).contains(&status) {
            Ok(data)
        } else {
            Err(PlaidError::from_response(status, data))
        }
    }

    /// `client.<method>(request)` for a method that answers `response.data`,
    /// waiting as long as it takes for a shared-gate slot.
    pub(crate) async fn call(&self, endpoint: &str, body: &Json) -> anyhow::Result<Json> {
        self.call_within(endpoint, body, None).await
    }

    /// [`PlaidClient::call`], failing with `QueueWaitTimeoutError` when no
    /// shared-gate slot comes within `max_wait_ms` (`None` waits as long as it
    /// takes).
    ///
    /// Inside `in_call_order` the call takes its turn first and its slot
    /// second, so the calls of one task, which go one at a time anyway, hold
    /// one slot between them rather than one each while they wait their turn.
    pub(crate) async fn call_within(
        &self,
        endpoint: &str,
        body: &Json,
        max_wait_ms: Option<f64>,
    ) -> anyhow::Result<Json> {
        let _turn = take_turn().await;
        match self.gate {
            None => Ok(self.send(endpoint, body).await?),
            Some(gate) => Ok(gate
                .add(|| self.send(endpoint, body), max_wait_ms)
                .await??),
        }
    }
}

/// How a request that got no answer failed, in axios's words where they
/// differ: the request timeout reads `timeout of 30000ms exceeded`.
fn transport_error(error: reqwest::Error) -> PlaidError {
    if error.is_timeout() {
        return PlaidError::transport(format!("timeout of {PLAID_REQUEST_TIMEOUT_MS}ms exceeded"));
    }
    PlaidError::transport(error.to_string())
}

/// Inside `in_call_order`, waits for the calls asked for before this one.
async fn take_turn() -> Option<tokio::sync::OwnedMutexGuard<()>> {
    match CALL_ORDER.try_with(Arc::clone) {
        Ok(order) => Some(order.lock_owned().await),
        Err(_) => None,
    }
}

tokio::task_local! {
    /// The turn of each Plaid call of the task, while `in_call_order` runs.
    static CALL_ORDER: Arc<tokio::sync::Mutex<()>>;
}

/// Runs `work` with its Plaid calls made one at a time, each in the order it
/// was asked for, whatever runs concurrently inside `work`.
///
/// Some Plaid calls are started at once (an item's transactions and
/// investment transactions, its accounts and holdings). Two requests in
/// flight at once could reach Plaid in either order; taking turns keeps the
/// order they were started in: the first page of each, then the next pages
/// as their answers come back. `conformance/tests/sync-plaid.test.ts` pins
/// that order.
pub async fn in_call_order<F: std::future::Future>(work: F) -> F::Output {
    CALL_ORDER
        .scope(Arc::new(tokio::sync::Mutex::new(())), work)
        .await
}

/// The client for `user`: the sandbox for the demo user, otherwise production
/// with the production secret, or with the development secret when there is
/// no production one. The SDK has no development environment any more, so
/// that client calls production too.
pub fn get_client(user: Option<&MaskedUser>) -> anyhow::Result<PlaidClient> {
    if !is_plaid_configured() {
        anyhow::bail!(NOT_CONFIGURED);
    }
    let env = &*ENV;
    let is_demo = user.is_some_and(|user| user.username == "demo");
    let (base_path, secret) = if is_demo {
        (PLAID_SANDBOX, env.secret_sandbox.clone())
    } else if present(&env.secret_production) {
        (PLAID_PRODUCTION, env.secret_production.clone())
    } else {
        (PLAID_PRODUCTION, env.secret_development.clone())
    };
    Ok(PlaidClient {
        base_path,
        client_id: env.client_id.clone(),
        secret,
        transport: Transport::Http,
        gate: Some(&PLAID_QUEUE),
    })
}

/// A production client, for what needs production credentials (webhook
/// verification): webhooks are only sent from production.
pub fn get_production_client() -> anyhow::Result<PlaidClient> {
    if !is_plaid_configured() {
        anyhow::bail!(NOT_CONFIGURED);
    }
    static PRODUCTION_CLIENT: OnceLock<PlaidClient> = OnceLock::new();
    Ok(PRODUCTION_CLIENT
        .get_or_init(|| {
            let env = &*ENV;
            if !present(&env.secret_production) {
                logger::warn(
                    "Production secret not configured - webhook verification will fail",
                    Some(&crate::ctx! { "component": "plaid" }),
                    None,
                );
            }
            PlaidClient {
                base_path: PLAID_PRODUCTION,
                client_id: env.client_id.clone(),
                secret: env.secret_production.clone(),
                transport: Transport::Http,
                gate: None,
            }
        })
        .clone())
}

/// Error codes a sync treats as "nothing to fetch" rather than a failure.
pub const IGNORABLE_ERROR_CODES: &[&str] = &["NO_INVESTMENT_ACCOUNTS"];

/// `ignorable_error_codes.has(code)`.
pub fn is_ignorable_error_code(code: &str) -> bool {
    IGNORABLE_ERROR_CODES.contains(&code)
}

/// An error whose message is the `JSON.stringify` of a value: how the logger
/// prints a thrown value that is a plain object, such as a Plaid error body.
pub(crate) fn logged_value(value: &Json) -> anyhow::Error {
    match value {
        Json::String(text) => anyhow::anyhow!("{text}"),
        other => anyhow::anyhow!("{}", json_stringify(other)),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_non_2xx_answer_fails_with_the_axios_message_and_keeps_the_body() {
        let error = PlaidError::from_response(
            400,
            json!({ "error_code": "ITEM_LOGIN_REQUIRED", "error_type": "ITEM_ERROR" }),
        );
        assert_eq!(error.to_string(), "Request failed with status code 400");
        let error = anyhow::Error::new(error);
        assert_eq!(
            error_code_of(plaid_error_of(&error)),
            Some("ITEM_LOGIN_REQUIRED")
        );
        assert!(is_item_error(plaid_error_of(&error)));
    }

    #[test]
    fn a_failure_without_an_answer_has_no_body() {
        let error = anyhow::Error::new(PlaidError::transport("socket hang up"));
        assert_eq!(plaid_error_of(&error), None);
        assert_eq!(error_code_of(plaid_error_of(&error)), None);
        assert!(!is_item_error(None));
    }

    #[test]
    fn only_no_investment_accounts_is_ignorable() {
        assert!(is_ignorable_error_code("NO_INVESTMENT_ACCOUNTS"));
        assert!(!is_ignorable_error_code("PRODUCTS_NOT_SUPPORTED"));
    }

    #[tokio::test]
    async fn in_call_order_calls_take_turns_in_the_order_they_were_asked_for() {
        let log = Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorder = log.clone();
        let transport: FakeTransport = Arc::new(move |endpoint: &str, _body: &Json| {
            let (endpoint, log) = (endpoint.to_string(), recorder.clone());
            Box::pin(async move {
                log.lock().unwrap().push(format!("start {endpoint}"));
                tokio::task::yield_now().await;
                log.lock().unwrap().push(format!("end {endpoint}"));
                Ok(json!({}))
            })
        });
        let client = PlaidClient::fake(transport);
        let pages = |name: &'static str, count: usize| {
            let client = client.clone();
            async move {
                for page in 1..=count {
                    client
                        .request(&format!("{name}#{page}"), &json!({}))
                        .await
                        .unwrap();
                }
            }
        };
        in_call_order(async { futures::join!(pages("tx", 3), pages("inv", 1)) }).await;
        assert_eq!(
            *log.lock().unwrap(),
            [
                "start tx#1",
                "end tx#1",
                "start inv#1",
                "end inv#1",
                "start tx#2",
                "end tx#2",
                "start tx#3",
                "end tx#3"
            ]
        );
    }

    #[tokio::test]
    async fn at_most_eight_calls_are_in_flight_and_a_bounded_call_is_shed() {
        let in_flight = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let peak = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let release = Arc::new(tokio::sync::Semaphore::new(0));
        let transport: FakeTransport = {
            let (in_flight, peak, release) = (in_flight.clone(), peak.clone(), release.clone());
            Arc::new(move |_endpoint: &str, _body: &Json| {
                let (in_flight, peak, release) = (in_flight.clone(), peak.clone(), release.clone());
                Box::pin(async move {
                    let now = in_flight.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                    peak.fetch_max(now, std::sync::atomic::Ordering::SeqCst);
                    release.acquire().await.unwrap().forget();
                    in_flight.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                    Ok(json!({}))
                })
            })
        };
        let client = PlaidClient::fake(transport);
        let calls: Vec<_> = (0..12)
            .map(|_| {
                let client = client.clone();
                tokio::spawn(async move { client.call("/accounts/get", &json!({})).await })
            })
            .collect();
        while in_flight.load(std::sync::atomic::Ordering::SeqCst) < PLAID_MAX_INFLIGHT {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        let error = client
            .call_within("/link/token/create", &json!({}), Some(20.0))
            .await
            .unwrap_err();
        assert!(is_queue_wait_timeout(&error), "{error}");
        assert_eq!(error.to_string(), "No queue slot available within 20ms");

        release.add_permits(12);
        for call in calls {
            call.await.unwrap().unwrap();
        }
        assert_eq!(
            peak.load(std::sync::atomic::Ordering::SeqCst),
            PLAID_MAX_INFLIGHT
        );
    }

    #[test]
    fn only_a_queue_wait_timeout_is_a_shed() {
        assert!(is_queue_wait_timeout(&anyhow::Error::new(
            crate::common::queue::QueueWaitTimeoutError { waited_ms: 5000.0 }
        )));
        assert!(!is_queue_wait_timeout(&anyhow::Error::new(
            PlaidError::transport("timeout of 30000ms exceeded")
        )));
    }

    #[tokio::test]
    async fn in_call_order_calls_take_their_turn_before_a_slot_so_one_task_holds_one_slot() {
        // A gate of its own: other tests share `PLAID_QUEUE`, so its slots can't be counted.
        let gate: &'static Queue =
            Box::leak(Box::new(Queue::new(|| 0, 60_000.0).with_max_inflight(2)));
        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Semaphore::new(0));
        let transport: FakeTransport = {
            let (started, release) = (started.clone(), release.clone());
            Arc::new(move |_endpoint: &str, _body: &Json| {
                let (started, release) = (started.clone(), release.clone());
                Box::pin(async move {
                    started.notify_one();
                    release.acquire().await.unwrap().forget();
                    Ok(json!({}))
                })
            })
        };
        let client = PlaidClient {
            gate: Some(gate),
            ..PlaidClient::fake(transport)
        };
        let call = move |name: &'static str| {
            let client = client.clone();
            async move { client.call(name, &json!({})).await.unwrap() }
        };
        let both = tokio::spawn(in_call_order(async move {
            futures::join!(
                call("/transactions/sync"),
                call("/investments/transactions/get")
            )
        }));

        // The first call is held at Plaid; the second has had every chance to queue.
        started.notified().await;
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            gate.available_inflight(),
            Some(1),
            "the call waiting for its turn must not hold a slot"
        );

        release.add_permits(2);
        both.await.unwrap();
        assert_eq!(gate.available_inflight(), Some(2));
    }

    #[tokio::test]
    async fn a_fake_client_answers_from_its_transport() {
        let client = PlaidClient::answering(|endpoint, body| {
            Ok(json!({ "endpoint": endpoint, "body": body }))
        });
        assert_eq!(
            client
                .request("/item/get", &json!({ "access_token": "a" }))
                .await
                .unwrap(),
            json!({ "endpoint": "/item/get", "body": { "access_token": "a" } })
        );
    }
}
