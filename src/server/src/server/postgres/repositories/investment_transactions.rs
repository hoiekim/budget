use std::borrow::Cow;

use hoie_database_client::{call, coalesce, col, max, val, Func, KeyRange, Query, Type};
use serde_json::json;

use super::transactions::{date_range, id_context, id_of, next_unknown_index, utc_today, Deleted};
use crate::filters;
use crate::js::{math_round, num, number_to_string, Json, Obj};
use crate::server::logger;
use crate::server::postgres::client::{pool, Executor};
use crate::server::postgres::database::shared_with;
use crate::server::postgres::database::{
    error_result, no_change_result, success_result, QueryData, SearchFilters, UpsertResult,
};
use crate::server::postgres::models::{investment_transaction, MaskedUser, UpdateArgs};

/// Plaid's `InvestmentTransactionType.Buy` and `InvestmentTransactionSubtype.Buy`.
const BUY: &str = "buy";
/// Plaid's `InvestmentTransactionType.Sell` and `InvestmentTransactionSubtype.Sell`.
const SELL: &str = "sell";

#[derive(Clone, Debug, Default)]
pub struct SearchInvestmentTransactionsOptions {
    pub account_id: Option<String>,
    pub start_date: Option<String>,
    pub end_date: Option<String>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

/// A (partial) `JSONInvestmentTransaction` that names its `investment_transaction_id`.
pub type PartialInvestmentTransaction = Obj;

pub async fn get_investment_transactions(
    user: &MaskedUser,
    options: &SearchInvestmentTransactionsOptions,
) -> anyhow::Result<Vec<Json>> {
    let mut filters = filters! { "user_id" => shared_with(user) };
    if let Some(account_id) = &options.account_id {
        filters.extend(filters! { "account_id" => account_id.as_str() });
    }
    let models = investment_transaction::TABLE
        .query(
            filters,
            SearchFilters {
                date_range: date_range(
                    "date",
                    options.start_date.as_deref(),
                    options.end_date.as_deref(),
                ),
                order_by: Some("date DESC".to_string()),
                limit: options.limit,
                offset: options.offset,
                ..Default::default()
            },
            None,
        )
        .await?;
    Ok(models.iter().map(investment_transaction::to_json).collect())
}

pub async fn get_investment_transaction(
    user: &MaskedUser,
    investment_transaction_id: &str,
) -> anyhow::Result<Option<Json>> {
    let model = investment_transaction::TABLE
        .query_one(filters! { "user_id" => shared_with(user), "investment_transaction_id" => investment_transaction_id })
        .await?;
    Ok(model.map(|row| investment_transaction::to_json(&row)))
}

/// Never fails: a transaction that cannot be written is logged and reported with status 500.
pub async fn upsert_investment_transactions(
    user: &MaskedUser,
    transactions: &[Obj],
    client: Option<&dyn Executor>,
) -> Vec<UpsertResult> {
    let mut results = Vec::new();

    for tx in transactions {
        let id = id_of(tx, "investment_transaction_id");
        let row = investment_transaction::from_json(tx, &user.user_id);
        match investment_transaction::TABLE
            .upsert(&row, None, client, None)
            .await
        {
            Ok(_) => results.push(success_result(&id, Some(1))),
            Err(error) => {
                logger::error(
                    "Failed to upsert investment transaction",
                    Some(&id_context(
                        "investmentTransactionId",
                        tx,
                        "investment_transaction_id",
                    )),
                    Some(&error),
                );
                results.push(error_result(&id));
            }
        }
    }
    results
}

/// Drops `source` from an update: nothing resets it, so a row relabelled
/// `manual` stays relabelled and starts being reconciled, and one provider
/// signs a movement positive when money arrives, turning its withdrawals into
/// deposits. The route's spec cannot express this; `validate_fields` checks the
/// fields it names rather than rejecting the ones it does not.
fn without_provenance(
    patch: &PartialInvestmentTransaction,
) -> Cow<'_, PartialInvestmentTransaction> {
    if !patch.contains_key("source") {
        return Cow::Borrowed(patch);
    }
    Cow::Owned(
        patch
            .iter()
            .filter(|(key, _)| key.as_str() != "source")
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
    )
}

/// The columns an update of `tx` sets: never its id, its owner or its origin.
fn update_row(tx: &PartialInvestmentTransaction, user_id: &str) -> QueryData {
    let mut row = investment_transaction::from_json(&without_provenance(tx), user_id);
    row.shift_remove("investment_transaction_id");
    row.shift_remove("user_id");
    row
}

/// Never fails: a transaction that cannot be written is logged and reported with status 500.
pub async fn update_investment_transactions(
    user: &MaskedUser,
    transactions: &[PartialInvestmentTransaction],
) -> Vec<UpsertResult> {
    let mut results = Vec::new();

    for tx in transactions {
        let id = id_of(tx, "investment_transaction_id");
        let row = update_row(tx, &user.user_id);

        // Scope the update to the caller's user_id: without this a
        // caller could patch another user's investment transaction by id.
        // Soft-deleted rows keep their primary key but are invisible to every
        // read. Updating one would report a change no user can see; excluding
        // them here keeps "update" and "reachable" in agreement.
        let updated = investment_transaction::TABLE
            .update(
                tx.get("investment_transaction_id").unwrap_or(&Json::Null),
                &row,
                UpdateArgs {
                    user_id: Some(shared_with(user)),
                    exclude_deleted: Some(true),
                    ..Default::default()
                },
            )
            .await;
        match updated {
            Ok(Some(_)) => results.push(success_result(&id, Some(1))),
            Ok(None) => results.push(no_change_result(&id)),
            Err(error) => {
                logger::error(
                    "Failed to update investment transaction",
                    Some(&id_context(
                        "investmentTransactionId",
                        tx,
                        "investment_transaction_id",
                    )),
                    Some(&error),
                );
                results.push(error_result(&id));
            }
        }
    }
    results
}

/// Same shape as `next_unknown_tx_index` in `transactions.rs`: see that comment
/// for the rationale on the "count soft-deleted" choice.
async fn next_inv_unknown_index(user_id: &str) -> anyhow::Result<f64> {
    // Postgres matched `^Unknown_[0-9]+$` and cast the digits. With no
    // regular expressions, the name is the prefix (`like`, its underscore
    // escaped) followed by one or more characters that are all digits
    // (nothing is left once each digit is replaced away), and the digits are
    // read as a BIGINT where Postgres read an INTEGER: a number past
    // INTEGER's range, which Postgres refused, counts here, and one past
    // BIGINT's is skipped.
    let digits = col("name").substr(9, col("name").length());
    let only_digits = (0..10).fold(digits.clone(), |rest, digit| {
        call(Func::Replace, [rest, val(digit.to_string()), val("")])
    });
    let owner = investment_transaction::TABLE.value("user_id", &json!(user_id))?;
    let highest = Query::table(investment_transaction::TABLE.name)
        .index(
            "idx_investment_transactions_user_id_investment_transaction_id",
            KeyRange::eq([val(owner)]),
        )
        .filter(col("name").like("Unknown\\_%"))
        .filter(col("name").length().gt(8))
        .filter(only_digits.eq(""))
        .select("max", coalesce([max(digits.try_cast(Type::Int)), val(0)]));
    let result = pool().query(highest).await?;
    Ok(next_unknown_index(result.rows.first()))
}

#[derive(Clone, Debug, Default)]
pub struct CreateManualInvestmentTransactionInput {
    pub account_id: String,
    pub security_id: Option<String>,
    /// Holding-derived defaults. When the mint is triggered from the
    /// holding detail page, the caller passes the holding's
    /// `institution_price` and `iso_currency_code` so the shell starts
    /// with a plausible non-zero price the user can confirm/correct.
    /// From the account-level `+` (no holding context) these are
    /// omitted and fall back to 0 / null.
    pub price: Option<f64>,
    pub iso_currency_code: Option<String>,
    pub quantity: Option<f64>,
    /// Stored as sent: the caller reconciles the row it is asking for.
    pub r#type: Option<String>,
    /// YYYY-MM-DD. Defaults to today when omitted.
    pub date: Option<String>,
}

/// `Math.round(value * 100) / 100`. A value that rounds to zero from below
/// stays the negative zero it is in JavaScript, and goes to the database as
/// such.
fn round_to_cents(value: f64) -> f64 {
    let cents = value * 100.0;
    let rounded = math_round(cents);
    (if rounded == 0.0 && cents.is_sign_negative() {
        -0.0
    } else {
        rounded
    }) / 100.0
}

fn manual_investment_transaction_row(
    user_id: &str,
    input: &CreateManualInvestmentTransactionInput,
    investment_transaction_id: &str,
    index: f64,
    today: &str,
) -> QueryData {
    let quantity = input.quantity.unwrap_or(0.0);
    let price = input.price.unwrap_or(0.0);
    // Derive `amount = quantity × price` when the caller provided both. The
    // TransactionsPage view filters out zero-amount investment rows, so a mint
    // that prefills only quantity (the divergence "N missing units" action)
    // would land the row in DB but invisible in the tx list. Deriving here
    // keeps the row visible without requiring the FE to re-POST the amount
    // after the shell insert.
    let amount = round_to_cents(quantity * price);
    let r#type = input.r#type.as_deref().unwrap_or(BUY);
    let mut tx = Obj::new();
    tx.insert(
        "investment_transaction_id".into(),
        json!(investment_transaction_id),
    );
    tx.insert("account_id".into(), json!(input.account_id));
    tx.insert("security_id".into(), json!(input.security_id));
    tx.insert("date".into(), json!(input.date.as_deref().unwrap_or(today)));
    tx.insert(
        "name".into(),
        json!(format!("Unknown_{}", number_to_string(index))),
    );
    tx.insert("amount".into(), num(amount));
    tx.insert("quantity".into(), num(quantity));
    tx.insert("price".into(), num(price));
    tx.insert("iso_currency_code".into(), json!(input.iso_currency_code));
    tx.insert("type".into(), json!(r#type));
    tx.insert(
        "subtype".into(),
        json!(if r#type == SELL { SELL } else { BUY }),
    );
    tx.insert("source".into(), json!("manual"));
    investment_transaction::from_json(&tx, user_id)
}

/// Inserts a shell `investment_transactions` row. Unlike the cash-side
/// `create_manual_transaction`, this is NOT gated on
/// `items.provider === MANUAL`: the motivating case (RSU/ESPP grants
/// that predate Plaid's 24-month window) lives on a Plaid-connected
/// brokerage account. Plaid sync only inserts/updates rows keyed by its
/// own IDs, so a manual UUID-shaped id has no collision surface.
/// `None` when the row could not be written.
pub async fn create_manual_investment_transaction(
    user: &MaskedUser,
    input: &CreateManualInvestmentTransactionInput,
) -> anyhow::Result<Option<Json>> {
    let investment_transaction_id = format!("manual-{}", uuid::Uuid::new_v4());
    let index = next_inv_unknown_index(&user.user_id).await?;
    let row = manual_investment_transaction_row(
        &user.user_id,
        input,
        &investment_transaction_id,
        index,
        &utc_today(),
    );
    let created = async {
        let Some(result) = investment_transaction::TABLE
            .insert(&row, Some(&["*"]), false)
            .await?
        else {
            return Ok(None);
        };
        anyhow::Ok(Some(investment_transaction::to_json(
            &investment_transaction::TABLE.validate(result)?,
        )))
    };
    match created.await {
        Ok(created) => Ok(created),
        Err(error) => {
            logger::error(
                "Failed to create manual investment transaction",
                Some(
                    &crate::ctx! { "investment_transaction_id": investment_transaction_id, "account_id": input.account_id },
                ),
                Some(&error),
            );
            Ok(None)
        }
    }
}

pub async fn delete_investment_transactions(
    user: &MaskedUser,
    transaction_ids: &[String],
    client: Option<&dyn Executor>,
) -> anyhow::Result<Deleted> {
    if transaction_ids.is_empty() {
        return Ok(Deleted { deleted: 0 });
    }
    let ids: Vec<Json> = transaction_ids.iter().map(|id| json!(id)).collect();
    let deleted = investment_transaction::TABLE
        .bulk_soft_delete(&ids, &[("user_id", shared_with(user))], client)
        .await?;
    Ok(Deleted { deleted })
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use async_trait::async_trait;
    use hoie_database_client::Expr;
    use serde_json::json;

    use super::*;
    use crate::server::postgres::client::{
        sqlstate, test_database, to_json, with_transaction, QueryResult, Statement,
    };
    use crate::server::postgres::models::user;

    const ID: &str = "itx-1";

    /// The user the tests that touch no database run as.
    fn test_user() -> MaskedUser {
        MaskedUser {
            user_id: "usr-1".to_string(),
            username: "hoie".to_string(),
        }
    }

    /// The object a `json!` literal wrote.
    fn obj(value: Json) -> Obj {
        match value {
            Json::Object(map) => map,
            other => panic!("not an object: {other}"),
        }
    }

    /// The row a mint with `input` inserts: `Table::insert` writes each of
    /// its columns as it is.
    fn inserted(input: CreateManualInvestmentTransactionInput) -> Obj {
        manual_investment_transaction_row("usr-1", &input, "manual-1", 1.0, "2026-11-21")
    }

    /// The columns the update for `patch` sets, with the values it sends
    /// (`updated` is set to the database's clock, no value), or `None` when
    /// it is no statement.
    fn updated(patch: Json) -> Option<Obj> {
        let row = update_row(&obj(patch), "usr-1");
        let update = investment_transaction::TABLE
            .update_statement(&json!(ID), &row, &[], true)
            .unwrap()?;
        Some(
            update
                .set
                .into_iter()
                .filter_map(|assign| match assign.value {
                    Expr::Value(value) => Some((assign.column, to_json(value))),
                    _ => None,
                })
                .collect(),
        )
    }

    // The mint stores the row it is asked for. Reconciling the four shape fields
    // is the caller's job (it is the only party that knows which field the user
    // touched), so the type arrives named rather than being worked out twice, once
    // here and once for the caller's own optimistic copy.
    // "createManualInvestmentTransaction"

    #[test]
    fn the_callers_type_is_stored_so_a_sale_is_not_minted_as_a_purchase() {
        let row = inserted(CreateManualInvestmentTransactionInput {
            account_id: "acc-1".into(),
            quantity: Some(-5.0),
            price: Some(30.0),
            r#type: Some("sell".into()),
            ..Default::default()
        });
        assert_eq!(row["type"], json!("sell"));
        assert_eq!(row["subtype"], json!("sell"));
        assert_eq!(row["quantity"], json!(-5));
        assert_eq!(row["amount"], json!(-150));
    }

    #[test]
    fn a_purchase_is_stored_as_one() {
        let row = inserted(CreateManualInvestmentTransactionInput {
            account_id: "acc-1".into(),
            quantity: Some(4.0),
            price: Some(25.0),
            r#type: Some("buy".into()),
            ..Default::default()
        });
        assert_eq!(row["type"], json!("buy"));
        assert_eq!(row["quantity"], json!(4));
        assert_eq!(row["amount"], json!(100));
    }

    // The account-level mint names no type, and a row has to start somewhere.
    #[test]
    fn a_caller_naming_no_type_gets_a_purchase() {
        let row = inserted(CreateManualInvestmentTransactionInput {
            account_id: "acc-1".into(),
            quantity: Some(2.0),
            price: Some(30.0),
            ..Default::default()
        });
        assert_eq!(row["type"], json!("buy"));
        assert_eq!(row["subtype"], json!("buy"));
        assert_eq!(row["amount"], json!(60));
    }

    #[test]
    fn a_mint_with_nothing_but_an_account_is_a_zero_purchase_dated_today() {
        let input = CreateManualInvestmentTransactionInput {
            account_id: "acc-1".into(),
            ..Default::default()
        };
        let row =
            manual_investment_transaction_row("usr-1", &input, "manual-1", 12.0, "2026-11-21");
        assert_eq!(
            crate::js::json_stringify(&Json::Object(row)),
            r#"{"user_id":"usr-1","investment_transaction_id":"manual-1","account_id":"acc-1","security_id":null,"date":"2026-11-21","name":"Unknown_12","amount":0,"quantity":0,"price":0,"iso_currency_code":null,"type":"buy","subtype":"buy","source":"manual","raw":{"investment_transaction_id":"manual-1","account_id":"acc-1","security_id":null,"date":"2026-11-21","name":"Unknown_12","amount":0,"quantity":0,"price":0,"iso_currency_code":null,"type":"buy","subtype":"buy"}}"#
        );
    }

    #[test]
    fn the_amount_is_quantity_times_price_to_the_cent_and_the_date_is_the_callers() {
        let row = inserted(CreateManualInvestmentTransactionInput {
            account_id: "acc-1".into(),
            security_id: Some("sec-1".into()),
            quantity: Some(1.5),
            price: Some(10.333),
            iso_currency_code: Some("USD".into()),
            date: Some("2025-01-02".into()),
            ..Default::default()
        });
        // 1.5 × 10.333 × 100 = 1549.95, which rounds to 1550.
        assert_eq!(row["amount"], json!(15.5));
        assert_eq!(row["quantity"], json!(1.5));
        assert_eq!(row["price"], json!(10.333));
        assert_eq!(row["date"], json!("2025-01-02"));
        assert_eq!(row["security_id"], json!("sec-1"));
        assert_eq!(row["iso_currency_code"], json!("USD"));
        assert_eq!(row["source"], json!("manual"));
    }

    #[test]
    fn rounding_to_cents_takes_halves_up_and_keeps_a_negative_zero() {
        assert_eq!(round_to_cents(1.005), 1.0);
        assert_eq!(round_to_cents(3.0 * 0.335), 1.01);
        assert_eq!(round_to_cents(-1.005), -1.0);
        assert_eq!(round_to_cents(-150.0), -150.0);
        for value in [-0.5 * 0.01, -0.001, -0.0] {
            let rounded = round_to_cents(value);
            assert!(rounded == 0.0 && rounded.is_sign_negative(), "{value}");
        }
        assert!(round_to_cents(0.004).is_sign_positive());
    }

    // A type other than the two that move shares is stored as sent, as a purchase's subtype.
    #[test]
    fn only_a_sale_gets_the_sale_subtype() {
        let row = inserted(CreateManualInvestmentTransactionInput {
            account_id: "acc-1".into(),
            r#type: Some("cash".into()),
            ..Default::default()
        });
        assert_eq!(row["type"], json!("cash"));
        assert_eq!(row["subtype"], json!("buy"));
    }

    // `source` records which writer produced a row, nothing resets it, and
    // normalization is scoped by it, so a patch able to set it would let a
    // provider row be relabelled permanently and rewritten from then on.
    // "updateInvestmentTransactions — provenance"

    #[test]
    fn a_patch_naming_source_does_not_write_it() {
        let row =
            updated(json!({ "investment_transaction_id": ID, "source": "manual", "quantity": 3 }))
                .unwrap();
        assert!(!row.contains_key("source"));
        assert_eq!(row["quantity"], json!(3));
    }

    #[test]
    fn a_patch_naming_only_source_writes_nothing_in_its_place() {
        assert!(updated(json!({ "investment_transaction_id": ID, "source": "manual" })).is_none());
    }

    // Reconciling the four shape fields is the editor's job, because only it
    // knows which one the user just touched. What arrives is stored as sent.
    #[test]
    fn the_fields_a_patch_does_name_are_written_with_the_values_it_sent() {
        let row = updated(json!({ "investment_transaction_id": ID, "type": "sell", "quantity": -5, "amount": -150 })).unwrap();
        assert_eq!(row["type"], json!("sell"));
        assert_eq!(row["quantity"], json!(-5));
        assert_eq!(row["amount"], json!(-150));
    }

    #[test]
    fn a_patch_touching_none_of_the_shape_fields_leaves_every_one_of_them_alone() {
        let row = updated(json!({ "investment_transaction_id": ID, "label": { "memo": "note" } }))
            .unwrap();
        for column in ["price", "amount", "quantity", "subtype", "type"] {
            assert!(!row.contains_key(column), "{column}");
        }
        assert_eq!(row["label_memo"], json!("note"));
    }

    #[test]
    fn a_patch_without_source_is_used_as_it_is() {
        let patch = obj(json!({ "investment_transaction_id": ID, "quantity": 3 }));
        assert!(matches!(without_provenance(&patch), Cow::Borrowed(_)));
        let patch = obj(json!({ "investment_transaction_id": ID, "source": null, "quantity": 3 }));
        assert_eq!(
            crate::js::json_stringify(&Json::Object(without_provenance(&patch).into_owned())),
            r#"{"investment_transaction_id":"itx-1","quantity":3}"#
        );
    }

    /// An executor that answers every statement with nothing and counts them.
    #[derive(Default)]
    struct Counting(Mutex<usize>);

    #[async_trait]
    impl Executor for Counting {
        async fn run(&self, _statement: Statement) -> anyhow::Result<QueryResult> {
            *self.0.lock().unwrap() += 1;
            Ok(QueryResult {
                rows: Vec::new(),
                row_count: Some(0),
            })
        }
    }

    #[tokio::test]
    async fn empty_input_writes_nothing() {
        let (user, client) = (test_user(), Counting::default());
        assert!(upsert_investment_transactions(&user, &[], Some(&client))
            .await
            .is_empty());
        assert!(update_investment_transactions(&user, &[]).await.is_empty());
        assert_eq!(
            delete_investment_transactions(&user, &[], Some(&client))
                .await
                .unwrap(),
            Deleted { deleted: 0 }
        );
        assert_eq!(*client.0.lock().unwrap(), 0);
    }

    // Against the database (see `client::test_database`; skipped, passing,
    // without `TEST_DATABASE_URL`). Every test writes ids of its own.

    /// A user of the test's own: an investment transaction's owner must be one.
    async fn new_user() -> MaskedUser {
        let username = format!("inv-{}", uuid::Uuid::new_v4().simple());
        let row = user::TABLE
            .insert(
                &obj(json!({ "username": username })),
                Some(&["user_id"]),
                false,
            )
            .await
            .unwrap()
            .unwrap();
        MaskedUser {
            user_id: row["user_id"].as_str().unwrap().to_string(),
            username,
        }
    }

    fn new_id() -> String {
        format!("itx-{}", uuid::Uuid::new_v4().simple())
    }

    /// A stored row, deleted or not.
    async fn find(id: &str) -> Option<Obj> {
        let options = SearchFilters {
            exclude_deleted: Some(false),
            ..Default::default()
        };
        let rows = investment_transaction::TABLE
            .query(
                filters! { "investment_transaction_id" => id },
                options,
                None,
            )
            .await
            .unwrap();
        rows.into_iter().next()
    }

    async fn stored(id: &str) -> Obj {
        find(id)
            .await
            .unwrap_or_else(|| panic!("no investment transaction {id}"))
    }

    /// Writes rows as `user`'s.
    async fn put(user: &MaskedUser, rows: Vec<Json>) {
        let rows: Vec<Obj> = rows.into_iter().map(obj).collect();
        for result in upsert_investment_transactions(user, &rows, None).await {
            assert_eq!(result.status, 200, "{}", result.id);
        }
    }

    fn named(name: Json) -> Json {
        json!({ "investment_transaction_id": new_id(), "account_id": "acc-1", "date": "2026-03-05", "name": name })
    }

    async fn minted_name(user: &MaskedUser) -> Json {
        let input = CreateManualInvestmentTransactionInput {
            account_id: "acc-1".into(),
            ..Default::default()
        };
        create_manual_investment_transaction(user, &input)
            .await
            .unwrap()
            .unwrap()["name"]
            .clone()
    }

    #[test]
    fn a_mint_is_named_one_past_its_owners_highest_unknown_n_deleted_rows_included() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (owner, other) = (new_user().await, new_user().await);
            assert_eq!(minted_name(&owner).await, json!("Unknown_1"));

            // Only `Unknown_` and digits count, and only on the owner's rows.
            let names = [
                "Unknown_12",
                "Unknown_007",
                "Unknown_x",
                "Unknown_",
                "Unknown_12b",
                "Unknown_+90",
                "Unknown_ 80",
                "Unknown_-70",
                "unknown_99",
                "UnknownX50",
                "My Unknown_77",
                "Rent",
            ];
            let mut rows: Vec<Json> = names.iter().map(|name| named(json!(name))).collect();
            rows.push(named(Json::Null));
            put(&owner, rows).await;
            put(&other, vec![named(json!("Unknown_500"))]).await;
            assert_eq!(minted_name(&owner).await, json!("Unknown_13"));

            // A deleted row still holds its number.
            let gone = named(json!("Unknown_40"));
            let gone_id = gone["investment_transaction_id"]
                .as_str()
                .unwrap()
                .to_string();
            put(&owner, vec![gone]).await;
            assert_eq!(
                delete_investment_transactions(&owner, &[gone_id], None)
                    .await
                    .unwrap(),
                Deleted { deleted: 1 }
            );
            assert_eq!(minted_name(&owner).await, json!("Unknown_41"));
            assert_eq!(minted_name(&other).await, json!("Unknown_501"));
        })
    }

    #[test]
    fn a_mint_stores_the_row_it_was_asked_for_and_answers_with_it() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let owner = new_user().await;
            let input = CreateManualInvestmentTransactionInput {
                account_id: "acc-1".into(),
                security_id: Some("sec-1".into()),
                price: Some(10.333),
                iso_currency_code: Some("USD".into()),
                quantity: Some(-1.5),
                r#type: Some("sell".into()),
                date: Some("2025-01-02".into()),
            };
            let minted = create_manual_investment_transaction(&owner, &input)
                .await
                .unwrap()
                .unwrap();
            let id = minted["investment_transaction_id"].as_str().unwrap();
            assert!(id.starts_with("manual-"), "{id}");
            let row = stored(id).await;
            assert_eq!(minted, investment_transaction::to_json(&row));
            let columns = [
                "user_id",
                "type",
                "subtype",
                "quantity",
                "price",
                "amount",
                "date",
                "security_id",
                "iso_currency_code",
                "source",
            ];
            assert_eq!(
                columns.map(|column| row[column].clone()),
                [
                    json!(owner.user_id),
                    json!("sell"),
                    json!("sell"),
                    json!(-1.5),
                    json!(10.333),
                    // -1.5 × 10.333 × 100 = -1549.95, which rounds to -1550.
                    json!(-15.5),
                    json!("2025-01-02"),
                    json!("sec-1"),
                    json!("USD"),
                    json!("manual"),
                ]
            );

            // A row the database refuses is logged and answers nothing.
            let too_long = CreateManualInvestmentTransactionInput {
                account_id: "a".repeat(256),
                ..Default::default()
            };
            assert!(create_manual_investment_transaction(&owner, &too_long)
                .await
                .unwrap()
                .is_none());
            // An owner that is no user id is refused, as Postgres refused it.
            let stranger = MaskedUser {
                user_id: "not-a-uuid".to_string(),
                username: "x".to_string(),
            };
            let error = create_manual_investment_transaction(&stranger, &input)
                .await
                .unwrap_err();
            assert_eq!(sqlstate(&error).as_deref(), Some("22P02"));
        })
    }

    async fn update_status(user: &MaskedUser, patch: Json) -> u16 {
        update_investment_transactions(user, &[obj(patch)]).await[0].status
    }

    #[test]
    fn an_update_writes_what_the_patch_names_but_its_source_and_only_on_the_callers_live_rows() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (owner, stranger, id) = (new_user().await, new_user().await, new_id());
            put(
                &owner,
                vec![json!({
                    "investment_transaction_id": id, "account_id": "acc-1", "date": "2026-03-05", "name": "BUY",
                    "type": "buy", "subtype": "buy", "quantity": 5, "price": 30, "amount": 150,
                })],
            )
            .await;
            let shape = |row: &Obj| {
                [
                    "source",
                    "type",
                    "subtype",
                    "quantity",
                    "price",
                    "amount",
                    "label_memo",
                ]
                .map(|column| row[column].clone())
            };

            assert_eq!(
                update_status(
                    &owner,
                    json!({ "investment_transaction_id": id, "source": "manual", "quantity": 3 })
                )
                .await,
                200
            );
            assert_eq!(
                shape(&stored(&id).await),
                [
                    json!("plaid"),
                    json!("buy"),
                    json!("buy"),
                    json!(3),
                    json!(30),
                    json!(150),
                    Json::Null
                ]
            );
            assert_eq!(
                update_status(
                    &owner,
                    json!({ "investment_transaction_id": id, "source": "manual" })
                )
                .await,
                304
            );

            let patch = json!({ "investment_transaction_id": id, "type": "sell", "quantity": -5, "amount": -150 });
            assert_eq!(update_status(&owner, patch).await, 200);
            let label = json!({ "investment_transaction_id": id, "label": { "memo": "note" } });
            assert_eq!(update_status(&owner, label).await, 200);
            let expected = [
                json!("plaid"),
                json!("sell"),
                json!("buy"),
                json!(-5),
                json!(30),
                json!(-150),
                json!("note"),
            ];
            assert_eq!(shape(&stored(&id).await), expected);

            // Another user's patch reaches nothing, nor does one of a deleted row.
            assert_eq!(
                update_status(
                    &stranger,
                    json!({ "investment_transaction_id": id, "quantity": 9 })
                )
                .await,
                304
            );
            delete_investment_transactions(&owner, std::slice::from_ref(&id), None)
                .await
                .unwrap();
            assert_eq!(
                update_status(
                    &owner,
                    json!({ "investment_transaction_id": id, "quantity": 9 })
                )
                .await,
                304
            );
            assert_eq!(shape(&stored(&id).await), expected);
        })
    }

    // Writes on the caller's transaction client.

    #[test]
    fn upsert_reports_each_transaction_and_carries_on_past_a_failure() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (owner, bad, good) = (new_user().await, new_id(), new_id());
            let transactions = [
                obj(
                    json!({ "investment_transaction_id": bad, "account_id": "acc-1", "date": "not a date" }),
                ),
                obj(
                    json!({ "investment_transaction_id": good, "account_id": "acc-1", "date": "2026-03-01", "label": { "memo": "m" } }),
                ),
            ];
            let result = upsert_investment_transactions(&owner, &transactions, None).await;
            assert_eq!(
                (result[0].id.as_str(), result[0].status),
                (bad.as_str(), 500)
            );
            assert_eq!(
                (result[1].id.as_str(), result[1].status),
                (good.as_str(), 200)
            );
            assert!(find(&bad).await.is_none());
            let row = stored(&good).await;
            assert_eq!(
                ["user_id", "date", "label_memo", "source", "raw"]
                    .map(|column| row[column].clone()),
                [
                    json!(owner.user_id),
                    json!("2026-03-01"),
                    json!("m"),
                    json!("plaid"),
                    json!({ "investment_transaction_id": good, "account_id": "acc-1", "date": "2026-03-01" }),
                ]
            );

            // On a transaction, the write goes with it: through the pool it
            // would have waited for the transaction and failed.
            let dropped = new_id();
            let (as_owner, row) = (
                owner.clone(),
                obj(
                    json!({ "investment_transaction_id": dropped, "account_id": "acc-1", "date": "2026-03-01" }),
                ),
            );
            let rolled_back: anyhow::Result<()> = with_transaction(move |tx| {
                Box::pin(async move {
                    let written = upsert_investment_transactions(&as_owner, &[row], Some(tx)).await;
                    anyhow::bail!("rolled back after {}", written[0].status)
                })
            })
            .await;
            assert_eq!(
                rolled_back.unwrap_err().to_string(),
                "rolled back after 200"
            );
            assert!(find(&dropped).await.is_none());
        })
    }

    #[test]
    fn delete_soft_deletes_the_callers_rows_by_id_on_the_given_client() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (owner, stranger) = (new_user().await, new_user().await);
            let (mine, theirs) = (named(json!("a")), named(json!("b")));
            let id_of = |row: &Json| {
                row["investment_transaction_id"]
                    .as_str()
                    .unwrap()
                    .to_string()
            };
            let (mine_id, theirs_id) = (id_of(&mine), id_of(&theirs));
            put(&owner, vec![mine]).await;
            put(&stranger, vec![theirs]).await;

            let (as_owner, ids) = (
                owner.clone(),
                vec![mine_id.clone(), theirs_id.clone(), new_id()],
            );
            let deleted = with_transaction(move |tx| {
                Box::pin(
                    async move { delete_investment_transactions(&as_owner, &ids, Some(tx)).await },
                )
            })
            .await
            .unwrap();
            assert_eq!(deleted, Deleted { deleted: 1 });
            assert_eq!(stored(&mine_id).await["is_deleted"], json!(true));
            assert_eq!(stored(&theirs_id).await["is_deleted"], json!(false));
            assert!(get_investment_transaction(&owner, &mine_id)
                .await
                .unwrap()
                .is_none());
        })
    }
}
