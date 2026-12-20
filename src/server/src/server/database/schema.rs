//! The declared schema as the database's tables, and bringing a database up
//! to it. At every start (and by `budget-server migrate`), under the named
//! lock [`MIGRATE_LOCK`]: tables that are missing are created whole, columns
//! that are missing are added (a `NOT NULL` one without a default gets one
//! inferred from its type, so existing rows have a value), and indexes that
//! are missing are created, after checking that no existing rows share a key
//! a unique one forbids. Nothing is ever dropped or changed: a column of
//! another type stops the start, and a column the schema does not declare is
//! only warned about.
//!
//! Where the database has no equivalent of the Postgres schema:
//!
//! - `VARCHAR(n)` is text with a check `<table>_<column>_length` that it has
//!   at most `n` characters (a broken one reports SQLSTATE `22001`, as
//!   Postgres did);
//! - the `sharing_user_ids(viewer)` SQL function is the Rust expression
//!   `database::sharing_user_ids`;
//! - the `pg_trgm` extension is gone (nothing in the generic layer used it);
//! - the primary key's index is named `primary`, not `<table>_pkey`
//!   (`client::DbError` reports it as `<table>_pkey`);
//! - a foreign key or check is made with its table: one declared later for
//!   a table that exists already is reported as a warning, not added.

use std::time::{Duration, Instant};

use hoie::{col, count, ColumnDef, Db, Decimal, IndexDef, Query, TableDef, Type, Value};
use hoie_database_client as hoie;

use crate::js::to_js_string;
use crate::server::logger;
use crate::server::database::client::{pool, to_json};
use crate::server::database::models::{
    tables, Column, ColumnDefault, ColumnType, Constraint, IndexDefinition, IndexKey, Table,
};

/// The named lock schema changes are made under, so two processes starting
/// at once do not both make them.
pub const MIGRATE_LOCK: &str = "budget.migrate";

/// How often the lock is asked for while another process holds it, how
/// often that is said, and how long it is waited for in all.
const LOCK_POLL: Duration = Duration::from_secs(1);
const LOCK_SAY_EVERY: Duration = Duration::from_secs(10);
const LOCK_WAIT: Duration = Duration::from_secs(300);

/// The name of a column's own unique index, as Postgres named it.
pub fn unique_column_index(table: &str, column: &str) -> String {
    format!("{table}_{column}_key")
}

/// The name of the check that stands for a `VARCHAR(n)` limit.
pub fn length_check(table: &str, column: &str) -> String {
    format!("{table}_{column}_length")
}

fn default_value(default: ColumnDefault, ty: ColumnType) -> Value {
    match default {
        ColumnDefault::Bool(b) => Value::Bool(b),
        ColumnDefault::Text(text) => Value::Text(text.to_string()),
        ColumnDefault::Number(n) => match ty {
            ColumnType::Decimal(_, scale) => Value::Decimal(Decimal::from(n).rescaled(scale)),
            ColumnType::Float => Value::Float(n as f64),
            _ => Value::Int(n),
        },
        ColumnDefault::Json(text) => Value::Json(crate::server::database::client::to_db_json(
            &serde_json::from_str(text).unwrap_or(serde_json::Value::Null),
        )),
        ColumnDefault::EmptyList => Value::List(Vec::new()),
        ColumnDefault::Now | ColumnDefault::RandomUuid => unreachable!("an expression default"),
    }
}

fn column_def(column: &Column) -> ColumnDef {
    let mut def = ColumnDef::new(column.name, column.value_type());
    if column.nullable {
        def = def.nullable();
    }
    match column.default {
        None => def,
        Some(ColumnDefault::Now) => def.default_now(),
        Some(ColumnDefault::RandomUuid) => def.default_random_uuid(),
        Some(other) => def.default(default_value(other, column.ty)),
    }
}

fn index_def(table: &str, index: &IndexDefinition) -> IndexDef {
    let mut def = IndexDef::new(&index.name(table));
    def = match index.key {
        IndexKey::Column(column) => def.on([column]),
        IndexKey::Columns(columns) => def.on(columns.iter().copied()),
        IndexKey::Expression { expression, .. } => def.on_expr(expression()),
    };
    if index.unique {
        def = def.unique();
    }
    if let Some(predicate) = index.predicate {
        def = def.filter(predicate());
    }
    def
}

/// One declared unique key, for the duplicate check before its index is made.
struct UniqueKey {
    label: String,
    keys: Vec<hoie::Expr>,
    predicate: Option<hoie::Expr>,
}

/// Every index of a table, the unique ones with their keys.
fn indexes_of(table: &Table) -> Vec<(IndexDef, Option<UniqueKey>)> {
    let mut indexes = Vec::new();
    for column in table.schema.iter().filter(|column| column.unique) {
        let def = IndexDef::new(&unique_column_index(table.name, column.name))
            .on([column.name])
            .unique();
        indexes.push((
            def,
            Some(UniqueKey {
                label: column.name.to_string(),
                keys: vec![col(column.name)],
                predicate: None,
            }),
        ));
    }
    for constraint in table.constraints {
        if let Constraint::Unique { name, columns } = constraint {
            let def = IndexDef::new(name).on(columns.iter().copied()).unique();
            let label = if columns.len() > 1 {
                format!("({})", columns.join(", "))
            } else {
                columns[0].to_string()
            };
            indexes.push((
                def,
                Some(UniqueKey {
                    label,
                    keys: columns.iter().map(|c| col(c)).collect(),
                    predicate: None,
                }),
            ));
        }
    }
    for index in table.indexes {
        let unique = index.unique.then(|| {
            let labels = index.labels();
            let label = if labels.len() > 1 {
                format!("({})", labels.join(", "))
            } else {
                labels[0].to_string()
            };
            UniqueKey {
                label,
                keys: index.key_exprs(),
                predicate: index.predicate.map(|p| p()),
            }
        });
        indexes.push((index_def(table.name, index), unique));
    }
    indexes
}

/// The database table a declared table is.
pub fn table_def(table: &Table) -> TableDef {
    let mut def = TableDef::new(table.name);
    for column in table.schema {
        def = def.column(column_def(column));
    }
    def = def.primary_key(table.primary_key_columns());
    for (index, _) in indexes_of(table) {
        def = def.index(index);
    }
    for column in table.schema {
        if let Some(reference) = column.references {
            def = def.foreign_key_to(
                [column.name],
                reference.table,
                [reference.column],
                reference.on_delete,
            );
        }
        if let ColumnType::Varchar(length) = column.ty {
            let within = col(column.name).length().le(i64::from(length));
            let check = if column.nullable {
                col(column.name).is_null().or(within)
            } else {
                within
            };
            def = def.check(&length_check(table.name, column.name), check);
        }
    }
    def
}

/// Every declared table, in the order they are created.
pub fn definitions() -> Vec<TableDef> {
    tables().into_iter().map(table_def).collect()
}

/// A `NOT NULL` column added to a table that has rows needs a value for
/// them: one inferred from its type unless it declares a default.
fn with_inferred_default(column: ColumnDef, ty: ColumnType) -> ColumnDef {
    if column.nullable || column.default.is_some() {
        return column;
    }
    match ty {
        ColumnType::Boolean => column.default(false),
        ColumnType::BigInt => column.default(0i64),
        ColumnType::Float => column.default(0.0),
        ColumnType::Decimal(_, scale) => {
            column.default(Value::Decimal(Decimal::from(0).rescaled(scale)))
        }
        ColumnType::Uuid => column.default_random_uuid(),
        ColumnType::Json => column.default(Value::Json(
            crate::server::database::client::to_db_json(&serde_json::json!({})),
        )),
        ColumnType::Timestamp => column.default_now(),
        ColumnType::Date => column.default(Value::Date(
            (hoie::Timestamp::now().micros().div_euclid(86_400_000_000)) as i32,
        )),
        ColumnType::TextArray => column.default(Value::List(Vec::new())),
        ColumnType::Text | ColumnType::Varchar(_) => column.default(""),
    }
}

/// The type rule: kinds are compared, a decimal's precision is not.
fn same_kind(a: &Type, b: &Type) -> bool {
    match (a, b) {
        (Type::Decimal(_), Type::Decimal(_)) => true,
        (Type::List(a), Type::List(b)) => same_kind(a, b),
        _ => a == b,
    }
}

/// What bringing the schema up to date did.
#[derive(Debug, Default)]
pub struct Migration {
    /// One line per table, column or index added, in the order they were.
    pub added: Vec<String>,
    /// What the database has that the schema does not declare, and what
    /// could not be added.
    pub warnings: Vec<String>,
}

/// The schema could not be brought up to date: a column of another type.
#[derive(Debug)]
pub struct SchemaMismatch {
    pub problems: Vec<String>,
}

impl std::fmt::Display for SchemaMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let list: Vec<String> = self
            .problems
            .iter()
            .map(|problem| format!("- {problem}"))
            .collect();
        write!(f, "Schema migration failed:\n{}", list.join("\n"))
    }
}

impl std::error::Error for SchemaMismatch {}

/// Stops the migration when existing rows share a key a unique index is
/// about to forbid, naming every shared key and nothing else of those rows.
async fn refuse_duplicate_keys<D: Db>(db: &D, table: &str, key: &UniqueKey) -> anyhow::Result<()> {
    // Migration-time uniqueness check scans every row of the table before creating the index.
    let mut query = Query::table(table).whole();
    for expr in &key.keys {
        query = query.filter(expr.clone().is_not_null());
    }
    if let Some(predicate) = &key.predicate {
        query = query.filter(predicate.clone());
    }
    query = query.group_by(key.keys.clone()).having(count().gt(1));
    for (position, expr) in key.keys.iter().enumerate() {
        query = query.select(&format!("k{position}"), expr.clone());
    }
    for expr in &key.keys {
        query = query.order_by(expr.clone());
    }
    let rows = db
        .query(query)
        .await
        .map_err(crate::server::database::client::DbError::from)?;
    if rows.is_empty() {
        return Ok(());
    }
    let duplicates: Vec<String> = rows
        .into_vec()
        .into_iter()
        .map(|row| {
            format!(
                "- {}",
                row.into_values()
                    .into_iter()
                    .map(|v| to_js_string(&to_json(v)))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
        .collect();
    anyhow::bail!(
        "These values of {} are shared by more than one {table} row, and must be unique. Change the rows so no two match, then start again:\n{}",
        key.label,
        duplicates.join("\n")
    )
}

/// Brings `db` up to the declared schema. The caller holds [`MIGRATE_LOCK`].
async fn bring_up_to_date<D: Db>(db: &D) -> anyhow::Result<Migration> {
    use crate::server::database::client::DbError;
    let found = db.describe().await.map_err(DbError::from)?;
    let declared = tables();

    // Refuse before changing anything.
    let mut problems = Vec::new();
    for table in &declared {
        let Some(existing) = found.iter().find(|t| t.name == table.name) else {
            continue;
        };
        for column in table.schema {
            if let Some(present) = existing.columns.iter().find(|c| c.name == column.name) {
                if !same_kind(&present.ty, &column.value_type()) {
                    problems.push(format!(
                        "{}.{} is {} in the database but {} in the schema",
                        table.name,
                        column.name,
                        present.ty.name(),
                        column.value_type().name()
                    ));
                }
            }
        }
    }
    if !problems.is_empty() {
        return Err(SchemaMismatch { problems }.into());
    }

    let mut migration = Migration::default();
    for table in &declared {
        let wanted = table_def(table);
        let Some(existing) = found.iter().find(|t| t.name == table.name) else {
            db.create_table(wanted).await.map_err(DbError::from)?;
            migration
                .added
                .push(format!("table {} created", table.name));
            continue;
        };
        for column in table.schema {
            if !existing.columns.iter().any(|c| c.name == column.name) {
                db.add_column(
                    table.name,
                    with_inferred_default(column_def(column), column.ty),
                )
                .await
                .map_err(DbError::from)?;
                migration
                    .added
                    .push(format!("column {}.{} added", table.name, column.name));
            }
        }
        for present in &existing.columns {
            if table.column(&present.name).is_none() {
                migration.warnings.push(format!(
                    "Extra column in database: {}.{} (not in schema)",
                    table.name, present.name
                ));
            }
        }
        for (index, unique) in indexes_of(table) {
            if existing.indexes.iter().any(|i| i.name == index.name) {
                continue;
            }
            if let Some(key) = &unique {
                refuse_duplicate_keys(db, table.name, key).await?;
            }
            let name = index.name.clone();
            db.create_index(table.name, index)
                .await
                .map_err(DbError::from)?;
            migration
                .added
                .push(format!("index {name} created on {}", table.name));
        }
        for foreign_key in &wanted.foreign_keys {
            if !existing
                .foreign_keys
                .iter()
                .any(|f| f.name == foreign_key.name)
            {
                migration.warnings.push(format!(
                    "Foreign key {} is not in the database: one cannot be added to an existing table",
                    foreign_key.name
                ));
            }
        }
        for check in &wanted.checks {
            if !existing.checks.iter().any(|c| c.name == check.name) {
                migration.warnings.push(format!(
                    "Check {} is not in the database: one cannot be added to an existing table",
                    check.name
                ));
            }
        }
    }
    Ok(migration)
}

/// Brings `client`'s database up to the declared schema in one exclusive
/// transaction: all of it is made or none.
async fn migrate_on(client: &hoie::Client) -> anyhow::Result<Migration> {
    use crate::server::database::client::DbError;
    let tx = client.begin().await.map_err(DbError::from)?;
    match bring_up_to_date(&tx).await {
        Ok(migration) => {
            tx.commit().await.map_err(DbError::from)?;
            Ok(migration)
        }
        Err(error) => {
            let _ = tx.rollback().await;
            Err(error)
        }
    }
}

/// Takes [`MIGRATE_LOCK`], waiting while another process holds it.
async fn take_lock() -> anyhow::Result<hoie::LockGuard> {
    let started = Instant::now();
    let mut said: Option<Instant> = None;
    loop {
        if let Some(guard) = pool().try_lock(MIGRATE_LOCK).await? {
            return Ok(guard);
        }
        if started.elapsed() >= LOCK_WAIT {
            anyhow::bail!(
                "another process has held the schema lock ({MIGRATE_LOCK}) for {} seconds",
                LOCK_WAIT.as_secs()
            );
        }
        if said.is_none_or(|at| at.elapsed() >= LOCK_SAY_EVERY) {
            logger::info(
                "Waiting for another process to finish bringing the schema up to date",
                None,
            );
            said = Some(Instant::now());
        }
        tokio::time::sleep(LOCK_POLL).await;
    }
}

/// Brings the pool's database up to the declared schema, under
/// [`MIGRATE_LOCK`], in one exclusive transaction: all of it is made or
/// none. The caller reports what was added.
pub async fn migrate() -> anyhow::Result<Migration> {
    let lock = take_lock().await?;
    let result = migrate_on(pool().raw()?).await;
    if let Err(error) = lock.unlock().await {
        logger::warn(
            "Giving up the schema lock failed",
            None,
            Some(&anyhow::Error::new(
                crate::server::database::client::DbError::from(error),
            )),
        );
    }
    result
}

/// `budget-server migrate`: reads `DATABASE_URL` (checked as at a start),
/// brings the schema up to date under [`MIGRATE_LOCK`], prints what it added
/// (the lines a start logs), warnings on standard error, then
/// `the schema is up to date`. It needs no other setting, and starts
/// nothing else: the cutover runs it before the server, whose background
/// jobs would write rows.
pub async fn migrate_command() -> anyhow::Result<()> {
    use anyhow::Context;
    crate::server::database::client::configure_pool()?;
    pool()
        .ping()
        .await
        .context("Could not reach the database")?;
    let migration = migrate().await?;
    for line in &migration.added {
        println!("{line}");
    }
    for warning in &migration.warnings {
        eprintln!("{warning}");
    }
    println!("the schema is up to date");
    pool().end();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::database::client::test_database;
    use crate::server::database::models::{session, sharing, transaction, user};
    use hoie::OnDelete;

    #[test]
    fn a_table_keeps_the_postgres_names_of_its_keys_and_indexes() {
        let users = table_def(&user::TABLE);
        let names: Vec<&str> = users.indexes.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "users_username_key",
                "users_auth_sub_key",
                "idx_users_lower_email"
            ]
        );
        let lower_email = users.find_index("idx_users_lower_email").unwrap();
        assert!(lower_email.unique);
        assert_eq!(lower_email.keys[0].expr, col("email").lower());
        assert_eq!(lower_email.filter, Some(col("email").is_not_null()));
        assert_eq!(users.primary_key, ["user_id"]);

        let invitations = table_def(&sharing::EMAIL_INVITATIONS_TABLE);
        let pair = invitations
            .find_index("sharing_email_invitations_pair_unique")
            .unwrap();
        assert!(pair.unique);
        assert_eq!(
            invitations.foreign_keys[0].name,
            "sharing_email_invitations_inviter_user_id_fkey"
        );
        assert_eq!(invitations.foreign_keys[0].on_delete, OnDelete::Cascade);
    }

    #[test]
    fn a_varchar_is_text_with_a_length_check() {
        let transactions = table_def(&transaction::TABLE);
        let source = transactions
            .columns
            .iter()
            .find(|c| c.name == "source")
            .unwrap();
        assert_eq!((source.ty.clone(), source.nullable), (Type::Text, false));
        let check = transactions
            .checks
            .iter()
            .find(|c| c.name == "transactions_source_length")
            .unwrap();
        assert_eq!(check.expr, col("source").length().le(20i64));
        let sessions = table_def(&session::TABLE);
        let check = sessions
            .checks
            .iter()
            .find(|c| c.name == "sessions_user_username_length")
            .unwrap();
        assert_eq!(
            check.expr,
            col("user_username")
                .is_null()
                .or(col("user_username").length().le(255i64))
        );
        let max_age = sessions
            .columns
            .iter()
            .find(|c| c.name == "cookie_max_age")
            .unwrap();
        assert_eq!(max_age.ty, Type::Int);
    }

    /// A database of its own, made by an older schema: `users` without
    /// `token`, without its lower-case email index, holding two addresses
    /// that differ only in case.
    async fn older_database() -> Option<(String, hoie::Client)> {
        let url = test_database::new_database_url().await?;
        let db = hoie::Client::connect_url(&url).await.unwrap();
        let mut users = table_def(&user::TABLE);
        users.columns.retain(|c| c.name != "token");
        users.checks.retain(|c| c.name != "users_token_length");
        users.indexes.retain(|i| i.name != "idx_users_lower_email");
        db.create_table(users).await.unwrap();
        for (name, email) in [
            ("a", "Ann@example.com"),
            ("b", "ann@EXAMPLE.com"),
            ("c", "cy@example.com"),
        ] {
            db.insert(
                hoie::Insert::into("users")
                    .set("username", name)
                    .set("email", email),
            )
            .await
            .unwrap();
        }
        Some((url, db))
    }

    #[test]
    fn rows_sharing_a_key_stop_the_migration_until_they_are_changed() {
        test_database::run(async {
            let Some((url, db)) = older_database().await else {
                return;
            };
            let error = migrate_on(&db).await.unwrap_err().to_string();
            assert_eq!(
                error,
                "These values of lower(email) are shared by more than one users row, and must be unique. \
                 Change the rows so no two match, then start again:\n- ann@example.com"
            );
            db.update(
                hoie::Update::rows(Query::table("users").whole().filter(col("username").eq("b")))
                    .set("email", "bob@example.com"),
            )
            .await
            .unwrap();
            // The failed run changed nothing: its transaction was rolled back.
            let migration = migrate_on(&db).await.unwrap();
            assert_eq!(
                migration.added[..3],
                [
                    "column users.token added",
                    "index idx_users_lower_email created on users",
                    "table sessions created"
                ]
            );
            assert_eq!(migration.added.len(), 2 + tables().len() - 1);
            assert_eq!(migration.warnings, ["Check users_token_length is not in the database: one cannot be added to an existing table"]);
            assert!(migrate_on(&db).await.unwrap().added.is_empty());
            test_database::drop_database(&url).await;
        })
    }

    #[test]
    fn a_column_of_another_type_stops_the_migration_before_any_change() {
        test_database::run(async {
            let Some(url) = test_database::new_database_url().await else {
                return;
            };
            let db = hoie::Client::connect_url(&url).await.unwrap();
            let mut users = table_def(&user::TABLE);
            users
                .columns
                .iter_mut()
                .find(|c| c.name == "expiry")
                .unwrap()
                .ty = Type::Text;
            users
                .columns
                .push(ColumnDef::new("legacy", Type::Int).nullable());
            db.create_table(users).await.unwrap();
            let error = migrate_on(&db).await.unwrap_err().to_string();
            assert_eq!(error, "Schema migration failed:\n- users.expiry is text in the database but timestamp in the schema");
            assert_eq!(db.describe().await.unwrap().len(), 1, "nothing was created");
            let fixed = table_def(&user::TABLE);
            db.drop_table("users").await.unwrap();
            let mut with_legacy = fixed.clone();
            with_legacy
                .columns
                .push(ColumnDef::new("legacy", Type::Int).nullable());
            db.create_table(with_legacy).await.unwrap();
            let migration = migrate_on(&db).await.unwrap();
            assert_eq!(
                migration.warnings,
                ["Extra column in database: users.legacy (not in schema)"]
            );
            test_database::drop_database(&url).await;
        })
    }

    #[test]
    fn decimals_of_any_precision_are_the_same_kind() {
        assert!(same_kind(&Type::decimal(15, 2), &Type::decimal(15, 6)));
        assert!(!same_kind(&Type::Text, &Type::Uuid));
        assert!(same_kind(&Type::list(Type::Text), &Type::list(Type::Text)));
    }

    #[test]
    fn the_schema_is_created_whole_and_a_second_run_adds_nothing() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let found = pool().raw().unwrap().describe().await.unwrap();
            for table in tables() {
                let present = found
                    .iter()
                    .find(|t| t.name == table.name)
                    .unwrap_or_else(|| panic!("{} missing", table.name));
                let columns: Vec<&str> = present.columns.iter().map(|c| c.name.as_str()).collect();
                assert_eq!(columns, table.columns(), "{}", table.name);
            }
            let again = migrate().await.unwrap();
            assert!(again.added.is_empty(), "{:?}", again.added);
            assert!(again.warnings.is_empty(), "{:?}", again.warnings);
        })
    }
}
