//! The budget app's backend: the HTTP API, and the PostgreSQL schema it keeps.
//!
//! - `server/…` holds the libraries the routes are built on
//! - `routes/…` holds the API endpoints
//! - `common/…` is the part of `src/client/common/…` the server uses
//! - `start.rs` is the HTTP server
//! - `js.rs` holds the JavaScript value semantics the API keeps
//!
//! The crate is a port of the app's former TypeScript server (Bun), which
//! the repository's history holds. Comments that compare with "the
//! TypeScript" or with Bun name what that server did, which this one keeps
//! doing so that clients and stored data see no difference.

pub mod common;
pub mod js;
pub mod routes;
pub mod server;
pub mod start;
