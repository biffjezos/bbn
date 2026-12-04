//! Service-to-service tokens: per-service Ed25519 keys (key id = service name) and the start-up checks.

use axum::{
    Router,
    body::Body,
    extract::FromRef,
    http::{Request, StatusCode},
    routing::get,
};
use hmmly_auth_core::{Service, ServiceClaims, Signer};
use hmmly_auth_opaque::wire;
use tower::ServiceExt;

use super::tests_support::*;
use super::*;

#[derive(Clone)]
struct State {
    auth: AuthContext,
}
impl FromRef<State> for AuthContext {
    fn from_ref(s: &State) -> Self {
        s.auth.clone()
    }
}

async fn router(keys: &Keys) -> Router {
    let auth = keys.ctx(Role::USERS).await;
    Router::new()
        .route("/svc", get(|ServiceToken(c): ServiceToken| async move { c.sub }))
        .route(
            "/only-location",
            get(|svc: ServiceToken| async move {
                use axum::response::IntoResponse;
                match svc.require_caller(&["location"]) {
                    Ok(()) => "ok".into_response(),
                    Err(r) => r.into_response(),
                }
            }),
        )
        .with_state(State { auth })
}

async fn call(r: &Router, path: &str, token: &str) -> StatusCode {
    let req = Request::builder().uri(path).header("x-service-token", token).body(Body::empty()).unwrap();
    r.clone().oneshot(req).await.unwrap().status()
}

fn token(private: &[u8], kid: &str, sub: &str) -> String {
    Signer::<Service>::ed25519(private, kid)
        .unwrap()
        .issue(&ServiceClaims::new(sub, std::time::Duration::from_secs(60)))
        .unwrap()
}

#[tokio::test]
async fn every_service_signs_with_its_own_key_and_the_receiver_accepts_it() {
    let keys = Keys::new();
    let r = router(&keys).await;
    for name in ["gateway", "location", "messages", "favourites"] {
        assert_eq!(call(&r, "/svc", &keys.service_token(name)).await, StatusCode::OK, "{name}");
    }
    // the cache signs the same way, one token per name
    let cache = ServiceTokenCache::with_signing_key(keys.location.private.clone());
    assert_eq!(call(&r, "/only-location", &cache.get("location").await.unwrap()).await, StatusCode::OK);
}

#[tokio::test]
async fn a_service_cannot_pose_as_another_one() {
    let keys = Keys::new();
    let r = router(&keys).await;
    // the key of `location` under the key id `gateway`: the signature does not match that key
    assert_eq!(call(&r, "/svc", &token(&keys.location.private, "gateway", "gateway")).await, StatusCode::UNAUTHORIZED);
    // its own key id but a different name in the token: the library's signer refuses to make it at all
    assert!(
        Signer::<Service>::ed25519(&keys.location.private, "location")
            .unwrap()
            .issue(&ServiceClaims::new("gateway", std::time::Duration::from_secs(60)))
            .is_err()
    );
    // a stranger's key, and a name nobody configured
    let stranger = pair();
    assert_eq!(call(&r, "/svc", &token(&stranger.private, "location", "location")).await, StatusCode::UNAUTHORIZED);
    assert_eq!(call(&r, "/svc", &token(&stranger.private, "evil", "evil")).await, StatusCode::UNAUTHORIZED);
    // endpoints name who may call them
    assert_eq!(call(&r, "/only-location", &keys.service_token("location")).await, StatusCode::OK);
    assert_eq!(call(&r, "/only-location", &keys.service_token("messages")).await, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn an_hs256_service_token_is_refused() {
    let keys = Keys::new();
    let r = router(&keys).await;
    for secret in ["shared-secret", ""] {
        let t = hs256_sign(
            secret,
            &serde_json::json!({ "sub": "gateway", "role": "service", "exp": now() + 60, "iat": now() }),
        );
        assert_eq!(call(&r, "/svc", &t).await, StatusCode::UNAUTHORIZED, "secret '{secret}'");
    }
}

#[tokio::test]
async fn service_key_configuration_is_checked_at_start() {
    let keys = Keys::new();
    let build = |role: Role, f: &dyn Fn(&mut KeyVars)| {
        let mut v = keys.vars(role);
        f(&mut v);
        AuthConfig::from_vars(role, &v)
    };
    // receivers need the public keys, signers need their own key
    assert!(build(Role::USERS, &|v| v.service_public = None).err().unwrap().contains("SERVICE_PUBLIC_KEYS"));
    assert!(build(Role::USERS, &|v| v.service_public = Some(String::new())).err().unwrap().contains("empty"));
    assert!(build(Role::LOCATION, &|v| v.service_signing = None).err().unwrap().contains("SERVICE_TOKEN_SIGNING_KEY"));
    // a service that calls nobody must not hold a signing key
    assert!(
        build(Role::USERS, &|v| v.service_signing = Some(wire::encode(&keys.location.private)))
            .err()
            .unwrap()
            .contains("must not be set")
    );
    assert!(
        build(Role::LOCATION, &|v| v.service_signing = Some("%%%".into())).err().unwrap().contains("not valid base64")
    );
    assert!(build(Role::USERS, &|v| v.service_public = Some("gateway:%%%".into())).err().unwrap().contains("base64"));
    // junk as a signing key stops the service at start
    let junk = build(Role::LOCATION, &|v| v.service_signing = Some(wire::encode(b"not a pkcs8 key"))).unwrap();
    assert!(junk.check_service_signing_key().unwrap_err().contains("SERVICE_TOKEN_SIGNING_KEY"));
    assert!(keys.config(Role::LOCATION).check_service_signing_key().is_ok());
    assert!(ServiceTokenCache::from_env(Role::USERS).is_err(), "a service without a signing key has no cache");
}
