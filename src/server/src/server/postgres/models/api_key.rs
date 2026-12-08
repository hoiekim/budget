use serde_json::json;

use hoie_database_client::OnDelete;

use super::base::{value_of, Check, Column, IndexDefinition, Row, Table};
use crate::js::Json;

pub static TABLE: Table = Table {
    name: "api_keys",
    primary_key: "key_id",
    schema: &[
        Column::uuid("key_id").primary_key().default_random_uuid(),
        Column::uuid("user_id")
            .not_null()
            .references("users", "user_id", OnDelete::Cascade),
        Column::varchar("name", 255).not_null(),
        Column::varchar("key_hash", 64).not_null().unique(),
        Column::varchar("key_prefix", 16).not_null(),
        Column::text_array("scopes").not_null().default_empty_list(),
        Column::timestamp("created_at").not_null().default_now(),
        Column::timestamp("last_used_at"),
        Column::timestamp("revoked_at"),
        Column::timestamp("expires_at"),
        // Framework-required: the insert and update builders always touch this column.
        Column::timestamp("updated").default_now(),
    ],
    constraints: &[],
    indexes: &[
        IndexDefinition::column("user_id"),
        IndexDefinition::column("key_hash"),
    ],
    model: "ApiKeyModel",
    checks: &[
        ("key_id", Check::String),
        ("user_id", Check::String),
        ("name", Check::String),
        ("key_hash", Check::String),
        ("key_prefix", Check::String),
        ("scopes", Check::StringArray),
        ("created_at", Check::String),
        ("last_used_at", Check::NullableString),
        ("revoked_at", Check::NullableString),
        ("expires_at", Check::NullableString),
        ("updated", Check::NullableString),
    ],
    supports_soft_delete: false,
};

/// `toJSON()`: everything but the hash.
pub fn to_json(row: &Row) -> Json {
    json!({
        "key_id": value_of(row, "key_id"),
        "user_id": value_of(row, "user_id"),
        "name": value_of(row, "name"),
        "key_prefix": value_of(row, "key_prefix"),
        "scopes": value_of(row, "scopes"),
        "created_at": value_of(row, "created_at"),
        "last_used_at": value_of(row, "last_used_at"),
        "revoked_at": value_of(row, "revoked_at"),
        "expires_at": value_of(row, "expires_at"),
    })
}
