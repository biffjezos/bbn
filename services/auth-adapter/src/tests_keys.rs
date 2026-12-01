//! Ed25519 user tokens, the legacy HS256 entry and the start-up checks of the key configuration.

use hmmly_auth_core::generate_ed25519;
use hmmly_auth_opaque::wire;
use serde_json::{Value, json};

use super::tests::{b64url_decode, now, old_sign};
use super::*;

const JWT: &str = "legacy-jwt-secret-for-tests-only";
const SVC: &str = "service-secret-for-tests-only";

async fn db() -> Database {
    mongodb::Client::with_uri_str("mongodb://127.0.0.1:1/?serverSelectionTimeoutMS=200").await.unwrap().database("unused")
}

fn keypair() -> (String, String) {
    let (private, public) = generate_ed25519().unwrap();
    (wire::encode(private), wire::encode(public))
}

fn cfg(signing: Option<&str>, kid: Option<&str>, public: Option<&str>, legacy: Option<&str>) -> Result<AuthConfig, String> {
    AuthConfig::from_values(JWT, SVC, signing, kid, public, legacy)
}

fn start_error(cfg: &AuthConfig, db: Database) -> String {
    match AuthContext::with_config(cfg, db) {
        Err(e) => e,
        Ok(_) => panic!("the service should have refused to start"),
    }
}

fn params() -> UserTokenParams<'static> {
    UserTokenParams { sub: "65f000000000000000000001", role: "user", tier: "regular", tv: 2, account_type: "user", ttl_secs: 600 }
}

fn header(token: &str) -> Value {
    serde_json::from_slice(&b64url_decode(token.split('.').next().unwrap())).unwrap()
}

fn old_hs256_user_token() -> String {
    old_sign(JWT, &json!({ "sub": "65f000000000000000000001", "role": "user", "tier": "regular", "tv": 2, "exp": now() + 600, "iat": now(), "account_type": "user" }))
}

#[tokio::test]
async fn the_issuer_signs_with_ed25519_and_every_verifier_accepts_it() {
    let (private, public) = keypair();
    let keys = format!("k1:{public}");
    let issuer = AuthContext::with_config(&cfg(Some(&private), None, Some(&keys), None).unwrap(), db().await).unwrap();
    let token = issuer.issue_user_token(params()).unwrap();
    let h = header(&token);
    assert_eq!((h["alg"].as_str(), h["kid"].as_str()), (Some("EdDSA"), Some("k1")), "{h}");
    assert_eq!(issuer.decode_user_token(&token).unwrap().tv, Some(2));

    // a verify-only service: public key (no signing key) and still the legacy secret
    let verifier = AuthContext::with_config(&cfg(None, None, Some(&keys), None).unwrap(), db().await).unwrap();
    let claims = verifier.decode_user_token(&token).unwrap();
    assert_eq!((claims.sub.as_str(), claims.role.as_str(), claims.account_type.as_str()), ("65f000000000000000000001", "user", "user"));
    // ... and the standalone decoder used by the gateway and the server
    let decoder = TokenDecoder::from_config(&cfg(None, None, Some(&keys), None).unwrap()).unwrap();
    assert_eq!(decoder.decode(&token).unwrap().sub, "65f000000000000000000001");
    // guest tokens are signed the same way
    assert_eq!(header(&issuer.issue_guest_token("g1").unwrap())["alg"], "EdDSA");
}

#[tokio::test]
async fn old_hs256_tokens_keep_working_until_the_legacy_entry_is_switched_off() {
    let (_, public) = keypair();
    let keys = format!("k1:{public}");
    let old = old_hs256_user_token();
    let during = TokenDecoder::from_config(&cfg(None, None, Some(&keys), None).unwrap()).unwrap();
    assert_eq!(during.decode(&old).unwrap().tv, Some(2), "nobody is logged out by the switch");
    let after = TokenDecoder::from_config(&cfg(None, None, Some(&keys), Some("off")).unwrap()).unwrap();
    assert!(after.decode(&old).is_err(), "with the legacy entry off an HS256 token is refused");
}

#[tokio::test]
async fn a_service_without_the_signing_key_cannot_mint_tokens() {
    let (_, public) = keypair();
    let keys = format!("k1:{public}");
    // legacy off + no signing key: nothing can be issued at all
    let only_verifies = AuthContext::with_config(&cfg(None, None, Some(&keys), Some("off")).unwrap(), db().await).unwrap();
    assert!(only_verifies.issue_user_token(params()).is_err());
    assert!(only_verifies.issue_guest_token("g").is_err());
}

#[tokio::test]
async fn forged_and_confused_tokens_are_refused() {
    let (private, public) = keypair();
    let (other_private, other_public) = keypair();
    let keys = format!("k1:{public}");
    let decoder = TokenDecoder::from_config(&cfg(None, None, Some(&keys), Some("off")).unwrap()).unwrap();

    // signed by a different key but claiming kid k1
    let impostor = AuthContext::with_config(&cfg(Some(&other_private), Some("k1"), Some(&format!("k1:{other_public}")), None).unwrap(), db().await).unwrap();
    assert!(decoder.decode(&impostor.issue_user_token(params()).unwrap()).is_err(), "wrong key under the right kid");
    // a key id nobody configured
    let unknown = AuthContext::with_config(&cfg(Some(&private), Some("k9"), Some(&format!("k9:{public}")), None).unwrap(), db().await).unwrap();
    assert!(decoder.decode(&unknown.issue_user_token(params()).unwrap()).is_err(), "unknown kid");
    // HS256 token whose secret is the PUBLIC key (the classic confusion attack)
    let confused = old_sign(&public, &json!({ "sub": "x", "role": "admin", "account_type": "user", "tv": 0, "exp": now() + 600, "iat": now() }));
    assert!(decoder.decode(&confused).is_err());
    // alg none
    let none = format!("{}.{}.", "eyJhbGciOiJub25lIiwidHlwIjoiSldUIn0", "eyJzdWIiOiJ4Iiwicm9sZSI6ImFkbWluIn0");
    assert!(decoder.decode(&none).is_err());
}

#[tokio::test]
async fn misconfiguration_stops_the_service_with_a_clear_message() {
    let (private, public) = keypair();
    let (_, other_public) = keypair();
    let d = db().await;
    // signing key whose public key is not in the list (or a mismatched pair)
    let missing = cfg(Some(&private), None, None, None).unwrap();
    assert!(start_error(&missing, d.clone()).contains("USER_TOKEN_PUBLIC_KEYS"));
    let mismatch = cfg(Some(&private), None, Some(&format!("k1:{other_public}")), None).unwrap();
    assert!(start_error(&mismatch, d.clone()).contains("USER_TOKEN_PUBLIC_KEYS"));
    // not a key at all
    let junk = cfg(Some(&wire::encode(b"not a pkcs8 key")), None, Some(&format!("k1:{public}")), None).unwrap();
    let _ = start_error(&junk, d.clone());

    assert!(cfg(None, None, Some("k1:%%%"), None).unwrap_err().contains("base64"));
    assert!(cfg(None, None, Some(&format!("k1:{}", wire::encode(b"short"))), None).unwrap_err().contains("32 bytes"));
    assert!(cfg(None, None, Some(&format!("bad kid:{public}")), None).unwrap_err().contains("key id"));
    assert!(cfg(None, None, Some(&format!("k1:{public},k1:{public}")), None).unwrap_err().contains("twice"));
    assert!(cfg(None, None, Some("nocolon"), None).is_err());
    assert!(cfg(None, Some("bad kid"), None, None).is_ok(), "the kid only matters together with a signing key");
    assert!(cfg(Some(&private), Some("bad kid"), Some(&format!("k1:{public}")), None).is_err());
    assert!(cfg(None, None, None, Some("maybe")).unwrap_err().contains("on or off"));
    assert!(cfg(None, None, None, Some("off")).unwrap_err().contains("USER_TOKEN_PUBLIC_KEYS"), "legacy off with no keys would accept nothing");
    // an empty HS256 secret would let anyone forge tokens
    assert!(AuthConfig::from_values("", SVC, None, None, None, None).unwrap_err().contains("empty"));
    assert!(AuthConfig::from_values("", SVC, None, None, Some(&format!("k1:{public}")), Some("off")).is_ok(), "no secret needed once the legacy entry is off");
}

#[test]
fn the_debug_output_never_contains_a_secret() {
    let (private, public) = keypair();
    let c = cfg(Some(&private), None, Some(&format!("k1:{public}")), None).unwrap();
    let shown = format!("{c:?}");
    assert!(!shown.contains(JWT) && !shown.contains(SVC) && !shown.contains(&private), "{shown}");
}
