//! What a connection may do: read the budget, or read it and change it.
//! [`READ`] opens the tools that read; [`WRITE`] also opens the ones that
//! change something, and implies [`READ`], since a change starts from what
//! was read. The user picks on the consent page when the client asked to
//! change things, and the API key the grant ends in holds what they picked.

/// Reading the budget: every tool that only reads.
pub const READ: &str = "mcp:read";
/// Changing it too: the tools that write, besides the ones that read.
pub const WRITE: &str = "mcp:write";

/// What a connection may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Read,
    ReadWrite,
}

impl Access {
    /// The scopes an API key for this access holds.
    pub fn scopes(self) -> Vec<String> {
        match self {
            Access::Read => vec![READ.to_string()],
            Access::ReadWrite => vec![READ.to_string(), WRITE.to_string()],
        }
    }

    pub fn can_write(self) -> bool {
        self == Access::ReadWrite
    }
}

/// The scopes the discovery documents and the bearer challenge name.
pub const SUPPORTED: [&str; 2] = [READ, WRITE];

/// The space-separated form of [`SUPPORTED`].
pub fn supported_text() -> String {
    SUPPORTED.join(" ")
}

/// The most an authorization request's `scope` asks for: [`Access::ReadWrite`]
/// when it names [`WRITE`], otherwise [`Access::Read`], also when it names
/// none. `None` when it names a scope this server does not know.
pub fn requested(scope: Option<&str>) -> Option<Access> {
    let names: Vec<&str> = scope.unwrap_or("").split(' ').filter(|name| !name.is_empty()).collect();
    if names.iter().any(|name| !SUPPORTED.contains(name)) {
        return None;
    }
    Some(if names.contains(&WRITE) { Access::ReadWrite } else { Access::Read })
}

/// What a key holding `scopes` may do, when it holds a connector scope.
pub fn granted(scopes: &[String]) -> Option<Access> {
    if scopes.iter().any(|scope| scope == WRITE) {
        Some(Access::ReadWrite)
    } else if scopes.iter().any(|scope| scope == READ) {
        Some(Access::Read)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(list: &[&str]) -> Vec<String> {
        list.iter().map(|scope| scope.to_string()).collect()
    }

    #[test]
    fn a_request_asks_to_write_only_by_naming_the_write_scope() {
        for scope in [None, Some(""), Some(" "), Some("mcp:read"), Some("mcp:read  mcp:read")] {
            assert_eq!(requested(scope), Some(Access::Read), "{scope:?}");
        }
        for scope in ["mcp:write", "mcp:read mcp:write", "mcp:write mcp:read"] {
            assert_eq!(requested(Some(scope)), Some(Access::ReadWrite), "{scope}");
        }
    }

    #[test]
    fn a_request_naming_an_unknown_scope_is_refused() {
        assert_eq!(requested(Some("mcp:read admin")), None);
        assert_eq!(requested(Some("MCP:READ")), None);
        assert_eq!(requested(Some("mcp:accounts")), None);
    }

    #[test]
    fn writing_implies_reading() {
        assert_eq!(granted(&held(&["mcp:read"])), Some(Access::Read));
        assert_eq!(granted(&held(&["mcp:write"])), Some(Access::ReadWrite));
        assert_eq!(granted(&held(&["mcp:read", "mcp:write", "transactions:suggest"])), Some(Access::ReadWrite));
        assert_eq!(granted(&held(&["transactions:suggest"])), None);
        assert_eq!(Access::Read.scopes(), ["mcp:read"]);
        assert_eq!(Access::ReadWrite.scopes(), ["mcp:read", "mcp:write"]);
        assert_eq!(supported_text(), "mcp:read mcp:write");
    }
}
