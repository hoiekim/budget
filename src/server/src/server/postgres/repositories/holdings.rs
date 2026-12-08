use serde_json::json;

use crate::filters;
use crate::js::{to_js_string, Json, Obj};
use crate::server::logger;
use crate::server::postgres::client::Executor;
use crate::server::postgres::database::shared_with;
use crate::server::postgres::database::{
    error_result, success_result, SearchFilters, UpsertResult,
};
use crate::server::postgres::models::{holding, MaskedUser};

pub async fn get_holdings(user: &MaskedUser) -> anyhow::Result<Vec<Json>> {
    let models = holding::TABLE
        .query(
            filters! { "user_id" => shared_with(user) },
            SearchFilters::default(),
            None,
        )
        .await?;
    Ok(models.iter().map(holding::to_json).collect())
}

/// Columns a holding conflict may rewrite. `holding_id` is derived from a
/// caller-supplied `account_id`, so without an allowlist `Table::upsert`
/// defaults to every supplied key and a colliding id reassigns the row's owner.
const HOLDING_UPDATE_COLUMNS: &[&str] = &[
    "security_id",
    "institution_price",
    "institution_price_as_of",
    "institution_value",
    "cost_basis",
    "quantity",
    "iso_currency_code",
    "raw",
];

/// Writes each holding, reporting one result per holding under its id (its
/// own, or `<account_id>-<security_id>`): a failed write is logged and
/// answers 500 for that holding alone.
pub async fn upsert_holdings(user: &MaskedUser, holdings: &[Obj]) -> Vec<UpsertResult> {
    let mut results = Vec::new();

    for holding in holdings {
        let row = holding::from_json(holding, &user.user_id);
        // The row always carries the id: `from_json` derives one where the holding has none.
        let holding_id = row.get("holding_id").map(to_js_string).unwrap_or_default();
        match holding::TABLE
            .upsert(&row, Some(HOLDING_UPDATE_COLUMNS), None, None)
            .await
        {
            Ok(_) => results.push(success_result(&holding_id, Some(1))),
            Err(error) => {
                logger::error(
                    "Failed to upsert holding",
                    Some(&crate::ctx! { "holdingId": row.get("holding_id") }),
                    Some(&error),
                );
                results.push(error_result(&holding_id));
            }
        }
    }
    results
}

/// One holdings row, failing when the write fails. Inside a transaction a
/// swallowed error leaves Postgres aborted, and the COMMIT that follows rolls
/// back without raising, so the caller would report a write that never
/// happened.
pub async fn upsert_holding_or_throw(
    user: &MaskedUser,
    holding: &Obj,
    client: Option<&dyn Executor>,
) -> anyhow::Result<()> {
    holding::TABLE
        .upsert(
            &holding::from_json(holding, &user.user_id),
            Some(HOLDING_UPDATE_COLUMNS),
            client,
            None,
        )
        .await?;
    Ok(())
}

/// Soft-deletes the user's holdings; returns how many were deleted.
pub async fn delete_holdings(user: &MaskedUser, holding_ids: &[String]) -> anyhow::Result<u64> {
    if holding_ids.is_empty() {
        return Ok(0);
    }
    // Snapshots are intentionally NOT soft-deleted. The sync path writes a
    // fresh `quantity = 0` terminator snapshot for every removed holding
    // BEFORE calling this: that terminator is the deletion signal historical
    // readers (charts, performance calculations) consume.
    let ids: Vec<Json> = holding_ids
        .iter()
        .map(|holding_id| json!(holding_id))
        .collect();
    holding::TABLE
        .bulk_soft_delete(&ids, &[("user_id", shared_with(user))], None)
        .await
}

pub async fn search_holdings_by_account_id(
    user: &MaskedUser,
    account_ids: &[String],
) -> anyhow::Result<Vec<Json>> {
    if account_ids.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<Json> = account_ids
        .iter()
        .map(|account_id| json!(account_id))
        .collect();
    let models = holding::TABLE
        .query(
            filters! { "user_id" => shared_with(user) },
            SearchFilters {
                in_filters: vec![("account_id".to_string(), ids)],
                ..Default::default()
            },
            None,
        )
        .await?;
    Ok(models.iter().map(holding::to_json).collect())
}

#[cfg(test)]
mod tests {
    use super::super::items::testing::{
        new_user, obj, test_user, unique_id, uuid_user, FakeExecutor,
    };
    use super::*;
    use crate::server::postgres::client::test_database;

    #[tokio::test]
    async fn empty_input_is_a_no_op() {
        assert_eq!(delete_holdings(&test_user(), &[]).await.unwrap(), 0);
        assert!(search_holdings_by_account_id(&test_user(), &[])
            .await
            .unwrap()
            .is_empty());
        assert!(upsert_holdings(&test_user(), &[]).await.is_empty());
    }

    // The conflict cases go through `upsert_holding_or_throw`, which writes
    // the same row with the same allowlist as `upsert_holdings`.

    fn position(holding_id: &str) -> Json {
        json!({
            "holding_id": holding_id,
            "account_id": "acct-A",
            "security_id": "sec-1",
            "quantity": 999,
            "cost_basis": 1,
            "institution_price": 1,
            "institution_price_as_of": "2026-07-01",
            "institution_value": 999,
            "iso_currency_code": "USD",
            "unofficial_currency_code": null,
        })
    }

    async fn stored(holding_id: &str) -> Obj {
        let rows = holding::TABLE
            .query(
                filters! { "holding_id" => holding_id },
                SearchFilters::default(),
                None,
            )
            .await
            .unwrap();
        rows.into_iter()
            .next()
            .unwrap_or_else(|| panic!("no holding {holding_id}"))
    }

    #[test]
    fn the_owner_is_inserted_on_a_first_write() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let ann = new_user("ann").await;
            let holding_id = unique_id("h");
            upsert_holding_or_throw(&ann, &obj(position(&holding_id)), None)
                .await
                .unwrap();
            let row = stored(&holding_id).await;
            assert_eq!(
                (
                    row["user_id"].clone(),
                    row["account_id"].clone(),
                    row["quantity"].clone()
                ),
                (json!(ann.user_id), json!("acct-A"), json!(999))
            );
        })
    }

    #[test]
    fn a_conflict_never_reassigns_the_row_owner_or_the_account_and_still_rewrites_the_position() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (ann, cy) = (new_user("ann").await, new_user("cy").await);
            let holding_id = unique_id("h");
            upsert_holding_or_throw(&ann, &obj(position(&holding_id)), None)
                .await
                .unwrap();
            let moved = json!({
                "holding_id": holding_id,
                "account_id": "acct-B",
                "security_id": "sec-2",
                "quantity": 5,
                "cost_basis": 2,
                "institution_price": 3,
                "institution_price_as_of": "2026-07-02",
                "institution_value": 15,
                "iso_currency_code": "CAD",
            });
            upsert_holding_or_throw(&cy, &obj(moved), None)
                .await
                .unwrap();
            let row = stored(&holding_id).await;
            assert_eq!(
                (row["user_id"].clone(), row["account_id"].clone()),
                (json!(ann.user_id), json!("acct-A"))
            );
            assert_eq!(
                [
                    &row["security_id"],
                    &row["quantity"],
                    &row["cost_basis"],
                    &row["institution_price"],
                    &row["institution_value"]
                ],
                [&json!("sec-2"), &json!(5), &json!(2), &json!(3), &json!(15)]
            );
            assert_eq!(
                (
                    row["institution_price_as_of"].clone(),
                    row["iso_currency_code"].clone()
                ),
                (json!("2026-07-02"), json!("CAD"))
            );
        })
    }

    #[test]
    fn a_column_the_caller_omitted_is_left_alone_rather_than_nulled() {
        // `institution_price_as_of` is optional on a provider's holding
        // payload. A conflict that rewrote it from a write that did not
        // carry it would wipe the stored date.
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let ann = new_user("ann").await;
            let holding_id = unique_id("h");
            upsert_holding_or_throw(&ann, &obj(position(&holding_id)), None)
                .await
                .unwrap();
            let partial = json!({ "holding_id": holding_id, "account_id": "acct-A", "security_id": "sec-1", "quantity": 7 });
            upsert_holding_or_throw(&ann, &obj(partial), None)
                .await
                .unwrap();
            let row = stored(&holding_id).await;
            assert_eq!(row["quantity"], json!(7));
            assert_eq!(
                (
                    row["institution_price_as_of"].clone(),
                    row["cost_basis"].clone()
                ),
                (json!("2026-07-01"), json!(1))
            );
        })
    }

    #[tokio::test]
    async fn a_failed_write_is_an_error_not_a_result() {
        let client = FakeExecutor::failing();
        let error =
            upsert_holding_or_throw(&uuid_user(), &obj(position("acct-A-sec-1")), Some(&client))
                .await
                .unwrap_err();
        assert_eq!(error.to_string(), "DB unavailable");
    }
}
