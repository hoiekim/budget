//! The server-sent event stream.

pub mod get_events;

use crate::server::route::Route;

pub fn routes() -> Vec<Route> {
    let mut routes = Vec::new();
    routes.extend(get_events::routes());
    routes
}
