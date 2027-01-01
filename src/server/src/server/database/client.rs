//! The connection pool, transactions, errors, and the one place values cross
//! between JSON and hoie-database.
//!
//! Results come back as JSON objects, columns in the order the statement
//! names them (a table's columns in model declaration order when the
//! statement names [`Table::columns`](crate::server::database::models::Table::columns)):
//!
//! - `NUMERIC`/`DECIMAL`, `BIGINT` and `FLOAT` as JS numbers (`parseFloat` of
//!   the decimal's text);
//! - `DATE` as `YYYY-MM-DD`;
//! - `TIMESTAMPTZ` as an ISO string with milliseconds and `Z` (microseconds
//!   are dropped, as a JS `Date` drops them);
//! - `UUID` as a lowercase hyphenated string;
//! - json parsed, numbers and key order as `JSON.parse` holds them;
//! - arrays as JSON arrays, booleans as booleans, `NULL` as `null`.
//!
//! Parameters are JSON values written as the type the column declares
//! ([`to_value`]): a string into a uuid, date or timestamp column is parsed,
//! a JS number into a decimal column goes through `js::number_to_string`
//! (the server rounds it to the column's scale, halves away from zero, as
//! Postgres rounds `NUMERIC(p, s)`), a string into a json column is parsed
//! as JSON text and an object or array is the json itself.

use std::fmt;
use std::sync::OnceLock;

use async_trait::async_trait;
use hoie::{Config, Db, Delete, ErrorCode, Insert, Query, Rows, Type, Update, Value};
use hoie_database_client as hoie;

use crate::js::{self, JsDate, Json, Obj};
use crate::server::{calculation_inputs, logger};

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

/// Connections the pool keeps when `DATABASE_URL` does not say (`?pool=N`).
pub const DEFAULT_POOL_SIZE: usize = 20;

/// A transaction or a held lock occupies a connection until it ends, and a
/// transaction's work may still read through the pool: one connection is
/// not enough.
pub const MIN_POOL_SIZE: usize = 2;

/// `DATABASE_URL` is missing or unusable. Refuses the start, as
/// `SsoConfigError` does.
#[derive(Debug)]
pub struct DatabaseConfigError {
    pub problems: Vec<String>,
}

impl fmt::Display for DatabaseConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let list: Vec<String> = self
            .problems
            .iter()
            .map(|problem| format!("- {problem}"))
            .collect();
        write!(f, "The database is misconfigured:\n{}", list.join("\n"))
    }
}

impl std::error::Error for DatabaseConfigError {}

/// Whether the URL's query string sets `name`.
fn has_setting(url: &str, name: &str) -> bool {
    let Some((_, query)) = url.split_once('?') else {
        return false;
    };
    query
        .split('&')
        .any(|pair| pair.split('=').next() == Some(name))
}

/// The client configuration `url` (the value of `DATABASE_URL`) describes:
/// a `database://` URL that names a database, with a pool of at least
/// [`MIN_POOL_SIZE`] (by default [`DEFAULT_POOL_SIZE`]).
pub fn config_from_url(url: Option<&str>) -> Result<Config, DatabaseConfigError> {
    let url = url.map(str::trim).filter(|url| !url.is_empty());
    let Some(url) = url else {
        return Err(DatabaseConfigError {
            problems: vec!["DATABASE_URL is not set: give the database's URL, database://<database>:<password>@<host>:5454".to_string()],
        });
    };
    if !url.starts_with("database://") {
        return Err(DatabaseConfigError {
            problems: vec!["DATABASE_URL must be a database:// URL (database://<database>:<password>@<host>:5454)".to_string()],
        });
    }
    let mut config = match Config::from_url(url) {
        Ok(config) => config,
        Err(error) => {
            return Err(DatabaseConfigError {
                problems: vec![format!("DATABASE_URL is not usable: {}", error.message)],
            })
        }
    };
    let mut problems = Vec::new();
    if config.database.is_empty() {
        problems.push("DATABASE_URL must name a database (database://<database>:<password>@<host>:5454), not the administrator".to_string());
    }
    if !has_setting(url, "pool") {
        config.pool_size = DEFAULT_POOL_SIZE;
    }
    if config.pool_size < MIN_POOL_SIZE {
        problems.push(format!(
            "DATABASE_URL's pool must be at least {MIN_POOL_SIZE}: a transaction holds one connection while its work may read through another"
        ));
    }
    if problems.is_empty() {
        if config.name.is_empty() {
            config.name = "budget".to_string();
        }
        Ok(config)
    } else {
        Err(DatabaseConfigError { problems })
    }
}

/// The configuration `DATABASE_URL` describes.
pub fn database_config() -> Result<Config, DatabaseConfigError> {
    config_from_url(std::env::var("DATABASE_URL").ok().as_deref())
}

static CLIENT: OnceLock<hoie::Client> = OnceLock::new();

/// Sets up the pool from `DATABASE_URL`, without connecting yet. Calling it
/// again once the pool is set up changes nothing.
pub fn configure_pool() -> anyhow::Result<()> {
    if CLIENT.get().is_some() {
        return Ok(());
    }
    let config = database_config()?;
    use_config(config)
}

/// Sets up the pool with `config` (tests point it at a database of their
/// own). An error once the pool is set up.
pub fn use_config(config: Config) -> anyhow::Result<()> {
    CLIENT
        .set(hoie::Client::lazy(config))
        .map_err(|_| anyhow::anyhow!("the database pool is already set up"))
}

fn client() -> anyhow::Result<&'static hoie::Client> {
    CLIENT.get().ok_or_else(|| {
        anyhow::Error::new(DbError {
            code: None,
            kind: Some(ErrorCode::Connection),
            message: "the database pool is not set up (DATABASE_URL)".to_string(),
            constraint: None,
            table: None,
        })
    })
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// A failed statement. `code` is the Postgres SQLSTATE that the database's
/// error code stands for ([`sqlstate_of`]), so code that tested a SQLSTATE
/// keeps working; `kind` is the database's own code.
#[derive(Debug, Clone)]
pub struct DbError {
    pub code: Option<String>,
    pub kind: Option<ErrorCode>,
    pub message: String,
    /// The index, check or foreign key broken, Postgres-named: the primary
    /// key is `<table>_pkey`.
    pub constraint: Option<String>,
    pub table: Option<String>,
}

impl DbError {
    /// An error with this SQLSTATE and no database code, for errors raised
    /// on this side (a value that is not of its column's type).
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        DbError {
            code: Some(code.to_string()),
            kind: None,
            message: message.into(),
            constraint: None,
            table: None,
        }
    }

    /// Whether this is a unique violation (`23505`).
    pub fn is_unique_violation(&self) -> bool {
        self.code.as_deref() == Some("23505")
    }
}

impl fmt::Display for DbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for DbError {}

/// The SQLSTATE a database error code stands for. `None` for a connection
/// that failed, which Postgres reported without one either.
pub fn sqlstate_of(code: ErrorCode) -> Option<&'static str> {
    Some(match code {
        ErrorCode::UniqueViolation => "23505",
        ErrorCode::ForeignKeyViolation => "23503",
        ErrorCode::NotNullViolation => "23502",
        ErrorCode::CheckViolation => "23514",
        ErrorCode::TypeMismatch => "22P02",
        ErrorCode::OutOfRange => "22003",
        ErrorCode::Arithmetic => "22012",
        ErrorCode::KeyTooLong => "54000",
        ErrorCode::NotFound => "42P01",
        ErrorCode::AlreadyExists => "42P07",
        ErrorCode::InvalidRequest => "42601",
        ErrorCode::LockTimeout => "55P03",
        ErrorCode::Timeout => "57014",
        ErrorCode::TransactionAborted => "25P02",
        ErrorCode::AccessDenied => "28000",
        ErrorCode::ProtocolMismatch => "08P01",
        ErrorCode::Connection => return None,
        ErrorCode::Io => "58030",
        ErrorCode::Corrupt => "XX001",
        ErrorCode::Unavailable => "57P03",
        // The last two are of a sharded database, which this one is not. A
        // client from before them reads both as `Internal`.
        ErrorCode::Internal | ErrorCode::WrongShard | ErrorCode::SeveralShards => "XX000",
        ErrorCode::Conflict => "40001",
        ErrorCode::NotPrepared => "26000",
        ErrorCode::Unmet => "P0002",
    })
}

impl From<hoie::DbError> for DbError {
    fn from(error: hoie::DbError) -> Self {
        let constraint = match (&error.constraint, &error.table) {
            (Some(name), Some(table)) if name == hoie::PRIMARY => Some(format!("{table}_pkey")),
            (constraint, _) => constraint.clone(),
        };
        // A `VARCHAR(n)` limit is a check named `<table>_<column>_length`
        // (see `schema.rs`): Postgres reported it as a value too long.
        let too_long = error.code == ErrorCode::CheckViolation
            && constraint
                .as_deref()
                .is_some_and(|name| name.ends_with("_length"));
        DbError {
            code: if too_long {
                Some("22001".to_string())
            } else {
                sqlstate_of(error.code).map(str::to_string)
            },
            kind: Some(error.code),
            message: error.message,
            constraint,
            table: error.table,
        }
    }
}

fn failed(error: hoie::DbError) -> anyhow::Error {
    let error = DbError::from(error);
    if error.kind == Some(ErrorCode::Connection) {
        logger::error(
            "Database connection lost",
            None,
            Some(&anyhow::anyhow!(error.message.clone())),
        );
    }
    anyhow::Error::new(error)
}

/// The database error anywhere in `error`'s chain.
pub fn db_error(error: &anyhow::Error) -> Option<&DbError> {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<DbError>())
}

/// The SQLSTATE of a database error anywhere in `error`'s chain.
pub fn sqlstate(error: &anyhow::Error) -> Option<String> {
    db_error(error).and_then(|e| e.code.clone())
}

// ---------------------------------------------------------------------------
// Values
// ---------------------------------------------------------------------------

/// Converts a `hoie_database_client::Json` value into `serde_json::Value`.
pub fn from_db_json(value: hoie::Json) -> Json {
    match value {
        hoie::Json::Null => Json::Null,
        hoie::Json::Bool(b) => Json::Bool(b),
        hoie::Json::Number(n) => {
            if let Some(i) = n.as_i64() {
                Json::Number(i.into())
            } else if let Some(u) = n.as_u64() {
                Json::Number(u.into())
            } else {
                n.as_f64()
                    .and_then(serde_json::Number::from_f64)
                    .map_or(Json::Null, Json::Number)
            }
        }
        hoie::Json::String(s) => Json::String(s),
        hoie::Json::Array(items) => Json::Array(items.into_iter().map(from_db_json).collect()),
        hoie::Json::Object(map) => Json::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), from_db_json(v.clone())))
                .collect(),
        ),
    }
}

/// Converts a `serde_json::Value` into `hoie_database_client::Json`.
pub fn to_db_json(value: &Json) -> hoie::Json {
    match value {
        Json::Null => hoie::Json::Null,
        Json::Bool(b) => hoie::Json::Bool(*b),
        Json::Number(n) => {
            if let Some(u) = n.as_u64() {
                hoie::Json::Number(hoie::JsonNumber::from(u))
            } else if let Some(i) = n.as_i64() {
                hoie::Json::Number(hoie::JsonNumber::from(i))
            } else {
                n.as_f64()
                    .and_then(hoie::JsonNumber::from_f64)
                    .map_or(hoie::Json::Null, hoie::Json::Number)
            }
        }
        Json::String(s) => hoie::Json::String(s.clone()),
        Json::Array(items) => hoie::Json::Array(items.iter().map(to_db_json).collect()),
        Json::Object(map) => {
            let mut out = hoie::JsonMap::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k.clone(), to_db_json(v));
            }
            hoie::Json::Object(out)
        }
    }
}

/// A value read from the database as the JSON the rest of the server works on.
pub fn to_json(value: Value) -> Json {
    match value {
        Value::Null => Json::Null,
        Value::Bool(b) => Json::Bool(b),
        Value::Int(n) => js::num(n as f64),
        Value::Float(f) => js::num(f),
        Value::Decimal(d) => js::num(js::parse_float(&d.to_string())),
        Value::Text(s) => Json::String(s),
        Value::Bytes(bytes) => Json::String(String::from_utf8_lossy(&bytes).into_owned()),
        Value::Uuid(bytes) => Json::String(hoie::Uuid(bytes).to_string()),
        // A JS Date holds whole milliseconds: the microseconds are dropped.
        Value::Timestamp(micros) => JsDate::from_ms((micros as f64 / 1000.0).trunc()).to_json(),
        Value::Date(days) => Json::String(hoie::Date(days).to_string()),
        Value::Json(json) => {
            let mut json = from_db_json(json);
            js::normalize_parsed(&mut json);
            json
        }
        Value::List(items) => Json::Array(items.into_iter().map(to_json).collect()),
    }
}

/// A row as a JSON object, columns in the statement's order.
pub fn row_to_obj(row: hoie::Row) -> Obj {
    let columns = row.columns().to_vec();
    columns
        .into_iter()
        .zip(row.into_values())
        .map(|(name, value)| (name.to_string(), to_json(value)))
        .collect()
}

pub fn rows_to_objs(rows: Rows) -> Vec<Obj> {
    rows.into_vec().into_iter().map(row_to_obj).collect()
}

fn mismatch(type_name: &str, json: &Json) -> anyhow::Error {
    anyhow::Error::new(DbError {
        code: Some("22P02".to_string()),
        kind: Some(ErrorCode::TypeMismatch),
        message: format!(
            "invalid input syntax for type {type_name}: {}",
            js::json_stringify(json)
        ),
        constraint: None,
        table: None,
    })
}

/// A date's text as Postgres reads it into a `DATE`: `YYYY-MM-DD`, or a
/// timestamp's text, whose date part it keeps.
fn parse_date(text: &str) -> Option<hoie::Date> {
    let text = text.trim();
    if let Some(date) = hoie::Date::parse(text) {
        return Some(date);
    }
    let (date, rest) = (text.get(..10)?, text.get(10..)?);
    if (rest.starts_with('T') || rest.starts_with(' ')) && hoie::Timestamp::parse(text).is_some() {
        return hoie::Date::parse(date);
    }
    None
}

fn number_of(json: &Json) -> Option<f64> {
    json.as_f64()
}

/// [`to_value`] for a value a request carried, compared as Postgres compared
/// it: a number or a boolean keeps its own kind, so the database refuses it
/// against a column of another type instead of converting it.
pub fn to_value_as_given(json: &Json, ty: Option<&Type>) -> anyhow::Result<Value> {
    match json {
        Json::Number(_) | Json::Bool(_) => Ok(untyped(json)),
        _ => to_value(json, ty),
    }
}

/// A JSON value as the value of a column of type `ty`; `None` (no column
/// known, as for a computed expression) keeps the value's own kind.
pub fn to_value(json: &Json, ty: Option<&Type>) -> anyhow::Result<Value> {
    if json.is_null() {
        return Ok(Value::Null);
    }
    let Some(ty) = ty else {
        return Ok(untyped(json));
    };
    Ok(match ty {
        Type::Text => match json {
            Json::String(s) => Value::Text(s.clone()),
            Json::Number(n) => Value::Text(js::number_to_string(n.as_f64().unwrap_or(f64::NAN))),
            Json::Bool(b) => Value::Text(b.to_string()),
            Json::Array(_) => Value::Text(js::to_js_string(json)),
            _ => Value::Text(js::json_stringify(json)),
        },
        Type::Uuid => match json {
            Json::String(s) => Value::Uuid(
                hoie::Uuid::parse(s.trim())
                    .ok_or_else(|| mismatch("uuid", json))?
                    .0,
            ),
            _ => return Err(mismatch("uuid", json)),
        },
        Type::Date => match json {
            Json::String(s) => Value::Date(parse_date(s).ok_or_else(|| mismatch("date", json))?.0),
            _ => return Err(mismatch("date", json)),
        },
        Type::Timestamp => match json {
            Json::String(s) => Value::Timestamp(
                hoie::Timestamp::parse(s.trim())
                    .ok_or_else(|| mismatch("timestamp with time zone", json))?
                    .0,
            ),
            _ => return Err(mismatch("timestamp with time zone", json)),
        },
        Type::Decimal(_) => {
            let text = match json {
                Json::Number(n) => js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
                Json::String(s) => s.trim().to_string(),
                _ => return Err(mismatch("numeric", json)),
            };
            Value::Decimal(
                text.parse::<hoie::Decimal>()
                    .map_err(|_| mismatch("numeric", json))?,
            )
        }
        Type::Int => match json {
            // A fractional JS number is rounded, as Postgres rounds a float into a BIGINT.
            Json::Number(n) => match n.as_i64() {
                Some(i) => Value::Int(i),
                None => {
                    let f = number_of(json).unwrap_or(f64::NAN);
                    if !f.is_finite() || f.abs() >= 9.2e18 {
                        return Err(mismatch("bigint", json));
                    }
                    Value::Int(f.round_ties_even() as i64)
                }
            },
            Json::String(s) => Value::Int(
                s.trim()
                    .parse::<i64>()
                    .map_err(|_| mismatch("bigint", json))?,
            ),
            _ => return Err(mismatch("bigint", json)),
        },
        Type::Float => match json {
            Json::Number(n) => Value::Float(n.as_f64().unwrap_or(f64::NAN)),
            Json::String(s) => Value::Float(
                s.trim()
                    .parse::<f64>()
                    .map_err(|_| mismatch("double precision", json))?,
            ),
            _ => return Err(mismatch("double precision", json)),
        },
        Type::Bool => match json {
            Json::Bool(b) => Value::Bool(*b),
            Json::String(s) => match s.trim().to_ascii_lowercase().as_str() {
                "t" | "true" | "y" | "yes" | "on" | "1" => Value::Bool(true),
                "f" | "false" | "n" | "no" | "off" | "0" => Value::Bool(false),
                _ => return Err(mismatch("boolean", json)),
            },
            _ => return Err(mismatch("boolean", json)),
        },
        // A string is JSON text, as Postgres reads a string into a json column.
        Type::Json => match json {
            Json::String(s) => Value::Json(to_db_json(
                &js::json_parse(s).ok_or_else(|| mismatch("json", json))?,
            )),
            other => Value::Json(to_db_json(other)),
        },
        Type::List(element) => match json {
            Json::Array(items) => Value::List(
                items
                    .iter()
                    .map(|item| to_value(item, Some(element)))
                    .collect::<anyhow::Result<Vec<_>>>()?,
            ),
            _ => return Err(mismatch(&ty.name(), json)),
        },
        Type::Bytes => match json {
            Json::String(s) => Value::Bytes(s.as_bytes().to_vec()),
            _ => return Err(mismatch("bytea", json)),
        },
    })
}

/// A JSON value with no column type to go by.
fn untyped(json: &Json) -> Value {
    match json {
        Json::Null => Value::Null,
        Json::Bool(b) => Value::Bool(*b),
        Json::Number(n) => match n.as_i64() {
            Some(i) => Value::Int(i),
            None => Value::Float(n.as_f64().unwrap_or(f64::NAN)),
        },
        Json::String(s) => Value::Text(s.clone()),
        Json::Array(items) => Value::List(items.iter().map(untyped).collect()),
        Json::Object(_) => Value::Json(to_db_json(json)),
    }
}

// ---------------------------------------------------------------------------
// Execution
// ---------------------------------------------------------------------------

/// What a statement gave: its rows as JSON and how many rows it read or wrote.
pub struct QueryResult {
    pub rows: Vec<Obj>,
    pub row_count: Option<u64>,
}

impl QueryResult {
    fn of(rows: Rows, write: bool) -> Self {
        let affected = rows.affected();
        let rows = rows_to_objs(rows);
        let row_count = if write { affected } else { rows.len() as u64 };
        QueryResult {
            rows,
            row_count: Some(row_count),
        }
    }
}

/// One statement built with the client's builders. A test's fake executor
/// can record them (`Debug`, `Clone`) and match on them.
#[derive(Clone, Debug)]
pub enum Statement {
    Query(Query),
    Insert(Insert),
    Update(Update),
    Delete(Delete),
}

impl From<Query> for Statement {
    fn from(query: Query) -> Self {
        Statement::Query(query)
    }
}

impl From<Insert> for Statement {
    fn from(insert: Insert) -> Self {
        Statement::Insert(insert)
    }
}

impl From<Update> for Statement {
    fn from(update: Update) -> Self {
        Statement::Update(update)
    }
}

impl From<Delete> for Statement {
    fn from(delete: Delete) -> Self {
        Statement::Delete(delete)
    }
}

async fn run_on<D: Db>(db: &D, statement: Statement) -> anyhow::Result<QueryResult> {
    match statement {
        Statement::Query(query) => db
            .query(query)
            .await
            .map(|rows| QueryResult::of(rows, false)),
        Statement::Insert(insert) => db
            .insert(insert)
            .await
            .map(|rows| QueryResult::of(rows, true)),
        Statement::Update(update) => db
            .update(update)
            .await
            .map(|rows| QueryResult::of(rows, true)),
        Statement::Delete(delete) => db
            .delete(delete)
            .await
            .map(|rows| QueryResult::of(rows, true)),
    }
    .map_err(failed)
}

/// Where a statement runs: the pool, or a transaction.
///
/// A transaction ([`with_transaction`], [`Pool::begin`]) is the database's
/// only writer until it ends: a write through the pool while one is open
/// waits for it, so work inside a transaction writes through the
/// transaction only. Reads through the pool are fine (they see the
/// database without the transaction's writes).
#[async_trait]
pub trait Executor: Send + Sync {
    async fn run(&self, statement: Statement) -> anyhow::Result<QueryResult>;

    async fn query(&self, query: Query) -> anyhow::Result<QueryResult> {
        self.run(Statement::Query(query)).await
    }

    async fn insert(&self, insert: Insert) -> anyhow::Result<QueryResult> {
        self.run(Statement::Insert(insert)).await
    }

    async fn update(&self, update: Update) -> anyhow::Result<QueryResult> {
        self.run(Statement::Update(update)).await
    }

    async fn delete(&self, delete: Delete) -> anyhow::Result<QueryResult> {
        self.run(Statement::Delete(delete)).await
    }

    /// The rows of a statement.
    async fn rows(&self, statement: Statement) -> anyhow::Result<Vec<Obj>> {
        Ok(self.run(statement).await?.rows)
    }

    /// The first row of a statement, if any.
    async fn first(&self, statement: Statement) -> anyhow::Result<Option<Obj>> {
        Ok(self.run(statement).await?.rows.into_iter().next())
    }
}

/// The pool: each statement runs on whichever connection is free.
pub struct Pool;

pub static POOL_EXECUTOR: Pool = Pool;

/// The pool as an executor, for call sites that take `&dyn Executor`.
pub fn pool() -> &'static Pool {
    &POOL_EXECUTOR
}

#[async_trait]
impl Executor for Pool {
    async fn run(&self, statement: Statement) -> anyhow::Result<QueryResult> {
        let written = written_table(&statement).map(str::to_string);
        let result = run_on(client()?, statement).await;
        // Outside a transaction a write shows as soon as it returns.
        if let Some(table) = written {
            calculation_inputs::note_write(&table);
        }
        result
    }
}

/// The table a statement writes to, if it writes.
pub fn written_table(statement: &Statement) -> Option<&str> {
    match statement {
        Statement::Query(_) => None,
        Statement::Insert(insert) => Some(&insert.table),
        Statement::Update(update) => Some(&update.rows.table),
        Statement::Delete(delete) => Some(&delete.rows.table),
    }
}

impl Pool {
    /// Starts an exclusive transaction: the database's only writer until it
    /// commits or rolls back. Dropping it unfinished rolls it back.
    pub async fn begin(&self) -> anyhow::Result<Tx> {
        let transaction = client()?.begin().await.map_err(failed)?;
        Ok(Tx { transaction, written: std::sync::Mutex::new(Vec::new()) })
    }

    /// Whether the database answers.
    pub async fn ping(&self) -> anyhow::Result<()> {
        client()?.ping().await.map_err(failed)
    }

    /// Takes the named lock, waiting while someone else holds it. It holds
    /// one connection until `unlock` (or until dropped).
    pub async fn lock(&self, name: &str) -> anyhow::Result<hoie::LockGuard> {
        client()?.lock(name).await.map_err(failed)
    }

    /// Takes the named lock if nobody holds it.
    pub async fn try_lock(&self, name: &str) -> anyhow::Result<Option<hoie::LockGuard>> {
        client()?.try_lock(name).await.map_err(failed)
    }

    /// The client itself, for what the executor does not cover (schema
    /// changes, `batch`, `explain`).
    pub fn raw(&self) -> anyhow::Result<&'static hoie::Client> {
        client()
    }

    /// Closes the pool's idle connections.
    pub fn end(&self) {
        if let Some(client) = CLIENT.get() {
            client.close();
        }
    }
}

/// An exclusive transaction. See [`Pool::begin`] and [`with_transaction`].
pub struct Tx {
    transaction: hoie::Transaction,
    /// The tables written to that the calculations' cached inputs are read
    /// from, so the commit makes those inputs stale.
    written: std::sync::Mutex<Vec<String>>,
}

#[async_trait]
impl Executor for Tx {
    async fn run(&self, statement: Statement) -> anyhow::Result<QueryResult> {
        if let Some(table) = written_table(&statement).filter(|table| calculation_inputs::is_input_table(table)) {
            let mut written = self.written.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if !written.iter().any(|known| known == table) {
                written.push(table.to_string());
            }
        }
        run_on(&self.transaction, statement).await
    }
}

impl Tx {
    pub async fn commit(self) -> anyhow::Result<()> {
        let result = self.transaction.commit().await.map_err(failed);
        // Its writes show once it commits, so the cached inputs go stale
        // then (and a reader that loaded them meanwhile loads them again).
        let written = self.written.into_inner().unwrap_or_else(|poisoned| poisoned.into_inner());
        for table in written {
            calculation_inputs::note_write(&table);
        }
        result
    }

    pub async fn rollback(self) -> anyhow::Result<()> {
        self.transaction.rollback().await.map_err(failed)
    }

    /// The client's transaction itself, for schema changes and savepoints.
    pub fn raw(&self) -> &hoie::Transaction {
        &self.transaction
    }
}

/// `executor` when given, else the pool.
pub fn or_pool(executor: Option<&dyn Executor>) -> &dyn Executor {
    executor.unwrap_or(&POOL_EXECUTOR)
}

/// Runs `work` in an exclusive transaction: commits when it succeeds, rolls
/// back when it fails (the work's error is the one returned). The database
/// has no other writer meanwhile, so `work` needs no locks of its own and
/// must not write through the pool (that write would wait for the
/// transaction, which waits for `work`).
///
/// ```ignore
/// with_transaction(|tx| Box::pin(async move {
///     accounts::TABLE.update(/* … */, UpdateArgs { client: Some(tx), ..Default::default() }).await?;
///     Ok(())
/// })).await?;
/// ```
pub async fn with_transaction<T, F>(work: F) -> anyhow::Result<T>
where
    T: Send,
    F: for<'c> FnOnce(&'c Tx) -> futures::future::BoxFuture<'c, anyhow::Result<T>> + Send,
{
    let tx = pool().begin().await?;
    match work(&tx).await {
        Ok(value) => {
            tx.commit().await?;
            Ok(value)
        }
        Err(error) => {
            if let Err(rollback) = tx.rollback().await {
                logger::warn(
                    "Rolling back a failed transaction failed",
                    None,
                    Some(&rollback),
                );
            }
            Err(error)
        }
    }
}

#[cfg(test)]
pub(crate) mod test_database {
    //! A database of the test process's own on the server `TEST_DATABASE_URL`
    //! names (an administrator's URL, `database://:<password>@<host>:<port>`),
    //! installed as the pool, its schema up to date. Tests that need it run
    //! on [`run`]'s runtime and return early, passing, when the variable is
    //! not set:
    //!
    //! ```ignore
    //! #[test]
    //! fn reads_back() {
    //!     test_database::run(async {
    //!         if !test_database::ready().await {
    //!             return;
    //!         }
    //!         // … through pool() or the tables …
    //!     })
    //! }
    //! ```

    use std::future::Future;
    use std::sync::LazyLock;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use tokio::sync::OnceCell;

    static READY: OnceCell<bool> = OnceCell::const_new();

    /// The test databases' names: the prefix, then the second they were made.
    const PREFIX: &str = "budget_test_";

    /// A run can't drop the database its pool holds until the process ends,
    /// so a later run drops the test databases older than this.
    const LEFT_BEHIND_AFTER: Duration = Duration::from_secs(60 * 60);

    /// The pool's connections run on the runtime that opened them: every
    /// database test runs on this one, `#[test] fn t() { run(async { … }) }`,
    /// not on a `#[tokio::test]` runtime of its own.
    static RUNTIME: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("a test runtime")
    });

    pub fn run<F: Future>(test: F) -> F::Output {
        RUNTIME.block_on(test)
    }

    /// The URL of a new, empty database on the test server; `None` without
    /// `TEST_DATABASE_URL`.
    pub async fn new_database_url() -> Option<String> {
        let Ok(admin_url) = std::env::var("TEST_DATABASE_URL") else {
            eprintln!("TEST_DATABASE_URL is not set: skipping a database test");
            return None;
        };
        let admin = hoie_database_client::Client::connect_url(&admin_url)
            .await
            .expect("TEST_DATABASE_URL connects");
        drop_left_behind(&admin).await;
        let name = format!("{PREFIX}{}_{}", now().as_secs(), uuid::Uuid::new_v4().simple());
        admin
            .admin()
            .create_database(&name, "test")
            .await
            .expect("creates the test database");
        let base = admin_url
            .split_once('@')
            .map(|(_, rest)| rest)
            .unwrap_or(&admin_url);
        let base = base.split('?').next().unwrap_or(base);
        Some(format!("database://{name}:test@{base}?pool=8"))
    }

    /// Drops a database [`new_database_url`] made, when its test is done with it.
    pub async fn drop_database(url: &str) {
        let admin_url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL made the database");
        let admin = hoie_database_client::Client::connect_url(&admin_url).await.expect("TEST_DATABASE_URL connects");
        let name = url.trim_start_matches("database://").split(':').next().unwrap_or_default();
        admin.admin().drop_database_if_exists(name).await.expect("drops the test database");
    }

    fn now() -> Duration {
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default()
    }

    /// Drops the test databases earlier runs left behind.
    async fn drop_left_behind(admin: &hoie_database_client::Client) {
        let names = admin.admin().list_databases().await.expect("lists the test server's databases");
        let cutoff = now().saturating_sub(LEFT_BEHIND_AFTER).as_secs();
        for name in names {
            let made = name.strip_prefix(PREFIX).and_then(|rest| rest.split('_').next()).and_then(|secs| secs.parse::<u64>().ok());
            if made.is_some_and(|made| made < cutoff) {
                let _ = admin.admin().drop_database_if_exists(&name).await;
            }
        }
    }

    /// Whether the pool points at a fresh database whose schema is up to date.
    pub async fn ready() -> bool {
        *READY
            .get_or_init(|| async {
                let Some(url) = new_database_url().await else {
                    return false;
                };
                super::use_config(super::config_from_url(Some(&url)).expect("a usable URL"))
                    .expect("the pool is set up once");
                crate::server::database::schema::migrate()
                    .await
                    .expect("the schema is created");
                true
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn refuses_a_missing_or_unusable_url() {
        let message = |url: Option<&str>| config_from_url(url).unwrap_err().to_string();
        assert!(
            message(None).starts_with("The database is misconfigured:\n- DATABASE_URL is not set")
        );
        assert!(message(Some("  ")).contains("DATABASE_URL is not set"));
        assert!(message(Some("postgres://u:p@h:5432/budget")).contains("must be a database:// URL"));
        assert!(message(Some("database://:admin@h:5454")).contains("must name a database"));
        assert!(
            message(Some("database://budget:pw@h:5454?pool=1")).contains("pool must be at least 2")
        );
        assert!(message(Some("database://budget:pw@h:5454?pool=0"))
            .contains("DATABASE_URL is not usable"));
        assert!(message(Some("database://budget:pw@h:5454?nope=1")).contains("an unknown setting"));
    }

    #[test]
    fn pools_twenty_connections_unless_the_url_says() {
        let config = config_from_url(Some("database://budget:pw@db:5454")).unwrap();
        assert_eq!(
            (
                config.database.as_str(),
                config.host.as_str(),
                config.port,
                config.pool_size
            ),
            ("budget", "db", 5454, 20)
        );
        assert_eq!(
            config_from_url(Some("database://budget:pw@db:5454?pool=4"))
                .unwrap()
                .pool_size,
            4
        );
    }

    #[test]
    fn reads_values_as_the_old_client_did() {
        assert_eq!(
            to_json(Value::Decimal("1234.50".parse().unwrap())),
            json!(1234.5)
        );
        assert_eq!(to_json(Value::Int(7)), json!(7));
        assert_eq!(to_json(Value::Date(19737)), json!("2024-01-15"));
        assert_eq!(
            to_json(Value::Timestamp(1_705_312_800_123_456)),
            json!("2024-01-15T10:00:00.123Z")
        );
        assert_eq!(
            to_json(Value::Uuid([0xAB; 16])),
            json!("abababab-abab-abab-abab-abababababab")
        );
        assert_eq!(
            to_json(Value::Json(to_db_json(
                &json!({ "b": 1.0, "10": 1, "2": 2 })
            )))
            .to_string(),
            r#"{"2":2,"10":1,"b":1}"#
        );
        assert_eq!(
            to_json(Value::List(vec![Value::Text("a".into()), Value::Null])),
            json!(["a", null])
        );
    }

    #[test]
    fn writes_values_as_their_column_declares() {
        let date = to_value(&json!("2024-01-15T23:00:00-05:00"), Some(&Type::Date)).unwrap();
        assert_eq!(date, Value::Date(19737));
        assert!(to_value(&json!("nope"), Some(&Type::Uuid)).is_err());
        assert_eq!(
            sqlstate(&to_value(&json!("nope"), Some(&Type::Uuid)).unwrap_err()).as_deref(),
            Some("22P02")
        );
        assert_eq!(
            to_value(&json!(2.675), Some(&Type::decimal(15, 2))).unwrap(),
            Value::Decimal("2.675".parse().unwrap())
        );
        assert_eq!(
            to_value(&json!(1e21), Some(&Type::decimal(30, 2))).unwrap(),
            Value::Decimal("1e21".parse().unwrap())
        );
        assert_eq!(
            to_value(&json!({ "a": 1 }), Some(&Type::Json)).unwrap(),
            Value::Json(to_db_json(&json!({ "a": 1 })))
        );
        assert_eq!(
            to_value(&json!("[1]"), Some(&Type::Json)).unwrap(),
            Value::Json(to_db_json(&json!([1])))
        );
        assert_eq!(
            to_value(&json!(["a", 1]), Some(&Type::list(Type::Text))).unwrap(),
            Value::List(vec![Value::Text("a".into()), Value::Text("1".into())])
        );
        assert_eq!(
            to_value(&json!(5), Some(&Type::Text)).unwrap(),
            Value::Text("5".into())
        );
        assert_eq!(
            to_value(&json!(2.5), Some(&Type::Int)).unwrap(),
            Value::Int(2)
        );
        assert_eq!(
            to_value(&Json::Null, Some(&Type::Uuid)).unwrap(),
            Value::Null
        );
    }

    #[test]
    fn maps_error_codes_to_sqlstates() {
        let error = DbError::from(
            hoie::DbError::new(ErrorCode::UniqueViolation, "dup")
                .with_constraint("users", hoie::PRIMARY),
        );
        assert_eq!(
            (error.code.as_deref(), error.constraint.as_deref()),
            (Some("23505"), Some("users_pkey"))
        );
        assert!(error.is_unique_violation());
        assert_eq!(
            DbError::from(hoie::DbError::new(ErrorCode::Connection, "refused")).code,
            None
        );
        assert_eq!(
            sqlstate(&anyhow::Error::new(error).context("while writing")).as_deref(),
            Some("23505")
        );
    }
}
