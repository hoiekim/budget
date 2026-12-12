use hoie_database_client::{col, val, KeyRange, Query};

use crate::filters;
use crate::js::{to_js_string, Json, Obj};
use crate::server::logger;
use crate::server::postgres::client::{pool, Executor};
use crate::server::postgres::database::{
    error_result, sharing_ids, success_result, Filters, SearchFilters, UpsertResult,
};
use crate::server::postgres::models::{holding, security, MaskedUser};

/// Securities the user has any holding for, active or soft-deleted, so the
/// answer is scoped to the caller's portfolio rather than leaking every
/// ticker the database has ever seen.
///
/// The holdings of the user's sharing group, by owner, each joined to its
/// security; `distinct` because a single security can back several holdings
/// (different accounts, historical rows). Soft-deleted holdings are
/// intentionally included so a recent unlink doesn't drop the security from
/// the client's dictionary mid-session.
pub async fn get_securities_for_user(user: &MaskedUser) -> anyhow::Result<Vec<Json>> {
    let owners = sharing_ids(pool(), &user.user_id).await?;
    let ranges = owners
        .iter()
        .map(|owner| Ok(KeyRange::eq([val(holding::TABLE.value("user_id", owner)?)])))
        .collect::<anyhow::Result<Vec<_>>>()?;
    let mut query = Query::table(holding::TABLE.name)
        .alias("h")
        .index_ranges("idx_holdings_user_id", ranges)
        .join(
            Query::table(security::TABLE.name)
                .alias("s")
                .key([col("h.security_id")]),
        )
        .distinct();
    // `s.*`, in model order.
    for column in security::TABLE.columns() {
        query = query.select(column, col(&format!("s.{column}")));
    }
    let result = pool().query(query).await?;
    result
        .rows
        .into_iter()
        .map(|row| Ok(security::to_json(&security::TABLE.validate(row)?)))
        .collect()
}

pub async fn get_security(security_id: &str) -> anyhow::Result<Option<Json>> {
    let model = security::TABLE.query_one(filters! { "security_id" => security_id }).await?;
    Ok(model.map(|model| security::to_json(&model)))
}

/// The filters of `search_securities`; one that is absent or empty is not applied.
#[derive(Clone, Debug, Default)]
pub struct SearchSecuritiesOptions {
    pub security_id: Option<String>,
    pub ticker_symbol: Option<String>,
    pub name: Option<String>,
}

/// The filters `search_securities` applies for `options`.
fn security_filters(options: SearchSecuritiesOptions) -> Filters {
    let mut filters = Filters::new();
    if let Some(security_id) = options.security_id.filter(|security_id| !security_id.is_empty()) {
        filters.extend(filters! { "security_id" => security_id });
    }
    if let Some(ticker_symbol) = options.ticker_symbol.filter(|ticker_symbol| !ticker_symbol.is_empty()) {
        filters.extend(filters! { "ticker_symbol" => ticker_symbol });
    }
    if let Some(name) = options.name.filter(|name| !name.is_empty()) {
        filters.extend(filters! { "name" => name });
    }
    filters
}

pub async fn search_securities(options: SearchSecuritiesOptions) -> anyhow::Result<Vec<Json>> {
    // `updated DESC` gives a stable pick when several rows share a ticker
    // (`security_id` is the identity, not the ticker): a caller that takes
    // the first reliably gets the most recently touched row.
    let models = security::TABLE
        .query(security_filters(options), SearchFilters { order_by: Some("updated DESC".to_string()), ..Default::default() }, None)
        .await?;
    Ok(models.iter().map(security::to_json).collect())
}

/// The stored security a manually entered ticker names: the most recently
/// touched row of that ticker on the same side of the crypto/non-crypto
/// split, so a coin and a same-ticker equity never answer for each other.
pub async fn get_security_by_ticker(ticker_symbol: &str, security_type: Option<&str>) -> anyhow::Result<Option<Json>> {
    let is_crypto = security_type == Some("cryptocurrency");
    let securities =
        search_securities(SearchSecuritiesOptions { ticker_symbol: Some(ticker_symbol.to_string()), ..Default::default() }).await?;
    Ok(securities.into_iter().find(|security| (security.get("type").and_then(Json::as_str) == Some("cryptocurrency")) == is_crypto))
}

/// The securities with these ids, in the order asked; unknown ids are left out.
pub async fn search_securities_by_id(security_ids: &[String]) -> anyhow::Result<Vec<Json>> {
    let mut results = Vec::new();
    for id in security_ids {
        if let Some(security) = get_security(id).await? {
            results.push(security);
        }
    }
    Ok(results)
}

/// Writes each security, reporting one result per security: a failed write
/// is logged and answers 500 for that security alone.
pub async fn upsert_securities(securities: &[Obj]) -> Vec<UpsertResult> {
    let mut results = Vec::new();

    for security in securities {
        let security_id = security.get("security_id").map(to_js_string).unwrap_or_default();
        let row = security::from_json(security);
        match security::TABLE.upsert(&row, None, None, None).await {
            Ok(_) => results.push(success_result(&security_id, Some(1))),
            Err(error) => {
                logger::error("Failed to upsert security", Some(&crate::ctx! { "securityId": security.get("security_id") }), Some(&error));
                results.push(error_result(&security_id));
            }
        }
    }
    results
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::items::testing::{new_user, obj, share, unique_id};
    use super::*;
    use crate::server::postgres::client::test_database;

    #[tokio::test]
    async fn empty_input_is_a_no_op() {
        assert!(search_securities_by_id(&[]).await.unwrap().is_empty());
        assert!(upsert_securities(&[]).await.is_empty());
    }

    /// Writes a security, then waits a moment so the next write's `updated` is later.
    async fn write(security: Json) {
        assert_eq!(upsert_securities(&[obj(security)]).await[0].status, 200);
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }

    fn ids_of(securities: &[Json]) -> Vec<&str> {
        securities
            .iter()
            .map(|security| security["security_id"].as_str().unwrap())
            .collect()
    }

    #[test]
    fn a_search_applies_each_filter_that_is_given_skips_an_empty_one_and_answers_the_most_recently_touched_first(
    ) {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (older, newer, ticker) = (unique_id("sec"), unique_id("sec"), unique_id("T"));
            write(json!({ "security_id": older, "ticker_symbol": ticker, "name": "Vanguard S&P 500 ETF" })).await;
            write(json!({ "security_id": newer, "ticker_symbol": ticker, "name": "Vanguard S&P 500 ETF (new)" })).await;

            let search = |security_id: &str, ticker_symbol: &str, name: &str| {
                search_securities(SearchSecuritiesOptions {
                    security_id: Some(security_id.to_string()),
                    ticker_symbol: Some(ticker_symbol.to_string()),
                    name: Some(name.to_string()),
                })
            };
            assert_eq!(
                ids_of(&search("", &ticker, "").await.unwrap()),
                [newer.as_str(), older.as_str()]
            );
            assert_eq!(
                ids_of(&search(&older, &ticker, "").await.unwrap()),
                [older.as_str()]
            );
            assert_eq!(
                ids_of(&search("", &ticker, "Vanguard S&P 500 ETF").await.unwrap()),
                [older.as_str()]
            );
            assert!(search(&older, &ticker, "Vanguard S&P 500 ETF (new)")
                .await
                .unwrap()
                .is_empty());

            // No filter: every security, the most recently touched first.
            let all = search_securities(SearchSecuritiesOptions::default())
                .await
                .unwrap();
            let all = ids_of(&all);
            let position = |id: &str| all.iter().position(|seen| *seen == id).unwrap();
            assert!(position(&newer) < position(&older));
        })
    }

    #[test]
    fn a_user_reads_the_securities_their_group_holds_or_held_each_once() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (ann, bob, cy) = (
                new_user("ann").await,
                new_user("bob").await,
                new_user("cy").await,
            );
            share(&[&ann, &bob]).await;
            let (held_twice, held_before, elsewhere) =
                (unique_id("sec"), unique_id("sec"), unique_id("sec"));
            for id in [&held_twice, &held_before, &elsewhere] {
                write(json!({ "security_id": id, "name": id })).await;
            }
            let hold = |owner: &MaskedUser, security_id: &str, is_deleted: bool| {
                let row = obj(json!({
                    "holding_id": unique_id("h"),
                    "user_id": owner.user_id,
                    "account_id": unique_id("acc"),
                    "security_id": security_id,
                    "is_deleted": is_deleted,
                }));
                async move { holding::TABLE.insert(&row, None, false).await.unwrap() }
            };
            hold(&ann, &held_twice, false).await;
            hold(&ann, &held_twice, false).await;
            hold(&bob, &held_before, true).await;
            hold(&cy, &elsewhere, false).await;

            let mut seen: Vec<String> = ids_of(&get_securities_for_user(&ann).await.unwrap())
                .into_iter()
                .map(str::to_string)
                .collect();
            seen.sort();
            let mut expected = vec![held_twice.clone(), held_before.clone()];
            expected.sort();
            assert_eq!(seen, expected);
            let theirs = get_securities_for_user(&cy).await.unwrap();
            assert_eq!(ids_of(&theirs), [elsewhere.as_str()]);
            assert_eq!(theirs[0]["name"], json!(elsewhere));
        })
    }
}
