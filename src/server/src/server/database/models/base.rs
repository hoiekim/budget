//! The `Table` base.
//!
//! A table declares its columns ([`Column`]: type, nullability, default,
//! key, reference), its table-level constraints and its indexes; `schema.rs`
//! makes the database's tables from them. A row is a JSON object as the
//! client decoded it. A table carries the type checks of its columns as data
//! ([`Check`]) and `validate` applies them: a row that fails is an error.
//! Each table's module adds its own `to_json(&row)`.
//!
//! The generic statements are built with the client's builders; each has a
//! `*_statement` twin that returns the statement unrun, for a repository that
//! wants to add to it.

use std::fmt;

use futures::stream::{self, BoxStream};
use hoie::{col, count, now, val, Delete, Expr, Insert, OnDelete, Query, Type, Update, Value, PRIMARY};
use hoie_database_client as hoie;

use crate::js::{Json, Obj};
use crate::server::database::client::{or_pool, pool, to_value, Executor};
use crate::server::database::database::{
    condition_with, live, parse_order_by, AdditionalWhere, Filter, Filters, NullMatches, QueryData,
    SearchFilters, SharingGroups,
};

/// Rows per database read when a result is streamed rather than returned whole.
pub const STREAM_BATCH_SIZE: usize = 500;

/// A validated row.
pub type Row = Obj;

/// The type check a model applies to one column; `None` is a missing column (`undefined`).
#[derive(Clone, Copy)]
pub enum Check {
    String,
    Number,
    Boolean,
    NullableString,
    NullableNumber,
    NullableBoolean,
    NullableObject,
    NullableArray,
    OptionalNullableObject,
    StringArray,
    Custom(fn(Option<&Json>) -> bool),
}

impl Check {
    pub fn passes(&self, value: Option<&Json>) -> bool {
        match self {
            Check::String => matches!(value, Some(Json::String(_))),
            Check::Number => matches!(value, Some(Json::Number(_))),
            Check::Boolean => matches!(value, Some(Json::Bool(_))),
            Check::NullableString => matches!(value, Some(Json::Null) | Some(Json::String(_))),
            Check::NullableNumber => matches!(value, Some(Json::Null) | Some(Json::Number(_))),
            Check::NullableBoolean => matches!(value, Some(Json::Null) | Some(Json::Bool(_))),
            // Arrays pass too, as they did when this check was
            // `typeof value === "object" && value !== null`.
            Check::NullableObject => matches!(
                value,
                Some(Json::Null) | Some(Json::Object(_)) | Some(Json::Array(_))
            ),
            Check::NullableArray => matches!(value, Some(Json::Null) | Some(Json::Array(_))),
            Check::OptionalNullableObject => {
                matches!(
                    value,
                    None | Some(Json::Null) | Some(Json::Object(_)) | Some(Json::Array(_))
                )
            }
            Check::StringArray => match value {
                Some(Json::Array(items)) => items.iter().all(|item| item.is_string()),
                _ => false,
            },
            Check::Custom(check) => check(value),
        }
    }
}

#[derive(Debug)]
pub struct ModelValidationError {
    pub model: &'static str,
    pub errors: Vec<String>,
}

impl fmt::Display for ModelValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} validation failed:\n{}",
            self.model,
            self.errors.join("\n")
        )
    }
}

impl std::error::Error for ModelValidationError {}

// ---------------------------------------------------------------------------
// Declared schema
// ---------------------------------------------------------------------------

/// A column's type as the schema declares it (the Postgres type it stood for
/// in brackets).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColumnType {
    /// `UUID`
    Uuid,
    /// `TEXT`
    Text,
    /// `VARCHAR(n)`: text, with a check `<table>_<column>_length` that it
    /// has at most `n` characters (the database has no length-limited text).
    Varchar(u32),
    /// `DECIMAL(precision, scale)`
    Decimal(u8, u8),
    /// `BIGINT`
    BigInt,
    /// `FLOAT` (double precision)
    Float,
    /// `BOOLEAN`
    Boolean,
    /// `DATE`
    Date,
    /// `TIMESTAMPTZ`
    Timestamp,
    /// `JSONB`
    Json,
    /// `TEXT[]`
    TextArray,
}

impl ColumnType {
    /// The database's type for the column.
    pub fn value_type(&self) -> Type {
        match self {
            ColumnType::Uuid => Type::Uuid,
            ColumnType::Text | ColumnType::Varchar(_) => Type::Text,
            ColumnType::Decimal(precision, scale) => Type::decimal(*precision, *scale),
            ColumnType::BigInt => Type::Int,
            ColumnType::Float => Type::Float,
            ColumnType::Boolean => Type::Bool,
            ColumnType::Date => Type::Date,
            ColumnType::Timestamp => Type::Timestamp,
            ColumnType::Json => Type::Json,
            ColumnType::TextArray => Type::list(Type::Text),
        }
    }
}

/// What an insert that leaves a column out stores.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColumnDefault {
    /// `CURRENT_TIMESTAMP`
    Now,
    /// `gen_random_uuid()`
    RandomUuid,
    Bool(bool),
    Text(&'static str),
    Number(i64),
    /// JSON text, such as `[]`.
    Json(&'static str),
    /// `'{}'` for an array column.
    EmptyList,
}

/// `REFERENCES <table>(<column>) ON DELETE …`. The foreign key is named
/// `<table>_<column>_fkey` as Postgres named it.
#[derive(Clone, Copy, Debug)]
pub struct Reference {
    pub table: &'static str,
    pub column: &'static str,
    pub on_delete: OnDelete,
}

/// One column of a table as the schema declares it. Nullable unless
/// `not_null` (or `primary_key`), as in SQL.
#[derive(Clone, Copy, Debug)]
pub struct Column {
    pub name: &'static str,
    pub ty: ColumnType,
    pub nullable: bool,
    pub primary_key: bool,
    /// A unique index of its own, named `<table>_<column>_key` as Postgres named it.
    pub unique: bool,
    pub default: Option<ColumnDefault>,
    pub references: Option<Reference>,
}

impl Column {
    pub const fn new(name: &'static str, ty: ColumnType) -> Column {
        Column {
            name,
            ty,
            nullable: true,
            primary_key: false,
            unique: false,
            default: None,
            references: None,
        }
    }

    pub const fn uuid(name: &'static str) -> Column {
        Column::new(name, ColumnType::Uuid)
    }

    pub const fn text(name: &'static str) -> Column {
        Column::new(name, ColumnType::Text)
    }

    pub const fn varchar(name: &'static str, length: u32) -> Column {
        Column::new(name, ColumnType::Varchar(length))
    }

    pub const fn decimal(name: &'static str, precision: u8, scale: u8) -> Column {
        Column::new(name, ColumnType::Decimal(precision, scale))
    }

    pub const fn bigint(name: &'static str) -> Column {
        Column::new(name, ColumnType::BigInt)
    }

    pub const fn float(name: &'static str) -> Column {
        Column::new(name, ColumnType::Float)
    }

    pub const fn boolean(name: &'static str) -> Column {
        Column::new(name, ColumnType::Boolean)
    }

    pub const fn date(name: &'static str) -> Column {
        Column::new(name, ColumnType::Date)
    }

    pub const fn timestamp(name: &'static str) -> Column {
        Column::new(name, ColumnType::Timestamp)
    }

    pub const fn json(name: &'static str) -> Column {
        Column::new(name, ColumnType::Json)
    }

    pub const fn text_array(name: &'static str) -> Column {
        Column::new(name, ColumnType::TextArray)
    }

    pub const fn not_null(mut self) -> Column {
        self.nullable = false;
        self
    }

    pub const fn primary_key(mut self) -> Column {
        self.primary_key = true;
        self.nullable = false;
        self
    }

    pub const fn unique(mut self) -> Column {
        self.unique = true;
        self
    }

    pub const fn default_now(mut self) -> Column {
        self.default = Some(ColumnDefault::Now);
        self
    }

    pub const fn default_random_uuid(mut self) -> Column {
        self.default = Some(ColumnDefault::RandomUuid);
        self
    }

    pub const fn default_bool(mut self, value: bool) -> Column {
        self.default = Some(ColumnDefault::Bool(value));
        self
    }

    pub const fn default_text(mut self, value: &'static str) -> Column {
        self.default = Some(ColumnDefault::Text(value));
        self
    }

    pub const fn default_number(mut self, value: i64) -> Column {
        self.default = Some(ColumnDefault::Number(value));
        self
    }

    pub const fn default_json(mut self, text: &'static str) -> Column {
        self.default = Some(ColumnDefault::Json(text));
        self
    }

    pub const fn default_empty_list(mut self) -> Column {
        self.default = Some(ColumnDefault::EmptyList);
        self
    }

    pub const fn references(
        mut self,
        table: &'static str,
        column: &'static str,
        on_delete: OnDelete,
    ) -> Column {
        self.references = Some(Reference {
            table,
            column,
            on_delete,
        });
        self
    }

    /// The database's type for the column.
    pub fn value_type(&self) -> Type {
        self.ty.value_type()
    }
}

/// A table-level constraint.
#[derive(Clone, Copy, Debug)]
pub enum Constraint {
    /// `PRIMARY KEY (a, b)`: a composite key. The generic writes refuse such
    /// a table.
    PrimaryKey(&'static [&'static str]),
    /// `CONSTRAINT <name> UNIQUE (a, b)`: a unique index of that name.
    Unique {
        name: &'static str,
        columns: &'static [&'static str],
    },
}

#[derive(Clone, Copy)]
pub enum IndexKey {
    Column(&'static str),
    Columns(&'static [&'static str]),
    /// An expression such as `lower(email)` (`label`, for messages) makes no
    /// index name of its own.
    Expression {
        expression: fn() -> Expr,
        label: &'static str,
        name: &'static str,
    },
}

#[derive(Clone, Copy)]
pub struct IndexDefinition {
    pub key: IndexKey,
    pub unique: bool,
    /// Makes the index partial: it covers only the rows this holds for.
    pub predicate: Option<fn() -> Expr>,
}

impl IndexDefinition {
    pub const fn column(column: &'static str) -> Self {
        IndexDefinition {
            key: IndexKey::Column(column),
            unique: false,
            predicate: None,
        }
    }

    pub const fn columns(columns: &'static [&'static str]) -> Self {
        IndexDefinition {
            key: IndexKey::Columns(columns),
            unique: false,
            predicate: None,
        }
    }

    /// `idx_<table>_<columns joined by _>`, or the expression's own name.
    pub fn name(&self, table: &str) -> String {
        match self.key {
            IndexKey::Column(column) => format!("idx_{table}_{column}"),
            IndexKey::Columns(columns) => format!("idx_{table}_{}", columns.join("_")),
            IndexKey::Expression { name, .. } => name.to_string(),
        }
    }

    /// The indexed columns, or the expression's label.
    pub fn labels(&self) -> Vec<&'static str> {
        match self.key {
            IndexKey::Column(column) => vec![column],
            IndexKey::Columns(columns) => columns.to_vec(),
            IndexKey::Expression { label, .. } => vec![label],
        }
    }

    /// The index keys as expressions.
    pub fn key_exprs(&self) -> Vec<Expr> {
        match self.key {
            IndexKey::Column(column) => vec![col(column)],
            IndexKey::Columns(columns) => columns.iter().map(|c| col(c)).collect(),
            IndexKey::Expression { expression, .. } => vec![expression()],
        }
    }
}

/// One database table: its schema, its row checks and the generic statements.
pub struct Table {
    pub name: &'static str,
    /// The primary key column (the first of a composite key).
    pub primary_key: &'static str,
    /// Columns in declaration order: the order rows come back in.
    pub schema: &'static [Column],
    pub constraints: &'static [Constraint],
    pub indexes: &'static [IndexDefinition],
    /// The model's class name, for validation errors.
    pub model: &'static str,
    pub checks: &'static [(&'static str, Check)],
    pub supports_soft_delete: bool,
}

/// Options of [`Table::update`] beyond the data.
#[derive(Default)]
pub struct UpdateArgs<'a> {
    /// Defaults to the primary key.
    pub returning: Option<&'a [&'a str]>,
    /// ANDs an owner condition into the filter: `user_id = id` for an id,
    /// the sharing group for [`shared_with`](crate::server::database::database::shared_with).
    pub user_id: Option<Filter>,
    pub client: Option<&'a dyn Executor>,
    pub extra_where: &'a [AdditionalWhere],
    /// Defaults to true: a soft-deleted row is not updated.
    pub exclude_deleted: Option<bool>,
}

/// The comparison `delete_by_condition` takes: one of `= <= >= < > != <>`.
fn compare(column: &str, operator: &str, value: Value) -> anyhow::Result<Expr> {
    let column = col(column);
    let value = val(value);
    Ok(match operator {
        "=" => column.eq(value),
        "<=" => column.le(value),
        ">=" => column.ge(value),
        "<" => column.lt(value),
        ">" => column.gt(value),
        "!=" | "<>" => column.ne(value),
        _ => anyhow::bail!("unsupported operator {operator:?}"),
    })
}

impl Table {
    pub fn columns(&self) -> Vec<&'static str> {
        self.schema.iter().map(|column| column.name).collect()
    }

    pub fn column(&self, name: &str) -> Option<&'static Column> {
        self.schema.iter().find(|column| column.name == name)
    }

    /// The database's type of a column; `None` for a name the table does not declare.
    pub fn column_type(&self, name: &str) -> Option<Type> {
        self.column(name).map(Column::value_type)
    }

    /// A JSON value as the value of `column`: the one place a table's
    /// values are written (see `client::to_value`).
    pub fn value(&self, column: &str, value: &Json) -> anyhow::Result<Value> {
        to_value(value, self.column_type(column).as_ref())
    }

    /// `column = value` (`IS NULL` for `null`), the value written as the column's type.
    pub fn eq(&self, column: &str, value: &Json) -> anyhow::Result<Expr> {
        Ok(match value {
            Json::Null => col(column).is_null(),
            value => col(column).eq(val(self.value(column, value)?)),
        })
    }

    /// `column` is one of `values`, written as the column's type.
    pub fn in_list(&self, column: &str, values: &[Json]) -> anyhow::Result<Expr> {
        let values = values
            .iter()
            .map(|value| self.value(column, value))
            .collect::<anyhow::Result<Vec<_>>>()?;
        Ok(col(column).in_list(val(Value::List(values))))
    }

    /// The condition a filter on `column` becomes; `null` matches `IS NULL`
    /// and a sharing group is a subquery (see `database::condition_with`).
    pub fn condition(&self, column: &str, filter: &Filter) -> anyhow::Result<Expr> {
        condition_with(
            column,
            filter,
            self.column_type(column).as_ref(),
            None,
            NullMatches::IsNull,
        )
    }

    fn condition_in(
        &self,
        column: &str,
        filter: &Filter,
        groups: &SharingGroups,
        nulls: NullMatches,
    ) -> anyhow::Result<Expr> {
        condition_with(
            column,
            filter,
            self.column_type(column).as_ref(),
            Some(groups),
            nulls,
        )
    }

    /// The columns of the primary key.
    pub fn primary_key_columns(&self) -> Vec<&'static str> {
        for constraint in self.constraints {
            if let Constraint::PrimaryKey(columns) = constraint {
                return columns.to_vec();
            }
        }
        vec![self.primary_key]
    }

    /// The name of the unique index made of exactly `columns`, for a
    /// conflict target: `primary` for the primary key.
    pub fn unique_index_on(&self, columns: &[&str]) -> Option<String> {
        let same = |other: &[&str]| {
            other.len() == columns.len() && other.iter().all(|c| columns.contains(c))
        };
        if same(&self.primary_key_columns()) {
            return Some(PRIMARY.to_string());
        }
        for constraint in self.constraints {
            if let Constraint::Unique {
                name,
                columns: unique,
            } = constraint
            {
                if same(unique) {
                    return Some(name.to_string());
                }
            }
        }
        if let [column] = columns {
            if self.column(column).is_some_and(|c| c.unique) {
                return Some(format!("{}_{column}_key", self.name));
            }
        }
        self.indexes
            .iter()
            .find(|index| {
                index.unique
                    && index.predicate.is_none()
                    && !matches!(index.key, IndexKey::Expression { .. })
                    && same(&index.labels())
            })
            .map(|index| index.name(self.name))
    }

    /// The model's columns for `RETURNING`, `*` standing for all of them.
    fn returning_columns(&self, columns: &[&str]) -> Vec<String> {
        let mut out = Vec::new();
        for column in columns {
            if *column == "*" {
                out.extend(self.columns().into_iter().map(str::to_string));
            } else {
                out.push(column.to_string());
            }
        }
        out
    }

    fn key_of(&self, primary_key_value: &Json) -> anyhow::Result<Expr> {
        Ok(val(self.value(self.primary_key, primary_key_value)?))
    }

    fn keys_of(&self, ids: &[Json]) -> anyhow::Result<Vec<[Expr; 1]>> {
        let mut seen: Vec<&Json> = Vec::new();
        let mut keys = Vec::new();
        for id in ids {
            if seen.contains(&id) {
                continue;
            }
            seen.push(id);
            keys.push([self.key_of(id)?]);
        }
        Ok(keys)
    }

    /// The model constructor: checks every column and keeps exactly the checked ones.
    pub fn validate(&self, mut row: Obj) -> anyhow::Result<Row> {
        let mut errors = Vec::new();
        for (key, check) in self.checks {
            let value = row.get(*key);
            if !check.passes(value) {
                errors.push(format!(
                    "{}: {} ({})",
                    key,
                    value
                        .map(crate::js::json_stringify)
                        .unwrap_or_else(|| "undefined".to_string()),
                    crate::js::type_of(value)
                ));
            }
        }
        if !errors.is_empty() {
            return Err(ModelValidationError {
                model: self.model,
                errors,
            }
            .into());
        }
        // A row read with the table's columns usually holds the checked
        // columns already, in the same order: it is the model as it stands.
        if row.len() == self.checks.len()
            && row
                .keys()
                .zip(self.checks)
                .all(|(key, (checked, _))| key == checked)
        {
            return Ok(row);
        }
        // Otherwise the checked values move over: a row's `raw` payload can be large.
        let mut model = Obj::new();
        for (key, _) in self.checks {
            if let Some((key, value)) = row.remove_entry(*key) {
                model.insert(key, value);
            }
        }
        Ok(model)
    }

    fn validate_all(&self, rows: Vec<Obj>) -> anyhow::Result<Vec<Row>> {
        rows.into_iter().map(|row| self.validate(row)).collect()
    }

    /// Composite-primary-key tables cannot use the single-column helpers.
    fn assert_simple_primary_key(&self, method: &str) -> anyhow::Result<()> {
        if self
            .constraints
            .iter()
            .any(|constraint| matches!(constraint, Constraint::PrimaryKey(_)))
        {
            anyhow::bail!(
                "Table.{}() is not supported on '{}' — composite PRIMARY KEY tables must write through the executor in their repository layer.",
                method,
                self.name
            );
        }
        Ok(())
    }

    fn with_defaults(&self, mut options: SearchFilters, filters: Filters) -> SearchFilters {
        options.filters = filters;
        options.exclude_deleted =
            Some(options.exclude_deleted.unwrap_or(self.supports_soft_delete));
        options
    }

    /// The query a search runs: the table's columns, conditions in a fixed
    /// order (owner, primary key, filters, `in` lists, case-insensitive
    /// equality, date range, live rows, keyset), then order, limit and offset.
    /// Sharing groups are read through `executor` first.
    pub async fn select(
        &self,
        filters: Filters,
        options: SearchFilters,
        executor: &dyn Executor,
    ) -> anyhow::Result<Query> {
        let options = self.with_defaults(options, filters);
        let viewers = SharingGroups::viewers(
            options
                .user_id
                .iter()
                .chain(options.filters.iter().map(|(_, filter)| filter)),
        );
        let groups = SharingGroups::resolve(executor, viewers).await?;
        self.select_with(&options, &groups)
    }

    fn select_with(
        &self,
        options: &SearchFilters,
        groups: &SharingGroups,
    ) -> anyhow::Result<Query> {
        let mut query = Query::table(self.name).planned().columns(self.columns());
        // A falsy user id (`""`, `null`) adds no condition.
        match &options.user_id {
            Some(Filter::Value(value)) if !crate::js::truthy(value) => {}
            Some(filter) => {
                query = query.filter(self.condition_in(
                    "user_id",
                    filter,
                    groups,
                    NullMatches::IsNull,
                )?)
            }
            None => {}
        }
        if let Some((column, value)) = &options.primary_key {
            query = query.filter(col(column).eq(val(self.value(column, value)?)));
        }
        for (column, filter) in &options.filters {
            query = query.filter(self.condition_in(column, filter, groups, NullMatches::IsNull)?);
        }
        for (column, values) in &options.in_filters {
            if !values.is_empty() {
                query = query.filter(self.in_list(column, values)?);
            }
        }
        if let Some((column, value)) = &options.equals_ignoring_case {
            query = query.filter(col(column).lower().eq(val(value.as_str()).lower()));
        }
        if let Some(range) = &options.date_range {
            if let Some(start) = range.start.as_ref().filter(|s| !s.is_empty()) {
                query = query.filter(col(&range.column).ge(val(
                    self.value(&range.column, &Json::String(start.clone()))?,
                )));
            }
            if let Some(end) = range.end.as_ref().filter(|s| !s.is_empty()) {
                query = query.filter(
                    col(&range.column)
                        .le(val(self.value(&range.column, &Json::String(end.clone()))?)),
                );
            }
        }
        if options.exclude_deleted.unwrap_or(true) {
            query = query.filter(live());
        }
        if let Some((column, value)) = &options.after {
            query = query.filter(col(column).gt(val(self.value(column, value)?)));
        }
        if let Some(order_by) = &options.order_by {
            for order in parse_order_by(order_by)? {
                query = query.order_by(order);
            }
        }
        if let Some(limit) = options.limit {
            query = query.limit(
                u64::try_from(limit).map_err(|_| anyhow::anyhow!("LIMIT must not be negative"))?,
            );
        }
        if let Some(offset) = options.offset {
            query = query.offset(
                u64::try_from(offset)
                    .map_err(|_| anyhow::anyhow!("OFFSET must not be negative"))?,
            );
        }
        Ok(query)
    }

    pub async fn query(
        &self,
        filters: Filters,
        options: SearchFilters,
        client: Option<&dyn Executor>,
    ) -> anyhow::Result<Vec<Row>> {
        let executor = or_pool(client);
        let query = self.select(filters, options, executor).await?;
        let result = executor.query(query).await?;
        self.validate_all(result.rows)
    }

    /// `query` in primary-key order, `batch_size` rows at a time, so a caller
    /// streaming a large result never holds more than one batch.
    pub fn query_in_batches(
        &'static self,
        filters: Filters,
        options: SearchFilters,
        batch_size: usize,
    ) -> BoxStream<'static, anyhow::Result<Vec<Row>>> {
        struct State {
            after: Option<(String, Json)>,
            done: bool,
        }
        let base = self.with_defaults(options, filters);
        Box::pin(stream::unfold(
            State {
                after: None,
                done: false,
            },
            move |mut state| {
                let base = base.clone();
                async move {
                    if state.done {
                        return None;
                    }
                    if let Err(error) = self.assert_simple_primary_key("queryInBatches") {
                        state.done = true;
                        return Some((Err(error), state));
                    }
                    let options = SearchFilters {
                        after: state.after.take(),
                        order_by: Some(self.primary_key.to_string()),
                        limit: Some(batch_size as i64),
                        offset: None,
                        ..base
                    };
                    // `select` takes the filters apart from the options.
                    let filters = options.filters.clone();
                    let result = match self.select(filters, options, pool()).await {
                        Ok(query) => pool().query(query).await,
                        Err(error) => Err(error),
                    };
                    let rows = match result {
                        Ok(result) => result.rows,
                        Err(error) => {
                            state.done = true;
                            return Some((Err(error), state));
                        }
                    };
                    if rows.is_empty() {
                        return None;
                    }
                    if rows.len() < batch_size {
                        state.done = true;
                    } else {
                        let last = rows[rows.len() - 1]
                            .get(self.primary_key)
                            .cloned()
                            .unwrap_or(Json::Null);
                        state.after = Some((self.primary_key.to_string(), last));
                    }
                    let validated = self.validate_all(rows);
                    if validated.is_err() {
                        state.done = true;
                    }
                    Some((validated, state))
                }
            },
        ))
    }

    pub async fn query_one(&self, filters: Filters) -> anyhow::Result<Option<Row>> {
        let options = SearchFilters {
            limit: Some(1),
            exclude_deleted: Some(self.supports_soft_delete),
            ..Default::default()
        };
        let query = self.select(filters, options, pool()).await?;
        let result = pool().query(query).await?;
        result
            .rows
            .into_iter()
            .next()
            .map(|row| self.validate(row))
            .transpose()
    }

    /// The insert of one row, `updated` set to now first.
    pub fn insert_statement(&self, data: &QueryData) -> anyhow::Result<Insert> {
        let mut insert = Insert::into(self.name);
        if !data.contains_key("updated") && self.column("updated").is_some() {
            insert = insert.set("updated", now());
        }
        for (column, value) in data {
            insert = insert.set(column, val(self.value(column, value)?));
        }
        Ok(insert)
    }

    /// Inserts one row. `on_conflict_do_nothing` turns a row that would break
    /// a unique constraint into no row written, resolving to `None`.
    pub async fn insert(
        &self,
        data: &QueryData,
        returning: Option<&[&str]>,
        on_conflict_do_nothing: bool,
    ) -> anyhow::Result<Option<Obj>> {
        self.assert_simple_primary_key("insert")?;
        let mut insert = self
            .insert_statement(data)?
            .returning(self.returning_columns(returning.unwrap_or(&[self.primary_key])));
        if on_conflict_do_nothing {
            insert = insert.on_conflict_do_nothing();
        }
        let result = pool().insert(insert).await?;
        Ok(result.rows.into_iter().next())
    }

    /// The update of one row by primary key, `updated` set to now; `None`
    /// when `data` sets nothing (the `raw` column is never updated).
    /// `extra_where`'s `null` is `IS NULL`; a sharing group is a subquery.
    pub fn update_statement(
        &self,
        primary_key_value: &Json,
        data: &QueryData,
        extra_where: &[AdditionalWhere],
        exclude_deleted: bool,
    ) -> anyhow::Result<Option<Update>> {
        let mut update = Update::table(self.name).key([self.key_of(primary_key_value)?]);
        let mut sets = 0;
        if !data.contains_key("updated") {
            update = update.set("updated", now());
        }
        for (column, value) in data {
            if column == "raw" || (column == self.primary_key && value == primary_key_value) {
                continue;
            }
            update = update.set(column, val(self.value(column, value)?));
            sets += 1;
        }
        if sets == 0 {
            return Ok(None);
        }
        for extra in extra_where {
            update = update.filter(self.condition(&extra.column, &extra.value)?);
        }
        if exclude_deleted {
            update = update.filter(live());
        }
        Ok(Some(update))
    }

    /// Updates one row by primary key; `None` when no row matched or `data` set nothing.
    pub async fn update(
        &self,
        primary_key_value: &Json,
        data: &QueryData,
        args: UpdateArgs<'_>,
    ) -> anyhow::Result<Option<Obj>> {
        self.assert_simple_primary_key("update")?;
        let mut extra_where: Vec<AdditionalWhere> = Vec::new();
        if let Some(owner) = args.user_id {
            extra_where.push(AdditionalWhere {
                column: "user_id".to_string(),
                value: owner,
            });
        }
        extra_where.extend(args.extra_where.iter().cloned());
        let exclude_deleted = args.exclude_deleted.unwrap_or(true) && self.supports_soft_delete;
        let Some(update) =
            self.update_statement(primary_key_value, data, &extra_where, exclude_deleted)?
        else {
            return Ok(None);
        };
        let update =
            update.returning(self.returning_columns(args.returning.unwrap_or(&[self.primary_key])));
        let result = or_pool(args.client).update(update).await?;
        Ok(result.rows.into_iter().next())
    }

    /// The conflict target: the unique index of `conflict_columns`, else the primary key.
    fn conflict_target(
        &self,
        conflict_columns: Option<&[&str]>,
    ) -> anyhow::Result<(String, Vec<String>)> {
        match conflict_columns {
            None => Ok((PRIMARY.to_string(), vec![self.primary_key.to_string()])),
            Some(columns) => {
                let index = self.unique_index_on(columns).ok_or_else(|| {
                    anyhow::anyhow!(
                        "{} has no unique index on ({})",
                        self.name,
                        columns.join(", ")
                    )
                })?;
                Ok((index, columns.iter().map(|c| c.to_string()).collect()))
            }
        }
    }

    /// The conflict clause: the update of `update_columns` (never the
    /// primary key or a conflict column) and `updated`, or nothing.
    fn on_conflict(
        &self,
        insert: Insert,
        target: &str,
        conflict_columns: &[String],
        update_columns: &[String],
    ) -> Insert {
        if update_columns.is_empty() {
            return insert.on_conflict_do_nothing_on(target);
        }
        let rewritten: Vec<&String> = update_columns
            .iter()
            .filter(|column| {
                column.as_str() != self.primary_key
                    && !conflict_columns.contains(column)
                    && column.as_str() != "updated"
            })
            .collect();
        let mut insert = insert.on_conflict_update(target).update_excluded(rewritten);
        if self.column("updated").is_some() {
            insert = insert.update("updated", now());
        }
        insert
    }

    /// Inserts a row or, on a primary-key conflict, updates `update_columns`
    /// (by default every column `data` carries). Returns the whole row.
    /// `conflict_columns` finds the existing row by another unique key than
    /// the primary key: the columns of a unique index the table declares.
    pub async fn upsert(
        &self,
        data: &QueryData,
        update_columns: Option<&[&str]>,
        client: Option<&dyn Executor>,
        conflict_columns: Option<&[&str]>,
    ) -> anyhow::Result<Option<Obj>> {
        self.assert_simple_primary_key("upsert")?;
        let writable: Vec<String> = data
            .keys()
            .filter(|key| key.as_str() != self.primary_key)
            .cloned()
            .collect();
        let update_columns: Vec<String> = match update_columns {
            Some(columns) => columns
                .iter()
                .filter(|c| writable.iter().any(|w| w == *c))
                .map(|c| c.to_string())
                .collect(),
            None => writable,
        };
        let (target, conflict) = self.conflict_target(conflict_columns)?;
        let insert = self
            .on_conflict(
                self.insert_statement(data)?,
                &target,
                &conflict,
                &update_columns,
            )
            .returning(self.columns());
        let result = or_pool(client).insert(insert).await?;
        Ok(result.rows.into_iter().next())
    }

    /// Upserts many rows in one round trip per distinct set of columns. Of
    /// rows sharing a primary key, the last wins.
    pub async fn upsert_many(
        &self,
        rows: &[QueryData],
        update_columns: Option<&[&str]>,
        client: Option<&dyn Executor>,
    ) -> anyhow::Result<Vec<Obj>> {
        self.assert_simple_primary_key("upsertMany")?;
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        // A JS Map keeps a key's first position and its last value.
        let mut deduped: indexmap::IndexMap<String, &QueryData> = indexmap::IndexMap::new();
        for row in rows {
            let key = row
                .get(self.primary_key)
                .map(crate::js::json_stringify)
                .unwrap_or_else(|| "undefined".to_string());
            deduped.insert(key, row);
        }
        let mut groups: indexmap::IndexMap<String, Vec<&QueryData>> = indexmap::IndexMap::new();
        for row in deduped.values() {
            let mut defined: Vec<&String> = row.keys().collect();
            defined.sort();
            let signature = defined
                .iter()
                .map(|k| k.as_str())
                .collect::<Vec<_>>()
                .join(",");
            groups.entry(signature).or_default().push(*row);
        }
        let executor = or_pool(client);
        let primary = [self.primary_key.to_string()];
        let mut upserted = Vec::new();
        for (signature, group) in &groups {
            let writable: Vec<&str> = signature
                .split(',')
                .filter(|column| *column != self.primary_key && !column.is_empty())
                .collect();
            let update: Vec<String> = match update_columns {
                Some(columns) => columns
                    .iter()
                    .filter(|c| writable.contains(c))
                    .map(|c| c.to_string())
                    .collect(),
                None => writable.iter().map(|c| c.to_string()).collect(),
            };
            let Some(first) = group.first() else { continue };
            let columns: Vec<&String> = first.keys().collect();
            let stamp = !first.contains_key("updated") && self.column("updated").is_some();
            let mut names: Vec<&str> = Vec::new();
            if stamp {
                names.push("updated");
            }
            names.extend(columns.iter().map(|c| c.as_str()));
            let mut insert = Insert::into(self.name).columns(names);
            for row in group {
                let mut values: Vec<Expr> = Vec::with_capacity(columns.len() + 1);
                if stamp {
                    values.push(now());
                }
                for column in &columns {
                    values.push(val(
                        self.value(column, row.get(*column).unwrap_or(&Json::Null))?
                    ));
                }
                insert = insert.values(values);
            }
            let insert = self
                .on_conflict(insert, PRIMARY, &primary, &update)
                .returning(self.columns());
            let result = executor.insert(insert).await?;
            upserted.extend(result.rows);
        }
        Ok(upserted)
    }

    /// Marks rows deleted: `is_deleted` true, `updated` now.
    fn soft_delete_of(&self, rows: Query) -> Update {
        Update::rows(rows)
            .set("is_deleted", true)
            .set("updated", now())
    }

    /// The owner condition of a bulk write, its sharing group read through `executor`.
    async fn owner_conditions(
        &self,
        filters: &[(&str, Filter)],
        executor: &dyn Executor,
    ) -> anyhow::Result<Vec<Expr>> {
        let viewers = SharingGroups::viewers(filters.iter().map(|(_, filter)| filter));
        let groups = SharingGroups::resolve(executor, viewers).await?;
        filters
            .iter()
            .map(|(column, filter)| {
                self.condition_in(column, filter, &groups, NullMatches::Nothing)
            })
            .collect()
    }

    pub async fn soft_delete(
        &self,
        primary_key_value: &Json,
        owner: Option<Filter>,
    ) -> anyhow::Result<bool> {
        self.assert_simple_primary_key("softDelete")?;
        let mut update = Update::table(self.name)
            .key([self.key_of(primary_key_value)?])
            .set("is_deleted", true)
            .set("updated", now());
        if let Some(owner) = &owner {
            update = update.filter(condition_with(
                "user_id",
                owner,
                self.column_type("user_id").as_ref(),
                None,
                NullMatches::Nothing,
            )?);
        }
        let result = pool().update(update.returning([self.primary_key])).await?;
        Ok(result.row_count.unwrap_or(0) > 0)
    }

    pub async fn query_by_ids(
        &self,
        ids: &[Json],
        additional_filters: &[(&str, Filter)],
    ) -> anyhow::Result<Vec<Row>> {
        self.assert_simple_primary_key("queryByIds")?;
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut query = Query::table(self.name)
            .keys(self.keys_of(ids)?)
            .columns(self.columns());
        if self.supports_soft_delete {
            query = query.filter(live());
        }
        for condition in self.owner_conditions(additional_filters, pool()).await? {
            query = query.filter(condition);
        }
        let result = pool().query(query).await?;
        self.validate_all(result.rows)
    }

    pub async fn bulk_soft_delete(
        &self,
        ids: &[Json],
        additional_filters: &[(&str, Filter)],
        client: Option<&dyn Executor>,
    ) -> anyhow::Result<u64> {
        self.assert_simple_primary_key("bulkSoftDelete")?;
        if ids.is_empty() {
            return Ok(0);
        }
        let executor = or_pool(client);
        let mut rows = Query::table(self.name).keys(self.keys_of(ids)?);
        for condition in self.owner_conditions(additional_filters, executor).await? {
            rows = rows.filter(condition);
        }
        let result = executor.update(self.soft_delete_of(rows)).await?;
        Ok(result.row_count.unwrap_or(0))
    }

    /// Soft-deletes the rows whose `column` equals `column_value`, or is any
    /// of it when it is an array (an empty array deletes nothing).
    pub async fn bulk_soft_delete_by_column(
        &self,
        column: &str,
        column_value: &Json,
        owner: Option<Filter>,
        client: Option<&dyn Executor>,
    ) -> anyhow::Result<u64> {
        self.assert_simple_primary_key("bulkSoftDeleteByColumn")?;
        let predicate = match column_value {
            Json::Array(items) if items.is_empty() => return Ok(0),
            Json::Array(items) => self.in_list(column, items)?,
            value => col(column).eq(val(self.value(column, value)?)),
        };
        let executor = or_pool(client);
        let mut rows = Query::table(self.name).planned().filter(predicate);
        if let Some(owner) = owner {
            for condition in self
                .owner_conditions(&[("user_id", owner)], executor)
                .await?
            {
                rows = rows.filter(condition);
            }
        }
        let result = executor.update(self.soft_delete_of(rows)).await?;
        Ok(result.row_count.unwrap_or(0))
    }

    /// Sets each column in `columns` to `NULL` (and stamps `updated`) on live
    /// rows whose `match_column` is one of `match_values` within `owner`.
    pub async fn bulk_clear_columns_by_column(
        &self,
        match_column: &str,
        match_values: &[Json],
        columns: &[&str],
        owner: Option<Filter>,
        client: Option<&dyn Executor>,
    ) -> anyhow::Result<u64> {
        self.assert_simple_primary_key("bulkClearColumnsByColumn")?;
        if match_values.is_empty() || columns.is_empty() {
            return Ok(0);
        }
        let predicate = self.in_list(match_column, match_values)?;
        let executor = or_pool(client);
        let mut rows = Query::table(self.name).planned().filter(predicate);
        if self.supports_soft_delete {
            rows = rows.filter(live());
        }
        if let Some(owner) = owner {
            for condition in self
                .owner_conditions(&[("user_id", owner)], executor)
                .await?
            {
                rows = rows.filter(condition);
            }
        }
        let mut update = Update::rows(rows);
        for &column in columns {
            update = update.set(column, val(Value::Null));
        }
        if self.supports_soft_delete {
            update = update.set("updated", now());
        }
        let result = executor.update(update).await?;
        Ok(result.row_count.unwrap_or(0))
    }

    /// Soft-deletes rows whose `column` matches a row of `source_table`
    /// selected by `match_column` being one of `match_values`. The related
    /// values are read first, through the same executor.
    #[allow(clippy::too_many_arguments)]
    pub async fn bulk_soft_delete_by_related_column(
        &self,
        column: &str,
        source_table: &str,
        select_column: &str,
        match_column: &str,
        match_values: &[Json],
        owner: Option<Filter>,
        client: Option<&dyn Executor>,
    ) -> anyhow::Result<u64> {
        self.assert_simple_primary_key("bulkSoftDeleteByRelatedColumn")?;
        if match_values.is_empty() {
            return Ok(0);
        }
        let executor = or_pool(client);
        let source = super::table_named(source_table)
            .ok_or_else(|| anyhow::anyhow!("no table {source_table}"))?;
        let related = Query::table(source_table)
            .planned()
            .filter(source.in_list(match_column, match_values)?)
            .select(select_column, col(select_column));
        let related: Vec<Json> = executor
            .query(related)
            .await?
            .rows
            .into_iter()
            .filter_map(|mut row| row.remove(select_column))
            .filter(|v| !v.is_null())
            .collect();
        if related.is_empty() {
            return Ok(0);
        }
        let mut rows = Query::table(self.name)
            .planned()
            .filter(self.in_list(column, &related)?);
        if let Some(owner) = owner {
            for condition in self
                .owner_conditions(&[("user_id", owner)], executor)
                .await?
            {
                rows = rows.filter(condition);
            }
        }
        let result = executor.update(self.soft_delete_of(rows)).await?;
        Ok(result.row_count.unwrap_or(0))
    }

    pub async fn hard_delete(&self, primary_key_value: &Json) -> anyhow::Result<bool> {
        self.assert_simple_primary_key("hardDelete")?;
        let result = pool()
            .delete(Delete::from(self.name).key([self.key_of(primary_key_value)?]))
            .await?;
        Ok(result.row_count.unwrap_or(0) > 0)
    }

    /// Deletes the rows with these ids that `filters` also match (`null`
    /// matches `IS NULL`); returns how many it deleted.
    pub async fn bulk_hard_delete(&self, ids: &[Json], filters: Filters) -> anyhow::Result<u64> {
        self.assert_simple_primary_key("bulkHardDelete")?;
        if ids.is_empty() {
            return Ok(0);
        }
        let mut rows = Query::table(self.name).keys(self.keys_of(ids)?);
        for (column, filter) in &filters {
            rows = rows.filter(self.condition(column, filter)?);
        }
        let result = pool().delete(Delete::rows(rows)).await?;
        Ok(result.row_count.unwrap_or(0))
    }

    pub async fn hard_delete_by_column(
        &self,
        column: &str,
        column_value: &Json,
    ) -> anyhow::Result<u64> {
        self.assert_simple_primary_key("hardDeleteByColumn")?;
        let rows = Query::table(self.name)
            .planned()
            .filter(col(column).eq(val(self.value(column, column_value)?)));
        let result = pool().delete(Delete::rows(rows)).await?;
        Ok(result.row_count.unwrap_or(0))
    }

    /// Deletes the rows where `column <operator> value` that `filters` also
    /// match (`null` matches `IS NULL`); `operator` is one of `= <= >= < > !=`.
    pub async fn delete_by_condition(
        &self,
        column: &str,
        operator: &str,
        value: &Json,
        filters: Filters,
    ) -> anyhow::Result<u64> {
        self.assert_simple_primary_key("deleteByCondition")?;
        let mut rows = Query::table(self.name)
            .planned()
            .filter(compare(column, operator, self.value(column, value)?)?);
        for (filter_column, filter) in &filters {
            rows = rows.filter(self.condition(filter_column, filter)?);
        }
        let result = pool().delete(Delete::rows(rows)).await?;
        Ok(result.row_count.unwrap_or(0))
    }

    /// How many rows `filters` match (`null` matches `IS NULL`), deleted ones
    /// left out where the table soft-deletes.
    pub async fn count(&self, filters: Filters) -> anyhow::Result<u64> {
        let mut query = Query::table(self.name).planned();
        for (column, filter) in &filters {
            query = query.filter(self.condition(column, filter)?);
        }
        if self.supports_soft_delete {
            query = query.filter(live());
        }
        let result = pool().query(query.select("n", count())).await?;
        let counted = result.rows.first().and_then(|row| row.get("n")).and_then(|n| n.as_f64());
        Ok(counted.unwrap_or(0.0) as u64)
    }
}

/// Reads a string column of a validated row; empty when absent or null.
pub fn str_of<'a>(row: &'a Obj, column: &str) -> &'a str {
    row.get(column).and_then(|v| v.as_str()).unwrap_or("")
}

/// A column of a row as an owned value; `null` when absent.
pub fn value_of(row: &Obj, column: &str) -> Json {
    row.get(column).cloned().unwrap_or(Json::Null)
}
