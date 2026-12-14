//! A change to one transaction, as `POST /transaction` makes it and the MCP
//! connector's `update_transaction` tool does: the label's category
//! confidence is inferred, the update is scoped to the user's group, and a
//! category change is mirrored into the rejected categories afterwards.

use crate::js::{Json, Obj};
use crate::server::infer_label_confidence::infer_label_confidence;
use crate::server::logger;
use crate::server::postgres::models::MaskedUser;
use crate::server::postgres::repositories::transactions::update_transactions;
use crate::server::postgres::UpsertResult;
use crate::server::record_category_rejection::{get_prev_label, record_category_rejection};

/// Whether a category change is mirrored into the rejected categories after
/// an update that answered `status`: only after one that changed the row. A
/// 304 changed nothing, because no live row the user can see has that id.
fn mirrors(status: u16) -> bool {
    status == 200
}

/// Updates the transaction `body` names by its `transaction_id` with the
/// fields `body` carries. The result is the repository's for that row: 200
/// when it was updated, 304 when no row the user can see has that id, 422
/// when the label names a budget or category the user does not own.
pub async fn update_transaction(user: &MaskedUser, transaction_id: &str, body: &Obj) -> anyhow::Result<Option<UpsertResult>> {
    let transaction = infer_label_confidence(body)?;

    // Read the previous label BEFORE the update. The update overwrites the
    // columns this needs to see (category_id, budget_id,
    // category_confidence), so reading in parallel would race against the
    // write and the mirror could mis-classify the rejection.
    let req_label = transaction.get("label").cloned();
    let will_touch_category = match &req_label {
        Some(Json::Object(label)) => label.contains_key("category_id"),
        _ => false,
    };
    let prev_label =
        if will_touch_category && !transaction_id.is_empty() { Some(get_prev_label(user, transaction_id).await?) } else { None };

    let result = update_transactions(user, std::slice::from_ref(&transaction)).await?.into_iter().next();

    // The rejected_categories mirror runs off the latency path: the answer
    // doesn't depend on whether it succeeds.
    if let (Some(result), Some(prev_label)) = (result.as_ref().filter(|result| mirrors(result.status)), prev_label) {
        if !result.id.is_empty() {
            let user = user.clone();
            let mirrored_id = result.id.clone();
            tokio::spawn(async move {
                if let Err(error) = record_category_rejection(&user, &mirrored_id, req_label.as_ref(), &prev_label).await {
                    logger::warn(
                        "Failed to mirror category change into rejected_categories",
                        Some(&crate::ctx! { "transactionId": mirrored_id }),
                        Some(&error),
                    );
                }
            });
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_update_that_changed_the_row_is_mirrored() {
        assert!(mirrors(200));
        for status in [304, 404, 422, 500] {
            assert!(!mirrors(status), "{status}");
        }
    }
}
