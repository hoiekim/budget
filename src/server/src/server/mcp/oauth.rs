//! The connector's OAuth 2.1 authorization server: discovery, dynamic client
//! registration, the consent page, the token endpoint, and the check of the
//! bearer token every MCP request carries.
//!
//! A code is redeemed for an API key holding the scopes the user picked on
//! the consent page ([`scopes`](super::scopes)), which expires
//! [`GRANT_LIFETIME_DAYS`] after the user allowed it: there is no refresh
//! token, so once it expires, or the user revokes it under API keys, the
//! client signs in again.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use base64::Engine;
use serde_json::{json, Map, Value};

use super::config::redirect_destination;
use super::page::{render_consent, render_error, render_refusal, ConsentPage};
use super::scopes::{self, DataScope};
use super::token::{
    client_digest, is_valid_verifier, now, random_id, s256_challenge, Client, Code, CODE_LIFETIME,
    MAX_TOKEN_LENGTH, TYP_CLIENT, TYP_CODE,
};
use super::{McpConfig, McpRequest, McpResponse};
use crate::js::JsDate;
use crate::server::bearer_auth::resolve_bearer_scopes;
use crate::server::logger;
use crate::server::postgres::models::MaskedUser;
use crate::server::postgres::repositories::api_keys::create_api_key;
use crate::server::postgres::repositories::users::get_masked_user_by_id;
use crate::server::validation::js_trim;

/// How long a grant's API key lasts.
pub const GRANT_LIFETIME_DAYS: i64 = 30;

const NAME: &str = "Budget";
const DEFAULT_CLIENT_NAME: &str = "An MCP client";
const MAX_CLIENT_NAME_CHARS: usize = 100;
const MAX_REDIRECT_URIS: usize = 10;
const MAX_STATE_LENGTH: usize = 2048;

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
            "scopes_supported": scopes::supported(),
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
            "scopes_supported": scopes::supported(),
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

/// RFC 7591 dynamic client registration. Nothing is stored: the client id is
/// the registration, signed.
pub fn register(req: &McpRequest, config: &McpConfig) -> McpResponse {
    let invalid = |description: &str| oauth_error(400, "invalid_client_metadata", description);
    let parsed = serde_json::from_str::<Value>(&req.body).ok();
    let Some(Value::Object(body)) = parsed.filter(|_| req.media_type().as_deref() == Some("application/json")) else {
        return invalid("The registration must be a JSON object.");
    };
    let Ok(Some(redirect_uris)) = string_list(&body, "redirect_uris") else {
        return oauth_error(400, "invalid_redirect_uri", "redirect_uris must list at least one URI.");
    };
    if redirect_uris.is_empty() || redirect_uris.len() > MAX_REDIRECT_URIS {
        return oauth_error(400, "invalid_redirect_uri", "redirect_uris must list one to ten URIs.");
    }
    if redirect_uris.iter().any(|uri| !config.is_allowed_redirect_uri(uri)) {
        return oauth_error(400, "invalid_redirect_uri", "This server does not send authorization codes to that redirect URI.");
    }
    let auth = match body.get("token_endpoint_auth_method") {
        None | Some(Value::Null) => AUTH_METHOD_NONE,
        Some(Value::String(method)) if [AUTH_METHOD_NONE, AUTH_METHOD_POST, AUTH_METHOD_BASIC].contains(&method.as_str()) => {
            method.as_str()
        }
        Some(_) => return invalid("Unsupported token_endpoint_auth_method."),
    };
    // MCP clients commonly ask for refresh_token beside authorization_code.
    // It is taken, and the answer's grant_types tells the client that only
    // the code grant is issued; a list without the code grant is refused.
    match string_list(&body, "grant_types") {
        Ok(None) => {}
        Ok(Some(grants))
            if grants.iter().any(|grant| grant == "authorization_code")
                && grants.iter().all(|grant| grant == "authorization_code" || grant == "refresh_token") => {}
        _ => return invalid("Only the authorization_code grant is supported."),
    }
    match string_list(&body, "response_types") {
        Ok(None) => {}
        Ok(Some(types)) if !types.is_empty() && types.iter().all(|kind| kind == "code") => {}
        _ => return invalid("Only the code response type is supported."),
    }
    let name = match body.get("client_name") {
        None | Some(Value::Null) => clean_client_name(None),
        Some(Value::String(name)) => clean_client_name(Some(name)),
        Some(_) => return invalid("client_name must be a string."),
    };

    let issued_at = now();
    let client = Client {
        typ: TYP_CLIENT.into(),
        name: name.clone(),
        redirect_uris: redirect_uris.clone(),
        auth: auth.into(),
        iat: issued_at,
        jti: random_id(),
    };
    let client_id = config.signer.seal(&client);
    // The id is the registration: one too long to be opened again would be
    // refused at every later step.
    if client_id.len() > MAX_TOKEN_LENGTH {
        return invalid("The registration is too large: register fewer or shorter redirect URIs.");
    }
    let mut answer = json!({
        "client_id": client_id,
        "client_id_issued_at": issued_at,
        "client_name": name,
        "redirect_uris": redirect_uris,
        "grant_types": ["authorization_code"],
        "response_types": ["code"],
        "token_endpoint_auth_method": auth,
        "scope": scopes::supported_text(),
    });
    if auth != AUTH_METHOD_NONE {
        answer["client_secret"] = Value::String(config.signer.client_secret(&client_id));
        answer["client_secret_expires_at"] = json!(0);
    }
    oauth_json(&answer, 201)
}

/// A validated authorization request.
#[derive(Debug, Clone, PartialEq)]
struct AuthorizeRequest {
    client_id: String,
    client: Client,
    redirect_uri: String,
    state: Option<String>,
    code_challenge: String,
    /// The request named its redirect URI, rather than leaving the client's only one.
    redirect_given: bool,
    /// The kinds of data the client asked for: the consent page offers these.
    offered: Vec<&'static DataScope>,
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

fn parse_authorize(params: &Params, config: &McpConfig) -> Result<AuthorizeRequest, Refusal> {
    if let Some(name) = repeated(params, &AUTHORIZE_PARAMS) {
        return Err(Refusal::Page(format!("The request repeats {name}.")));
    }
    let get = |name: &str| param(params, name);
    let Some(client_id) = get("client_id").filter(|id| !id.is_empty()) else {
        return Err(Refusal::Page("The request names no client.".into()));
    };
    let Some(client) = config.signer.open::<Client>(&client_id, TYP_CLIENT) else {
        return Err(Refusal::Page("This client is not registered here. Remove the connector and add it again.".into()));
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
        return refuse("invalid_scope", "The scopes are mcp:accounts, mcp:transactions, mcp:budgets and mcp:holdings.");
    };
    if let Some(requested) = get("resource").filter(|resource| !resource.is_empty()) {
        let requested = without_trailing_slash(&requested);
        if requested != config.resource() && requested != config.base_url {
            return refuse("invalid_target", "This server issues tokens for its own MCP endpoint only.");
        }
    }
    Ok(AuthorizeRequest { client_id, client, redirect_uri, state, code_challenge: challenge, redirect_given, offered })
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

/// The consent page for `request`, with the kinds of data in `chosen` ticked.
fn consent_response(
    request: &AuthorizeRequest,
    params: &[(&str, String)],
    chosen: &[&'static DataScope],
    error: Option<&str>,
    status: u16,
) -> McpResponse {
    let redirect_host = redirect_destination(&request.redirect_uri);
    let choices: Vec<(&DataScope, bool)> = request.offered.iter().map(|data| (*data, chosen.contains(data))).collect();
    let page = ConsentPage {
        params,
        choices: &choices,
        client_name: &request.client.name,
        redirect_host: &redirect_host,
        lifetime_days: GRANT_LIFETIME_DAYS,
        error,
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
pub fn authorize_page(req: &McpRequest, config: &McpConfig) -> McpResponse {
    match parse_authorize(&req.query, config) {
        Ok(request) => consent_response(&request, &carried_params(&req.query), &request.offered, None, 200),
        // Anyone can register a client, so an error goes back unasked only
        // to a redirect URI the operator trusts; any other gets a page that
        // links there (RFC 9700 §4.11.2).
        Err(Refusal::Redirect { redirect_uri, state, error, description }) if !config.is_trusted_redirect_uri(&redirect_uri) => {
            let location = error_location(&redirect_uri, &state, error, description, config);
            html(render_refusal(description, &redirect_destination(&redirect_uri), &location), 400, None)
        }
        Err(refusal) => refusal_response(refusal, config, 302),
    }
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

/// The kinds of data the consent form ticked, in the page's order; `Err`
/// when it names one the request did not offer.
fn chosen_scopes(form: &Params, request: &AuthorizeRequest) -> Result<Vec<&'static DataScope>, ()> {
    let ticked: Vec<&str> = form.iter().filter(|(key, _)| key == "grant").map(|(_, value)| value.as_str()).collect();
    if ticked.iter().any(|scope| !request.offered.iter().any(|data| data.scope == *scope)) {
        return Err(());
    }
    Ok(request.offered.iter().copied().filter(|data| ticked.contains(&data.scope)).collect())
}

/// `POST /oauth/authorize`: the consent page's answer. Allow grants the
/// account this browser is signed in to, for the kinds of data ticked.
pub async fn authorize_decision(req: &McpRequest, config: &McpConfig) -> anyhow::Result<McpResponse> {
    // Only the consent page itself posts here.
    if !is_same_origin_post(req, config) {
        return Ok(html(render_error("The request did not come from this site's consent page."), 403, None));
    }
    let form = match read_form(req) {
        Ok(form) => form,
        Err(refused) => return Ok(refused),
    };
    let request = match parse_authorize(&form, config) {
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
            return Ok(refusal_response(refusal, config, 303));
        }
        _ => return Ok(html(render_error("The form was not answered."), 400, None)),
    }
    let Ok(chosen) = chosen_scopes(&form, &request) else {
        return Ok(html(render_error("The form names data the app did not ask for."), 400, None));
    };
    if chosen.is_empty() {
        let message = "Choose at least one kind of data to share, or press Cancel.";
        return Ok(consent_response(&request, &params, &chosen, Some(message), 400));
    }

    let Some(user) = crate::start::load_session(&req.headers).await.user else {
        let message = "You are not signed in to Budget in this browser. Open Budget, sign in, then press Allow again.";
        return Ok(consent_response(&request, &params, &chosen, Some(message), 401));
    };
    let code = config.signer.seal(&Code {
        typ: TYP_CODE.into(),
        sub: user.user_id.clone(),
        cid: client_digest(&request.client_id),
        redirect_uri: request.redirect_uri.clone(),
        challenge: request.code_challenge.clone(),
        exp: now() + CODE_LIFETIME,
        jti: random_id(),
        redirect_given: request.redirect_given,
        scopes: chosen.iter().map(|data| data.scope.to_string()).collect(),
    });
    let granted = chosen.iter().map(|data| data.scope).collect::<Vec<_>>().join(" ");
    logger::info("Connector authorized", Some(&crate::ctx! { "userId": user.user_id, "client": request.client.name, "scopes": granted }));
    let mut pairs = vec![("code", code.as_str())];
    if let Some(state) = &request.state {
        pairs.push(("state", state));
    }
    pairs.push(("iss", &config.base_url));
    Ok(redirect_to(&with_query(&request.redirect_uri, &pairs), 303))
}

/// Codes already redeemed, until they expire: a code is good once. Kept in
/// memory, so it holds per server process; a replayed code still needs its
/// PKCE verifier.
fn redeemed_codes() -> &'static Mutex<HashMap<String, i64>> {
    static CODES: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();
    CODES.get_or_init(Default::default)
}

/// Marks a code redeemed; `false` when it already was.
fn redeem(code: &Code) -> bool {
    let mut codes = redeemed_codes().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let now = now();
    codes.retain(|_, exp| *exp > now);
    codes.insert(code.jti.clone(), code.exp).is_none()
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
pub async fn token(req: &McpRequest, config: &McpConfig) -> anyhow::Result<McpResponse> {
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
    let Some(client) = config.signer.open::<Client>(&client_id, TYP_CLIENT) else {
        return Ok(invalid_client(basic));
    };
    if client.auth != AUTH_METHOD_NONE && !client_secret.is_some_and(|secret| config.signer.is_client_secret(&client_id, &secret)) {
        return Ok(invalid_client(basic));
    }
    let invalid_grant = |description: &str| oauth_error(400, "invalid_grant", description);

    match param(&form, "grant_type").as_deref() {
        Some("authorization_code") => {}
        Some(_) => return Ok(oauth_error(400, "unsupported_grant_type", "Only authorization_code is supported.")),
        None => return Ok(oauth_error(400, "invalid_request", "grant_type is required.")),
    }
    let Some(code) = param(&form, "code")
        .and_then(|code| config.signer.open::<Code>(&code, TYP_CODE))
        .filter(|code| !code.scopes.is_empty())
    else {
        return Ok(invalid_grant("The code is not valid or has expired."));
    };
    if code.cid != client_digest(&client_id) {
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
    if !is_valid_verifier(&verifier) || s256_challenge(&verifier) != code.challenge {
        return Ok(invalid_grant("The PKCE code verifier does not match."));
    }
    if !redeem(&code) {
        return Ok(invalid_grant("The code has already been used."));
    }
    let Some(user) = get_masked_user_by_id(&code.sub).await? else {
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
    /// The key's user, and the kinds of data it may read.
    User(MaskedUser, Vec<&'static DataScope>),
}

/// Checks the access token an MCP request carries, as bearer auth does for
/// a route: an API key of budget's own, or one the identity provider issued.
pub async fn authenticate(req: &McpRequest) -> anyhow::Result<Bearer> {
    let header = req.header("authorization");
    if !header.is_some_and(|value| value.starts_with("Bearer ")) {
        return Ok(Bearer::Missing);
    }
    Ok(match resolve_bearer_scopes(header, &scopes::accepted(), &req.ip).await? {
        Ok(Some((user, held))) => match scopes::granted(&held) {
            granted if granted.is_empty() => Bearer::Invalid,
            granted => Bearer::User(user, granted),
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
    use crate::server::mcp::config::{parse_config, McpEnv};

    const CALLBACK: &str = "https://claude.ai/api/mcp/auth_callback";
    const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";

    fn config() -> McpConfig {
        parse_config(&McpEnv {
            secret: Some("TEST_SECRET_DO_NOT_USE_0123456789".into()),
            host_name: Some("budget.example.test".into()),
            redirect_uris: None,
        })
        .unwrap()
        .unwrap()
    }

    fn client_id(config: &McpConfig, redirect_uris: &[&str]) -> String {
        config.signer.seal(&Client {
            typ: TYP_CLIENT.into(),
            name: "Claude".into(),
            redirect_uris: redirect_uris.iter().map(|uri| uri.to_string()).collect(),
            auth: AUTH_METHOD_NONE.into(),
            iat: 0,
            jti: random_id(),
        })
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

    fn offered(params: &[(String, String)], config: &McpConfig) -> Vec<&'static str> {
        parse_authorize(params, config).unwrap().offered.iter().map(|data| data.scope).collect()
    }

    #[test]
    fn the_page_offers_the_kinds_of_data_the_client_asked_for() {
        let config = config();
        let every = ["mcp:accounts", "mcp:transactions", "mcp:budgets", "mcp:holdings"];
        assert_eq!(offered(&params(&config), &config), every);
        assert_eq!(offered(&with(params(&config), "scope", Some("mcp:read")), &config), every);
        assert_eq!(offered(&with(params(&config), "scope", Some("mcp:holdings mcp:budgets")), &config), ["mcp:budgets", "mcp:holdings"]);
        assert_eq!(redirect_error(parse_authorize(&with(params(&config), "scope", Some("mcp:write")), &config)), "invalid_scope");
    }

    #[test]
    fn the_form_may_tick_only_what_was_offered() {
        let config = config();
        let request = parse_authorize(&with(params(&config), "scope", Some("mcp:accounts mcp:budgets")), &config).unwrap();
        let ticked = |values: &[&str]| -> Vec<(String, String)> {
            values.iter().map(|value| ("grant".to_string(), value.to_string())).collect()
        };
        let chosen = |values: &[&str]| chosen_scopes(&ticked(values), &request).map(|data| data.iter().map(|data| data.scope).collect::<Vec<_>>());
        assert_eq!(chosen(&["mcp:budgets", "mcp:accounts"]), Ok(vec!["mcp:accounts", "mcp:budgets"]));
        assert_eq!(chosen(&["mcp:budgets", "mcp:budgets"]), Ok(vec!["mcp:budgets"]));
        assert_eq!(chosen(&[]), Ok(vec![]));
        assert_eq!(chosen(&["mcp:accounts", "mcp:transactions"]), Err(()));
        assert_eq!(chosen(&["mcp:read"]), Err(()));
    }

    #[test]
    fn an_unknown_client_or_redirect_uri_is_never_redirected_to() {
        let config = config();
        for refused in [
            with(params(&config), "client_id", None),
            with(params(&config), "client_id", Some("mcp1.forged.mac")),
            with(params(&config), "redirect_uri", Some("https://evil.example/cb")),
            with(with(params(&config), "client_id", Some(&client_id(&config, &[CALLBACK, "https://b.example/cb"]))), "redirect_uri", None),
        ] {
            assert!(matches!(parse_authorize(&refused, &config), Err(Refusal::Page(_))), "{refused:?}");
        }
        let other = parse_config(&McpEnv {
            secret: Some("OTHER_SECRET_0123456789abcdefghijk".into()),
            host_name: Some("budget.example.test".into()),
            redirect_uris: None,
        })
        .unwrap()
        .unwrap();
        assert!(matches!(parse_authorize(&with(params(&config), "client_id", Some(&client_id(&other, &[CALLBACK]))), &config), Err(Refusal::Page(_))));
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

    #[test]
    fn a_code_is_redeemed_once() {
        let code = Code {
            typ: TYP_CODE.into(),
            sub: "user-1".into(),
            cid: client_digest("client"),
            redirect_uri: CALLBACK.into(),
            challenge: CHALLENGE.into(),
            exp: now() + 60,
            jti: random_id(),
            redirect_given: true,
            scopes: vec!["mcp:accounts".into()],
        };
        assert!(redeem(&code));
        assert!(!redeem(&code));
        assert!(redeem(&Code { jti: random_id(), ..code }));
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
            let response = register(&req, &config);
            (response.status, serde_json::from_str::<Value>(&response.body).unwrap())
        };
        for extra in ["", r#","grant_types":["authorization_code"]"#, r#","grant_types":["authorization_code","refresh_token"]"#] {
            let (status, body) = register_with(extra);
            assert_eq!(status, 201, "{extra}");
            assert_eq!(body["grant_types"], json!(["authorization_code"]), "{extra}");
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
             scope=\"mcp:accounts mcp:transactions mcp:budgets mcp:holdings\""
        );
        assert!(bearer_challenge(&config, true).ends_with(", error=\"invalid_token\""));
    }
}
