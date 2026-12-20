//! The connector's OAuth 2.1 authorization server: discovery, dynamic client
//! registration, the consent page, the token endpoint, and the check of the
//! bearer token every MCP request carries.
//!
//! A code is redeemed for an API key holding the access the user picked on
//! the consent page ([`scopes`](super::scopes)), which expires
//! [`GRANT_LIFETIME_DAYS`] after the user allowed it: there is no refresh
//! token, so once it expires, or the user revokes it under API keys, the
//! client signs in again.

use std::time::Duration;

use base64::Engine;
use serde_json::{json, Map, Value};

use super::config::redirect_destination;
use super::page::{render_consent, render_error, render_refusal, ConsentPage};
use super::scopes::{self, Access};
use super::token::{
    hash_token, is_token_shape, is_valid_verifier, matches_hash, now, random_token, s256_challenge, CODE_LIFETIME,
};
use super::{McpConfig, McpRequest, McpResponse};
use crate::js::JsDate;
use crate::server::auth_client::is_local_path;
use crate::server::bearer_auth::resolve_bearer_scopes;
use crate::server::logger;
use crate::server::database::models::MaskedUser;
use crate::server::database::repositories::api_keys::create_api_key;
use crate::server::database::repositories::mcp_oauth::{
    count_unused_clients, get_client, get_code, insert_client, insert_code, mark_client_used, purge_mcp_oauth,
    oldest_unused_client_ids, remove_clients_if_unused, take_code, McpClient, McpCode,
};
use crate::server::rate_limit::RateLimiter;
use crate::server::database::repositories::users::get_masked_user_by_id;
use crate::server::session::parse_cookies;
use crate::server::validation::js_trim;

/// How long a grant's API key lasts.
pub const GRANT_LIFETIME_DAYS: i64 = 30;

const NAME: &str = "Budget";

/// The consent page's own path, which sign-in comes back to.
const AUTHORIZE_PATH: &str = "/oauth/authorize";

/// The cookie that carries an Allow pressed while no one was signed in
/// through the sign-in: the access picked, and a digest of the exact
/// authorization request it was pressed for. Only the consent form's own
/// post sets it. The consent page that sign-in comes back to finishes the
/// grant when it sees the session and this cookie for the same request,
/// and otherwise shows the page with the pick kept. Either way it is read
/// once. `__Host-` keeps a sibling host from setting it, and `SameSite=Lax`
/// lets it back after a sign-in through another site.
const ALLOW_COOKIE: &str = "__Host-mcp_allow";
/// How long a sign-in may take for the Allow pressed before it to count:
/// as long as single sign-on gives its own sign-in (`LOGIN_TTL_S`), so an
/// Allow left behind at the sign-in page doesn't stay usable for long.
const ALLOW_LIFETIME_S: i64 = 5 * 60;

/// Said on the consent page when the way back from sign-in is too long to
/// carry.
const SIGN_IN_ELSEWHERE: &str = "This request is too long to come back to after signing in. Open Budget in this browser, \
sign in, then press Allow again.";
const DEFAULT_CLIENT_NAME: &str = "An MCP client";
const MAX_CLIENT_NAME_CHARS: usize = 100;
const MAX_REDIRECT_URIS: usize = 10;
const MAX_STATE_LENGTH: usize = 2048;

/// Registration is open, so it is bounded: an address may register this
/// many clients an hour, and at most this many clients that were never
/// signed in through are kept, the oldest of them making way for a new one.
const REGISTRATIONS_PER_ADDRESS_PER_HOUR: i64 = 20;
const MAX_UNUSED_CLIENTS: u64 = 1000;
static REGISTRATION_RATE_LIMITER: RateLimiter =
    RateLimiter::new("mcp-register", REGISTRATIONS_PER_ADDRESS_PER_HOUR, 60.0 * 60.0 * 1000.0);
/// Held from counting the unused clients to adding one, so registrations
/// made at once cannot together pass [`MAX_UNUSED_CLIENTS`].
static REGISTERING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A client never signed in through is removed this long after it registered.
const UNUSED_CLIENT_HOURS: f64 = 24.0;
/// A client not signed in through for this long is removed. Its grants'
/// API keys last [`GRANT_LIFETIME_DAYS`], so it has long been unused.
const IDLE_CLIENT_DAYS: f64 = 365.0;

const NOT_REGISTERED: &str = "This client is not registered here. Remove the connector and add it again.";

const AUTH_METHOD_NONE: &str = "none";
const AUTH_METHOD_POST: &str = "client_secret_post";
const AUTH_METHOD_BASIC: &str = "client_secret_basic";

/// The query or form pairs of a request, in order.
type Params = [(String, String)];

fn param(params: &Params, name: &str) -> Option<String> {
    params.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone())
}

/// The first of `names` that `params` carries more than once (RFC 6749
/// §3.1: a parameter must not be repeated).
fn repeated<'a>(params: &Params, names: &[&'a str]) -> Option<&'a str> {
    names.iter().copied().find(|name| params.iter().filter(|(key, _)| key == name).count() > 1)
}

/// A JSON answer no cache may keep: every OAuth response.
fn oauth_json(body: &Value, status: u16) -> McpResponse {
    McpResponse::json(body, status).with_header("Cache-Control", "no-store")
}

fn oauth_error(status: u16, error: &str, description: &str) -> McpResponse {
    oauth_json(&json!({ "error": error, "error_description": description }), status)
}

pub fn method_not_allowed(allow: &str) -> McpResponse {
    oauth_error(405, "invalid_request", "Method not allowed.").with_header("Allow", allow)
}

/// RFC 9728: where the MCP endpoint's tokens come from.
pub fn protected_resource_metadata(config: &McpConfig) -> McpResponse {
    McpResponse::json(
        &json!({
            "resource": config.resource(),
            "authorization_servers": [config.base_url],
            "scopes_supported": scopes::SUPPORTED,
            "bearer_methods_supported": ["header"],
            "resource_name": NAME,
        }),
        200,
    )
}

/// RFC 8414: the authorization server's endpoints and what they support.
pub fn authorization_server_metadata(config: &McpConfig) -> McpResponse {
    let base = &config.base_url;
    McpResponse::json(
        &json!({
            "issuer": base,
            "authorization_endpoint": format!("{base}/oauth/authorize"),
            "token_endpoint": format!("{base}/oauth/token"),
            "registration_endpoint": format!("{base}/oauth/register"),
            "scopes_supported": scopes::SUPPORTED,
            "response_types_supported": ["code"],
            "response_modes_supported": ["query"],
            "grant_types_supported": ["authorization_code"],
            "token_endpoint_auth_methods_supported": [AUTH_METHOD_NONE, AUTH_METHOD_POST, AUTH_METHOD_BASIC],
            "code_challenge_methods_supported": ["S256"],
            "authorization_response_iss_parameter_supported": true,
        }),
        200,
    )
}

/// The strings of a JSON array field, or `Err` when it is present and not one.
fn string_list(body: &Map<String, Value>, key: &str) -> Result<Option<Vec<String>>, ()> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => {
            items.iter().map(|item| item.as_str().map(str::to_string).ok_or(())).collect::<Result<_, _>>().map(Some)
        }
        Some(_) => Err(()),
    }
}

/// A client name fit to show: control characters dropped, trimmed, at most
/// [`MAX_CLIENT_NAME_CHARS`].
fn clean_client_name(name: Option<&str>) -> String {
    let cleaned: String = name.unwrap_or("").chars().filter(|c| !c.is_control()).take(MAX_CLIENT_NAME_CHARS).collect();
    match js_trim(&cleaned) {
        "" => DEFAULT_CLIENT_NAME.to_string(),
        trimmed => trimmed.to_string(),
    }
}

/// A registration that passed its checks, not yet stored.
#[derive(Debug, Clone, PartialEq)]
struct Registration {
    name: String,
    redirect_uris: Vec<String>,
    auth: &'static str,
}

/// Checks a registration's metadata (RFC 7591 §2).
fn parse_registration(req: &McpRequest, config: &McpConfig) -> Result<Registration, McpResponse> {
    let invalid = |description: &str| oauth_error(400, "invalid_client_metadata", description);
    let parsed = serde_json::from_str::<Value>(&req.body).ok();
    let Some(Value::Object(body)) = parsed.filter(|_| req.media_type().as_deref() == Some("application/json")) else {
        return Err(invalid("The registration must be a JSON object."));
    };
    let Ok(Some(redirect_uris)) = string_list(&body, "redirect_uris") else {
        return Err(oauth_error(400, "invalid_redirect_uri", "redirect_uris must list at least one URI."));
    };
    if redirect_uris.is_empty() || redirect_uris.len() > MAX_REDIRECT_URIS {
        return Err(oauth_error(400, "invalid_redirect_uri", "redirect_uris must list one to ten URIs."));
    }
    if redirect_uris.iter().any(|uri| !config.is_allowed_redirect_uri(uri)) {
        return Err(oauth_error(400, "invalid_redirect_uri", "This server does not send authorization codes to that redirect URI."));
    }
    let auth = match body.get("token_endpoint_auth_method") {
        None | Some(Value::Null) => AUTH_METHOD_NONE,
        Some(Value::String(method)) if method == AUTH_METHOD_NONE => AUTH_METHOD_NONE,
        Some(Value::String(method)) if method == AUTH_METHOD_POST => AUTH_METHOD_POST,
        Some(Value::String(method)) if method == AUTH_METHOD_BASIC => AUTH_METHOD_BASIC,
        Some(_) => return Err(invalid("Unsupported token_endpoint_auth_method.")),
    };
    // MCP clients commonly ask for refresh_token beside authorization_code.
    // It is taken, and the answer's grant_types tells the client that only
    // the code grant is issued; a list without the code grant is refused.
    match string_list(&body, "grant_types") {
        Ok(None) => {}
        Ok(Some(grants))
            if grants.iter().any(|grant| grant == "authorization_code")
                && grants.iter().all(|grant| grant == "authorization_code" || grant == "refresh_token") => {}
        _ => return Err(invalid("Only the authorization_code grant is supported.")),
    }
    match string_list(&body, "response_types") {
        Ok(None) => {}
        Ok(Some(types)) if !types.is_empty() && types.iter().all(|kind| kind == "code") => {}
        _ => return Err(invalid("Only the code response type is supported.")),
    }
    let name = match body.get("client_name") {
        None | Some(Value::Null) => clean_client_name(None),
        Some(Value::String(name)) => clean_client_name(Some(name)),
        Some(_) => return Err(invalid("client_name must be a string.")),
    };
    Ok(Registration { name, redirect_uris, auth })
}

/// The answer to a registration refused for the load it would add.
fn too_many_registrations(description: &str) -> McpResponse {
    oauth_error(429, "temporarily_unavailable", description).with_header("Retry-After", "3600")
}

/// How many unused clients to remove so that, with one more, there are no
/// more than `max`.
fn surplus(unused: u64, max: u64) -> u64 {
    (unused + 1).saturating_sub(max)
}

/// Adds the client, first removing the oldest unused ones while there are
/// [`MAX_UNUSED_CLIENTS`]: a flood of registrations replaces older ones
/// rather than shutting registration for everyone.
async fn add_client(client: &McpClient) -> anyhow::Result<()> {
    let _registering = REGISTERING.lock().await;
    let oldest = oldest_unused_client_ids(surplus(count_unused_clients().await?, MAX_UNUSED_CLIENTS)).await?;
    let removed = remove_clients_if_unused(&oldest).await?;
    if removed > 0 {
        logger::warn(
            &format!("Removed {removed} unused connector client(s) to make room for a new one"),
            Some(&crate::ctx! { "component": "mcp" }),
            None,
        );
    }
    insert_client(client).await
}

/// RFC 7591 dynamic client registration. The client is stored under a
/// random id; a confidential one's secret is stored only as its SHA-256.
pub async fn register(req: &McpRequest, config: &McpConfig) -> anyhow::Result<McpResponse> {
    let registration = match parse_registration(req, config) {
        Ok(registration) => registration,
        Err(refused) => return Ok(refused),
    };
    // Checked and charged at once, under the limiter's lock, so
    // registrations sent at once can't together pass the limit.
    if !REGISTRATION_RATE_LIMITER.try_consume(&req.ip) {
        return Ok(too_many_registrations("Too many registrations from this address: try again later."));
    }
    let client_id = random_token();
    let secret = (registration.auth != AUTH_METHOD_NONE).then(random_token);
    let added = add_client(&McpClient {
        client_id: client_id.clone(),
        name: registration.name.clone(),
        redirect_uris: registration.redirect_uris.clone(),
        auth_method: registration.auth.to_string(),
        secret_hash: secret.as_deref().map(hash_token),
    })
    .await;
    if let Err(error) = added {
        REGISTRATION_RATE_LIMITER.refund(&req.ip, 1);
        return Err(error);
    }
    let mut answer = json!({
        "client_id": client_id,
        "client_id_issued_at": now(),
        "client_name": registration.name,
        "redirect_uris": registration.redirect_uris,
        "grant_types": ["authorization_code"],
        "response_types": ["code"],
        "token_endpoint_auth_method": registration.auth,
        "scope": scopes::supported_text(),
    });
    if let Some(secret) = secret {
        answer["client_secret"] = Value::String(secret);
        answer["client_secret_expires_at"] = json!(0);
    }
    Ok(oauth_json(&answer, 201))
}

/// Removes the expired codes and the stale clients; returns what it removed.
async fn sweep() -> anyhow::Result<u64> {
    let ago = |hours: f64| JsDate::from_ms(JsDate::now_ms() - hours * 60.0 * 60.0 * 1000.0);
    let purged = purge_mcp_oauth(JsDate::now(), ago(UNUSED_CLIENT_HOURS), ago(IDLE_CLIENT_DAYS * 24.0)).await?;
    Ok(purged.total())
}

/// Starts the connector's cleanup: a minute after start, then hourly.
pub fn start_sweep() {
    tokio::spawn(async {
        tokio::time::sleep(Duration::from_secs(60)).await;
        loop {
            match sweep().await {
                Ok(0) => {}
                Ok(count) => logger::info(
                    &format!("Purged {count} expired connector sign-in row(s)"),
                    Some(&crate::ctx! { "component": "mcp" }),
                ),
                Err(error) => logger::error("Connector cleanup error", Some(&crate::ctx! { "component": "mcp" }), Some(&error)),
            }
            tokio::time::sleep(Duration::from_secs(60 * 60)).await;
        }
    });
}

/// A validated authorization request.
#[derive(Debug, Clone, PartialEq)]
struct AuthorizeRequest {
    client: McpClient,
    redirect_uri: String,
    state: Option<String>,
    code_challenge: String,
    /// The request named its redirect URI, rather than leaving the client's only one.
    redirect_given: bool,
    /// The most the client asked for: the consent page offers up to this.
    offered: Access,
}

/// Why an authorization request is refused.
#[derive(Debug, Clone, PartialEq)]
enum Refusal {
    /// The client or its redirect URI is not one to send the browser back
    /// to: shown on a page of our own.
    Page(String),
    /// Sent back to the client (RFC 6749 §4.1.2.1).
    Redirect { redirect_uri: String, state: Option<String>, error: &'static str, description: &'static str },
}

/// The parameters an authorization request carries, and the consent form posts back.
const AUTHORIZE_PARAMS: [&str; 8] =
    ["response_type", "client_id", "redirect_uri", "state", "code_challenge", "code_challenge_method", "scope", "resource"];

fn without_trailing_slash(value: &str) -> &str {
    value.strip_suffix('/').unwrap_or(value)
}

/// The client an authorization request names, from the database: `None`
/// when it names none, or one that is not registered here.
async fn named_client(params: &Params) -> anyhow::Result<Option<McpClient>> {
    match param(params, "client_id").filter(|id| is_token_shape(id)) {
        Some(client_id) => get_client(&client_id).await,
        None => Ok(None),
    }
}

/// Checks an authorization request, its client read from the database.
async fn parse_authorize(params: &Params, config: &McpConfig) -> anyhow::Result<Result<AuthorizeRequest, Refusal>> {
    let client = named_client(params).await?;
    Ok(check_authorize(params, client, config))
}

/// Checks an authorization request whose client, if registered, is `client`.
fn check_authorize(params: &Params, client: Option<McpClient>, config: &McpConfig) -> Result<AuthorizeRequest, Refusal> {
    if let Some(name) = repeated(params, &AUTHORIZE_PARAMS) {
        return Err(Refusal::Page(format!("The request repeats {name}.")));
    }
    let get = |name: &str| param(params, name);
    let Some(client_id) = get("client_id").filter(|id| !id.is_empty()) else {
        return Err(Refusal::Page("The request names no client.".into()));
    };
    let Some(client) = client.filter(|client| client.client_id == client_id) else {
        return Err(Refusal::Page(NOT_REGISTERED.into()));
    };
    let given = get("redirect_uri").filter(|uri| !uri.is_empty());
    let redirect_given = given.is_some();
    let redirect_uri = match given {
        Some(uri) => uri,
        None if client.redirect_uris.len() == 1 => client.redirect_uris[0].clone(),
        None => return Err(Refusal::Page("The request names no redirect URI.".into())),
    };
    if !client.redirect_uris.contains(&redirect_uri) || !config.is_allowed_redirect_uri(&redirect_uri) {
        return Err(Refusal::Page("The redirect URI is not one this client registered.".into()));
    }

    let state = get("state");
    let refuse = |error, description| {
        Err(Refusal::Redirect { redirect_uri: redirect_uri.clone(), state: state.clone(), error, description })
    };
    if state.as_ref().is_some_and(|state| state.len() > MAX_STATE_LENGTH) {
        return refuse("invalid_request", "state is too long.");
    }
    if get("response_type").as_deref() != Some("code") {
        return refuse("unsupported_response_type", "Only the code response type is supported.");
    }
    let challenge = get("code_challenge").unwrap_or_default();
    if get("code_challenge_method").as_deref() != Some("S256") || !is_valid_verifier(&challenge) {
        return refuse("invalid_request", "PKCE with the S256 method is required.");
    }
    let Some(offered) = scopes::requested(get("scope").as_deref()) else {
        return refuse("invalid_scope", "The scopes are mcp:read and mcp:write.");
    };
    if let Some(requested) = get("resource").filter(|resource| !resource.is_empty()) {
        let requested = without_trailing_slash(&requested);
        if requested != config.resource() && requested != config.base_url {
            return refuse("invalid_target", "This server issues tokens for its own MCP endpoint only.");
        }
    }
    Ok(AuthorizeRequest { client, redirect_uri, state, code_challenge: challenge, redirect_given, offered })
}

/// `redirect_uri` with `pairs` added to its query.
fn with_query(redirect_uri: &str, pairs: &[(&str, &str)]) -> String {
    match url::Url::parse(redirect_uri) {
        Ok(mut url) => {
            {
                let mut query = url.query_pairs_mut();
                for (key, value) in pairs {
                    query.append_pair(key, value);
                }
            }
            url.to_string()
        }
        // Registered URIs were parsed when they were checked; unreachable.
        Err(_) => redirect_uri.to_string(),
    }
}

/// A redirect no cache may keep. `303` after the consent form's POST, so the
/// browser follows it with a GET; `302` otherwise.
fn redirect_to(location: &str, status: u16) -> McpResponse {
    McpResponse::new(status, None, String::new())
        .with_header("Location", location)
        .with_header("Cache-Control", "no-store")
}

/// Where an error goes back to the client: its redirect URI, carrying the
/// error, `state` and, as RFC 9207 has it, `iss`.
fn error_location(redirect_uri: &str, state: &Option<String>, error: &str, description: &str, config: &McpConfig) -> String {
    let mut pairs = vec![("error", error), ("error_description", description)];
    if let Some(state) = state {
        pairs.push(("state", state));
    }
    pairs.push(("iss", &config.base_url));
    with_query(redirect_uri, &pairs)
}

/// Sends the browser back to the client with an error.
fn refusal_response(refusal: Refusal, config: &McpConfig, status: u16) -> McpResponse {
    match refusal {
        Refusal::Page(message) => html(render_error(&message), 400, None),
        Refusal::Redirect { redirect_uri, state, error, description } => {
            redirect_to(&error_location(&redirect_uri, &state, error, description, config), status)
        }
    }
}

/// The origin of a URI, when it has one that can be serialized.
fn origin_of(uri: &str) -> Option<String> {
    let origin = url::Url::parse(uri).ok()?.origin();
    origin.is_tuple().then(|| origin.ascii_serialization())
}

/// The `form-action` source that lets a form's answer redirect to `uri`: its
/// origin, or for an app's own scheme (`cursor://…`), the scheme.
fn form_action_source(uri: &str) -> Option<String> {
    let parsed = url::Url::parse(uri).ok()?;
    match parsed.scheme() {
        "http" | "https" => origin_of(uri),
        scheme => Some(format!("{scheme}:")),
    }
}

/// The policy of a connector page: no script, nothing loaded, never framed.
/// `form-action` governs where a submitted form may end up, redirects
/// included, so it names the redirect URI's origin when the form can lead there.
/// Signing in leaves from this origin's sign-in page, in a navigation of its
/// own, so `form-action` never needs to name the sign-in provider.
fn page_policy(redirect_uri: Option<&str>) -> String {
    let mut form_action = "'self'".to_string();
    if let Some(source) = redirect_uri.and_then(form_action_source) {
        form_action.push(' ');
        form_action.push_str(&source);
    }
    format!("default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; frame-ancestors 'none'; form-action {form_action}")
}

fn html(body: String, status: u16, redirect_uri: Option<&str>) -> McpResponse {
    McpResponse::new(status, Some("text/html; charset=utf-8"), body)
        .with_header("Cache-Control", "no-store")
        .with_header("Content-Security-Policy", page_policy(redirect_uri))
}

/// The query of the consent page for an authorization request's `params`.
fn consent_query(params: &[(&str, String)]) -> String {
    url::form_urlencoded::Serializer::new(String::new()).extend_pairs(params).finish()
}

/// Where the consent form sends a browser to sign in: Budget's sign-in page,
/// which comes back to the consent page with `params` once signed in.
/// Always this origin's page: the browser checks the page's `form-action`
/// on every redirect after the form, and a sign-in provider may redirect
/// anywhere. The sign-in page sends single sign-on back to this very
/// location, so the way back is the sign-in page's own same-site step to
/// the consent page (`LoginPage.tsx`), which carries the session cookie that
/// a redirect from the provider cannot. `None` when that is too long to carry.
fn sign_in_location(params: &[(&str, String)]) -> Option<String> {
    let back = format!("{AUTHORIZE_PATH}?{}", consent_query(params));
    let mut sign_in = url::form_urlencoded::Serializer::new(String::new());
    sign_in.append_pair("returnTo", &back);
    let location = format!("/login?{}", sign_in.finish());
    (is_local_path(&back) && is_local_path(&location)).then_some(location)
}

/// What an Allow pressed before signing in is bound to: the digest of the
/// request's parameters as the consent form carries them.
fn request_digest(params: &[(&str, String)]) -> String {
    hash_token(&consent_query(params))
}

/// Carries an Allow for the request with `params`, with `chosen`, through the sign-in.
fn allow_cookie(params: &[(&str, String)], chosen: Access) -> String {
    let access = if chosen.can_write() { "write" } else { "read" };
    let digest = request_digest(params);
    format!("{ALLOW_COOKIE}={access}.{digest}; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age={ALLOW_LIFETIME_S}")
}

fn clear_allow_cookie() -> String {
    format!("{ALLOW_COOKIE}=; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=0")
}

/// Whether the browser holds an Allow cookie, for any request.
fn holds_allow(req: &McpRequest) -> bool {
    parse_cookies(req.header("cookie").unwrap_or_default()).contains_key(ALLOW_COOKIE)
}

/// The access an Allow pressed before signing in picked for exactly this
/// request: `None` when the browser holds none for it. Changing is picked
/// only when the client asked for it too.
fn pending_allow(req: &McpRequest, request: &AuthorizeRequest, params: &[(&str, String)]) -> Option<Access> {
    let cookies = parse_cookies(req.header("cookie").unwrap_or_default());
    let (access, digest) = cookies.get(ALLOW_COOKIE)?.split_once('.')?;
    if !matches_hash(&consent_query(params), digest) {
        return None;
    }
    match access {
        "write" if request.offered.can_write() => Some(Access::ReadWrite),
        "read" | "write" => Some(Access::Read),
        _ => None,
    }
}

/// `response`, deleting the Allow cookie when the browser holds one: it is read once.
fn clearing_allow(response: McpResponse, req: &McpRequest) -> McpResponse {
    if holds_allow(req) {
        response.with_header("Set-Cookie", clear_allow_cookie())
    } else {
        response
    }
}

/// Whether this is a page of this site loading the consent page itself:
/// `Sec-Fetch-Site: same-origin`, or no `Sec-Fetch-Site` from a browser that
/// sends none. The session cookie is `SameSite=Strict`, so it reaches the page
/// only from this site or a sibling host; this leaves out the sibling. And
/// only the page loaded as a page: a `GET` with `Sec-Fetch-Mode: navigate`
/// and `Sec-Fetch-Dest: document` where the browser sends them, never a
/// `HEAD`, a `fetch` or an image.
fn is_same_origin_navigation(req: &McpRequest) -> bool {
    req.method == "GET"
        && req.header("sec-fetch-site").is_none_or(|site| site == "same-origin")
        && req.header("sec-fetch-mode").is_none_or(|mode| mode == "navigate")
        && req.header("sec-fetch-dest").is_none_or(|dest| dest == "document")
}

/// The consent page for `request`, with `chosen` picked, naming who is
/// signed in when the page can tell.
fn consent_response(
    request: &AuthorizeRequest,
    params: &[(&str, String)],
    chosen: Access,
    error: Option<&str>,
    status: u16,
    signed_in_as: Option<&str>,
) -> McpResponse {
    let redirect_host = redirect_destination(&request.redirect_uri);
    let page = ConsentPage {
        params,
        offered: request.offered,
        chosen,
        client_name: &request.client.name,
        redirect_host: &redirect_host,
        lifetime_days: GRANT_LIFETIME_DAYS,
        error,
        signed_in_as,
    };
    html(render_consent(&page), status, Some(&request.redirect_uri))
}

fn carried_params(params: &Params) -> Vec<(&'static str, String)> {
    AUTHORIZE_PARAMS.iter().filter_map(|name| param(params, name).map(|value| (*name, value))).collect()
}

/// `GET /oauth/authorize`: the consent page.
///
/// The session cookie is `SameSite=Strict`, so when the client opens this
/// page from another site the browser leaves the cookie off and the page
/// cannot tell who is signed in. Its form posts back to this origin, and that
/// request does carry the cookie.
///
/// Sign-in comes back here from the sign-in page, a step from this site
/// that does carry the session cookie. If Allow was pressed for this very
/// request before signing in, the grant is finished here, with the access
/// picked then; otherwise the page is shown, with that pick kept.
pub async fn authorize_page(req: &McpRequest, config: &McpConfig) -> anyhow::Result<McpResponse> {
    Ok(match parse_authorize(&req.query, config).await? {
        Ok(request) => {
            let params = carried_params(&req.query);
            let pending = pending_allow(req, &request, &params);
            let user = crate::start::load_session(&req.headers).await.user;
            if let (Some(chosen), Some(user)) = (pending, &user) {
                if is_same_origin_navigation(req) {
                    return Ok(clearing_allow(grant(&request, user, chosen, config, 302).await?, req));
                }
            }
            // Reading is picked until the user picks more, or comes back from
            // signing in with more picked.
            let chosen = pending.unwrap_or(Access::Read);
            let signed_in_as = user.as_ref().map(|user| user.username.as_str());
            clearing_allow(consent_response(&request, &params, chosen, None, 200, signed_in_as), req)
        }
        // Anyone can register a client, so an error goes back unasked only
        // to a redirect URI the operator trusts; any other gets a page that
        // links there (RFC 9700 §4.11.2).
        Err(Refusal::Redirect { redirect_uri, state, error, description }) if !config.is_trusted_redirect_uri(&redirect_uri) => {
            let location = error_location(&redirect_uri, &state, error, description, config);
            html(render_refusal(description, &redirect_destination(&redirect_uri), &location), 400, None)
        }
        Err(refusal) => refusal_response(refusal, config, 302),
    })
}

/// Whether a form post came from a page of this site: `Sec-Fetch-Site:
/// same-origin`, or, from a browser that sends no `Sec-Fetch-Site`, an
/// `Origin` that is this site's. A post with neither is refused.
fn is_same_origin_post(req: &McpRequest, config: &McpConfig) -> bool {
    match req.header("sec-fetch-site") {
        Some(site) => site == "same-origin",
        None => req.header("origin").is_some_and(|origin| Some(origin.to_string()) == origin_of(&config.base_url)),
    }
}

/// The pairs of a form body, or the refusal when the body is not a form.
fn read_form(req: &McpRequest) -> Result<Vec<(String, String)>, McpResponse> {
    if req.media_type().as_deref() != Some("application/x-www-form-urlencoded") {
        return Err(oauth_error(415, "invalid_request", "Expected a form body."));
    }
    Ok(url::form_urlencoded::parse(req.body.as_bytes()).into_owned().collect())
}

/// The access the consent form picked: reading when it picked nothing;
/// `Err` when it picked more than the request offered, or answered twice.
fn chosen_access(form: &Params, request: &AuthorizeRequest) -> Result<Access, ()> {
    let picked: Vec<&str> = form.iter().filter(|(key, _)| key == "access").map(|(_, value)| value.as_str()).collect();
    match picked.as_slice() {
        [] | ["read"] => Ok(Access::Read),
        ["write"] if request.offered.can_write() => Ok(Access::ReadWrite),
        _ => Err(()),
    }
}

/// `POST /oauth/authorize`: the consent page's answer. Allow grants the
/// account this browser is signed in to, with the access picked.
pub async fn authorize_decision(req: &McpRequest, config: &McpConfig) -> anyhow::Result<McpResponse> {
    // Only the consent page itself posts here.
    if !is_same_origin_post(req, config) {
        return Ok(html(render_error("The request did not come from this site's consent page."), 403, None));
    }
    let form = match read_form(req) {
        Ok(form) => form,
        Err(refused) => return Ok(refused),
    };
    let request = match parse_authorize(&form, config).await? {
        Ok(request) => request,
        Err(refusal) => return Ok(refusal_response(refusal, config, 303)),
    };
    let params = carried_params(&form);

    match param(&form, "decision").as_deref() {
        Some("allow") => {}
        Some("deny") => {
            let refusal = Refusal::Redirect {
                redirect_uri: request.redirect_uri,
                state: request.state,
                error: "access_denied",
                description: "The user did not allow access.",
            };
            return Ok(clearing_allow(refusal_response(refusal, config, 303), req));
        }
        _ => return Ok(html(render_error("The form was not answered."), 400, None)),
    }
    let Ok(chosen) = chosen_access(&form, &request) else {
        return Ok(html(render_error("The form names access the app did not ask for."), 400, None));
    };

    // In a browser no one is signed in to, Allow signs in first: off to
    // sign in, carrying this Allow, and back to this page, which finishes it.
    let Some(user) = crate::start::load_session(&req.headers).await.user else {
        return Ok(match sign_in_location(&params) {
            Some(location) => redirect_to(&location, 303).with_header("Set-Cookie", allow_cookie(&params, chosen)),
            None => clearing_allow(consent_response(&request, &params, chosen, Some(SIGN_IN_ELSEWHERE), 401, None), req),
        });
    };
    Ok(clearing_allow(grant(&request, &user, chosen, config, 303).await?, req))
}

/// Issues a code for `request` to `user`, with `chosen`, and sends the
/// browser back to the client with it.
async fn grant(request: &AuthorizeRequest, user: &MaskedUser, chosen: Access, config: &McpConfig, status: u16) -> anyhow::Result<McpResponse> {
    let code = random_token();
    let inserted = insert_code(&McpCode {
        code_hash: hash_token(&code),
        client_id: request.client.client_id.clone(),
        user_id: user.user_id.clone(),
        redirect_uri: request.redirect_uri.clone(),
        redirect_given: request.redirect_given,
        code_challenge: request.code_challenge.clone(),
        scopes: chosen.scopes(),
        expires_at: JsDate::from_ms(JsDate::now_ms() + (CODE_LIFETIME * 1000) as f64),
    })
    .await;
    if let Err(error) = inserted {
        // The client may have been removed since the form was read, to make
        // room for newer registrations: that is no server error.
        if get_client(&request.client.client_id).await?.is_none() {
            return Ok(refusal_response(Refusal::Page(NOT_REGISTERED.into()), config, status));
        }
        return Err(error);
    }
    let granted = chosen.scopes().join(" ");
    logger::info("Connector authorized", Some(&crate::ctx! { "userId": user.user_id, "client": request.client.name, "scopes": granted }));
    let mut pairs = vec![("code", code.as_str())];
    if let Some(state) = &request.state {
        pairs.push(("state", state));
    }
    pairs.push(("iss", &config.base_url));
    Ok(redirect_to(&with_query(&request.redirect_uri, &pairs), status))
}

/// The credentials a token request presents: `Authorization: Basic`, or the
/// form's fields. The flag says which.
#[allow(clippy::type_complexity)]
fn client_credentials(req: &McpRequest, form: &Params) -> Result<(Option<String>, Option<String>, bool), ()> {
    let basic = req.header("authorization").and_then(|value| {
        let (scheme, rest) = value.split_once(' ')?;
        scheme.eq_ignore_ascii_case("basic").then(|| rest.trim().to_string())
    });
    let Some(basic) = basic else {
        return Ok((param(form, "client_id"), param(form, "client_secret"), false));
    };
    let decoded = base64::engine::general_purpose::STANDARD.decode(basic).map_err(|_| ())?;
    let decoded = String::from_utf8(decoded).map_err(|_| ())?;
    let (id, secret) = decoded.split_once(':').ok_or(())?;
    // RFC 6749 §2.3.1: both are form-encoded before they are joined.
    let decode = |value: &str| url::form_urlencoded::parse(format!("v={value}").as_bytes()).next().map(|(_, v)| v.into_owned());
    Ok((decode(id), decode(secret), true))
}

fn invalid_client(basic: bool) -> McpResponse {
    let response = oauth_error(401, "invalid_client", "Client authentication failed.");
    if basic {
        response.with_header("WWW-Authenticate", "Basic realm=\"Budget\"")
    } else {
        response
    }
}

/// When a grant made `now_ms` ends, as the API key stores it.
fn grant_expiry(now_ms: f64) -> Option<String> {
    JsDate::from_ms(now_ms + (GRANT_LIFETIME_DAYS * 24 * 60 * 60 * 1000) as f64).to_iso_string()
}

/// The name a grant's API key is listed under.
fn grant_key_name(client_name: &str) -> String {
    format!("{client_name} (connector)")
}

/// `POST /oauth/token`: redeems a code for an access token, a new API key.
pub async fn token(req: &McpRequest) -> anyhow::Result<McpResponse> {
    let form = match read_form(req) {
        Ok(form) => form,
        Err(refused) => return Ok(refused),
    };
    const TOKEN_PARAMS: [&str; 6] = ["grant_type", "code", "redirect_uri", "code_verifier", "client_id", "client_secret"];
    if let Some(name) = repeated(&form, &TOKEN_PARAMS) {
        return Ok(oauth_error(400, "invalid_request", &format!("{name} must not be repeated.")));
    }
    let Ok((client_id, client_secret, basic)) = client_credentials(req, &form) else {
        return Ok(invalid_client(true));
    };
    let Some(client_id) = client_id else {
        return Ok(invalid_client(basic));
    };
    let client = match is_token_shape(&client_id) {
        true => get_client(&client_id).await?,
        false => None,
    };
    let Some(client) = client else {
        return Ok(invalid_client(basic));
    };
    if client.auth_method != AUTH_METHOD_NONE
        && !client_secret.zip(client.secret_hash.as_deref()).is_some_and(|(secret, stored)| matches_hash(&secret, stored))
    {
        return Ok(invalid_client(basic));
    }
    let invalid_grant = |description: &str| oauth_error(400, "invalid_grant", description);

    match param(&form, "grant_type").as_deref() {
        Some("authorization_code") => {}
        Some(_) => return Ok(oauth_error(400, "unsupported_grant_type", "Only authorization_code is supported.")),
        None => return Ok(oauth_error(400, "invalid_request", "grant_type is required.")),
    }
    let code = match param(&form, "code").filter(|code| is_token_shape(code)) {
        Some(code) => get_code(&hash_token(&code)).await?,
        None => None,
    };
    let Some(code) = code.filter(|code| !code.scopes.is_empty()) else {
        return Ok(invalid_grant("The code is not valid or has expired."));
    };
    if code.client_id != client.client_id {
        return Ok(invalid_grant("The code was issued to another client."));
    }
    match param(&form, "redirect_uri") {
        Some(uri) if uri != code.redirect_uri => {
            return Ok(invalid_grant("redirect_uri does not match the authorization request."));
        }
        None if code.redirect_given => {
            return Ok(invalid_grant("redirect_uri is required: the authorization request named one."));
        }
        _ => {}
    }
    let verifier = param(&form, "code_verifier").unwrap_or_default();
    if !is_valid_verifier(&verifier) || s256_challenge(&verifier) != code.code_challenge {
        return Ok(invalid_grant("The PKCE code verifier does not match."));
    }
    // Noted before the code is taken: making room removes a client only while
    // it is unused. A failure here must not cost the grant.
    if let Err(error) = mark_client_used(&client.client_id).await {
        logger::warn("Could not note a connector client as used", Some(&crate::ctx! { "component": "mcp" }), Some(&error));
    }
    // Redeeming deletes the code: of two requests with it, one takes it.
    if !take_code(&code.code_hash).await? {
        return Ok(invalid_grant("The code has already been used."));
    }
    let Some(user) = get_masked_user_by_id(&code.user_id).await? else {
        return Ok(invalid_grant("The account is no longer available."));
    };

    let now_ms = JsDate::now_ms();
    let expires_at = grant_expiry(now_ms).ok_or_else(|| anyhow::anyhow!("timestamp out of range"))?;
    let created = create_api_key(&user.user_id, &grant_key_name(&client.name), &code.scopes, Some(&expires_at)).await?;
    logger::info("Connector token issued", Some(&crate::ctx! { "userId": user.user_id, "keyId": created.key_id }));
    Ok(oauth_json(
        &json!({
            "access_token": created.plaintext,
            "token_type": "Bearer",
            "expires_in": GRANT_LIFETIME_DAYS * 24 * 60 * 60,
            "scope": code.scopes.join(" "),
        }),
        200,
    ))
}

/// What a request's bearer token proves.
pub enum Bearer {
    /// No `Authorization: Bearer` header.
    Missing,
    /// A token that is not a live key holding a connector scope.
    Invalid,
    /// The identity provider could not say whether the token is good.
    Unavailable,
    /// The key's user, and what it may do.
    User(MaskedUser, Access),
}

/// Checks the access token an MCP request carries, as bearer auth does for
/// a route: an API key of budget's own, or one the identity provider issued.
pub async fn authenticate(req: &McpRequest) -> anyhow::Result<Bearer> {
    let header = req.header("authorization");
    if !header.is_some_and(|value| value.starts_with("Bearer ")) {
        return Ok(Bearer::Missing);
    }
    Ok(match resolve_bearer_scopes(header, &scopes::SUPPORTED, &req.ip).await? {
        Ok(Some((user, held))) => match scopes::granted(&held) {
            Some(access) => Bearer::User(user, access),
            None => Bearer::Invalid,
        },
        Ok(None) => Bearer::Invalid,
        Err(_) => Bearer::Unavailable,
    })
}

/// The `WWW-Authenticate` challenge that sends a client to discovery.
pub fn bearer_challenge(config: &McpConfig, invalid: bool) -> String {
    let mut challenge = format!(
        "Bearer resource_metadata=\"{}/.well-known/oauth-protected-resource\", scope=\"{}\"",
        config.base_url,
        scopes::supported_text()
    );
    if invalid {
        challenge.push_str(", error=\"invalid_token\"");
    }
    challenge
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    use crate::server::mcp::config::{parse_config, McpEnv};

    const CALLBACK: &str = "https://claude.ai/api/mcp/auth_callback";
    const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";

    fn config() -> McpConfig {
        parse_config(&McpEnv { host_name: Some("budget.example.test".into()), ..McpEnv::default() }).unwrap().unwrap()
    }

    thread_local! {
        /// The clients this test registered, as the database would hold them.
        static REGISTERED: std::cell::RefCell<Vec<McpClient>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    /// A newly registered public client's id.
    fn client_id(_config: &McpConfig, redirect_uris: &[&str]) -> String {
        let client = McpClient {
            client_id: random_token(),
            name: "Claude".into(),
            redirect_uris: redirect_uris.iter().map(|uri| uri.to_string()).collect(),
            auth_method: AUTH_METHOD_NONE.into(),
            secret_hash: None,
        };
        let id = client.client_id.clone();
        REGISTERED.with(|registered| registered.borrow_mut().push(client));
        id
    }

    /// [`check_authorize`] with the client looked up among those this test registered.
    fn parse_authorize(params: &Params, config: &McpConfig) -> Result<AuthorizeRequest, Refusal> {
        let client = param(params, "client_id")
            .filter(|id| is_token_shape(id))
            .and_then(|id| REGISTERED.with(|registered| registered.borrow().iter().find(|client| client.client_id == id).cloned()));
        check_authorize(params, client, config)
    }

    fn params(config: &McpConfig) -> Vec<(String, String)> {
        [
            ("response_type", "code".to_string()),
            ("client_id", client_id(config, &[CALLBACK])),
            ("redirect_uri", CALLBACK.to_string()),
            ("state", "xyz".to_string()),
            ("code_challenge", CHALLENGE.to_string()),
            ("code_challenge_method", "S256".to_string()),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect()
    }

    fn with(mut params: Vec<(String, String)>, name: &str, value: Option<&str>) -> Vec<(String, String)> {
        params.retain(|(key, _)| key != name);
        if let Some(value) = value {
            params.push((name.to_string(), value.to_string()));
        }
        params
    }

    fn redirect_error(result: Result<AuthorizeRequest, Refusal>) -> &'static str {
        match result {
            Err(Refusal::Redirect { error, .. }) => error,
            other => panic!("expected a redirect, got {other:?}"),
        }
    }

    #[test]
    fn a_complete_request_is_accepted() {
        let config = config();
        let request = parse_authorize(&params(&config), &config).unwrap();
        assert_eq!(request.redirect_uri, CALLBACK);
        assert_eq!(request.state.as_deref(), Some("xyz"));
        assert_eq!(request.code_challenge, CHALLENGE);
        assert!(request.redirect_given);
        for resource in ["https://budget.example.test/mcp", "https://budget.example.test/mcp/", "https://budget.example.test"] {
            assert!(parse_authorize(&with(params(&config), "resource", Some(resource)), &config).is_ok(), "{resource}");
        }
        assert!(parse_authorize(&with(params(&config), "scope", Some("mcp:read")), &config).is_ok());
    }

    #[test]
    fn the_page_offers_writing_only_when_the_client_asked_for_it() {
        let config = config();
        let offered = |params: &[(String, String)]| parse_authorize(params, &config).unwrap().offered;
        assert_eq!(offered(&params(&config)), Access::Read);
        assert_eq!(offered(&with(params(&config), "scope", Some("mcp:read"))), Access::Read);
        assert_eq!(offered(&with(params(&config), "scope", Some("mcp:read mcp:write"))), Access::ReadWrite);
        assert_eq!(redirect_error(parse_authorize(&with(params(&config), "scope", Some("mcp:accounts")), &config)), "invalid_scope");
    }

    #[test]
    fn the_form_may_pick_only_what_was_offered() {
        let config = config();
        let picked = |scope: &str, values: &[&str]| {
            let request = parse_authorize(&with(params(&config), "scope", Some(scope)), &config).unwrap();
            let form: Vec<(String, String)> = values.iter().map(|value| ("access".to_string(), value.to_string())).collect();
            chosen_access(&form, &request)
        };
        assert_eq!(picked("mcp:read mcp:write", &["write"]), Ok(Access::ReadWrite));
        assert_eq!(picked("mcp:read mcp:write", &["read"]), Ok(Access::Read));
        assert_eq!(picked("mcp:read mcp:write", &[]), Ok(Access::Read));
        assert_eq!(picked("mcp:read", &["read"]), Ok(Access::Read));
        assert_eq!(picked("mcp:read", &["write"]), Err(()));
        assert_eq!(picked("mcp:read mcp:write", &["read", "write"]), Err(()));
        assert_eq!(picked("mcp:read mcp:write", &["admin"]), Err(()));
    }

    #[test]
    fn an_unknown_client_or_redirect_uri_is_never_redirected_to() {
        let config = config();
        for refused in [
            with(params(&config), "client_id", None),
            with(params(&config), "client_id", Some("mcp1.forged.mac")),
            with(params(&config), "client_id", Some(&random_token())),
            with(params(&config), "redirect_uri", Some("https://evil.example/cb")),
            with(with(params(&config), "client_id", Some(&client_id(&config, &[CALLBACK, "https://b.example/cb"]))), "redirect_uri", None),
        ] {
            assert!(matches!(parse_authorize(&refused, &config), Err(Refusal::Page(_))), "{refused:?}");
        }
        // A client found under another id than the request's is not its client.
        let known = client_id(&config, &[CALLBACK]);
        let found = REGISTERED.with(|registered| registered.borrow().iter().find(|client| client.client_id == known).cloned());
        assert!(matches!(check_authorize(&params(&config), found, &config), Err(Refusal::Page(_))));
    }

    #[test]
    fn pkce_s256_is_required() {
        let config = config();
        assert_eq!(redirect_error(parse_authorize(&with(params(&config), "code_challenge_method", Some("plain")), &config)), "invalid_request");
        assert_eq!(redirect_error(parse_authorize(&with(params(&config), "code_challenge_method", None), &config)), "invalid_request");
        assert_eq!(redirect_error(parse_authorize(&with(params(&config), "code_challenge", Some("short")), &config)), "invalid_request");
        assert_eq!(redirect_error(parse_authorize(&with(params(&config), "code_challenge", None), &config)), "invalid_request");
    }

    #[test]
    fn other_response_types_scopes_states_and_resources_are_refused() {
        let config = config();
        assert_eq!(redirect_error(parse_authorize(&with(params(&config), "response_type", Some("token")), &config)), "unsupported_response_type");
        assert_eq!(redirect_error(parse_authorize(&with(params(&config), "response_type", None), &config)), "unsupported_response_type");
        assert_eq!(redirect_error(parse_authorize(&with(params(&config), "scope", Some("mcp:read admin")), &config)), "invalid_scope");
        assert_eq!(redirect_error(parse_authorize(&with(params(&config), "resource", Some("https://other.example/mcp")), &config)), "invalid_target");
        assert_eq!(redirect_error(parse_authorize(&with(params(&config), "state", Some(&"s".repeat(2049))), &config)), "invalid_request");
        assert!(parse_authorize(&with(params(&config), "state", Some(&"s".repeat(2048))), &config).is_ok());
    }

    #[test]
    fn the_only_registered_redirect_uri_is_the_default() {
        let config = config();
        let request = parse_authorize(&with(params(&config), "redirect_uri", None), &config).unwrap();
        assert_eq!(request.redirect_uri, CALLBACK);
        assert!(!request.redirect_given);
    }

    #[test]
    fn a_repeated_parameter_is_refused_on_a_page() {
        let config = config();
        let mut repeated_state = params(&config);
        repeated_state.push(("state".into(), "other".into()));
        assert_eq!(parse_authorize(&repeated_state, &config), Err(Refusal::Page("The request repeats state.".into())));
    }

    #[test]
    fn refusals_go_back_with_state_and_issuer() {
        let config = config();
        let refusal = Refusal::Redirect {
            redirect_uri: "https://client.example/cb?keep=1".into(),
            state: Some("a b".into()),
            error: "access_denied",
            description: "No.",
        };
        let response = refusal_response(refusal, &config, 303);
        assert_eq!(response.status, 303);
        assert_eq!(
            response.header("location"),
            Some("https://client.example/cb?keep=1&error=access_denied&error_description=No.&state=a+b&iss=https%3A%2F%2Fbudget.example.test")
        );
        assert_eq!(response.header("cache-control"), Some("no-store"));
    }

    #[test]
    fn the_page_policy_lets_the_form_reach_only_the_client() {
        assert_eq!(
            page_policy(Some("https://claude.ai/api/mcp/auth_callback?x=1")),
            "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; frame-ancestors 'none'; form-action 'self' https://claude.ai"
        );
        assert!(page_policy(Some("cursor://anysphere.cursor-retrieval/cb")).ends_with("form-action 'self' cursor:"));
        assert!(page_policy(None).ends_with("form-action 'self'"));
    }

    fn request_with_cookie(cookie: &str) -> McpRequest {
        McpRequest {
            method: "GET".into(),
            path: AUTHORIZE_PATH.into(),
            query: vec![],
            headers: [("cookie".to_string(), cookie.to_string())].into_iter().collect(),
            body: String::new(),
            ip: "203.0.113.9".into(),
        }
    }

    fn authorize_request(client_id: &str, offered: Access) -> AuthorizeRequest {
        AuthorizeRequest {
            client: McpClient {
                client_id: client_id.into(),
                name: "Claude".into(),
                redirect_uris: vec!["https://claude.ai/cb".into()],
                auth_method: "none".into(),
                secret_hash: None,
            },
            redirect_uri: "https://claude.ai/cb".into(),
            redirect_given: true,
            code_challenge: "c".into(),
            state: None,
            offered,
        }
    }

    fn carried(state: &str) -> Vec<(&'static str, String)> {
        vec![("client_id", "client-a".to_string()), ("state", state.to_string())]
    }

    #[test]
    fn an_allow_carried_through_sign_in_counts_only_for_its_own_request_and_only_as_far_as_it_asked() {
        let both = authorize_request("client-a", Access::ReadWrite);
        let digest = request_digest(&carried("s"));
        let cookie = |value: &str| request_with_cookie(&format!("other=1; {ALLOW_COOKIE}={value}"));
        assert_eq!(pending_allow(&cookie(&format!("write.{digest}")), &both, &carried("s")), Some(Access::ReadWrite));
        assert_eq!(pending_allow(&cookie(&format!("read.{digest}")), &both, &carried("s")), Some(Access::Read));
        // Changing only as far as the client asked.
        let read_only = authorize_request("client-a", Access::Read);
        assert_eq!(pending_allow(&cookie(&format!("write.{digest}")), &read_only, &carried("s")), Some(Access::Read));
        // Another request, even one parameter apart, is not this Allow's.
        assert_eq!(pending_allow(&cookie(&format!("write.{digest}")), &both, &carried("t")), None);
        for value in ["", "write", "write.", "admin.x", &format!("admin.{digest}"), &format!("write.{digest}x")] {
            assert_eq!(pending_allow(&cookie(value), &both, &carried("s")), None, "{value}");
        }
        assert_eq!(pending_allow(&request_with_cookie("other=1"), &both, &carried("s")), None);
        assert!(holds_allow(&cookie("x")) && !holds_allow(&request_with_cookie("other=1")));
    }

    #[test]
    fn the_allow_cookie_is_host_only_short_lived_and_names_the_request_by_its_digest() {
        let digest = request_digest(&carried("s"));
        assert_eq!(digest, hash_token("client_id=client-a&state=s"));
        assert_eq!(
            allow_cookie(&carried("s"), Access::ReadWrite),
            format!("__Host-mcp_allow=write.{digest}; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=300")
        );
        assert_eq!(
            allow_cookie(&carried("s"), Access::Read),
            format!("__Host-mcp_allow=read.{digest}; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=300")
        );
        assert_eq!(clear_allow_cookie(), "__Host-mcp_allow=; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=0");
    }

    #[test]
    fn only_a_navigation_from_this_site_finishes_an_allow() {
        let with = |method: &str, headers: &[(&str, &str)]| {
            let mut req = request_with_cookie("");
            req.method = method.into();
            for (name, value) in headers {
                req.headers.insert((*name).into(), (*value).into());
            }
            is_same_origin_navigation(&req)
        };
        let page = [("sec-fetch-site", "same-origin"), ("sec-fetch-mode", "navigate"), ("sec-fetch-dest", "document")];
        assert!(with("GET", &page) && with("GET", &[("sec-fetch-site", "same-origin")]) && with("GET", &[]));
        for site in ["same-site", "cross-site", "none"] {
            assert!(!with("GET", &[("sec-fetch-site", site), page[1], page[2]]), "{site}");
        }
        // Only the page itself, loaded: not a HEAD, a fetch or an image.
        assert!(!with("HEAD", &page));
        assert!(!with("GET", &[page[0], ("sec-fetch-mode", "cors"), ("sec-fetch-dest", "empty")]));
        assert!(!with("GET", &[page[0], ("sec-fetch-mode", "cors"), page[2]]));
        assert!(!with("GET", &[page[0], ("sec-fetch-mode", "no-cors"), ("sec-fetch-dest", "image")]));
        assert!(!with("GET", &[page[0], page[1], ("sec-fetch-dest", "iframe")]));
    }

    #[test]
    fn sign_in_comes_back_to_the_consent_page_with_its_parameters() {
        let params = [("client_id", "a b".to_string()), ("state", "x&y=z".to_string())];
        let location = sign_in_location(&params).unwrap();
        assert_eq!(location, "/login?returnTo=%2Foauth%2Fauthorize%3Fclient_id%3Da%2Bb%26state%3Dx%2526y%253Dz");
        let back: String = url::form_urlencoded::parse(location.split_once('?').unwrap().1.as_bytes())
            .find(|(key, _)| key == "returnTo")
            .unwrap()
            .1
            .into_owned();
        assert_eq!(back, "/oauth/authorize?client_id=a+b&state=x%26y%3Dz");
        // A way back too long to carry is no way back, counting the sign-in
        // page's own location, which single sign-on comes back to.
        assert_eq!(sign_in_location(&[("state", "x".repeat(2048))]), None);
        assert_eq!(sign_in_location(&[("state", "&".repeat(410))]), None);
        assert!(sign_in_location(&[("state", "x".repeat(1900))]).is_some());
    }

    #[test]
    fn basic_credentials_are_form_decoded() {
        let encoded = base64::engine::general_purpose::STANDARD.encode("my%20id:s%3Acret");
        let req = McpRequest {
            method: "POST".into(),
            path: "/oauth/token".into(),
            query: Vec::new(),
            headers: HashMap::from([("authorization".to_string(), format!("Basic {encoded}"))]),
            body: String::new(),
            ip: "127.0.0.1".into(),
        };
        assert_eq!(client_credentials(&req, &[]), Ok((Some("my id".into()), Some("s:cret".into()), true)));
        let form = [("client_id".to_string(), "id".to_string())];
        let plain = McpRequest { headers: HashMap::new(), ..req };
        assert_eq!(client_credentials(&plain, &form), Ok((Some("id".into()), None, false)));
    }

    #[test]
    fn a_registration_may_ask_for_refresh_tokens_beside_codes_but_must_ask_for_codes() {
        let config = config();
        let register_with = |extra: &str| {
            let req = McpRequest {
                method: "POST".into(),
                path: "/oauth/register".into(),
                query: Vec::new(),
                headers: HashMap::from([("content-type".to_string(), "application/json".to_string())]),
                body: format!("{{\"redirect_uris\":[\"{CALLBACK}\"]{extra}}}"),
                ip: "127.0.0.1".into(),
            };
            match parse_registration(&req, &config) {
                Ok(registration) => (200, json!({ "redirect_uris": registration.redirect_uris, "auth": registration.auth })),
                Err(response) => (response.status, serde_json::from_str::<Value>(&response.body).unwrap()),
            }
        };
        for extra in ["", r#","grant_types":["authorization_code"]"#, r#","grant_types":["authorization_code","refresh_token"]"#] {
            assert_eq!(register_with(extra), (200, json!({ "redirect_uris": [CALLBACK], "auth": "none" })), "{extra}");
        }
        for method in [AUTH_METHOD_POST, AUTH_METHOD_BASIC] {
            let extra = format!(r#","token_endpoint_auth_method":"{method}""#);
            assert_eq!(register_with(&extra).1["auth"], json!(method));
        }
        for extra in [r#","grant_types":[]"#, r#","grant_types":["refresh_token"]"#, r#","grant_types":["authorization_code","implicit"]"#] {
            assert_eq!(register_with(extra), (400, json!({ "error": "invalid_client_metadata", "error_description": "Only the authorization_code grant is supported." })), "{extra}");
        }
        for extra in [r#","response_types":[]"#, r#","response_types":["token"]"#] {
            assert_eq!(register_with(extra), (400, json!({ "error": "invalid_client_metadata", "error_description": "Only the code response type is supported." })), "{extra}");
        }
    }

    #[test]
    fn a_grant_lasts_thirty_days_and_is_named_for_its_client() {
        assert_eq!(grant_expiry(0.0).as_deref(), Some("1970-01-31T00:00:00.000Z"));
        assert_eq!(grant_key_name("Claude"), "Claude (connector)");
    }

    #[test]
    fn client_names_are_cleaned() {
        assert_eq!(clean_client_name(None), DEFAULT_CLIENT_NAME);
        assert_eq!(clean_client_name(Some("  \u{0007} ")), DEFAULT_CLIENT_NAME);
        assert_eq!(clean_client_name(Some(" Claude\n ")), "Claude");
        assert_eq!(clean_client_name(Some(&"x".repeat(150))).chars().count(), MAX_CLIENT_NAME_CHARS);
    }

    #[test]
    fn the_challenge_names_the_metadata_and_scope() {
        let config = config();
        assert_eq!(
            bearer_challenge(&config, false),
            "Bearer resource_metadata=\"https://budget.example.test/.well-known/oauth-protected-resource\", \
             scope=\"mcp:read mcp:write\""
        );
        assert!(bearer_challenge(&config, true).ends_with(", error=\"invalid_token\""));
    }

    #[test]
    fn a_new_client_makes_room_only_once_the_unused_ones_are_at_the_limit() {
        assert_eq!(surplus(0, MAX_UNUSED_CLIENTS), 0);
        assert_eq!(surplus(MAX_UNUSED_CLIENTS - 1, MAX_UNUSED_CLIENTS), 0);
        assert_eq!(surplus(MAX_UNUSED_CLIENTS, MAX_UNUSED_CLIENTS), 1);
        // Over the limit, as after lowering it: back down to it.
        assert_eq!(surplus(MAX_UNUSED_CLIENTS + 5, MAX_UNUSED_CLIENTS), 6);
    }
}
