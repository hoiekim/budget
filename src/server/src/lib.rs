//! The budget app's backend: the HTTP API, and the database schema it keeps.
//!
//! - `server/…` holds the libraries the routes are built on
//! - `routes/…` holds the API endpoints
//! - `calculation/…` is the client's calculation library, ported
//! - `common/…` is the part of `src/client/common/…` the server uses
//! - `start.rs` is the HTTP server
//! - `js.rs` holds the JavaScript value semantics the API keeps
//!
//! Where the code keeps JavaScript's semantics, or a wording or an order
//! that looks arbitrary, it does so on purpose: clients and stored data
//! depend on it.

pub mod calculation;
pub mod common;
pub mod js;
pub mod routes;
pub mod server;
pub mod start;
