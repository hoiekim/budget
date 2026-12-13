//! `POST /transaction`.

use serde_json::json;

use crate::server::logger;
use crate::server::route::{ApiResponse, Ctx, HandlerResult, Route};
use crate::server::transaction_label::update_transaction;
use crate::server::validation::{
    require_body_object, require_string_field, validate_fields, validation_error, FieldSpec, FieldType, DECIMAL_15_2_MAX,
};

/// Typed fields `transaction::from_json` copies into a row
/// (`models/transaction.rs`). `amount` and `date` are not nullable: `date` is
/// a `DATE NOT NULL` column and the client's `JSONTransaction.amount` is a
/// plain number that downstream arithmetic reads unguarded. The `label.*`
/// fields accept explicit null: that is how the client clears a label.
const TRANSACTION_BODY_SPEC: &[FieldSpec] = &[
    FieldSpec::new("amount", FieldType::Number).max(DECIMAL_15_2_MAX),
    FieldSpec::new("date", FieldType::Date),
    FieldSpec::new("pending", FieldType::Boolean).nullable(),
    FieldSpec::new("label.budget_id", FieldType::Uuid).nullable(),
    FieldSpec::new("label.category_id", FieldType::Uuid).nullable(),
    FieldSpec::new("label.category_confidence", FieldType::Number).nullable(),
];

async fn post_transaction(ctx: &mut Ctx) -> HandlerResult {
    let Some(user) = ctx.session.user.clone() else {
        return Ok(ApiResponse::failed("Request user is not authenticated.").into());
    };

    let body = match require_body_object(&ctx.req) {
        Ok(body) => body.clone(),
        Err(message) => return Ok(validation_error(message).into()),
    };

    let tx_id = match require_string_field(&body, "transaction_id") {
        Ok(id) => id,
        Err(message) => return Ok(validation_error(message).into()),
    };

    if let Err(message) = validate_fields(&body, TRANSACTION_BODY_SPEC) {
        return Ok(validation_error(message).into());
    }

    let updated = async {
        let result = update_transaction(&user, &tx_id, &body).await?;
        if result.as_ref().is_some_and(|result| result.status == 422) {
            return Ok(ApiResponse::failed("Failed to update transaction."));
        }
        let Some(result) = result.filter(|result| result.status < 400) else {
            anyhow::bail!("Database responded with an error.");
        };
        anyhow::Ok(ApiResponse::success_with(json!({ "transaction_id": result.id })))
    };

    match updated.await {
        Ok(response) => Ok(response.into()),
        Err(error) => {
            logger::error("Failed to update transaction", Some(&crate::ctx! { "transactionId": tx_id }), Some(&error));
            Err(error)
        }
    }
}

pub fn routes() -> Vec<Route> {
    vec![crate::route!("POST", "/transaction", post_transaction)]
}
