//! Ed25519 user tokens and the start-up checks of the key configuration.

use hmmly_auth_opaque::wire;
use serde_json::{Value, json};

use super::tests_support::*;
use super::*;

fn header(token: &str) -> Value {
    serde_json::from_slice(&b64url_decode(token.split('.').next().unwrap())).unwrap()
}

fn params() -> UserTokenParams<'static> {
    UserTokenParams {
        sub: "65f000000000000000000001",
        role: "user",
        tier: "regular",
        tv: 2,
        account_type: "user",
        channel: crate::roles::Channel::Web,
        jti: "jti-for-tests",
        ttl_secs: 600,
    }
}

fn build(keys: &Keys, role: Role, f: &dyn Fn(&mut KeyVars)) -> Result<AuthConfig, String> {
    let mut v = keys.vars(role);
    f(&mut v);
    AuthConfig::from_vars(role, &v)
}

#[tokio::test]
async fn the_issuer_signs_with_ed25519_and_every_verifier_accepts_it() {
    let keys = Keys::new();
    let issuer = keys.issuer().await;
    let token = issuer.issue_user_token(params()).unwrap();
    let h = header(&token);
    assert_eq!((h["alg"].as_str(), h["kid"].as_str()), (Some("EdDSA"), Some("k1")), "{h}");
    assert_eq!(issuer.decode_user_token(&token).unwrap().tv, Some(2));

    // a verify-only service, and the standalone decoder used by the gateway and the server
    let claims = keys.ctx(Role::USERS).await.decode_user_token(&token).unwrap();
    assert_eq!(
        (claims.sub.as_str(), claims.role.as_str(), claims.account_type.as_str()),
        ("65f000000000000000000001", "user", "user")
    );
    for role in [Role::SERVER, Role::GATEWAY] {
        assert_eq!(
            TokenDecoder::from_config(&keys.config(role)).unwrap().decode(&token).unwrap().sub,
            "65f000000000000000000001"
        );
    }
    assert_eq!(header(&issuer.issue_guest_token("g1").unwrap())["alg"], "EdDSA");
}

#[tokio::test]
async fn a_service_without_the_signing_key_cannot_mint_tokens() {
    let keys = Keys::new();
    let only_verifies = keys.ctx(Role::USERS).await;
    assert!(only_verifies.issue_user_token(params()).is_err());
    assert!(only_verifies.issue_guest_token("g").is_err());
}

#[tokio::test]
async fn forged_and_confused_tokens_are_refused() {
    let keys = Keys::new();
    let decoder = TokenDecoder::from_config(&keys.config(Role::SERVER)).unwrap();
    let other = Keys::new();

    // signed by a different key but claiming kid k1
    let impostor = other.issuer().await;
    assert!(decoder.decode(&impostor.issue_user_token(params()).unwrap()).is_err(), "wrong key under the right kid");
    // a key id nobody configured
    let mut v = other.vars(Role::AUTHORITY);
    v.user_kid = Some("k9".into());
    v.user_public = Some(format!("k9:{}", other.user.public));
    let unknown = AuthContext::with_config(&AuthConfig::from_vars(Role::AUTHORITY, &v).unwrap(), db().await).unwrap();
    assert!(decoder.decode(&unknown.issue_user_token(params()).unwrap()).is_err(), "unknown kid");
    // HS256 token whose secret is the PUBLIC key (the classic confusion attack)
    let confused = hs256_sign(
        &keys.user.public,
        &json!({ "sub": "x", "role": "admin", "account_type": "user", "tv": 0, "exp": now() + 600, "iat": now() }),
    );
    assert!(decoder.decode(&confused).is_err());
    // alg none
    let none = format!("{}.{}.", "eyJhbGciOiJub25lIiwidHlwIjoiSldUIn0", "eyJzdWIiOiJ4Iiwicm9sZSI6ImFkbWluIn0");
    assert!(decoder.decode(&none).is_err());
}

#[tokio::test]
async fn every_role_needs_exactly_its_keys() {
    let keys = Keys::new();
    for role in [
        Role::AUTHORITY,
        Role::USERS,
        Role::BLOCKS,
        Role::LOCATION,
        Role::MESSAGES,
        Role::FAVOURITES,
        Role::VERIFICATION,
        Role::GATEWAY,
        Role::SERVER,
    ] {
        AuthConfig::from_vars(role, &keys.vars(role)).unwrap_or_else(|e| panic!("{}: {e}", role.audience));
    }
    // the public user keys are needed everywhere
    for role in [Role::AUTHORITY, Role::USERS, Role::GATEWAY, Role::SERVER] {
        assert!(
            build(&keys, role, &|v| v.user_public = None).err().unwrap().contains("USER_TOKEN_PUBLIC_KEYS"),
            "{}",
            role.audience
        );
    }
    // only the authority has the signing key, and it must have it
    assert!(
        build(&keys, Role::AUTHORITY, &|v| v.user_signing = None).err().unwrap().contains("USER_TOKEN_SIGNING_KEY")
    );
    for role in [Role::USERS, Role::GATEWAY, Role::SERVER, Role::LOCATION] {
        let e = build(&keys, role, &|v| v.user_signing = Some(wire::encode(&keys.user.private))).err().unwrap();
        assert!(e.contains("must not be set"), "{}: {e}", role.audience);
    }
    // gateway assertions are needed by receivers and the gateway, not by the server
    assert!(
        build(&keys, Role::MESSAGES, &|v| v.assertion_public = None)
            .err()
            .unwrap()
            .contains("GATEWAY_ASSERTION_PUBLIC_KEYS")
    );
    assert!(build(&keys, Role::SERVER, &|v| v.assertion_public = None).is_ok());
}

#[tokio::test]
async fn misconfiguration_stops_the_service_with_a_clear_message() {
    let keys = Keys::new();
    let d = db().await;
    let start = |f: &dyn Fn(&mut KeyVars)| match AuthContext::with_config(
        &build(&keys, Role::AUTHORITY, f).unwrap(),
        d.clone(),
    ) {
        Err(e) => e,
        Ok(_) => panic!("the service should have refused to start"),
    };
    // a mismatched pair: the public key of another signer
    let other = pair();
    assert!(start(&|v| v.user_public = Some(format!("k1:{}", other.public))).contains("USER_TOKEN_PUBLIC_KEYS"));
    // the public key listed under another key id
    assert!(start(&|v| v.user_public = Some(format!("k2:{}", keys.user.public))).contains("USER_TOKEN_PUBLIC_KEYS"));
    // not a key at all
    let _ = start(&|v| v.user_signing = Some(wire::encode(b"not a pkcs8 key")));

    let public = |s: &str| build(&keys, Role::SERVER, &|v| v.user_public = Some(s.into()));
    assert!(public("k1:%%%").err().unwrap().contains("base64"));
    assert!(public(&format!("k1:{}", wire::encode(b"short"))).err().unwrap().contains("32 bytes"));
    assert!(public(&format!("bad kid:{}", keys.user.public)).err().unwrap().contains("key id"));
    assert!(public(&format!("k1:{0},k1:{0}", keys.user.public)).err().unwrap().contains("twice"));
    assert!(public("nocolon").is_err());
    assert!(public("").is_err(), "no key at all would accept nothing");
    assert!(build(&keys, Role::AUTHORITY, &|v| v.user_kid = Some("bad kid".into())).is_err());
}

#[test]
fn the_debug_output_never_contains_a_secret() {
    let keys = Keys::new();
    let c = keys.config(Role::AUTHORITY);
    let shown = format!("{c:?}");
    assert!(!shown.contains(&wire::encode(&keys.user.private)), "{shown}");
    let g = format!("{:?}", keys.config(Role::GATEWAY));
    assert!(
        !g.contains(&wire::encode(&keys.gateway_assertion.private))
            && !g.contains(&wire::encode(&keys.gateway.private)),
        "{g}"
    );
}
