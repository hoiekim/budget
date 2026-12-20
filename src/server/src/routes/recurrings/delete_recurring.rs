//! `DELETE /recurrings`.

use crate::server::database::models::recurring;
use crate::server::database::repositories::recurrings::{
    dismiss_recurring, remove_from_recurring, RecurringConfirmResult,
};
use crate::server::database::repositories::sharing::get_row_owner;
use crate::server::route::{ApiResponse, Ctx, HandlerResult, Route};
use crate::server::validation::{require_query_string, validation_error};

use super::post_recurring::with_recurring;

/// `DELETE /recurrings?id=<recurring_id>`: the user's "this isn't right"
/// action on a suggested-or-confirmed recurring. Goes through
/// `dismiss_recurring`, which sets `status='dismissed'` (not
/// `is_deleted=TRUE`): the engine remembers the dismissal and won't re-suggest
/// THIS merchant group, but the transactions stay eligible for other
/// recurrings. Soft-deletion is reserved for the system cascade (when every
/// member transaction is removed).
///
/// `DELETE /recurrings?id=<recurring_id>&transaction_id=<transaction_id>`:
/// takes that one transaction out of the recurring ("Mark as Non-Recurring"
/// on a transaction's detail page) through `remove_from_recurring`, leaving
/// the rest of the group as it is. Answers `{ recurring_id, recurring }`,
/// without `recurring` when it no longer reads back: the transaction was its
/// last live member, and the recurring was dismissed with it.
async fn dismiss_recurring_route(ctx: &mut Ctx) -> HandlerResult {
    let Some(user) = ctx.user().cloned() else {
        return Ok(ApiResponse::failed("Request user is not authenticated.").into());
    };

    let id = match require_query_string(&ctx.req, "id") {
        Ok(id) => id,
        Err(message) => return Ok(validation_error(message).into()),
    };
    // Present but empty is refused, not read as absent: that would dismiss
    // the whole recurring in place of taking one transaction out of it.
    let transaction_id = if ctx.req.query.contains_key("transaction_id") {
        match require_query_string(&ctx.req, "transaction_id") {
            Ok(transaction_id) => Some(transaction_id),
            Err(message) => return Ok(validation_error(message).into()),
        }
    } else {
        None
    };

    let owner = get_row_owner(&user, &recurring::TABLE, &id).await?.unwrap_or(user);
    if let Some(transaction_id) = transaction_id {
        return Ok(match remove_from_recurring(&owner, &id, &transaction_id).await? {
            RecurringConfirmResult::Ok => with_recurring(&owner, &id).await?,
            RecurringConfirmResult::Failed { error } => ApiResponse::failed(error),
        }
        .into());
    }
    Ok(match dismiss_recurring(&owner, &id).await? {
        RecurringConfirmResult::Ok => ApiResponse::success(),
        RecurringConfirmResult::Failed { error } => ApiResponse::failed(error),
    }
    .into())
}

pub fn routes() -> Vec<Route> {
    vec![crate::route!("DELETE", "/recurrings", dismiss_recurring_route)]
}
