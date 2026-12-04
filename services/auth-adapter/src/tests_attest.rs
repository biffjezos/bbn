//! The live human check's attestations: made with the verification service's own key, valid for one audience, never
//! valid as any other kind of token, and the key variables follow the same rules as every other key.

use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
};

use hmmly_auth_core::{AttestationVerifier, UsedTokens, User, Verifier};
use hmmly_auth_opaque::wire;
use hmmly_verification_core::attest::{Attester, KeyProofExt};

use super::tests_support::*;
use super::*;

/// The statements are signed by the verification library, exactly as the service does it (keys from our config).
fn issuer(keys: &Keys) -> Attester {
    let k = AttestationKeys::from_config(&keys.config(Role::VERIFICATION)).expect("keys");
    Attester::new(&k.signing_key_pkcs8, &k.public_key).expect("valid issuer")
}

/// What a consumer does: the public key under the key id `verification`, its own audience.
fn verifier(keys: &Keys, audience: &str) -> AttestationVerifier {
    AttestationVerifier::new()
        .with_ed25519("verification", &wire::decode(&keys.attestation.public).unwrap())
        .unwrap()
        .expect_audience(audience)
}

const SESSION: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f90";
const PK: &str =
    "BAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

#[test]
fn the_key_proof_names_the_session_the_challenge_and_the_key_for_the_browser() {
    let keys = Keys::new();
    let token = issuer(&keys).key_proof(SESSION, "blink", PK).unwrap();
    let a = verifier(&keys, "browser").verify_attestation::<KeyProofExt>(&token).unwrap();
    assert_eq!((a.sub.as_str(), a.iss.as_str(), a.aud.as_str()), (SESSION, "verification", "browser"));
    assert_eq!(a.ext, KeyProofExt { challenge: "blink".into(), pk: PK.into() });
    assert_eq!(a.exp - a.iat, 150);
    assert!(a.jti.len() == 32 && a.jti.bytes().all(|b| b.is_ascii_hexdigit()));
}

#[test]
fn the_pass_is_for_the_authority_and_carries_the_headshot_digest() {
    let keys = Keys::new();
    let digest = "ab".repeat(32);
    let token = issuer(&keys).pass(SESSION, "both_palms", Some(&digest)).unwrap();
    let a = verifier(&keys, "authority").verify_attestation::<PassExt>(&token).unwrap();
    assert_eq!((a.sub.as_str(), a.aud.as_str()), (SESSION, "authority"));
    assert_eq!(a.ext, PassExt { challenge: "both_palms".into(), hs: Some(digest) });
    assert_eq!(a.exp - a.iat, 15 * 60);
    // no digest -> no field at all
    let bare = issuer(&keys).pass(SESSION, "blink", None).unwrap();
    assert_eq!(verifier(&keys, "authority").verify_attestation::<PassExt>(&bare).unwrap().ext.hs, None);
}

#[test]
fn each_statement_is_valid_for_its_own_audience_only() {
    let keys = Keys::new();
    let i = issuer(&keys);
    let proof = i.key_proof(SESSION, "blink", PK).unwrap();
    let pass = i.pass(SESSION, "blink", None).unwrap();
    assert!(verifier(&keys, "authority").verify_attestation::<KeyProofExt>(&proof).is_err(), "a key proof is no pass");
    assert!(verifier(&keys, "browser").verify_attestation::<PassExt>(&pass).is_err(), "a pass is no key proof");
    assert!(verifier(&keys, "location").verify_attestation::<PassExt>(&pass).is_err());
}

#[test]
fn another_key_or_a_tampered_token_is_refused() {
    let keys = Keys::new();
    let token = issuer(&keys).pass(SESSION, "blink", None).unwrap();
    assert!(verifier(&Keys::new(), "authority").verify_attestation::<PassExt>(&token).is_err(), "another issuer's key");
    let mut bytes = token.clone().into_bytes();
    let n = bytes.len() - 3;
    bytes[n] = if bytes[n] == b'A' { b'B' } else { b'A' };
    assert!(verifier(&keys, "authority").verify_attestation::<PassExt>(&String::from_utf8(bytes).unwrap()).is_err());
}

#[tokio::test]
async fn no_other_kind_of_token_accepts_an_attestation() {
    let keys = Keys::new();
    let token = issuer(&keys).pass(SESSION, "blink", None).unwrap();
    // as a login token: the user decoder (the gateway's and the server's) with the attestation key registered too
    let user_verifier =
        Verifier::<User>::new().with_ed25519("verification", &wire::decode(&keys.attestation.public).unwrap()).unwrap();
    assert!(user_verifier.verify_user::<BbnExt>(&token).is_err());
    assert!(keys.issuer().await.decode_user_token(&token).is_err());
    // and a login token is no attestation
    let login = keys.user_token("user").await;
    assert!(verifier(&keys, "authority").verify_attestation::<PassExt>(&login).is_err());
}

#[test]
fn the_key_variables_follow_the_rules_of_every_other_key() {
    let keys = Keys::new();
    // the verification service signs and must have both variables
    assert!(AuthConfig::from_vars(Role::VERIFICATION, &keys.vars(Role::VERIFICATION)).is_ok());
    let mut v = keys.vars(Role::VERIFICATION);
    v.attestation_signing = None;
    assert!(AuthConfig::from_vars(Role::VERIFICATION, &v).err().unwrap().contains("ATTESTATION_SIGNING_KEY"));
    let mut v = keys.vars(Role::VERIFICATION);
    v.attestation_public = None;
    assert!(AuthConfig::from_vars(Role::VERIFICATION, &v).err().unwrap().contains("ATTESTATION_PUBLIC_KEYS"));
    // nobody else may hold the signing key
    for role in [
        Role::AUTHORITY,
        Role::USERS,
        Role::BLOCKS,
        Role::LOCATION,
        Role::MESSAGES,
        Role::FAVOURITES,
        Role::GATEWAY,
        Role::SERVER,
    ] {
        let mut v = keys.vars(role);
        v.attestation_signing = Some(wire::encode(&keys.attestation.private));
        assert!(AuthConfig::from_vars(role, &v).err().unwrap().contains("must not be set"), "{}", role.audience);
    }
    // the public server may show the public key, and starts without it
    let mut v = keys.vars(Role::SERVER);
    assert!(public_keys_for_page_text(&keys, &v).unwrap().starts_with("verification:"));
    v.attestation_public = None;
    assert!(AuthConfig::from_vars(Role::SERVER, &v).is_ok());
    assert_eq!(public_keys_for_page_text(&keys, &v), None);
}

fn public_keys_for_page_text(keys: &Keys, v: &KeyVars) -> Option<String> {
    let _ = keys;
    super::attest::public_keys_for_page(&AuthConfig::from_vars(Role::SERVER, v).unwrap())
}

#[test]
fn the_service_gets_its_key_pair_and_the_library_refuses_a_pair_that_does_not_match() {
    let keys = Keys::new();
    let ok = AttestationKeys::from_config(&keys.config(Role::VERIFICATION)).unwrap();
    assert!(Attester::new(&ok.signing_key_pkcs8, &ok.public_key).is_ok());
    // a public key that is not the pair of the signing key: the library stops the service at start
    let mut v = keys.vars(Role::VERIFICATION);
    v.attestation_public = Some(format!("verification:{}", Keys::new().attestation.public));
    let other = AttestationKeys::from_config(&AuthConfig::from_vars(Role::VERIFICATION, &v).unwrap()).unwrap();
    assert_eq!(Attester::new(&other.signing_key_pkcs8, &other.public_key).err().unwrap().code(), "KEY_PAIR_MISMATCH");
    // listed under another key id: this service's key is the one under `verification`
    let mut v = keys.vars(Role::VERIFICATION);
    v.attestation_public = Some(format!("other:{}", keys.attestation.public));
    let cfg = AuthConfig::from_vars(Role::VERIFICATION, &v).unwrap();
    assert!(AttestationKeys::from_config(&cfg).err().unwrap().contains("key id `verification`"));
    // junk
    let mut v = keys.vars(Role::VERIFICATION);
    v.attestation_signing = Some(wire::encode(b"not a pkcs8 key"));
    let junk = AttestationKeys::from_config(&AuthConfig::from_vars(Role::VERIFICATION, &v).unwrap()).unwrap();
    assert_eq!(Attester::new(&junk.signing_key_pkcs8, &junk.public_key).err().unwrap().code(), "BAD_SIGNING_KEY");
}

#[test]
fn the_revocation_hook_fails_closed_when_the_database_cannot_answer() {
    // (a revoked-token lookup against an unreachable database must be an error, never "not revoked")
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let store = MongoVersions { db: db().await };
        assert!(store.token_status(&"a".repeat(32)).await.is_err());
    });
}

// ── the authority accepts a pass once ─────────────────────────────────────────

/// An atomic insert-if-absent under one lock, like the unique `_id` of the real store.
#[derive(Default, Clone)]
struct MemoryUsed(Arc<Mutex<HashSet<String>>>);
impl UsedTokens for MemoryUsed {
    async fn first_use(&self, jti: &str, _expires_at: u64) -> Result<bool, AuthError> {
        Ok(self.0.lock().unwrap().insert(jti.to_string()))
    }
}

/// A store that is down.
struct FailingUsed;
impl UsedTokens for FailingUsed {
    async fn first_use(&self, _jti: &str, _expires_at: u64) -> Result<bool, AuthError> {
        Err(AuthError::internal("store down"))
    }
}

fn consumer<U: UsedTokens>(keys: &Keys, used: U) -> AttestationConsumer<U> {
    AttestationConsumer::with_store(&keys.config(Role::AUTHORITY), used).unwrap().expect("keys are configured")
}

#[tokio::test]
async fn a_pass_is_accepted_once_and_names_the_session_the_challenge_and_the_headshot() {
    let keys = Keys::new();
    let c = consumer(&keys, MemoryUsed::default());
    let digest = "cd".repeat(32);
    let token = issuer(&keys).pass(SESSION, "both_palms", Some(&digest)).unwrap();
    let pass = c.consume_pass(&token).await.unwrap();
    assert_eq!(
        pass,
        PassClaims { session_id: SESSION.into(), challenge: "both_palms".into(), headshot_sha256: Some(digest) }
    );
    assert!(matches!(c.consume_pass(&token).await, Err(AuthError::AttestationUsed)), "the second use is refused");
}

#[tokio::test]
async fn twenty_parallel_uses_of_one_pass_accept_exactly_one() {
    let keys = Keys::new();
    let c = Arc::new(consumer(&keys, MemoryUsed::default()));
    let token = issuer(&keys).pass(SESSION, "blink", None).unwrap();
    let handles: Vec<_> = (0..20)
        .map(|_| {
            let (c, t) = (c.clone(), token.clone());
            tokio::spawn(async move { c.consume_pass(&t).await.is_ok() })
        })
        .collect();
    let mut accepted = 0;
    for h in handles {
        accepted += usize::from(h.await.unwrap());
    }
    assert_eq!(accepted, 1);
}

#[tokio::test]
async fn a_refused_token_does_not_burn_a_good_pass_and_a_store_failure_never_accepts() {
    let keys = Keys::new();
    let c = consumer(&keys, MemoryUsed::default());
    let token = issuer(&keys).pass(SESSION, "blink", None).unwrap();
    // a tampered copy, a key proof (wrong audience) and one signed by a stranger are refused...
    let mut bytes = token.clone().into_bytes();
    let n = bytes.len() - 3;
    bytes[n] = if bytes[n] == b'A' { b'B' } else { b'A' };
    assert!(c.consume_pass(&String::from_utf8(bytes).unwrap()).await.is_err());
    assert!(c.consume_pass(&issuer(&keys).key_proof(SESSION, "blink", PK).unwrap()).await.is_err());
    assert!(c.consume_pass(&issuer(&Keys::new()).pass(SESSION, "blink", None).unwrap()).await.is_err());
    // ...and none of them used up the good one
    assert!(c.consume_pass(&token).await.is_ok());
    // a store that is down accepts nothing
    let down = consumer(&keys, FailingUsed);
    let fresh = issuer(&keys).pass(SESSION, "blink", None).unwrap();
    assert!(down.consume_pass(&fresh).await.is_err());
}

#[test]
fn without_a_configured_key_the_authority_has_no_consumer_and_other_roles_cannot_have_one() {
    let keys = Keys::new();
    let mut v = keys.vars(Role::AUTHORITY);
    v.attestation_public = None;
    let cfg = AuthConfig::from_vars(Role::AUTHORITY, &v).expect("the authority starts without the key");
    assert!(AttestationConsumer::with_store(&cfg, MemoryUsed::default()).unwrap().is_none());
    // only a role that consumes may build a consumer
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let cfg = keys.config(Role::USERS);
        assert!(AttestationConsumer::from_config(&cfg, db().await).is_err());
    });
}

#[tokio::test]
async fn a_correctly_signed_pass_that_lives_longer_than_fifteen_minutes_is_refused() {
    let keys = Keys::new();
    let c = consumer(&keys, MemoryUsed::default());
    let signer = hmmly_auth_core::AttestationSigner::ed25519(&keys.attestation.private, "verification").unwrap();
    let make = |minutes: u64| {
        let a = hmmly_auth_core::Attestation::new(
            "verification",
            SESSION,
            "authority",
            std::time::Duration::from_secs(minutes * 60),
            PassExt { challenge: "blink".into(), hs: None },
        )
        .unwrap();
        signer.issue(&a).unwrap()
    };
    assert!(c.consume_pass(&make(20)).await.is_err(), "20 minutes is above what this consumer accepts");
    assert!(c.consume_pass(&make(15)).await.is_ok(), "15 minutes is the limit");
}
