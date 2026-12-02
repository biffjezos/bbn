//! The live human check's attestations: made with the verification service's own key, valid for one audience, never
//! valid as any other kind of token, and the key variables follow the same rules as every other key.

use hmmly_auth_core::{AttestationVerifier, User, Verifier};
use hmmly_auth_opaque::wire;

use super::tests_support::*;
use super::*;

fn issuer(keys: &Keys) -> AttestationIssuer {
    AttestationIssuer::from_config(&keys.config(Role::VERIFICATION)).expect("valid issuer")
}

/// What a consumer does: the public key under the key id `verification`, its own audience.
fn verifier(keys: &Keys, audience: &str) -> AttestationVerifier {
    AttestationVerifier::new().with_ed25519("verification", &wire::decode(&keys.attestation.public).unwrap()).unwrap().expect_audience(audience)
}

const SESSION: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f90";
const PK: &str = "BAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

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
    let user_verifier = Verifier::<User>::new().with_ed25519("verification", &wire::decode(&keys.attestation.public).unwrap()).unwrap();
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
    for role in [Role::AUTHORITY, Role::USERS, Role::BLOCKS, Role::LOCATION, Role::MESSAGES, Role::FAVOURITES, Role::GATEWAY, Role::SERVER] {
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
fn a_public_key_that_does_not_match_the_signing_key_stops_the_service_at_start() {
    let keys = Keys::new();
    let mut v = keys.vars(Role::VERIFICATION);
    v.attestation_public = Some(format!("verification:{}", Keys::new().attestation.public));
    let cfg = AuthConfig::from_vars(Role::VERIFICATION, &v).unwrap();
    assert!(AttestationIssuer::from_config(&cfg).err().unwrap().contains("must contain the public key"));
    // listed under another key id: the issuer is always `verification`
    let mut v = keys.vars(Role::VERIFICATION);
    v.attestation_public = Some(format!("other:{}", keys.attestation.public));
    let cfg = AuthConfig::from_vars(Role::VERIFICATION, &v).unwrap();
    assert!(AttestationIssuer::from_config(&cfg).is_err());
    // junk
    let mut v = keys.vars(Role::VERIFICATION);
    v.attestation_signing = Some(wire::encode(b"not a pkcs8 key"));
    let cfg = AuthConfig::from_vars(Role::VERIFICATION, &v).unwrap();
    assert!(AttestationIssuer::from_config(&cfg).err().unwrap().contains("not a usable Ed25519 key"));
}

#[test]
fn the_revocation_hook_fails_closed_when_the_database_cannot_answer() {
    // (a revoked-token lookup against an unreachable database must be an error, never "not revoked")
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let store = MongoVersions { db: db().await };
        assert!(store.token_revoked(&"a".repeat(32)).await.is_err());
    });
}
