//! The data layer, on hoie-database.

pub mod client;
#[allow(clippy::module_inception)]
pub mod database;
pub mod initialize;
pub mod models;
pub mod repositories;
pub mod schema;

pub use client::{
    or_pool, pool, sqlstate, with_transaction, DbError, Executor, Pool, QueryResult, Statement, Tx,
};
pub use database::*;
pub use initialize::{initialize_database, VERSION};
