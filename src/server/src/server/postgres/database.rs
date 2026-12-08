//! The generic pieces statements are made of: filters, the live-row
//! predicate, sharing groups, search options and write results. A column's
//! value is a JSON value; a key absent from the data is `undefined` and is
//! skipped, `null` is written (or matched with `is_null`).
//!
//! What replaced the SQL-carrying items of the Postgres version:
//!
//! - `SOFT_DELETE_CONDITION` → [`live()`] (and [`live_in`] for a joined alias);
//! - `SHARING_USER_IDS` / `shared_with_sql(column, "$N")` → [`shared_with_expr`]
//!   (one statement, a subquery: right where the statement already reaches its
//!   rows by key) or [`sharing_ids`] then `col(column).in_list(ids)` (two
//!   round trips, but the owner column's index is used);
//! - `sharing_lock_key_sql`, `SHARING_MEMBERSHIP_LOCK_KEY` → nothing: an
//!   exclusive transaction is the database's only writer, so work that took
//!   those advisory locks needs none;
//! - `equality_condition` → [`condition`];
//! - `PreparedQuery`, `build_select_with_filters` → `Table::select`, a client
//!   `Query`; `build_insert`, `build_update`, `build_upsert`,
//!   `build_upsert_many`, `build_soft_delete`, `UpdateOptions` →
//!   `Table::insert_statement`, `Table::update_statement`, … (client
//!   builders), see `models/base.rs`;
//! - `build_create_table`, `build_create_index`, `build_select_duplicate_keys`
//!   → `schema.rs`.

use std::collections::HashMap;

use hoie::{col, list, list_of, val, Expr, KeyRange, Order, Query, Type, Value};
use hoie_database_client as hoie;

use crate::js::{Json, Obj};
use crate::server::postgres::client::{to_value, to_value_as_given, Executor};

/// Column values keyed by column name, in insertion order.
pub type QueryData = Obj;

/// The rows not soft-deleted: `is_deleted IS NULL OR is_deleted = FALSE`.
pub fn live() -> Expr {
    col("is_deleted").is_null().or(col("is_deleted").eq(false))
}

/// [`live()`] for the rows of a joined table, by its alias.
pub fn live_in(alias: &str) -> Expr {
    let column = format!("{alias}.is_deleted");
    col(&column).is_null().or(col(&column).eq(false))
}

/// A filter value: `Value(null)` matches `IS NULL`, `IsNotNull` matches `IS NOT NULL`.
#[derive(Clone, Debug)]
pub enum Filter {
    Value(Json),
    IsNotNull,
    /// On an owner column: the rows of this user (by id) and of everyone
    /// they share data with.
    SharedWith(String),
    /// A value a request carried, compared as Postgres compared it (see
    /// `to_value_as_given`): a number against a text key fails the read.
    AsGiven(Json),
}

impl<T: Into<Json>> From<T> for Filter {
    fn from(value: T) -> Self {
        Filter::Value(value.into())
    }
}

/// The filter that matches the rows of `user` and of everyone they share data with:
/// `table.query(filters! { "user_id" => shared_with(user) }, …)`.
pub fn shared_with(user: &crate::server::postgres::models::MaskedUser) -> Filter {
    Filter::SharedWith(user.user_id.clone())
}

fn viewer_value(viewer: &str) -> anyhow::Result<Value> {
    to_value(&Json::String(viewer.to_string()), Some(&Type::Uuid))
}

/// The list of `viewer` and everyone in their sharing group, as one
/// expression (the `sharing_user_ids(viewer)` SQL function it replaces):
/// the group's other members, then `viewer`. An error when `viewer` is not a
/// uuid, as Postgres refused one.
///
/// A subquery in a filter makes the server read the table whole unless the
/// statement names its rows by key or index (`Update::table(t).key(…)`): to
/// find rows by their owner, resolve the group first with [`sharing_ids`].
pub fn sharing_user_ids(viewer: &str) -> anyhow::Result<Expr> {
    let viewer = viewer_value(viewer)?;
    let peers = Query::table("sharing_members")
        .alias("own")
        .key([val(viewer.clone())])
        .join(
            Query::table("sharing_members")
                .alias("peer")
                .index(
                    "idx_sharing_members_group_id",
                    KeyRange::eq([col("own.group_id")]),
                )
                .filter(col("peer.user_id").ne(val(viewer.clone()))),
        )
        .select("user_id", col("peer.user_id"));
    Ok(list_of(peers).list_concat(list([val(viewer)])))
}

/// `<column> is one of sharing_user_ids(viewer)`, in one statement.
pub fn shared_with_expr(column: &str, viewer: &str) -> anyhow::Result<Expr> {
    Ok(col(column).in_list(sharing_user_ids(viewer)?))
}

async fn sharing_values(executor: &dyn Executor, viewer: &str) -> anyhow::Result<Vec<Value>> {
    let viewer_value = viewer_value(viewer)?;
    let peers = Query::table("sharing_members")
        .alias("own")
        .key([val(viewer_value.clone())])
        .join(
            Query::table("sharing_members")
                .alias("peer")
                .index(
                    "idx_sharing_members_group_id",
                    KeyRange::eq([col("own.group_id")]),
                )
                .filter(col("peer.user_id").ne(val(viewer_value.clone()))),
        )
        .select("user_id", col("peer.user_id"));
    let rows = executor.query(peers).await?.rows;
    let mut ids: Vec<Value> = Vec::with_capacity(rows.len() + 1);
    for row in rows {
        if let Some(id) = row.get("user_id") {
            ids.push(to_value(id, Some(&Type::Uuid))?);
        }
    }
    ids.push(viewer_value);
    Ok(ids)
}

/// `viewer` and everyone in their sharing group, read now through
/// `executor`: the group's other members, then `viewer`. Match an owner
/// column with `col(column).in_list(ids)` (strings are written as the
/// column's type, see `Table::value`).
pub async fn sharing_ids(executor: &dyn Executor, viewer: &str) -> anyhow::Result<Vec<Json>> {
    let ids = sharing_values(executor, viewer).await?;
    Ok(ids
        .into_iter()
        .map(crate::server::postgres::client::to_json)
        .collect())
}

/// The sharing groups of the viewers a statement's filters name, read once
/// before the statement is built.
#[derive(Default)]
pub struct SharingGroups(HashMap<String, Vec<Value>>);

impl SharingGroups {
    /// The viewers the [`Filter::SharedWith`] among `filters` name.
    pub fn viewers<'a>(filters: impl IntoIterator<Item = &'a Filter>) -> Vec<String> {
        let mut viewers: Vec<String> = Vec::new();
        for filter in filters {
            if let Filter::SharedWith(viewer) = filter {
                if !viewers.contains(viewer) {
                    viewers.push(viewer.clone());
                }
            }
        }
        viewers
    }

    /// Reads the group of each viewer (see [`SharingGroups::viewers`]).
    pub async fn resolve(executor: &dyn Executor, viewers: Vec<String>) -> anyhow::Result<Self> {
        let mut groups = HashMap::new();
        for viewer in viewers {
            let ids = sharing_values(executor, &viewer).await?;
            groups.insert(viewer, ids);
        }
        Ok(SharingGroups(groups))
    }

    fn get(&self, viewer: &str) -> Option<&Vec<Value>> {
        self.0.get(viewer)
    }
}

/// How a `Filter::Value(null)` matches.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum NullMatches {
    /// `column IS NULL`: the search filters, an update's extra conditions.
    IsNull,
    /// `column = NULL`, which matches no row: the extra filters of the bulk
    /// writes and of `soft_delete`, which bound `= $N` whatever the value.
    Nothing,
}

/// The condition a filter on `column` (of type `ty`, when known) becomes:
/// `= value`, `IS NULL` for `Value(null)`, `IS NOT NULL`, or the sharing
/// group (resolved in `groups` when there, else as a subquery).
pub fn condition_with(
    column: &str,
    filter: &Filter,
    ty: Option<&Type>,
    groups: Option<&SharingGroups>,
    nulls: NullMatches,
) -> anyhow::Result<Expr> {
    Ok(match filter {
        Filter::IsNotNull => col(column).is_not_null(),
        Filter::Value(Json::Null) if nulls == NullMatches::IsNull => col(column).is_null(),
        Filter::Value(value) => col(column).eq(val(to_value(value, ty)?)),
        Filter::AsGiven(value) => col(column).eq(val(to_value_as_given(value, ty)?)),
        Filter::SharedWith(viewer) => match groups.and_then(|groups| groups.get(viewer)) {
            Some(ids) => {
                let ids: Vec<Value> = match ty {
                    Some(Type::Uuid) | None => ids.clone(),
                    Some(other) => ids
                        .iter()
                        .map(|id| id.clone().coerce(other))
                        .collect::<Result<_, _>>()
                        .map_err(anyhow::Error::from)?,
                };
                col(column).in_list(val(Value::List(ids)))
            }
            None => shared_with_expr(column, viewer)?,
        },
    })
}

/// [`condition_with`] for a filter in a search: `null` matches `IS NULL`,
/// a sharing group is a subquery.
pub fn condition(column: &str, filter: &Filter, ty: Option<&Type>) -> anyhow::Result<Expr> {
    condition_with(column, filter, ty, None, NullMatches::IsNull)
}

/// Equality filters in order: `(column, filter)`.
pub type Filters = Vec<(String, Filter)>;

/// Builds [`Filters`] from `"column" => value` pairs; a value is anything
/// `Into<Json>`, or `Filter::IsNotNull`.
///
/// ```ignore
/// let filters = filters! { "user_id" => user_id, "merchant_name" => Filter::IsNotNull };
/// ```
#[macro_export]
macro_rules! filters {
    ($($column:expr => $value:expr),* $(,)?) => {{
        let list: $crate::server::postgres::database::Filters =
            vec![$( ($column.to_string(), $crate::server::postgres::database::Filter::from($value)) ),*];
        list
    }};
}

/// Filters from an object: every present key is an equality (or `IS NULL`) filter.
pub fn filters_from(data: &Obj) -> Filters {
    data.iter()
        .map(|(key, value)| (key.clone(), Filter::Value(value.clone())))
        .collect()
}

/// Extra condition ANDed into an update's filter (`Value(null)` is `IS NULL`).
#[derive(Clone, Debug)]
pub struct AdditionalWhere {
    pub column: String,
    pub value: Filter,
}

impl AdditionalWhere {
    pub fn new(column: &str, value: impl Into<Filter>) -> Self {
        AdditionalWhere {
            column: column.to_string(),
            value: value.into(),
        }
    }
}

/// `ORDER BY` text as orders: `"date DESC, transaction_id"`. Only column
/// names, each optionally followed by `ASC` or `DESC`.
pub fn parse_order_by(text: &str) -> anyhow::Result<Vec<Order>> {
    let mut orders = Vec::new();
    for part in text.split(',') {
        let words: Vec<&str> = part.split_whitespace().collect();
        let (column, direction) = match words.as_slice() {
            [column] => (*column, "ASC"),
            [column, direction] => (*column, *direction),
            _ => anyhow::bail!("unsupported order: {part:?}"),
        };
        if !column
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
            || column.is_empty()
        {
            anyhow::bail!("unsupported order: {part:?}");
        }
        orders.push(match direction.to_ascii_uppercase().as_str() {
            "ASC" => col(column).asc(),
            "DESC" => col(column).desc(),
            _ => anyhow::bail!("unsupported order: {part:?}"),
        });
    }
    Ok(orders)
}

#[derive(Clone, Debug, Default)]
pub struct DateRange {
    pub column: String,
    /// `YYYY-MM-DD` (or any text that reads as the column's type).
    pub start: Option<String>,
    pub end: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct SearchFilters {
    /// The owner filter: a user id (a falsy one, like an empty one, adds no
    /// condition) or [`shared_with`] a user.
    pub user_id: Option<Filter>,
    pub primary_key: Option<(String, Json)>,
    pub filters: Filters,
    /// `column IN (…)`; an empty list is skipped.
    pub in_filters: Vec<(String, Vec<Json>)>,
    pub date_range: Option<DateRange>,
    /// `None` takes the default: exclude soft-deleted rows.
    pub exclude_deleted: Option<bool>,
    /// `lower(column) = lower(value)`.
    pub equals_ignoring_case: Option<(String, String)>,
    /// Keyset pagination: only rows whose `column` sorts after `value`.
    pub after: Option<(String, Json)>,
    /// Column names, each optionally followed by `ASC` or `DESC`, separated by commas.
    pub order_by: Option<String>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

/// What a repository write reports: the row's id and an HTTP-like status.
#[derive(Clone, Debug)]
pub struct UpsertResult {
    pub id: String,
    pub status: u16,
}

impl UpsertResult {
    pub fn to_json(&self) -> Json {
        serde_json::json!({ "update": { "_id": self.id }, "status": self.status })
    }
}

pub fn success_result(id: &str, row_count: Option<u64>) -> UpsertResult {
    UpsertResult {
        id: id.to_string(),
        status: if row_count.unwrap_or(0) > 0 { 200 } else { 404 },
    }
}

pub fn error_result(id: &str) -> UpsertResult {
    UpsertResult {
        id: id.to_string(),
        status: 500,
    }
}

/// The write was refused because the request named a row the caller can't use.
pub fn refused_result(id: &str) -> UpsertResult {
    UpsertResult {
        id: id.to_string(),
        status: 422,
    }
}

pub fn no_change_result(id: &str) -> UpsertResult {
    UpsertResult {
        id: id.to_string(),
        status: 304,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_an_order_of_columns() {
        let orders = parse_order_by("snapshot_date DESC, snapshot_id").unwrap();
        assert_eq!(orders.len(), 2);
        assert!(orders[0].desc && !orders[1].desc);
        assert!(parse_order_by("lower(name)").is_err());
        assert!(parse_order_by("a SIDEWAYS").is_err());
    }

    #[test]
    fn a_null_filter_matches_is_null_or_nothing() {
        let is_null = condition("revoked_at", &Filter::Value(Json::Null), None).unwrap();
        assert_eq!(is_null, col("revoked_at").is_null());
        let nothing = condition_with(
            "user_id",
            &Filter::Value(Json::Null),
            None,
            None,
            NullMatches::Nothing,
        )
        .unwrap();
        assert_eq!(nothing, col("user_id").eq(val(Value::Null)));
    }

    #[test]
    fn a_sharing_group_needs_a_uuid() {
        assert!(sharing_user_ids("not-a-uuid").is_err());
        assert!(sharing_user_ids("00000000-0000-0000-0000-000000000001").is_ok());
    }
}
