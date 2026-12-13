//! What a connection may read: one scope per kind of data, each opening the
//! one tool that reads it. The user picks among the scopes the client asked
//! for on the consent page, and the API key the grant ends in holds the ones
//! they picked.

/// A kind of data a connection may be given, and the tool that reads it.
#[derive(Debug, PartialEq, Eq)]
pub struct DataScope {
    pub scope: &'static str,
    pub tool: &'static str,
    /// Its name on the consent page.
    pub label: &'static str,
    /// What the consent page says it shows.
    pub detail: &'static str,
    /// What it is, in a sentence the model reads.
    pub kind: &'static str,
    /// What its tool is for, in the instructions the model reads.
    pub usage: &'static str,
}

/// Every kind of data, in the order the consent page lists them.
pub const DATA_SCOPES: [DataScope; 4] = [
    DataScope {
        scope: "mcp:accounts",
        tool: "list_accounts",
        label: "Accounts",
        detail: "accounts and balances",
        kind: "accounts",
        usage: "list_accounts for accounts and balances",
    },
    DataScope {
        scope: "mcp:transactions",
        tool: "list_transactions",
        label: "Transactions",
        detail: "transactions, with the names of their accounts, categories and budgets",
        kind: "transactions",
        usage: "list_transactions for transactions in a date range",
    },
    DataScope {
        scope: "mcp:budgets",
        tool: "list_budgets",
        label: "Budgets",
        detail: "budgets, with their sections, categories and planned amounts",
        kind: "budgets",
        usage: "list_budgets for budgets with their sections and categories",
    },
    DataScope {
        scope: "mcp:holdings",
        tool: "list_holdings",
        label: "Investments",
        detail: "investment holdings, with the names of their accounts",
        kind: "investment holdings",
        usage: "list_holdings for investments",
    },
];

/// The scope keys issued before there was a choice held: every kind of data.
/// A client may still ask for it, and is offered every kind.
pub const ALL_DATA: &str = "mcp:read";

/// The scopes the discovery documents and the bearer challenge name.
pub fn supported() -> Vec<&'static str> {
    DATA_SCOPES.iter().map(|data| data.scope).collect()
}

/// The space-separated form of [`supported`].
pub fn supported_text() -> String {
    supported().join(" ")
}

/// Every scope a connector's key can hold.
pub fn accepted() -> Vec<&'static str> {
    let mut accepted = supported();
    accepted.push(ALL_DATA);
    accepted
}

fn by_scope(scope: &str) -> Option<&'static DataScope> {
    DATA_SCOPES.iter().find(|data| data.scope == scope)
}

/// The kinds of data an authorization request's `scope` asks for, in the
/// consent page's order: every kind when it names none, or names
/// [`ALL_DATA`]. `Err` names a scope this server does not know.
pub fn requested(scope: Option<&str>) -> Result<Vec<&'static DataScope>, String> {
    let names: Vec<&str> = scope.unwrap_or("").split(' ').filter(|name| !name.is_empty()).collect();
    if let Some(unknown) = names.iter().find(|name| **name != ALL_DATA && by_scope(name).is_none()) {
        return Err(unknown.to_string());
    }
    let all = names.is_empty() || names.contains(&ALL_DATA);
    Ok(DATA_SCOPES.iter().filter(|data| all || names.contains(&data.scope)).collect())
}

/// The kinds of data a key's scopes open, in the consent page's order.
pub fn granted(scopes: &[String]) -> Vec<&'static DataScope> {
    let all = scopes.iter().any(|scope| scope == ALL_DATA);
    DATA_SCOPES.iter().filter(|data| all || scopes.iter().any(|scope| scope == data.scope)).collect()
}

/// The kind of data `tool` reads, when it is a tool of the connector's.
pub fn of_tool(tool: &str) -> Option<&'static DataScope> {
    DATA_SCOPES.iter().find(|data| data.tool == tool)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scopes(data: &[&DataScope]) -> Vec<&'static str> {
        data.iter().map(|data| data.scope).collect()
    }

    #[test]
    fn a_request_naming_no_kind_of_data_or_all_of_it_asks_for_every_kind() {
        let every = ["mcp:accounts", "mcp:transactions", "mcp:budgets", "mcp:holdings"];
        for scope in [None, Some(""), Some(" "), Some("mcp:read"), Some("mcp:accounts mcp:read")] {
            assert_eq!(scopes(&requested(scope).unwrap()), every, "{scope:?}");
        }
    }

    #[test]
    fn a_request_asks_for_the_kinds_it_names_in_the_pages_order() {
        assert_eq!(scopes(&requested(Some("mcp:holdings mcp:accounts")).unwrap()), ["mcp:accounts", "mcp:holdings"]);
        assert_eq!(scopes(&requested(Some("mcp:budgets  mcp:budgets")).unwrap()), ["mcp:budgets"]);
    }

    #[test]
    fn a_request_naming_an_unknown_scope_is_refused() {
        assert_eq!(requested(Some("mcp:accounts admin")), Err("admin".to_string()));
        assert_eq!(requested(Some("MCP:ACCOUNTS")), Err("MCP:ACCOUNTS".to_string()));
    }

    #[test]
    fn a_key_opens_the_kinds_it_holds_and_an_older_key_every_kind() {
        let held = |list: &[&str]| list.iter().map(|scope| scope.to_string()).collect::<Vec<_>>();
        assert_eq!(scopes(&granted(&held(&["mcp:transactions", "transactions:suggest"]))), ["mcp:transactions"]);
        assert_eq!(scopes(&granted(&held(&["mcp:read"]))).len(), 4);
        assert!(granted(&held(&["transactions:suggest"])).is_empty());
    }

    #[test]
    fn each_tool_has_its_own_scope() {
        for data in &DATA_SCOPES {
            assert_eq!(of_tool(data.tool), Some(data));
        }
        assert_eq!(of_tool("delete_account"), None);
        assert_eq!(supported_text(), "mcp:accounts mcp:transactions mcp:budgets mcp:holdings");
        assert_eq!(accepted().last(), Some(&"mcp:read"));
    }
}
