//! `POST /recurrings`.

use serde_json::json;

use crate::js::{math_round, num, Json, Obj};
use crate::server::recurring_from_transactions::create_from_transactions;
use crate::server::postgres::models::{recurring, transaction, MaskedUser};
use crate::server::postgres::repositories::recurrings::{
    add_to_recurring, confirm_recurring, get_recurrings, rename_recurring, set_recurring_label, set_recurring_splits,
    GetRecurringsOptions, Recurring, RecurringConfirmResult, RecurringResult,
};
use crate::server::postgres::repositories::sharing::get_row_owner;
use crate::server::route::{ApiResponse, Ctx, HandlerResult, Route};
use crate::server::validation::{
    js_trim, require_body_object, validate_fields, validation_error, FieldSpec, FieldType, Validation,
};

const MAX_SPLITS: usize = 20;

const SPLIT_SPEC: [FieldSpec; 3] = [
    FieldSpec::new("amount", FieldType::Number).required(),
    FieldSpec::new("label.budget_id", FieldType::Uuid).nullable(),
    FieldSpec::new("label.category_id", FieldType::Uuid).nullable(),
];

const LABEL_SPEC: [FieldSpec; 2] = [
    FieldSpec::new("label.budget_id", FieldType::Uuid).nullable(),
    FieldSpec::new("label.category_id", FieldType::Uuid).nullable(),
];

/// `value ?? null` for a key of an optional object.
fn or_null(object: Option<&Obj>, key: &str) -> Json {
    object.and_then(|object| object.get(key)).cloned().unwrap_or(Json::Null)
}

/// `{ budget_id, category_id }` from an optional label object, each `?? null`.
fn label_of(label: Option<&Obj>) -> Obj {
    let mut out = Obj::new();
    out.insert("budget_id".into(), or_null(label, "budget_id"));
    out.insert("category_id".into(), or_null(label, "category_id"));
    out
}

/// The body's `splits` as `JSONRecurringSplit`s: amounts rounded to cents,
/// labels filled in with nulls.
fn parse_splits(value: Option<&Json>) -> Validation<Vec<Json>> {
    let Some(Json::Array(items)) = value else { return Err("splits must be an array".to_string()) };
    if items.len() > MAX_SPLITS {
        return Err(format!("A recurring can have at most {MAX_SPLITS} splits"));
    }
    let mut splits = Vec::new();
    for item in items {
        let fields = match item {
            Json::Object(fields) => fields,
            // An array passes as an object, and then has no fields to check.
            Json::Array(_) => return Err("Field amount must be an object".to_string()),
            _ => return Err("Each split must be an object".to_string()),
        };
        validate_fields(fields, &SPLIT_SPEC)?;
        let amount = fields.get("amount").and_then(Json::as_f64).unwrap_or(f64::NAN);
        let label = fields.get("label").and_then(Json::as_object);
        let cents = math_round(amount * 100.0) / 100.0;
        if cents <= 0.0 {
            return Err("Each split amount must be positive".to_string());
        }
        let mut split = Obj::new();
        split.insert("amount".into(), num(cents));
        split.insert("label".into(), Json::Object(label_of(label)));
        splits.push(Json::Object(split));
    }
    Ok(splits)
}

/// The recurring as it now stands, members' labels included, for the writing
/// tab to apply directly (it filters out its own realtime event).
async fn read_back(user: &MaskedUser, recurring_id: &str) -> anyhow::Result<Option<Recurring>> {
    let recurrings = get_recurrings(
        user,
        GetRecurringsOptions { recurring_ids: Some(vec![recurring_id.to_string()]), ..Default::default() },
    )
    .await?;
    Ok(recurrings.into_iter().next())
}

/// `{ recurring_id, recurring }`, without `recurring` when it no longer reads back.
pub(super) async fn with_recurring(user: &MaskedUser, recurring_id: &str) -> anyhow::Result<ApiResponse> {
    let mut body = Obj::new();
    body.insert("recurring_id".into(), json!(recurring_id));
    if let Some(recurring) = read_back(user, recurring_id).await? {
        body.insert("recurring".into(), recurring);
    }
    Ok(ApiResponse::success_with(Json::Object(body)))
}

/// The string ids among `ids`.
fn string_ids(ids: &[Json]) -> Vec<String> {
    ids.iter().filter_map(|id| id.as_str().map(str::to_string)).collect()
}

/// Works on a recurring (`recurring_id`, with `transaction_ids`,
/// `merchant_name`, `splits` or `label`, or alone to confirm it), or creates
/// one from `transaction_ids`.
async fn post_recurring(ctx: &mut Ctx) -> HandlerResult {
    let Some(requester) = ctx.user().cloned() else {
        return Ok(ApiResponse::failed("Request user is not authenticated.").into());
    };

    let body = match require_body_object(&ctx.req) {
        Ok(body) => body.clone(),
        Err(message) => return Ok(validation_error(message).into()),
    };

    // A recurring belongs to the owner of its transactions, and the detection
    // job reads and locks it under that owner. A request from someone sharing
    // data with the owner is carried out as the owner; an id outside the
    // requester's reach stays the requester's, and is then not found.
    let anchor = match (body.get("recurring_id"), body.get("transaction_ids")) {
        (Some(Json::String(recurring_id)), _) => get_row_owner(&requester, &recurring::TABLE, recurring_id).await?,
        (_, Some(Json::Array(ids))) => match ids.first() {
            Some(Json::String(first)) => get_row_owner(&requester, &transaction::TABLE, first).await?,
            _ => None,
        },
        _ => None,
    };
    let user = anchor.unwrap_or(requester);

    // With recurring_id and transaction_ids, add those transactions to the
    // existing recurring (the detail page's "add to recurring" affordance);
    // with merchant_name, rename it; with label, set its default
    // budget/category; with splits, set the splits its joining charges take.
    // With recurring_id alone, confirm a suggested recurring.
    if let Some(Json::String(recurring_id)) = body.get("recurring_id") {
        if let Some(Json::Array(ids)) = body.get("transaction_ids") {
            let transaction_ids = string_ids(ids);
            return Ok(match add_to_recurring(&user, recurring_id, &transaction_ids).await? {
                RecurringResult::Ok { .. } => with_recurring(&user, recurring_id).await?,
                RecurringResult::Failed { error } => ApiResponse::failed(error),
            }
            .into());
        }
        if let Some(merchant_name) = body.get("merchant_name") {
            let name = match merchant_name {
                Json::String(name) => js_trim(name),
                _ => "",
            };
            if name.is_empty() {
                return Ok(validation_error("merchant_name must be a non-empty string").into());
            }
            return Ok(match rename_recurring(&user, recurring_id, name).await? {
                RecurringConfirmResult::Ok => ApiResponse::success_with(json!({ "recurring_id": recurring_id })),
                RecurringConfirmResult::Failed { error } => ApiResponse::failed(error),
            }
            .into());
        }
        if body.contains_key("splits") {
            let splits = match parse_splits(body.get("splits")) {
                Ok(splits) => splits,
                Err(message) => return Ok(validation_error(message).into()),
            };
            return Ok(match set_recurring_splits(&user, recurring_id, &splits).await? {
                RecurringConfirmResult::Ok => with_recurring(&user, recurring_id).await?,
                RecurringConfirmResult::Failed { error } => ApiResponse::failed(error),
            }
            .into());
        }
        if body.contains_key("label") {
            if let Err(message) = validate_fields(&body, &LABEL_SPEC) {
                return Ok(validation_error(message).into());
            }
            let label = match body.get("label") {
                Some(Json::Object(label)) => label,
                _ => return Ok(validation_error("label must be an object").into()),
            };
            return Ok(match set_recurring_label(&user, recurring_id, &label_of(Some(label))).await? {
                RecurringConfirmResult::Ok => with_recurring(&user, recurring_id).await?,
                RecurringConfirmResult::Failed { error } => ApiResponse::failed(error),
            }
            .into());
        }
        return Ok(match confirm_recurring(&user, recurring_id).await? {
            RecurringConfirmResult::Ok => with_recurring(&user, recurring_id).await?,
            RecurringConfirmResult::Failed { error } => ApiResponse::failed(error),
        }
        .into());
    }

    // Otherwise create a new recurring from explicit transaction ids (the
    // "mark as recurring" affordance). Manual creation is user intent, not a
    // suggestion: the members just have to agree on one merchant group and
    // one direction; the cadence is estimated from the median interval
    // without the detection pass's tolerance gate.
    let Some(Json::Array(ids)) = body.get("transaction_ids") else {
        return Ok(validation_error("transaction_ids must be an array of transaction ids").into());
    };
    let transaction_ids = string_ids(ids);
    if transaction_ids.is_empty() {
        return Ok(validation_error("at least one transaction is required").into());
    }

    // A caller-supplied name wins (the detail page's "name this recurring"
    // input); otherwise fall back to the most common merchant_name among the
    // members.
    let custom_name = match body.get("merchant_name") {
        Some(Json::String(name)) if !js_trim(name).is_empty() => Some(js_trim(name).to_string()),
        _ => None,
    };
    Ok(match create_from_transactions(&user, transaction_ids, custom_name).await? {
        RecurringResult::Ok { recurring_id } => with_recurring(&user, &recurring_id).await?,
        RecurringResult::Failed { error } => ApiResponse::failed(error),
    }
    .into())
}

pub fn routes() -> Vec<Route> {
    vec![crate::route!("POST", "/recurrings", post_recurring)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn splits(value: Json) -> Validation<Vec<Json>> {
        parse_splits(Some(&value))
    }

    #[test]
    fn splits_must_be_an_array_of_at_most_twenty() {
        assert_eq!(parse_splits(None), Err("splits must be an array".into()));
        assert_eq!(splits(json!(null)), Err("splits must be an array".into()));
        assert_eq!(splits(json!({ "amount": 1 })), Err("splits must be an array".into()));
        let many: Vec<Json> = (0..21).map(|_| json!({ "amount": 1 })).collect();
        assert_eq!(splits(Json::Array(many)), Err("A recurring can have at most 20 splits".into()));
        let twenty: Vec<Json> = (0..20).map(|_| json!({ "amount": 1 })).collect();
        assert_eq!(splits(Json::Array(twenty)).map(|s| s.len()), Ok(20));
    }

    #[test]
    fn each_split_is_an_object_with_a_positive_amount() {
        for item in [json!(null), json!(0), json!(""), json!(false), json!(5), json!("x"), json!(true)] {
            assert_eq!(splits(json!([item])), Err("Each split must be an object".into()));
        }
        assert_eq!(splits(json!([[]])), Err("Field amount must be an object".into()));
        assert_eq!(splits(json!([{}])), Err("Missing required field: amount".into()));
        assert_eq!(splits(json!([{ "amount": null }])), Err("Field amount must be a number".into()));
        assert_eq!(splits(json!([{ "amount": "5" }])), Err("Field amount must be a number".into()));
        assert_eq!(splits(json!([{ "amount": 0.004 }])), Err("Each split amount must be positive".into()));
        assert_eq!(splits(json!([{ "amount": -1 }])), Err("Each split amount must be positive".into()));
        assert_eq!(splits(json!([{ "amount": 1, "label": 5 }])), Err("Field label must be an object".into()));
        assert_eq!(
            splits(json!([{ "amount": 1, "label": { "budget_id": "x" } }])),
            Err("Field label.budget_id must be a uuid".into())
        );
    }

    #[test]
    fn amounts_round_to_cents_and_labels_fill_in() {
        let budget = "3f2504e0-4f89-41d3-9a0c-0305e82c3301";
        assert_eq!(
            splits(json!([{ "amount": 12.345 }, { "amount": 0.005, "label": { "budget_id": budget } }, { "amount": 3, "label": null }])),
            Ok(vec![
                json!({ "amount": 12.35, "label": { "budget_id": null, "category_id": null } }),
                json!({ "amount": 0.01, "label": { "budget_id": budget, "category_id": null } }),
                json!({ "amount": 3, "label": { "budget_id": null, "category_id": null } }),
            ])
        );
    }
}
