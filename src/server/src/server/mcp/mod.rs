//! An MCP server at `/mcp` through which an AI agent (Claude, ChatGPT,
//! Cursor, any MCP client) reads a user's budget, and, with the user's
//! choice, changes it, and the OAuth 2.1 authorization server it signs in
//! through.
//!
//! The connector is on while `HOST_NAME` is set ([`config`]). Its tools are
//! in [`tools`], the JSON-RPC endpoint in [`server`], and the sign-in in
//! [`oauth`]: discovery (RFC 9728, RFC 8414), dynamic client registration
//! (RFC 7591), and the authorization-code grant with PKCE. Registered
//! clients and unredeemed codes are rows in the database under random ids
//! ([`token`]), as sessions are. The access token a grant ends in
//! is an API key holding the [`scopes`] the user allowed, so it is listed, expires and
//! is revoked as every API key is, and `/mcp` checks it as bearer auth does
//! for the API.

mod budget_edits;
mod budget_summary;
pub mod config;
mod history;
pub mod oauth;
mod page;
mod portfolio;
mod recurrings;
pub mod scopes;
pub mod server;
mod splits;
pub mod token;
pub mod tools;
mod transfers;

use std::collections::HashMap;

pub use config::{initialize_mcp, mcp_config, McpConfig};

/// The paths this module answers, lower-cased and without a trailing slash.
const RESOURCE_METADATA: &str = "/.well-known/oauth-protected-resource";
const RESOURCE_METADATA_FOR_MCP: &str = "/.well-known/oauth-protected-resource/mcp";
const AUTHORIZATION_SERVER_METADATA: &str = "/.well-known/oauth-authorization-server";
const REGISTER: &str = "/oauth/register";
const AUTHORIZE: &str = "/oauth/authorize";
const TOKEN: &str = "/oauth/token";
const MCP: &str = "/mcp";

/// A request for one of the connector's paths, as the HTTP server read it.
pub struct McpRequest {
    pub method: String,
    pub path: String,
    /// The query's pairs in order; a repeated name appears more than once.
    pub query: Vec<(String, String)>,
    /// Header values by lower-case name; a repeated header joined with ", ".
    pub headers: HashMap<String, String>,
    pub body: String,
    pub ip: String,
}

impl McpRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }

    /// The media type of the body, lower-cased, without its parameters.
    fn media_type(&self) -> Option<String> {
        self.header("content-type").and_then(|value| value.split(';').next()).map(|media| media.trim().to_ascii_lowercase())
    }
}

/// The connector's answer. The HTTP server adds the baseline security
/// headers it does not set itself.
#[derive(Debug, Clone, PartialEq)]
pub struct McpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl McpResponse {
    pub fn new(status: u16, content_type: Option<&str>, body: String) -> McpResponse {
        let headers = content_type.map(|value| vec![("Content-Type".to_string(), value.to_string())]).unwrap_or_default();
        McpResponse { status, headers, body }
    }

    pub fn json(body: &serde_json::Value, status: u16) -> McpResponse {
        McpResponse::new(status, Some("application/json"), body.to_string())
    }

    pub fn with_header(mut self, name: &str, value: impl Into<String>) -> McpResponse {
        self.headers.push((name.to_string(), value.into()));
        self
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }
}

fn normalized(path: &str) -> String {
    let lower = path.to_ascii_lowercase();
    match lower.strip_suffix('/') {
        Some(stripped) if !stripped.is_empty() => stripped.to_string(),
        _ => lower,
    }
}

/// Whether `path` is one this module answers.
pub fn is_mcp_path(path: &str) -> bool {
    matches!(
        normalized(path).as_str(),
        RESOURCE_METADATA | RESOURCE_METADATA_FOR_MCP | AUTHORIZATION_SERVER_METADATA | REGISTER | AUTHORIZE | TOKEN | MCP
    )
}

/// Answers a request for one of this module's paths; `None` for any other.
pub async fn handle(req: &McpRequest, config: &McpConfig) -> anyhow::Result<Option<McpResponse>> {
    let path = normalized(&req.path);
    let method = req.method.as_str();
    let get = method == "GET" || method == "HEAD";
    let response = match path.as_str() {
        RESOURCE_METADATA | RESOURCE_METADATA_FOR_MCP if get => oauth::protected_resource_metadata(config),
        AUTHORIZATION_SERVER_METADATA if get => oauth::authorization_server_metadata(config),
        REGISTER if method == "POST" => oauth::register(req, config).await?,
        AUTHORIZE if get => oauth::authorize_page(req, config).await?,
        AUTHORIZE if method == "POST" => oauth::authorize_decision(req, config).await?,
        TOKEN if method == "POST" => oauth::token(req).await?,
        MCP if method == "POST" => server::handle_post(req, config).await?,
        MCP => server::method_not_allowed(),
        RESOURCE_METADATA | RESOURCE_METADATA_FOR_MCP | AUTHORIZATION_SERVER_METADATA => oauth::method_not_allowed("GET"),
        REGISTER | TOKEN => oauth::method_not_allowed("POST"),
        AUTHORIZE => oauth::method_not_allowed("GET, POST"),
        _ => return Ok(None),
    };
    Ok(Some(response))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn its_paths_are_matched_without_case_or_a_trailing_slash() {
        for path in [
            "/mcp",
            "/MCP/",
            "/oauth/token",
            "/oauth/register",
            "/oauth/authorize/",
            "/.well-known/oauth-protected-resource",
            "/.well-known/oauth-protected-resource/mcp",
            "/.well-known/oauth-authorization-server",
        ] {
            assert!(is_mcp_path(path), "{path}");
        }
        for path in ["/", "/mcpx", "/mcp/tools", "/oauth", "/api/mcp", "/mcp//", "/.well-known/openid-configuration"] {
            assert!(!is_mcp_path(path), "{path}");
        }
    }
}
