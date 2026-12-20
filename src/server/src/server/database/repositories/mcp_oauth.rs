//! The MCP connector's registered clients and unredeemed authorization codes.

use serde_json::json;

use crate::filters;
use crate::js::{JsDate, Json, Obj};
use crate::server::database::models::base::{str_of, value_of};
use crate::server::database::models::mcp_oauth::{CLIENTS_TABLE, CODES_TABLE};
use crate::server::database::database::SearchFilters;
use crate::server::database::models::{Row, UpdateArgs};

/// A registered client.
#[derive(Clone, Debug, PartialEq)]
pub struct McpClient {
    pub client_id: String,
    pub name: String,
    pub redirect_uris: Vec<String>,
    /// `none` for a public client, or how a confidential one presents its secret.
    pub auth_method: String,
    /// A confidential client's secret, as its SHA-256 in hex.
    pub secret_hash: Option<String>,
}

/// An authorization code, as the consent page granted it.
#[derive(Clone, Debug, PartialEq)]
pub struct McpCode {
    /// The code, as its SHA-256 in hex.
    pub code_hash: String,
    pub client_id: String,
    pub user_id: String,
    pub redirect_uri: String,
    pub redirect_given: bool,
    pub code_challenge: String,
    pub scopes: Vec<String>,
    pub expires_at: JsDate,
}

fn strings_of(row: &Row, column: &str) -> Vec<String> {
    row.get(column)
        .and_then(|value| value.as_array())
        .map(|items| items.iter().filter_map(|item| item.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

fn to_client(row: &Row) -> McpClient {
    McpClient {
        client_id: str_of(row, "client_id").to_string(),
        name: str_of(row, "client_name").to_string(),
        redirect_uris: strings_of(row, "redirect_uris"),
        auth_method: str_of(row, "auth_method").to_string(),
        secret_hash: row.get("secret_hash").and_then(|value| value.as_str()).map(str::to_string),
    }
}

fn to_code(row: &Row) -> McpCode {
    McpCode {
        code_hash: str_of(row, "code_hash").to_string(),
        client_id: str_of(row, "client_id").to_string(),
        user_id: str_of(row, "user_id").to_string(),
        redirect_uri: str_of(row, "redirect_uri").to_string(),
        redirect_given: value_of(row, "redirect_given").as_bool().unwrap_or(false),
        code_challenge: str_of(row, "code_challenge").to_string(),
        scopes: strings_of(row, "scopes"),
        expires_at: JsDate::parse(str_of(row, "expires_at")),
    }
}

pub async fn insert_client(client: &McpClient) -> anyhow::Result<()> {
    let mut data = Obj::new();
    data.insert("client_id".into(), json!(client.client_id));
    data.insert("client_name".into(), json!(client.name));
    data.insert("redirect_uris".into(), json!(client.redirect_uris));
    data.insert("auth_method".into(), json!(client.auth_method));
    data.insert("secret_hash".into(), json!(client.secret_hash));
    CLIENTS_TABLE.insert(&data, None, false).await?;
    Ok(())
}

pub async fn get_client(client_id: &str) -> anyhow::Result<Option<McpClient>> {
    Ok(CLIENTS_TABLE.query_one(filters! { "client_id" => client_id }).await?.as_ref().map(to_client))
}

/// Notes that a redemption of a code issued to the client got past every
/// check, just before the code is taken.
pub async fn mark_client_used(client_id: &str) -> anyhow::Result<()> {
    let mut data = Obj::new();
    data.insert("last_used_at".into(), JsDate::now().to_json());
    CLIENTS_TABLE.update(&json!(client_id), &data, UpdateArgs::default()).await?;
    Ok(())
}

/// How many clients registered and were never signed in through.
pub async fn count_unused_clients() -> anyhow::Result<u64> {
    CLIENTS_TABLE.count(filters! { "last_used_at" => Json::Null }).await
}

/// The ids of the `count` clients that registered first among those never
/// signed in through.
pub async fn oldest_unused_client_ids(count: u64) -> anyhow::Result<Vec<Json>> {
    if count == 0 {
        return Ok(Vec::new());
    }
    let oldest = CLIENTS_TABLE
        .query(
            filters! { "last_used_at" => Json::Null },
            SearchFilters {
                order_by: Some("created_at ASC, client_id ASC".to_string()),
                limit: Some(count as i64),
                ..Default::default()
            },
            None,
        )
        .await?;
    Ok(oldest.iter().map(|row| value_of(row, "client_id")).collect())
}

/// Removes those of the clients that are still never signed in through (their
/// codes go with them), so one signed in through since its id was read is
/// kept; returns how many it removed.
pub async fn remove_clients_if_unused(client_ids: &[Json]) -> anyhow::Result<u64> {
    CLIENTS_TABLE.bulk_hard_delete(client_ids, filters! { "last_used_at" => Json::Null }).await
}

pub async fn insert_code(code: &McpCode) -> anyhow::Result<()> {
    let mut data = Obj::new();
    data.insert("code_hash".into(), json!(code.code_hash));
    data.insert("client_id".into(), json!(code.client_id));
    data.insert("user_id".into(), json!(code.user_id));
    data.insert("redirect_uri".into(), json!(code.redirect_uri));
    data.insert("redirect_given".into(), json!(code.redirect_given));
    data.insert("code_challenge".into(), json!(code.code_challenge));
    data.insert("scopes".into(), json!(code.scopes));
    data.insert("expires_at".into(), code.expires_at.to_json());
    CODES_TABLE.insert(&data, None, false).await?;
    Ok(())
}

/// The code with this hash while it is unredeemed and unexpired.
pub async fn get_code(code_hash: &str) -> anyhow::Result<Option<McpCode>> {
    let Some(code) = CODES_TABLE.query_one(filters! { "code_hash" => code_hash }).await?.as_ref().map(to_code) else {
        return Ok(None);
    };
    // Expiry is enforced here, at the point of use, not just in the sweep.
    // An unparseable value fails closed.
    Ok((code.expires_at.get_time() > JsDate::now_ms()).then_some(code))
}

/// Redeems a code: deletes it, `true` for the one caller whose delete took it.
pub async fn take_code(code_hash: &str) -> anyhow::Result<bool> {
    CODES_TABLE.hard_delete(&json!(code_hash)).await
}

/// What [`purge_mcp_oauth`] removed.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Purged {
    pub codes: u64,
    pub unused_clients: u64,
    pub idle_clients: u64,
}

impl Purged {
    pub fn total(&self) -> u64 {
        self.codes + self.unused_clients + self.idle_clients
    }
}

/// Removes the codes that expired by `now`, the clients registered before
/// `unused_before` and never signed in through, and the clients last signed
/// in through before `idle_before`.
pub async fn purge_mcp_oauth(now: JsDate, unused_before: JsDate, idle_before: JsDate) -> anyhow::Result<Purged> {
    let codes = CODES_TABLE.delete_by_condition("expires_at", "<=", &now.to_json(), Vec::new()).await?;
    let unused_clients = CLIENTS_TABLE
        .delete_by_condition("created_at", "<", &unused_before.to_json(), filters! { "last_used_at" => Json::Null })
        .await?;
    let idle_clients = CLIENTS_TABLE.delete_by_condition("last_used_at", "<", &idle_before.to_json(), Vec::new()).await?;
    Ok(Purged { codes, unused_clients, idle_clients })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::database::client::test_database;
    use crate::server::database::models::user;

    // Against the database (see `client::test_database`; skipped, passing,
    // without `TEST_DATABASE_URL`). Every test writes ids of its own.

    /// Held by the tests that remove other rows than their own (the sweep,
    /// removing the oldest unused clients), so they don't race each other.
    static REMOVING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    fn tag() -> String {
        uuid::Uuid::new_v4().simple().to_string()
    }

    async fn new_user() -> String {
        let user_id = uuid::Uuid::new_v4().to_string();
        let mut data = Obj::new();
        data.insert("user_id".into(), json!(user_id));
        data.insert("username".into(), json!(format!("mcp-{}", tag())));
        data.insert("password".into(), json!("x"));
        user::TABLE.insert(&data, None, false).await.unwrap();
        user_id
    }

    fn client(client_id: &str) -> McpClient {
        McpClient {
            client_id: client_id.to_string(),
            name: "Claude".to_string(),
            redirect_uris: vec!["https://claude.ai/api/mcp/auth_callback".to_string(), "http://localhost:1234/cb".to_string()],
            auth_method: "client_secret_post".to_string(),
            secret_hash: Some("ab".repeat(32)),
        }
    }

    fn code(code_hash: &str, client_id: &str, user_id: &str, expires_at: JsDate) -> McpCode {
        McpCode {
            code_hash: code_hash.to_string(),
            client_id: client_id.to_string(),
            user_id: user_id.to_string(),
            redirect_uri: "https://claude.ai/api/mcp/auth_callback".to_string(),
            redirect_given: true,
            code_challenge: "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM".to_string(),
            scopes: vec!["mcp:read".to_string(), "mcp:write".to_string()],
            expires_at,
        }
    }

    /// Sets a client's timestamps, as if it had registered or been used then.
    async fn backdate(client_id: &str, column: &str, at: JsDate) {
        let mut data = Obj::new();
        data.insert(column.into(), at.to_json());
        CLIENTS_TABLE.update(&json!(client_id), &data, UpdateArgs::default()).await.unwrap();
    }

    fn days_ago(days: f64) -> JsDate {
        JsDate::from_ms(JsDate::now_ms() - days * 24.0 * 60.0 * 60.0 * 1000.0)
    }

    #[test]
    fn a_client_reads_back_as_registered() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let id = tag();
            assert_eq!(get_client(&id).await.unwrap(), None);
            insert_client(&client(&id)).await.unwrap();
            assert_eq!(get_client(&id).await.unwrap(), Some(client(&id)));
            let public = McpClient { client_id: tag(), auth_method: "none".into(), secret_hash: None, ..client(&id) };
            insert_client(&public).await.unwrap();
            assert_eq!(get_client(&public.client_id).await.unwrap(), Some(public));
        })
    }

    #[test]
    fn a_code_is_taken_once_and_not_after_it_expires() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let client_id = tag();
            insert_client(&client(&client_id)).await.unwrap();
            let user_id = new_user().await;
            let live = code(&tag(), &client_id, &user_id, JsDate::from_ms(JsDate::now_ms() + 60_000.0));
            insert_code(&live).await.unwrap();
            let read = get_code(&live.code_hash).await.unwrap().unwrap();
            assert_eq!((read.client_id.as_str(), read.scopes.clone(), read.redirect_given), (client_id.as_str(), live.scopes.clone(), true));
            assert!(take_code(&live.code_hash).await.unwrap());
            assert!(!take_code(&live.code_hash).await.unwrap());
            assert_eq!(get_code(&live.code_hash).await.unwrap(), None);

            let expired = code(&tag(), &client_id, &user_id, JsDate::from_ms(JsDate::now_ms() - 1.0));
            insert_code(&expired).await.unwrap();
            assert_eq!(get_code(&expired.code_hash).await.unwrap(), None);
        })
    }

    #[test]
    fn the_sweep_removes_expired_codes_and_stale_clients_only() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let _removing = REMOVING.lock().await;
            let user_id = new_user().await;
            let [fresh, unused, used, idle] = [tag(), tag(), tag(), tag()];
            for id in [&fresh, &unused, &used, &idle] {
                insert_client(&client(id)).await.unwrap();
            }
            backdate(&unused, "created_at", days_ago(2.0)).await;
            backdate(&used, "created_at", days_ago(400.0)).await;
            backdate(&used, "last_used_at", days_ago(10.0)).await;
            backdate(&idle, "last_used_at", days_ago(400.0)).await;
            let live = code(&tag(), &fresh, &user_id, JsDate::from_ms(JsDate::now_ms() + 60_000.0));
            let expired = code(&tag(), &fresh, &user_id, JsDate::from_ms(JsDate::now_ms() - 1.0));
            let of_idle = code(&tag(), &idle, &user_id, JsDate::from_ms(JsDate::now_ms() + 60_000.0));
            for code in [&live, &expired, &of_idle] {
                insert_code(code).await.unwrap();
            }

            // Other tests add rows too, so what this sweep counts is not this test's alone.
            purge_mcp_oauth(JsDate::now(), days_ago(1.0), days_ago(365.0)).await.unwrap();
            assert!(get_client(&fresh).await.unwrap().is_some());
            assert!(get_client(&used).await.unwrap().is_some());
            assert_eq!(get_client(&unused).await.unwrap(), None);
            assert_eq!(get_client(&idle).await.unwrap(), None);
            assert!(get_code(&live.code_hash).await.unwrap().is_some());
            assert!(!take_code(&expired.code_hash).await.unwrap());
            // A client's codes go with it.
            assert!(!take_code(&of_idle.code_hash).await.unwrap());
        })
    }

    #[test]
    fn a_used_client_is_marked_and_counted_apart() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let id = tag();
            insert_client(&client(&id)).await.unwrap();
            let used_at = || async { CLIENTS_TABLE.query_one(filters! { "client_id" => id.as_str() }).await.unwrap().unwrap().get("last_used_at").cloned() };
            assert_eq!(used_at().await, Some(serde_json::Value::Null));
            assert!(count_unused_clients().await.unwrap() >= 1);
            mark_client_used(&id).await.unwrap();
            assert!(used_at().await.is_some_and(|at| at.is_string()));
            // Registered long ago, but used: not swept as unused.
            backdate(&id, "created_at", days_ago(30.0)).await;
            let _removing = REMOVING.lock().await;
            purge_mcp_oauth(JsDate::now(), days_ago(1.0), days_ago(365.0)).await.unwrap();
            assert!(get_client(&id).await.unwrap().is_some());
        })
    }

    #[test]
    fn the_oldest_unused_clients_are_removed_first_and_used_ones_never() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let _removing = REMOVING.lock().await;
            let year = |y: i32| JsDate::parse(&format!("{y}-01-01T00:00:00.000Z"));
            // Older than any other test's rows, so they are the oldest unused ones.
            let [used, first, second, third] = [tag(), tag(), tag(), tag()];
            for (id, registered) in [(&used, 1989), (&first, 1990), (&second, 1991), (&third, 1992)] {
                insert_client(&client(id)).await.unwrap();
                backdate(id, "created_at", year(registered)).await;
            }
            mark_client_used(&used).await.unwrap();
            let user_id = new_user().await;
            let of_first = code(&tag(), &first, &user_id, JsDate::from_ms(JsDate::now_ms() + 60_000.0));
            insert_code(&of_first).await.unwrap();

            assert_eq!(oldest_unused_client_ids(0).await.unwrap(), Vec::<Json>::new());
            let oldest = oldest_unused_client_ids(2).await.unwrap();
            assert_eq!(oldest, vec![json!(first), json!(second)]);
            assert_eq!(remove_clients_if_unused(&oldest).await.unwrap(), 2);
            assert_eq!(get_client(&first).await.unwrap(), None);
            assert_eq!(get_client(&second).await.unwrap(), None);
            assert!(get_client(&third).await.unwrap().is_some());
            assert!(get_client(&used).await.unwrap().is_some());
            // A removed client's codes go with it.
            assert!(!take_code(&of_first.code_hash).await.unwrap());

            for id in [&used, &third] {
                CLIENTS_TABLE.hard_delete(&json!(id)).await.unwrap();
            }
        })
    }

    #[test]
    fn a_client_signed_in_through_after_it_was_picked_is_not_removed() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let _removing = REMOVING.lock().await;
            let year = |y: i32| JsDate::parse(&format!("{y}-01-01T00:00:00.000Z"));
            let [first, second] = [tag(), tag()];
            for (id, registered) in [(&first, 1980), (&second, 1981)] {
                insert_client(&client(id)).await.unwrap();
                backdate(id, "created_at", year(registered)).await;
            }
            let picked = oldest_unused_client_ids(2).await.unwrap();
            assert_eq!(picked, vec![json!(first), json!(second)]);
            // Signed in through between the read and the removal.
            mark_client_used(&first).await.unwrap();
            assert_eq!(remove_clients_if_unused(&picked).await.unwrap(), 1);
            assert!(get_client(&first).await.unwrap().is_some());
            assert_eq!(get_client(&second).await.unwrap(), None);
            CLIENTS_TABLE.hard_delete(&json!(first)).await.unwrap();
        })
    }
}
