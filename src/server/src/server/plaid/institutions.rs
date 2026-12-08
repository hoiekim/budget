//! Institutions by id.

use std::sync::{LazyLock, Mutex};

use indexmap::IndexMap;
use serde_json::json;

use super::util::{error_code_of, get_client, is_queue_wait_timeout, plaid_error_of};
use crate::common::queue::Queue;
use crate::js::{JsDate, Json, Obj};
use crate::server::logger;
use crate::server::postgres::models::MaskedUser;

/// A sub-cap inside the shared Plaid gate, so one institutions batch cannot
/// take every slot from the sync paths.
static INSTITUTION_QUEUE: LazyLock<Queue> =
    LazyLock::new(|| Queue::new(|| 0, 60_000.0).with_max_inflight(4));

/// Plaid ids come from Link's own catalog, so an id it rejects is not expected
/// to start resolving soon; the one that plausibly could, a freshly connected
/// item's, is forgotten when the item is created.
pub const UNRESOLVABLE_INSTITUTION_TTL: f64 = 1000.0 * 60.0 * 60.0;
const MAX_UNRESOLVABLE_INSTITUTIONS: usize = 10_000;

/// Ids Plaid said do not exist, each with the time its entry expires, oldest
/// first.
#[derive(Default)]
struct UnresolvableInstitutions {
    until: IndexMap<String, f64>,
}

impl UnresolvableInstitutions {
    fn remember(&mut self, id: &str, now: f64) {
        self.until.shift_remove(id);
        if self.until.len() >= MAX_UNRESOLVABLE_INSTITUTIONS {
            // Insertion order with one TTL: the first key is the soonest to expire.
            self.until.shift_remove_index(0);
        }
        self.until
            .insert(id.to_string(), now + UNRESOLVABLE_INSTITUTION_TTL);
    }

    fn contains(&mut self, id: &str, now: f64) -> bool {
        match self.until.get(id) {
            None => false,
            Some(expires_at) if now < *expires_at => true,
            Some(_) => {
                self.until.shift_remove(id);
                false
            }
        }
    }

    fn forget(&mut self, id: &str) {
        self.until.shift_remove(id);
    }
}

// Same scope as the queue: the round trips it saves are metered per deployment.
static UNRESOLVABLE: LazyLock<Mutex<UnresolvableInstitutions>> = LazyLock::new(Mutex::default);

fn unresolvable() -> std::sync::MutexGuard<'static, UnresolvableInstitutions> {
    UNRESOLVABLE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Plaid's answer for an institution_id outside its catalog.
fn is_unknown_institution_error(error: &anyhow::Error) -> bool {
    error_code_of(plaid_error_of(error)) == Some("INVALID_INSTITUTION")
}

/// True while Plaid's last answer for `id` was that no such institution exists.
/// Transient failures are never recorded, so they are asked again next time.
pub fn is_unresolvable_institution(id: &str) -> bool {
    unresolvable().contains(id, JsDate::now_ms())
}

pub fn forget_unresolvable_institution(id: &str) {
    unresolvable().forget(id);
}

/// The fields of Plaid's institution a `JSONInstitution` keeps, in order.
const INSTITUTION_FIELDS: [&str; 10] = [
    "institution_id",
    "name",
    "products",
    "country_codes",
    "url",
    "primary_color",
    "logo",
    "routing_numbers",
    "oauth",
    "status",
];

/// The `JSONInstitution` of a `/institutions/get_by_id` answer: the fields it
/// keeps, each left out where Plaid sent none.
pub fn institution_of(data: &Json) -> anyhow::Result<Json> {
    let institution = match data {
        Json::Null => {
            anyhow::bail!("null is not an object (evaluating 'response.data.institution')")
        }
        Json::Object(map) => map.get("institution"),
        _ => None,
    };
    let institution = match institution {
        None | Some(Json::Null) => anyhow::bail!("Right side of assignment cannot be destructured"),
        Some(Json::Object(map)) => map.clone(),
        Some(_) => Obj::new(),
    };
    let mut picked = Obj::new();
    for field in INSTITUTION_FIELDS {
        if let Some(value) = institution.get(field) {
            picked.insert(field.to_string(), value.clone());
        }
    }
    Ok(Json::Object(picked))
}

/// One institution from Plaid, or `None` when it could not be fetched
/// (logged). A shared-gate slot that does not come by `deadline` (ms since
/// the epoch) fails it with `QueueWaitTimeoutError`, which is not logged here.
async fn get_institution(
    user: &MaskedUser,
    id: &str,
    deadline: Option<f64>,
) -> anyhow::Result<Option<Json>> {
    let client = get_client(Some(user))?;
    // At least 1 ms: a bound of zero or less would wait as long as it takes.
    let max_wait_ms = deadline.map(|deadline| (deadline - JsDate::now_ms()).max(1.0));

    let fetched = async {
        let data = client
            .call_within(
                "/institutions/get_by_id",
                &json!({ "institution_id": id, "country_codes": ["US"] }),
                max_wait_ms,
            )
            .await?;
        institution_of(&data)
    };
    match fetched.await {
        Ok(institution) => Ok(Some(institution)),
        Err(error) if is_queue_wait_timeout(&error) => Err(error),
        Err(error) => {
            if is_unknown_institution_error(&error) {
                unresolvable().remember(id, JsDate::now_ms());
            }
            logger::error(
                "Failed to get institution data",
                Some(&crate::ctx! { "institutionId": id }),
                Some(&error),
            );
            Ok(None)
        }
    }
}

/// Resolves a set of institution ids through the shared concurrency gate. Ids
/// Plaid cannot resolve are absent from the result rather than failing the
/// batch. `max_wait_ms` bounds the whole batch, both queues included, not each
/// id: an id that gets no slot by then is left out and logged at warn.
pub async fn get_institutions_by_ids(
    user: &MaskedUser,
    ids: &[String],
    max_wait_ms: Option<f64>,
) -> anyhow::Result<Vec<Json>> {
    let deadline = max_wait_ms
        .filter(|wait| *wait > 0.0)
        .map(|wait| JsDate::now_ms() + wait);
    let lookups = ids.iter().map(|id| async move {
        let looked_up = match INSTITUTION_QUEUE
            .add(|| get_institution(user, id, deadline), max_wait_ms)
            .await
        {
            Ok(result) => result,
            Err(error) => Err(error.into()),
        };
        match looked_up {
            Err(error) if is_queue_wait_timeout(&error) => {
                logger::warn(
                    "Institution lookup shed by the Plaid concurrency gate",
                    Some(&crate::ctx! { "institutionId": id }),
                    None,
                );
                Ok(None)
            }
            other => other,
        }
    });
    let settled = futures::future::join_all(lookups).await;
    let mut institutions = Vec::new();
    for institution in settled {
        if let Some(institution) = institution? {
            institutions.push(institution);
        }
    }
    Ok(institutions)
}

#[cfg(test)]
mod tests {
    use super::super::util::PlaidError;
    use super::*;

    #[test]
    fn keeps_the_fields_of_a_json_institution_and_drops_the_rest() {
        let data = json!({
            "institution": {
                "institution_id": "ins_1",
                "name": "Bank",
                "products": ["transactions"],
                "country_codes": ["US"],
                "url": null,
                "oauth": false,
                "routing_numbers": [],
                "dtc_numbers": ["1"],
            },
            "request_id": "r",
        });
        assert_eq!(
            institution_of(&data).unwrap(),
            json!({
                "institution_id": "ins_1",
                "name": "Bank",
                "products": ["transactions"],
                "country_codes": ["US"],
                "url": null,
                "routing_numbers": [],
                "oauth": false,
            })
        );
    }

    #[test]
    fn an_answer_without_an_institution_is_a_failure() {
        assert!(institution_of(&json!({ "request_id": "r" })).is_err());
        assert!(institution_of(&json!(null)).is_err());
        assert!(institution_of(&json!({ "institution": null })).is_err());
        assert_eq!(institution_of(&json!("text")).ok(), None);
    }

    #[test]
    fn only_plaids_catalog_miss_counts_as_unknown() {
        let miss = anyhow::Error::from(PlaidError::from_response(
            400,
            json!({ "error_code": "INVALID_INSTITUTION" }),
        ));
        let other = anyhow::Error::from(PlaidError::from_response(
            400,
            json!({ "error_code": "RATE_LIMIT_EXCEEDED" }),
        ));
        let transport = anyhow::Error::from(PlaidError::transport("connection reset"));
        assert!(is_unknown_institution_error(&miss));
        assert!(!is_unknown_institution_error(&other));
        assert!(!is_unknown_institution_error(&transport));
        assert!(!is_unknown_institution_error(&anyhow::anyhow!(
            "INVALID_INSTITUTION"
        )));
    }

    #[test]
    fn a_remembered_id_is_unresolvable_until_its_ttl() {
        let mut cache = UnresolvableInstitutions::default();
        assert!(!cache.contains("ins_bogus", 0.0));
        cache.remember("ins_bogus", 1_000.0);
        assert!(cache.contains("ins_bogus", 1_000.0 + UNRESOLVABLE_INSTITUTION_TTL - 1.0));
        assert!(!cache.contains("ins_bogus", 1_000.0 + UNRESOLVABLE_INSTITUTION_TTL));
        assert!(
            !cache.contains("ins_bogus", 1_000.0),
            "an expired entry is dropped, not revived"
        );
    }

    #[test]
    fn a_forgotten_id_is_asked_again() {
        let mut cache = UnresolvableInstitutions::default();
        cache.remember("ins_new", 0.0);
        cache.remember("ins_other", 0.0);
        cache.forget("ins_new");
        assert!(!cache.contains("ins_new", 1.0));
        assert!(cache.contains("ins_other", 1.0));
    }

    #[test]
    fn a_full_cache_drops_the_soonest_to_expire() {
        let mut cache = UnresolvableInstitutions::default();
        for i in 0..MAX_UNRESOLVABLE_INSTITUTIONS {
            cache.remember(&format!("ins_{i}"), i as f64);
        }
        cache.remember("ins_0", MAX_UNRESOLVABLE_INSTITUTIONS as f64);
        cache.remember("ins_last", MAX_UNRESOLVABLE_INSTITUTIONS as f64);
        assert_eq!(cache.until.len(), MAX_UNRESOLVABLE_INSTITUTIONS);
        let now = MAX_UNRESOLVABLE_INSTITUTIONS as f64;
        assert!(!cache.contains("ins_1", now), "the oldest entry is evicted");
        assert!(
            cache.contains("ins_0", now),
            "re-remembering moves an id to the back"
        );
        assert!(cache.contains("ins_last", now));
    }
}
