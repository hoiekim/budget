use serde_json::json;

use hoie_database_client::{col, Expr};

use super::base::{str_of, Check, Column, IndexDefinition, IndexKey, Row, Table};
use crate::js::Json;

/// A user as the rest of the app may see one: no password.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MaskedUser {
    pub user_id: String,
    pub username: String,
}

impl MaskedUser {
    pub fn to_json(&self) -> Json {
        json!({ "user_id": self.user_id, "username": self.username })
    }
}

#[derive(Clone, Debug)]
pub struct User {
    pub user_id: String,
    pub username: String,
    pub password: String,
}

/// `lower(email)`: what `idx_users_lower_email` indexes.
fn lower_email() -> Expr {
    col("email").lower()
}

/// `email IS NOT NULL`: the users `idx_users_lower_email` covers.
fn has_email() -> Expr {
    col("email").is_not_null()
}

pub static TABLE: Table = Table {
    name: "users",
    primary_key: "user_id",
    schema: &[
        Column::uuid("user_id").primary_key().default_random_uuid(),
        Column::varchar("username", 255).not_null().unique(),
        Column::varchar("password", 255),
        Column::varchar("email", 255),
        Column::timestamp("expiry"),
        Column::varchar("token", 255),
        Column::text("auth_sub").unique(),
        Column::timestamp("updated").default_now(),
        Column::boolean("is_deleted").default_bool(false),
    ],
    constraints: &[],
    indexes: &[IndexDefinition {
        key: IndexKey::Expression {
            expression: lower_email,
            label: "lower(email)",
            name: "idx_users_lower_email",
        },
        unique: true,
        predicate: Some(has_email),
    }],
    model: "UserModel",
    checks: &[
        ("user_id", Check::String),
        ("username", Check::String),
        ("password", Check::NullableString),
        ("email", Check::NullableString),
        ("expiry", Check::NullableString),
        ("token", Check::NullableString),
        ("auth_sub", Check::NullableString),
        ("updated", Check::NullableString),
        ("is_deleted", Check::NullableBoolean),
    ],
    supports_soft_delete: true,
};

/// `toMaskedUser()` / `toJSON()`.
pub fn to_masked_user(row: &Row) -> MaskedUser {
    MaskedUser {
        user_id: str_of(row, "user_id").to_string(),
        username: str_of(row, "username").to_string(),
    }
}

/// `toUser()`: an error for a user with no password set.
pub fn to_user(row: &Row) -> anyhow::Result<User> {
    match row.get("password").and_then(|p| p.as_str()) {
        Some(password) => Ok(User {
            user_id: str_of(row, "user_id").to_string(),
            username: str_of(row, "username").to_string(),
            password: password.to_string(),
        }),
        None => anyhow::bail!("User has no password set"),
    }
}
