//! Whether the connector is on, where it is served, and where it may send a
//! browser back to.
//!
//! The connector is on while `HOST_NAME` is set to a bare host name: it names
//! the origin every URL the discovery documents give starts with. What the
//! sign-in keeps (registered clients, codes not yet redeemed) is in the
//! database, so nothing else has to be set. `MCP_REDIRECT_URIS` can narrow
//! where codes may go.

use std::sync::OnceLock;

use url::Url;

use crate::server::logger;
use crate::server::sso::config::host_of;
use crate::server::validation::js_trim;

/// The longest redirect URI a client may register.
pub const MAX_REDIRECT_URI_LENGTH: usize = 2000;

/// The connector's settings, read once at boot.
pub struct McpConfig {
    /// `https://<HOST_NAME>`: the OAuth issuer, without a trailing slash.
    pub base_url: String,
    /// `MCP_REDIRECT_URIS`: when not empty, the only redirect URIs (besides
    /// loopback ones) a client may register.
    pub redirect_uris: Vec<String>,
}

impl McpConfig {
    /// The protected resource: the MCP endpoint, which tokens are issued for.
    pub fn resource(&self) -> String {
        format!("{}/mcp", self.base_url)
    }

    /// Whether a client may register `uri` to receive authorization codes.
    pub fn is_allowed_redirect_uri(&self, uri: &str) -> bool {
        is_allowed_redirect_uri_with(uri, &self.redirect_uris)
    }

    /// Whether an error may send the browser to `uri` with no one pressing
    /// anything (RFC 9700 §4.11.2).
    pub fn is_trusted_redirect_uri(&self, uri: &str) -> bool {
        is_trusted_redirect_uri_with(uri, &self.redirect_uris)
    }
}

/// The environment the connector reads.
#[derive(Clone, Debug, Default)]
pub struct McpEnv {
    pub host_name: Option<String>,
    pub redirect_uris: Option<String>,
    /// `MCP_SECRET`, which older versions needed: read only to say it is no longer used.
    pub secret: Option<String>,
}

fn read_env() -> McpEnv {
    let var = |name: &str| std::env::var(name).ok();
    McpEnv { host_name: var("HOST_NAME"), redirect_uris: var("MCP_REDIRECT_URIS"), secret: var("MCP_SECRET") }
}

fn non_empty(raw: &Option<String>) -> Option<String> {
    raw.as_deref().map(js_trim).filter(|value| !value.is_empty()).map(str::to_string)
}

/// Why the connector is off though `HOST_NAME` is set.
pub const NOT_A_BARE_HOST_NAME: &str = "The MCP connector is off: HOST_NAME is not a bare host name";

/// `https://<host_name>`, when `host_name` is a bare host name (a port may follow it).
fn base_url_of(host_name: &str) -> Option<String> {
    match Url::parse(&format!("https://{host_name}/")) {
        Ok(url) if host_of(&url) == host_name.to_lowercase() => Some(format!("https://{}", host_of(&url))),
        _ => None,
    }
}

/// The connector's settings: `Ok(None)` while it is off, which it is unless
/// `HOST_NAME` is a bare host name, and the problems with them when it is on
/// and they do not hold together.
pub fn parse_config(env: &McpEnv) -> Result<Option<McpConfig>, Vec<String>> {
    let Some(base_url) = non_empty(&env.host_name).and_then(|host_name| base_url_of(&host_name)) else { return Ok(None) };
    let redirect_uris: Vec<String> = non_empty(&env.redirect_uris)
        .map(|list| list.split(',').map(js_trim).filter(|uri| !uri.is_empty()).map(str::to_string).collect())
        .unwrap_or_default();
    let problems: Vec<String> = redirect_uris
        .iter()
        .filter(|uri| !is_registrable(uri))
        .map(|uri| format!("MCP_REDIRECT_URIS lists a URI codes cannot be sent to: {uri}"))
        .collect();
    if !problems.is_empty() {
        return Err(problems);
    }
    Ok(Some(McpConfig { base_url, redirect_uris }))
}

/// What boot says of the settings besides turning the connector on: why it
/// is off though `HOST_NAME` is set, and that `MCP_SECRET` is no longer read.
pub fn notices(env: &McpEnv) -> Vec<&'static str> {
    let mut notices = Vec::new();
    if non_empty(&env.host_name).is_some_and(|host_name| base_url_of(&host_name).is_none()) {
        notices.push(NOT_A_BARE_HOST_NAME);
    }
    if non_empty(&env.secret).is_some() {
        notices.push(MCP_SECRET_UNUSED);
    }
    notices
}

/// Said at boot while `MCP_SECRET` is still set.
pub const MCP_SECRET_UNUSED: &str = "MCP_SECRET is no longer used and can be removed";

static CONFIG: OnceLock<Option<McpConfig>> = OnceLock::new();

/// Reads the connector's settings at boot. A bad `MCP_REDIRECT_URIS` stops
/// the start, as single sign-on's settings do.
pub fn initialize_mcp() -> anyhow::Result<()> {
    let env = read_env();
    for notice in notices(&env) {
        logger::warn(notice, None, None);
    }
    let config = parse_config(&env).map_err(|problems| {
        let list: Vec<String> = problems.iter().map(|problem| format!("- {problem}")).collect();
        anyhow::anyhow!("The MCP connector is misconfigured:\n{}", list.join("\n"))
    })?;
    let _ = CONFIG.set(config);
    Ok(())
}

/// The connector's settings while it is on.
pub fn mcp_config() -> Option<&'static McpConfig> {
    CONFIG.get().and_then(Option::as_ref)
}

/// Schemes no client may receive a code through: they run script, read
/// local files, or are not an app's to claim.
const REFUSED_SCHEMES: [&str; 15] = [
    "javascript", "data", "vbscript", "file", "blob", "about", "filesystem", "view-source", "ftp", "ws", "wss",
    "mailto", "tel", "sms", "intent",
];

/// A URI a code could be sent to at all: absolute, no fragment (RFC 6749
/// §3.1.2), no user name or password to hide where it goes, and not in one
/// of the [`REFUSED_SCHEMES`].
fn is_registrable(uri: &str) -> bool {
    if uri.is_empty() || uri.len() > MAX_REDIRECT_URI_LENGTH {
        return false;
    }
    let Ok(parsed) = Url::parse(uri) else { return false };
    parsed.fragment().is_none()
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && !REFUSED_SCHEMES.contains(&parsed.scheme())
        // `Url` lower-cases the scheme; the URI as given has to start with it.
        && uri.starts_with(&format!("{}:", parsed.scheme()))
}

fn is_loopback(parsed: &Url) -> bool {
    parsed.scheme() == "http"
        && matches!(
            parsed.host(),
            Some(url::Host::Domain("localhost"))
                | Some(url::Host::Ipv4(std::net::Ipv4Addr::LOCALHOST))
                | Some(url::Host::Ipv6(std::net::Ipv6Addr::LOCALHOST))
        )
}

/// Whether a client may register `uri`. Any MCP client may connect, so with
/// no `configured` list that is:
///
/// - an `https` URI: a web client's callback;
/// - an `http` URI on a loopback address, any port: a client on the user's
///   own machine (RFC 8252 §7.3);
/// - a URI in an app's own scheme, such as `cursor://…`: a desktop client
///   (RFC 8252 §7.1), unless the scheme is one of [`REFUSED_SCHEMES`].
///
/// Registration is open, so what keeps a code from reaching someone the user
/// did not mean to connect is the consent page, which names where the code
/// goes, and PKCE. A `configured` list narrows it to those exact URIs, with
/// loopback ones still allowed.
pub fn is_allowed_redirect_uri_with(uri: &str, configured: &[String]) -> bool {
    if !is_registrable(uri) {
        return false;
    }
    let Ok(parsed) = Url::parse(uri) else { return false };
    if is_loopback(&parsed) {
        return true;
    }
    if !configured.is_empty() {
        return configured.iter().any(|allowed| allowed == uri);
    }
    match parsed.scheme() {
        "https" => parsed.host_str().is_some_and(|host| !host.is_empty()),
        "http" => false,
        _ => true,
    }
}

/// Whether an error may send the browser to `uri` unasked: a loopback URI,
/// which is the user's own machine, or one the operator listed in
/// `configured`. Registration is open, so any other URI may be anyone's, and
/// a redirect to it from this site, unasked, would lend it this site's name.
pub fn is_trusted_redirect_uri_with(uri: &str, configured: &[String]) -> bool {
    if !is_allowed_redirect_uri_with(uri, configured) {
        return false;
    }
    Url::parse(uri).is_ok_and(|parsed| is_loopback(&parsed)) || configured.iter().any(|allowed| allowed == uri)
}

/// Where a redirect URI sends the browser, as the consent page names it:
/// the host of a web callback, or the app scheme of a desktop one.
pub fn redirect_destination(uri: &str) -> String {
    let Ok(parsed) = Url::parse(uri) else { return uri.to_string() };
    match (parsed.scheme(), parsed.host_str()) {
        ("https", Some(host)) => host.to_string(),
        ("http", Some(_)) => {
            let place = host_of(&parsed);
            // Only a loopback address is this computer; another `http` host is
            // one `MCP_REDIRECT_URIS` let in.
            if is_loopback(&parsed) {
                format!("{place} on this computer")
            } else {
                place
            }
        }
        (scheme, Some(host)) if !host.is_empty() => format!("the app that opens {scheme}:// links ({scheme}://{host})"),
        (scheme, _) => format!("the app that opens {scheme}: links"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(host_name: Option<&str>, redirect_uris: Option<&str>) -> McpEnv {
        McpEnv { host_name: host_name.map(str::to_string), redirect_uris: redirect_uris.map(str::to_string), secret: None }
    }

    fn problems_of(env: McpEnv) -> Vec<String> {
        match parse_config(&env) {
            Err(problems) => problems,
            Ok(_) => Vec::new(),
        }
    }

    #[test]
    fn the_connector_is_off_without_a_bare_host_name() {
        assert!(matches!(parse_config(&env(None, None)), Ok(None)));
        assert!(matches!(parse_config(&env(Some("  "), Some("https://client.example/cb"))), Ok(None)));
        assert!(notices(&env(None, None)).is_empty());
        for host in ["https://budget.example.com", "budget.example.com/app", "user@budget.example.com", "budget example"] {
            assert!(matches!(parse_config(&env(Some(host), None)), Ok(None)), "{host}");
            assert_eq!(notices(&env(Some(host), None)), [NOT_A_BARE_HOST_NAME], "{host}");
        }
    }

    #[test]
    fn the_connector_is_served_at_the_host_name() {
        let config = parse_config(&env(Some(" Budget.Example.com "), None)).unwrap().unwrap();
        assert_eq!(config.base_url, "https://budget.example.com");
        assert_eq!(config.resource(), "https://budget.example.com/mcp");
        assert!(config.redirect_uris.is_empty());
        let config = parse_config(&env(Some("budget.example.com:8443"), None)).unwrap().unwrap();
        assert_eq!(config.base_url, "https://budget.example.com:8443");
        assert!(notices(&env(Some("budget.example.com"), None)).is_empty());
    }

    #[test]
    fn a_left_over_secret_is_noted_and_changes_nothing() {
        let with_secret = McpEnv { secret: Some("0123456789abcdef0123456789abcdef".into()), ..env(Some("budget.example.com"), None) };
        assert_eq!(notices(&with_secret), [MCP_SECRET_UNUSED]);
        assert_eq!(parse_config(&with_secret).unwrap().unwrap().base_url, "https://budget.example.com");
        assert!(matches!(parse_config(&McpEnv { host_name: None, ..with_secret }), Ok(None)));
    }

    #[test]
    fn a_bad_redirect_list_stops_the_start() {
        assert_eq!(
            problems_of(env(Some("budget.example.com"), Some("https://client.example/cb, javascript:alert(1)"))),
            ["MCP_REDIRECT_URIS lists a URI codes cannot be sent to: javascript:alert(1)"]
        );
    }

    #[test]
    fn a_configured_list_is_read_as_given() {
        let config =
            parse_config(&env(Some("budget.example.com"), Some(" https://a.example/cb ,, https://b.example/cb"))).unwrap().unwrap();
        assert_eq!(config.redirect_uris, ["https://a.example/cb", "https://b.example/cb"]);
    }

    #[test]
    fn any_web_loopback_or_app_callback_is_allowed() {
        for uri in [
            "https://claude.ai/api/mcp/auth_callback",
            "https://chatgpt.com/connector_platform_oauth_redirect",
            "https://agent.example/oauth/callback?x=1",
            "http://localhost:33418/callback",
            "http://127.0.0.1:8080/",
            "http://[::1]:9000/cb?x=1",
            "http://localhost/callback",
            "cursor://anysphere.cursor-retrieval/oauth/user-budget/callback",
            "com.example.agent:/oauth2redirect",
        ] {
            assert!(is_allowed_redirect_uri_with(uri, &[]), "{uri}");
        }
    }

    #[test]
    fn other_callbacks_are_refused() {
        for uri in [
            "",
            "not a uri",
            "/relative/cb",
            "https://user@agent.example/cb",
            "https://agent.example:pw@evil.example/cb",
            "https://agent.example/cb#frag",
            "http://agent.example/cb",
            "http://localhost.evil.example/callback",
            "http://localhost:80@evil.example/",
            "http://user@localhost/cb",
            "http://localhost/cb#frag",
            "http://10.0.0.1/cb",
            "javascript:alert(1)",
            "JavaScript:alert(1)",
            "data:text/html,<script>alert(1)</script>",
            "file:///etc/passwd",
            "vbscript:msgbox",
            "ws://localhost/cb",
            "mailto:someone@example.com",
        ] {
            assert!(!is_allowed_redirect_uri_with(uri, &[]), "{uri}");
        }
        assert!(!is_allowed_redirect_uri_with(&format!("https://agent.example/{}", "a".repeat(2000)), &[]));
    }

    #[test]
    fn only_a_loopback_or_configured_uri_is_trusted_with_an_error() {
        let configured = vec!["https://claude.ai/api/mcp/auth_callback".to_string()];
        for uri in ["http://127.0.0.1:33418/callback", "http://localhost/cb", "http://[::1]:9/cb"] {
            assert!(is_trusted_redirect_uri_with(uri, &[]), "{uri}");
            assert!(is_trusted_redirect_uri_with(uri, &configured), "{uri}");
        }
        assert!(is_trusted_redirect_uri_with("https://claude.ai/api/mcp/auth_callback", &configured));
        for uri in ["https://claude.ai/api/mcp/auth_callback", "https://evil.example/login", "cursor://anysphere.cursor-mcp/oauth/callback"] {
            assert!(!is_trusted_redirect_uri_with(uri, &[]), "{uri}");
        }
        assert!(!is_trusted_redirect_uri_with("https://evil.example/login", &configured));
        assert!(!is_trusted_redirect_uri_with("javascript:alert(1)", &["javascript:alert(1)".to_string()]));
    }

    #[test]
    fn a_configured_list_is_the_only_one_besides_loopback() {
        let configured = vec!["https://client.example/cb".to_string()];
        assert!(is_allowed_redirect_uri_with("https://client.example/cb", &configured));
        assert!(!is_allowed_redirect_uri_with("https://client.example/cb2", &configured));
        assert!(!is_allowed_redirect_uri_with("https://claude.ai/api/mcp/auth_callback", &configured));
        assert!(!is_allowed_redirect_uri_with("cursor://anysphere.cursor-retrieval/cb", &configured));
        assert!(is_allowed_redirect_uri_with("http://127.0.0.1:8080/cb", &configured));
    }

    #[test]
    fn the_consent_page_names_where_the_code_goes() {
        assert_eq!(redirect_destination("https://claude.ai/api/mcp/auth_callback"), "claude.ai");
        assert_eq!(redirect_destination("http://127.0.0.1:8080/cb"), "127.0.0.1:8080 on this computer");
        assert_eq!(redirect_destination("http://localhost/cb"), "localhost on this computer");
        assert_eq!(redirect_destination("http://agent.internal:8080/cb"), "agent.internal:8080");
        assert_eq!(
            redirect_destination("cursor://anysphere.cursor-retrieval/cb"),
            "the app that opens cursor:// links (cursor://anysphere.cursor-retrieval)"
        );
        assert_eq!(redirect_destination("com.example.agent:/cb"), "the app that opens com.example.agent: links");
    }
}
