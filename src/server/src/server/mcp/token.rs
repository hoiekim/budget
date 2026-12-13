//! The signed values the connector's OAuth server hands out: client ids,
//! client secrets and authorization codes. The access token itself is an API
//! key (`oauth::token`), so it is stored and revoked as every key is.
//!
//! Each signed value is `mcp1.<payload>.<mac>`: the payload is base64url
//! JSON naming its kind (`typ`), and the MAC is HMAC-SHA256 over
//! `mcp1.<payload>` under a key derived from `MCP_SECRET` for this use alone.
//! A value of one kind is never accepted as another.

use base64::Engine;
use hmac::{Hmac, Mac};
use rand::RngCore;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

const PREFIX: &str = "mcp1";
const KEY_INFO: &[u8] = b"budget mcp oauth signing key v1";
const CLIENT_SECRET_INFO: &str = "client-secret:";

/// How long an authorization code holds, in seconds.
pub const CODE_LIFETIME: i64 = 5 * 60;

/// The longest value [`Signer::open`] reads; anything longer is not ours.
pub const MAX_TOKEN_LENGTH: usize = 8 * 1024;

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// The current time in seconds.
pub fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// A digest of a client id short enough to carry in every code.
pub fn client_digest(client_id: &str) -> String {
    b64(&Sha256::digest(client_id.as_bytes())[..16])
}

/// A registered client. Its id is this, signed: registration stores nothing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Client {
    pub typ: String,
    pub name: String,
    pub redirect_uris: Vec<String>,
    /// `none` for a public client, or how a confidential one presents its secret.
    pub auth: String,
    pub iat: i64,
    /// A random id, so every registration is a client of its own.
    pub jti: String,
}

/// What a granted authorization code carries to the token endpoint.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Code {
    pub typ: String,
    /// The user who allowed access.
    pub sub: String,
    /// [`client_digest`] of the client the code was issued to.
    pub cid: String,
    pub redirect_uri: String,
    /// The PKCE S256 challenge.
    pub challenge: String,
    pub exp: i64,
    /// A random id, so a code can be refused the second time it is redeemed.
    pub jti: String,
    /// The authorization request named `redirect_uri`, so redeeming the code
    /// must name it too (RFC 6749 §4.1.3).
    pub redirect_given: bool,
    /// The scopes the user allowed: the API key the code is redeemed for holds them.
    pub scopes: Vec<String>,
}

pub const TYP_CLIENT: &str = "client";
pub const TYP_CODE: &str = "code";

/// Signs and opens the values, under a key derived from a secret.
pub struct Signer {
    key: [u8; 32],
}

impl Signer {
    /// The key is HMAC-SHA256 of [`KEY_INFO`] under the secret, so the secret
    /// itself never signs anything.
    pub fn from_secret(secret: &str) -> Signer {
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC takes a key of any length");
        mac.update(KEY_INFO);
        Signer { key: mac.finalize().into_bytes().into() }
    }

    fn mac(&self, message: &str) -> Vec<u8> {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.key).expect("HMAC takes a key of any length");
        mac.update(message.as_bytes());
        mac.finalize().into_bytes().to_vec()
    }

    pub fn seal<T: Serialize>(&self, claims: &T) -> String {
        let payload = b64(&serde_json::to_vec(claims).expect("the claims serialize"));
        let signed = format!("{PREFIX}.{payload}");
        let mac = b64(&self.mac(&signed));
        format!("{signed}.{mac}")
    }

    /// The claims of a value this signer sealed with kind `typ`, or `None`
    /// for anything else: a bad signature, another kind, or an expired one
    /// (when the kind has an `exp`).
    pub fn open<T: DeserializeOwned>(&self, value: &str, typ: &str) -> Option<T> {
        if value.len() > MAX_TOKEN_LENGTH {
            return None;
        }
        let (signed, mac) = value.rsplit_once('.')?;
        let payload = signed.strip_prefix(PREFIX)?.strip_prefix('.')?;
        let given = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(mac).ok()?;
        if !bool::from(self.mac(signed).ct_eq(&given)) {
            return None;
        }
        let json: serde_json::Value =
            serde_json::from_slice(&base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload).ok()?).ok()?;
        if json.get("typ").and_then(serde_json::Value::as_str) != Some(typ) {
            return None;
        }
        if let Some(exp) = json.get("exp") {
            if exp.as_i64().is_none_or(|exp| exp <= now()) {
                return None;
            }
        }
        serde_json::from_value(json).ok()
    }

    /// The secret of a confidential client, derived from its id.
    pub fn client_secret(&self, client_id: &str) -> String {
        b64(&self.mac(&format!("{CLIENT_SECRET_INFO}{client_id}")))
    }

    pub fn is_client_secret(&self, client_id: &str, secret: &str) -> bool {
        bool::from(self.client_secret(client_id).as_bytes().ct_eq(secret.as_bytes()))
    }
}

/// `BASE64URL(SHA256(verifier))`, the S256 challenge of a PKCE verifier.
pub fn s256_challenge(verifier: &str) -> String {
    b64(&Sha256::digest(verifier.as_bytes()))
}

/// Whether a PKCE verifier, or an S256 challenge, is well formed (RFC 7636
/// §4.1, §4.2): 43 to 128 of the unreserved characters.
pub fn is_valid_verifier(verifier: &str) -> bool {
    (43..=128).contains(&verifier.len())
        && verifier.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'))
}

/// A random id for a client or a code.
pub fn random_id() -> String {
    let mut bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut bytes);
    b64(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "TEST_SECRET_DO_NOT_USE_0123456789";

    fn code(exp: i64) -> Code {
        Code {
            typ: TYP_CODE.into(),
            sub: "user-1".into(),
            cid: client_digest("client"),
            redirect_uri: "https://claude.ai/api/mcp/auth_callback".into(),
            challenge: "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM".into(),
            exp,
            jti: random_id(),
            redirect_given: true,
            scopes: vec!["mcp:accounts".into()],
        }
    }

    #[test]
    fn a_sealed_value_opens_as_its_own_kind_only() {
        let signer = Signer::from_secret(SECRET);
        let granted = code(now() + 60);
        let sealed = signer.seal(&granted);
        assert!(sealed.starts_with("mcp1."));
        assert_eq!(signer.open::<Code>(&sealed, TYP_CODE), Some(granted));
        assert_eq!(signer.open::<Code>(&sealed, TYP_CLIENT), None);
    }

    #[test]
    fn a_value_signed_under_another_secret_or_altered_is_refused() {
        let signer = Signer::from_secret(SECRET);
        let other = Signer::from_secret("OTHER_TEST_SECRET_0123456789abcdef");
        assert_eq!(signer.open::<Code>(&other.seal(&code(now() + 60)), TYP_CODE), None);

        let sealed = signer.seal(&code(now() + 60));
        let (head, mac) = sealed.rsplit_once('.').unwrap();
        let forged_payload = b64(&serde_json::to_vec(&code(now() + 999_999)).unwrap());
        assert_eq!(signer.open::<Code>(&format!("mcp1.{forged_payload}.{mac}"), TYP_CODE), None);
        assert_eq!(signer.open::<Code>(&format!("{head}.{mac}x"), TYP_CODE), None);
        assert_eq!(signer.open::<Code>(&format!("mcp2{}", &sealed[4..]), TYP_CODE), None);
        assert_eq!(signer.open::<Code>("", TYP_CODE), None);
        assert_eq!(signer.open::<Code>("mcp1..", TYP_CODE), None);
        assert_eq!(signer.open::<Code>(&"a".repeat(MAX_TOKEN_LENGTH + 1), TYP_CODE), None);
    }

    #[test]
    fn an_expired_value_is_refused() {
        let signer = Signer::from_secret(SECRET);
        assert_eq!(signer.open::<Code>(&signer.seal(&code(now() - 1)), TYP_CODE), None);
        assert_eq!(signer.open::<Code>(&signer.seal(&code(now())), TYP_CODE), None);
    }

    #[test]
    fn the_secret_itself_is_not_the_signing_key() {
        let payload = format!("mcp1.{}", b64(&serde_json::to_vec(&code(now() + 60)).unwrap()));
        let mut mac = Hmac::<Sha256>::new_from_slice(SECRET.as_bytes()).unwrap();
        mac.update(payload.as_bytes());
        let forged = format!("{payload}.{}", b64(&mac.finalize().into_bytes()));
        assert_eq!(Signer::from_secret(SECRET).open::<Code>(&forged, TYP_CODE), None);
    }

    #[test]
    fn client_secrets_are_bound_to_their_client() {
        let signer = Signer::from_secret(SECRET);
        let secret = signer.client_secret("client-a");
        assert!(signer.is_client_secret("client-a", &secret));
        assert!(!signer.is_client_secret("client-b", &secret));
        assert!(!signer.is_client_secret("client-a", ""));
        assert_ne!(Signer::from_secret("OTHER_TEST_SECRET_0123456789abcdef").client_secret("client-a"), secret);
    }

    #[test]
    fn pkce_s256() {
        // RFC 7636 appendix B.
        assert_eq!(s256_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
        assert!(is_valid_verifier("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"));
        assert!(is_valid_verifier(&"a".repeat(43)));
        assert!(is_valid_verifier(&"a".repeat(128)));
        assert!(!is_valid_verifier(&"a".repeat(42)));
        assert!(!is_valid_verifier(&"a".repeat(129)));
        assert!(!is_valid_verifier(&format!("{}+", "a".repeat(43))));
    }
}
