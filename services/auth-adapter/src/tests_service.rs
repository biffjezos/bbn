//! Service-to-service tokens: per-service Ed25519 keys (key id = service name), the legacy shared secret and the
//! start-up checks of that configuration.

use axum::{
    body::Body,
    extract::FromRef,
    http::{Request, StatusCode},
    routing::get,
    Router,
};
use hmmly_auth_core::{generate_ed25519, Service, ServiceClaims, Signer};
use hmmly_auth_opaque::wire;
use tower::ServiceExt;

use super::*;

const JWT: &str = "legacy-jwt-secret-for-tests-only";
const SVC: &str = "service-secret-for-tests-only";

#[derive(Clone)]
struct State {
    auth: AuthContext,
}
impl FromRef<State> for AuthContext {
    fn from_ref(s: &State) -> Self {
        s.auth.clone()
    }
}

async fn db() -> Database {
    mongodb::Client::with_uri_str("mongodb://127.0.0.1:1/?serverSelectionTimeoutMS=200").await.unwrap().database("unused")
}

fn keypair() -> (Vec<u8>, String) {
    let (private, public) = generate_ed25519().unwrap();
    (private.to_vec(), wire::encode(public))
}

fn cfg(signing: Option<&str>, public: Option<&str>, legacy: Option<&str>) -> Result<AuthConfig, String> {
    AuthConfig::from_values(JWT, SVC, None, None, None, None)?.with_service_values(signing, public, legacy)
}

async fn router(cfg: &AuthConfig) -> Router {
    let auth = AuthContext::with_config(cfg, db().await).expect("valid config");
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

async fn token_for(name: &str, private: &[u8]) -> String {
    ServiceTokenCache::with_signing_key(Some(private.to_vec())).get(name, "").await.unwrap()
}

async fn legacy_token_for(name: &str) -> String {
    ServiceTokenCache::with_signing_key(None).get(name, SVC).await.unwrap()
}

#[tokio::test]
async fn each_service_signs_with_its_own_key_and_only_names_itself() {
    let (loc_priv, loc_pub) = keypair();
    let (gw_priv, gw_pub) = keypair();
    let keys = format!("location:{loc_pub},gateway:{gw_pub}");
    let r = router(&cfg(None, Some(&keys), Some("off")).unwrap()).await;

    let loc = token_for("location", &loc_priv).await;
    let gw = token_for("gateway", &gw_priv).await;
    assert_eq!(call(&r, "/svc", &loc).await, StatusCode::OK);
    assert_eq!(call(&r, "/svc", &gw).await, StatusCode::OK);
    // the endpoint that names `location` accepts only that service, however valid the other token is
    assert_eq!(call(&r, "/only-location", &loc).await, StatusCode::OK);
    assert_eq!(call(&r, "/only-location", &gw).await, StatusCode::FORBIDDEN);

    // the library refuses to issue a token for another name with a key whose id is a different service ...
    let as_gateway_with_location_key = Signer::<Service>::ed25519(&loc_priv, "gateway").unwrap();
    let forged = as_gateway_with_location_key.issue(&ServiceClaims::new("gateway", Duration::from_secs(60))).unwrap();
    // ... and a token the location key signs while calling itself `gateway` does not verify against gateway's public key
    assert_eq!(call(&r, "/svc", &forged).await, StatusCode::UNAUTHORIZED, "location's key must not pass as gateway");

    // an unknown key id and a key nobody listed are refused
    let (stranger_priv, _) = keypair();
    assert_eq!(call(&r, "/svc", &token_for("evil", &stranger_priv).await).await, StatusCode::UNAUTHORIZED);
    assert_eq!(call(&r, "/svc", &token_for("location", &stranger_priv).await).await, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn the_shared_secret_is_accepted_until_it_is_switched_off() {
    let (loc_priv, loc_pub) = keypair();
    let keys = format!("location:{loc_pub}");
    let legacy = legacy_token_for("gateway").await;

    // default (on): both kinds verify
    let r_on = router(&cfg(None, Some(&keys), None).unwrap()).await;
    assert_eq!(call(&r_on, "/svc", &legacy).await, StatusCode::OK);
    assert_eq!(call(&r_on, "/svc", &token_for("location", &loc_priv).await).await, StatusCode::OK);

    // off: only the per-service keys
    let r_off = router(&cfg(None, Some(&keys), Some("off")).unwrap()).await;
    assert_eq!(call(&r_off, "/svc", &legacy).await, StatusCode::UNAUTHORIZED);
    assert_eq!(call(&r_off, "/svc", &token_for("location", &loc_priv).await).await, StatusCode::OK);

    // nothing configured at all: exactly the old behaviour
    let r_old = router(&cfg(None, None, None).unwrap()).await;
    assert_eq!(call(&r_old, "/svc", &legacy).await, StatusCode::OK);
}

#[tokio::test]
async fn the_cache_keeps_one_token_per_service_name() {
    let (private, _) = keypair();
    let cache = ServiceTokenCache::with_signing_key(Some(private));
    let a1 = cache.get("messages", "").await.unwrap();
    let a2 = cache.get("messages", "").await.unwrap();
    let b = cache.get("favourites", "").await.unwrap();
    assert_eq!(a1, a2, "same name: the cached token is reused");
    assert_ne!(a1, b, "another name must not get the first name's token");
    let kid = |t: &str| -> String {
        let h: serde_json::Value = serde_json::from_slice(&super::tests::b64url_decode(t.split('.').next().unwrap())).unwrap();
        format!("{}/{}", h["alg"].as_str().unwrap(), h["kid"].as_str().unwrap())
    };
    assert_eq!(kid(&a1), "EdDSA/messages");
    assert_eq!(kid(&b), "EdDSA/favourites");
    // without a signing key it still issues the legacy HS256 token (no key id)
    let legacy = ServiceTokenCache::with_signing_key(None).get("gateway", SVC).await.unwrap();
    let h: serde_json::Value = serde_json::from_slice(&super::tests::b64url_decode(legacy.split('.').next().unwrap())).unwrap();
    assert_eq!(h["alg"], "HS256");
}

#[tokio::test]
async fn bad_service_key_configuration_stops_the_service_at_start() {
    let (private, public) = keypair();
    let ok_keys = format!("location:{public}");
    // switching the shared secret off needs the public keys
    assert!(cfg(None, None, Some("off")).unwrap_err().contains("SERVICE_PUBLIC_KEYS"));
    assert!(cfg(None, None, Some("maybe")).unwrap_err().contains("on or off"));
    // malformed lists
    assert!(cfg(None, Some("location"), None).unwrap_err().contains("kid:base64"));
    assert!(cfg(None, Some("bad name:AAAA"), None).unwrap_err().contains("bad key id"));
    assert!(cfg(None, Some("location:AAAA"), None).unwrap_err().contains("32 bytes"));
    assert!(cfg(None, Some(&format!("location:{public},location:{public}")), None).unwrap_err().contains("twice"));
    assert!(cfg(Some("%%%"), None, None).unwrap_err().contains("not valid base64"));
    // a signing key that is not an Ed25519 key refuses to start
    let junk = cfg(Some(&wire::encode(b"not a pkcs8 key")), Some(&ok_keys), None).unwrap();
    match AuthContext::with_config(&junk, db().await) {
        Err(e) => assert!(e.contains("SERVICE_TOKEN_SIGNING_KEY"), "{e}"),
        Ok(_) => panic!("a junk signing key must stop the service"),
    }
    // a good one starts
    assert!(AuthContext::with_config(&cfg(Some(&wire::encode(&private)), Some(&ok_keys), None).unwrap(), db().await).is_ok());
    // an empty shared secret would let anyone forge service tokens while it is accepted
    let empty = AuthConfig::from_values(JWT, "", None, None, None, None).unwrap().with_service_values(None, None, None).unwrap();
    match AuthContext::with_config(&empty, db().await) {
        Err(e) => assert!(e.contains("SERVICE_SECRET"), "{e}"),
        Ok(_) => panic!("an empty SERVICE_SECRET must stop the service"),
    }
    // ... but it is fine once the shared secret is switched off
    let empty_off = AuthConfig::from_values(JWT, "", None, None, None, None).unwrap().with_service_values(None, Some(&ok_keys), Some("off")).unwrap();
    assert!(AuthContext::with_config(&empty_off, db().await).is_ok());
}
