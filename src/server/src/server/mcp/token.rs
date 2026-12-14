//! The random values the connector's OAuth server hands out: client ids,
//! client secrets and authorization codes. A client and a code are rows in
//! the database (`repositories::mcp_oauth`), found by id as a session is; a
//! secret or a code is stored only as its SHA-256. The access token itself is
//! an API key (`oauth::token`), so it is stored and revoked as every key is.

use base64::Engine;
use rand::RngCore;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// How long an authorization code holds, in seconds.
pub const CODE_LIFETIME: i64 = 5 * 60;

/// The length of every value [`random_token`] makes: 32 bytes in base64url.
pub const TOKEN_LENGTH: usize = 43;

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// The current time in seconds.
pub fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// A new client id, client secret or code: 32 random bytes, base64url.
pub fn random_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    b64(&bytes)
}

/// Whether `value` could be one [`random_token`] made, so it is worth
/// looking up: anything else, such as a client id signed by an older
/// version, is unknown without asking the database.
pub fn is_token_shape(value: &str) -> bool {
    value.len() == TOKEN_LENGTH && value.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// A secret or a code as it is stored: SHA-256, in hex.
pub fn hash_token(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}

/// Whether `secret` is the one stored as `stored_hash`.
pub fn matches_hash(secret: &str, stored_hash: &str) -> bool {
    bool::from(hash_token(secret).as_bytes().ct_eq(stored_hash.as_bytes()))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_random_and_of_one_shape() {
        let (a, b) = (random_token(), random_token());
        assert_ne!(a, b);
        assert!(is_token_shape(&a) && is_token_shape(&b));
        assert!(!is_token_shape(""));
        assert!(!is_token_shape(&format!("{}=", &a[..42])));
        assert!(!is_token_shape(&format!("{a}x")));
        assert!(!is_token_shape("mcp1.eyJ0eXAiOiJjbGllbnQifQ.AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"));
    }

    #[test]
    fn a_secret_matches_only_its_own_hash() {
        let secret = random_token();
        let stored = hash_token(&secret);
        assert_eq!(stored.len(), 64);
        assert_ne!(stored, secret);
        assert!(matches_hash(&secret, &stored));
        assert!(!matches_hash(&random_token(), &stored));
        assert!(!matches_hash("", &stored));
        assert!(!matches_hash(&secret, ""));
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
