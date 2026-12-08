//! Stores every (transaction, category) pair the user has explicitly
//! rejected. Read by the auto-suggest engine's merchant signal to downweight
//! categories the user keeps saying no to.
//!
//! Composite PRIMARY KEY on `(transaction_id, category_id)`: at most one row
//! per pair. Other tables only carry the current state; this table exists
//! *because* the denormalized columns can't carry rejection history
//! (`transactions.label_category_id` is a single current label, not a
//! sequence). Confirmations and the engine's ephemeral scores live elsewhere
//! (`transactions.label_category_id` + `label_category_confidence`).

use hoie_database_client::OnDelete;

use super::base::{Check, Column, Constraint, IndexDefinition, Row, Table};
use super::js_object::Literal;
use crate::js::Json;

pub static TABLE: Table = Table {
    name: "rejected_categories",
    // Composite primary key; `Table` requires a single-column `primary_key`
    // for its built-in CRUD helpers, none of which the rejected-categories
    // repository uses (all writes go through raw SQL). The guard in those
    // helpers is an error for anyone who reaches for them on this table.
    primary_key: "transaction_id",
    schema: &[
        // transactions.transaction_id is VARCHAR(255). The FK keeps rejection
        // rows bound to a real transaction and cascades on transaction delete.
        Column::varchar("transaction_id", 255)
            .not_null()
            .references("transactions", "transaction_id", OnDelete::Cascade),
        Column::uuid("user_id")
            .not_null()
            .references("users", "user_id", OnDelete::Cascade),
        // category_id is part of the composite PK, so it must be NOT NULL.
        Column::uuid("category_id").not_null().references(
            "categories",
            "category_id",
            OnDelete::Cascade,
        ),
        Column::timestamp("rejected_at").default_now(),
    ],
    constraints: &[Constraint::PrimaryKey(&["transaction_id", "category_id"])],
    indexes: &[IndexDefinition::column("user_id")],
    model: "RejectedCategoryModel",
    checks: &[
        ("transaction_id", Check::String),
        ("user_id", Check::String),
        ("category_id", Check::String),
        ("rejected_at", Check::NullableString),
    ],
    supports_soft_delete: false,
};

/// `rejectedCategoryColumns`.
pub fn columns() -> Vec<&'static str> {
    TABLE.columns()
}

/// `toJSON()`: the row as a JSON object.
pub fn to_json(row: &Row) -> Json {
    Literal::new()
        .opt("transaction_id", row.get("transaction_id"))
        .opt("category_id", row.get("category_id"))
        .opt("rejected_at", row.get("rejected_at"))
        .into()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::base::{ColumnDefault, ColumnType, UpdateArgs};
    use super::super::js_object::testing::{assert_json, obj};
    use super::*;
    use crate::js::Obj;
    use crate::server::postgres::client::test_database;
    use crate::server::postgres::database::SearchFilters;

    fn row() -> Json {
        json!({
            "transaction_id": "tx-1",
            "user_id": "0b6d4a2e-6f0c-4a52-9c1f-5d1f6f1f3a10",
            "category_id": "c2a4b1de-7c64-4b6e-9e0a-6a1d2c3b4e5f",
            "rejected_at": "2026-06-01T00:00:00.000Z",
        })
    }

    #[test]
    fn to_json_leaves_out_the_owner() {
        let row = TABLE.validate(obj(row())).unwrap();
        assert_json(
            &to_json(&row),
            json!({ "transaction_id": "tx-1", "category_id": "c2a4b1de-7c64-4b6e-9e0a-6a1d2c3b4e5f", "rejected_at": "2026-06-01T00:00:00.000Z" }),
        );
    }

    #[test]
    fn to_json_keeps_a_null_rejected_at_and_a_row_needs_the_key() {
        let mut row = obj(row());
        row.insert("rejected_at".into(), Json::Null);
        let validated = TABLE.validate(row.clone()).unwrap();
        assert_eq!(to_json(&validated).get("rejected_at"), Some(&Json::Null));

        row.shift_remove("rejected_at");
        let error = TABLE.validate(row).unwrap_err().to_string();
        assert_eq!(
            error,
            "RejectedCategoryModel validation failed:\nrejected_at: undefined (undefined)"
        );
    }

    // The built-in single-PK helpers must fail for this table: composite
    // PRIMARY KEY (transaction_id, category_id) means `primary_key`
    // (= "transaction_id" alone) is not the row key. The guard catches misuse
    // before a statement goes out.

    fn data() -> Obj {
        obj(json!({ "transaction_id": "tx-1", "user_id": "u-1", "category_id": "cat-A" }))
    }

    fn assert_guarded<T>(result: anyhow::Result<T>, method: &str) {
        let Err(error) = result else {
            panic!("Table.{method}() went through")
        };
        assert_eq!(
            error.to_string(),
            format!(
                "Table.{method}() is not supported on 'rejected_categories' — composite PRIMARY KEY tables must write through the executor in their repository layer."
            )
        );
    }

    #[tokio::test]
    async fn insert_fails_must_use_raw_queries_in_the_repository() {
        assert_guarded(TABLE.insert(&data(), None, false).await, "insert");
    }

    #[tokio::test]
    async fn upsert_fails_the_obvious_wrong_helper_choice() {
        assert_guarded(TABLE.upsert(&data(), None, None, None).await, "upsert");
    }

    #[tokio::test]
    async fn hard_delete_fails_it_would_drop_every_row_of_a_transaction_not_one_pair() {
        assert_guarded(TABLE.hard_delete(&json!("tx-1")).await, "hardDelete");
    }

    #[tokio::test]
    async fn update_fails() {
        let update = obj(json!({ "rejected_at": "now" }));
        assert_guarded(
            TABLE
                .update(&json!("tx-1"), &update, UpdateArgs::default())
                .await,
            "update",
        );
    }

    #[tokio::test]
    async fn query_by_ids_fails() {
        assert_guarded(
            TABLE.query_by_ids(&[json!("tx-1")], &[]).await,
            "queryByIds",
        );
    }

    #[tokio::test]
    async fn hard_delete_by_column_fails() {
        assert_guarded(
            TABLE
                .hard_delete_by_column("transaction_id", &json!("tx-1"))
                .await,
            "hardDeleteByColumn",
        );
    }

    #[tokio::test]
    async fn delete_by_condition_fails_also_unsafe_on_a_composite_key() {
        assert_guarded(
            TABLE
                .delete_by_condition("rejected_at", "<", &json!("2025-01-01"))
                .await,
            "deleteByCondition",
        );
    }

    #[test]
    fn query_the_filter_based_read_is_unaffected_it_does_not_use_the_primary_key() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            // No soft-delete condition either: the table has no `is_deleted`.
            let nobody = uuid::Uuid::new_v4().to_string();
            let rows = TABLE
                .query(
                    crate::filters! { "user_id" => nobody },
                    SearchFilters::default(),
                    None,
                )
                .await
                .unwrap();
            assert!(rows.is_empty());
        })
    }

    // "rejectedCategoriesTable — schema invariants"

    #[test]
    fn constraint_list_includes_the_composite_pk() {
        assert!(matches!(
            TABLE.constraints,
            [Constraint::PrimaryKey(["transaction_id", "category_id"])]
        ));
        assert_eq!(
            TABLE.primary_key_columns(),
            ["transaction_id", "category_id"]
        );
    }

    #[test]
    fn schema_is_minimal_only_the_four_columns_we_need() {
        let mut columns = columns();
        columns.sort();
        assert_eq!(
            columns,
            ["category_id", "rejected_at", "transaction_id", "user_id"]
        );
    }

    #[test]
    fn rejected_at_defaults_to_current_timestamp() {
        // So adding a rejection only needs to set the three NOT NULL columns.
        let column = TABLE.column("rejected_at").unwrap();
        assert_eq!(
            (column.ty, column.nullable, column.default),
            (ColumnType::Timestamp, true, Some(ColumnDefault::Now))
        );
    }
}
