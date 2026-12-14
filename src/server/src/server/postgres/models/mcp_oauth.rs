//! The MCP connector's sign-in state: the clients that registered, and the
//! authorization codes not yet redeemed. Each row is found by a random id, as
//! a session is; a secret or a code is stored only as its SHA-256.

use hoie_database_client::OnDelete;

use super::base::{Check, Column, IndexDefinition, Table};

/// A client registered through dynamic client registration (RFC 7591).
pub static CLIENTS_TABLE: Table = Table {
    name: "mcp_clients",
    primary_key: "client_id",
    schema: &[
        Column::varchar("client_id", 64).primary_key(),
        Column::text("client_name").not_null(),
        Column::text_array("redirect_uris").not_null().default_empty_list(),
        // `none` for a public client, or how a confidential one presents its secret.
        Column::varchar("auth_method", 32).not_null(),
        // A confidential client's secret, as its SHA-256 in hex.
        Column::varchar("secret_hash", 64),
        Column::timestamp("created_at").not_null().default_now(),
        // When a redemption of a code issued to it last got past every check;
        // never, while it is null.
        Column::timestamp("last_used_at"),
        // Framework-required: the insert and update builders always touch this column.
        Column::timestamp("updated").default_now(),
    ],
    constraints: &[],
    indexes: &[IndexDefinition::column("created_at"), IndexDefinition::column("last_used_at")],
    model: "McpClientModel",
    checks: &[
        ("client_id", Check::String),
        ("client_name", Check::String),
        ("redirect_uris", Check::StringArray),
        ("auth_method", Check::String),
        ("secret_hash", Check::NullableString),
        ("created_at", Check::String),
        ("last_used_at", Check::NullableString),
        ("updated", Check::NullableString),
    ],
    supports_soft_delete: false,
};

/// An authorization code a user granted on the consent page. Redeeming it
/// deletes the row, so it is good once.
pub static CODES_TABLE: Table = Table {
    name: "mcp_codes",
    primary_key: "code_hash",
    schema: &[
        // The code, as its SHA-256 in hex.
        Column::varchar("code_hash", 64).primary_key(),
        Column::varchar("client_id", 64)
            .not_null()
            .references("mcp_clients", "client_id", OnDelete::Cascade),
        Column::uuid("user_id")
            .not_null()
            .references("users", "user_id", OnDelete::Cascade),
        Column::text("redirect_uri").not_null(),
        // The authorization request named `redirect_uri`, so redeeming the
        // code must name it too (RFC 6749 §4.1.3).
        Column::boolean("redirect_given").not_null(),
        // The PKCE S256 challenge.
        Column::varchar("code_challenge", 128).not_null(),
        // The scopes the user allowed: the API key the code is redeemed for holds them.
        Column::text_array("scopes").not_null().default_empty_list(),
        Column::timestamp("expires_at").not_null(),
        // Framework-required: the insert and update builders always touch this column.
        Column::timestamp("updated").default_now(),
    ],
    constraints: &[],
    indexes: &[IndexDefinition::column("expires_at")],
    model: "McpCodeModel",
    checks: &[
        ("code_hash", Check::String),
        ("client_id", Check::String),
        ("user_id", Check::String),
        ("redirect_uri", Check::String),
        ("redirect_given", Check::Boolean),
        ("code_challenge", Check::String),
        ("scopes", Check::StringArray),
        ("expires_at", Check::String),
        ("updated", Check::NullableString),
    ],
    supports_soft_delete: false,
};
