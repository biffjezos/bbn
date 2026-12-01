//! Compatibility tests: tokens signed the way the OLD bbn code signed them must still verify, and
//! the extractors must answer with the old status codes and `{ error, code }` bodies.
//! (MongoDB is not needed: the client connects lazily and none of these paths reads from it.)

use axum::{
    Router,
    body::Body,
    extract::FromRef,
    http::{Request, StatusCode},
    routing::get,
};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::*;

const JWT: &str = "test-jwt-secret-not-used-anywhere-else";
const SVC: &str = "test-service-secret-not-used-anywhere";

#[derive(Clone)]
struct State {
    auth: AuthContext,
}
impl FromRef<State> for AuthContext {
    fn from_ref(s: &State) -> Self {
        s.auth.clone()
    }
}

async fn app() -> Router {
    let client = mongodb::Client::with_uri_str("mongodb://127.0.0.1:1/?serverSelectionTimeoutMS=200")
        .await
        .expect("client builds without connecting");
    let auth = AuthContext::new(JWT, SVC, client.database("unused"));
    Router::new()
        .route("/any", get(|AuthToken(c): AuthToken| async move { c.sub }))
        .route("/registered", get(|RequireRegistered(c): RequireRegistered| async move { c.sub }))
        .route("/admin", get(|AdminUser(c): AdminUser| async move { c.sub }))
        .route("/service", get(|ServiceToken(c): ServiceToken| async move { c.sub }))
        .route(
            "/only-location",
            get(|svc: ServiceToken| async move {
                match svc.require_caller(&["location"]) {
                    Ok(()) => "ok".into_response(),
                    Err(r) => r.into_response(),
                }
            }),
        )
        .route(
            "/gateway",
            get(|AuthedByGateway(i): AuthedByGateway| async move {
                format!("{}|{}|{}|{}|{:?}|{}", i.sub, i.role, i.tier, i.radii.nearby_m, i.radii.message_m, i.has_feature("x"))
            }),
        )
        .with_state(State { auth })
}

pub(crate) fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
}

/// Sign arbitrary claims the way the old code did (HS256, plain `jsonwebtoken`).
pub(crate) fn old_sign(secret: &str, claims: &Value) -> String {
    encode(&Header::new(Algorithm::HS256), claims, &EncodingKey::from_secret(secret.as_bytes())).unwrap()
}

/// The exact JSON shape of the old `issue_guest_token`.
fn old_guest_token(id: &str, exp_offset: i64) -> String {
    old_sign(JWT, &json!({
        "sub": id, "role": "guest", "tier": "guest", "account_type": "guest",
        "exp": now() as i64 + exp_offset, "iat": now(),
    }))
}

/// The exact JSON shape of the old `issue_user_token`.
fn old_user_token(role: &str) -> String {
    old_sign(JWT, &json!({
        "sub": "65f000000000000000000001", "nickname": "Biff", "sex": "m", "age": 30,
        "role": role, "tier": "regular", "tv": 3, "exp": now() + 600, "iat": now(),
        "account_type": "user",
    }))
}

/// The exact JSON shape of the old service token (`ServiceTokenCache`).
fn old_service_token(role: &str, secret: &str) -> String {
    old_sign(secret, &json!({ "sub": "gateway", "role": role, "exp": now() + 60, "iat": now() }))
}

async fn call(router: &Router, path: &str, headers: &[(&str, String)]) -> (StatusCode, String) {
    let mut req = Request::builder().uri(path);
    for (k, v) in headers {
        req = req.header(*k, v);
    }
    let res = router.clone().oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

fn bearer_header(t: &str) -> [(&'static str, String); 1] {
    [("authorization", format!("Bearer {t}"))]
}

fn body(s: &str) -> Value {
    serde_json::from_str(s).unwrap()
}

#[tokio::test]
async fn old_guest_token_is_accepted() {
    let r = app().await;
    let (st, b) = call(&r, "/any", &bearer_header(&old_guest_token("guest-1", 600))).await;
    assert_eq!((st, b.as_str()), (StatusCode::OK, "guest-1"));
}

#[tokio::test]
async fn old_user_token_decodes_with_all_fields() {
    let decoder = TokenDecoder::from_config(&AuthConfig::from_values(JWT, SVC, None, None, None, None).unwrap()).unwrap();
    let c = decoder.decode(&old_user_token("user")).unwrap();
    assert_eq!(c.sub, "65f000000000000000000001");
    assert_eq!((c.role.as_str(), c.tv), ("user", Some(3)));
    // tokens issued before the change still carry nickname/sex/age: they decode and are ignored
    assert_eq!((c.tier.as_deref(), c.account_type.as_str()), (Some("regular"), "user"));
}

#[tokio::test]
async fn issued_tokens_keep_the_old_json_shape() {
    let client = mongodb::Client::with_uri_str("mongodb://127.0.0.1:1").await.unwrap();
    let ctx = AuthContext::new(JWT, SVC, client.database("unused"));
    let t = ctx
        .issue_user_token(UserTokenParams {
            sub: "65f000000000000000000001", role: "user",
            tier: "regular", tv: 3, account_type: "user", ttl_secs: 600,
        })
        .unwrap();
    let payload = t.split('.').nth(1).unwrap();
    let json: Value = serde_json::from_slice(&b64url_decode(payload)).unwrap();
    for k in ["sub", "role", "tv", "iat", "exp", "tier", "account_type"] {
        assert!(json.get(k).is_some(), "missing claim {k}: {json}");
    }
    for k in ["nickname", "age", "sex"] {
        assert!(json.get(k).is_none(), "personal data {k} must not be in the token: {json}");
    }
    assert_eq!(json["tv"], 3);
    // and the old decoder accepted this shape, so the new decoder must too:
    assert_eq!(ctx.decode_user_token(&t).unwrap().tv, Some(3));

    let g = ctx.issue_guest_token("g-1").unwrap();
    let gj: Value = serde_json::from_slice(&b64url_decode(g.split('.').nth(1).unwrap())).unwrap();
    assert_eq!(gj["role"], "guest");
    assert_eq!(gj["tier"], "guest");
    assert_eq!(gj["account_type"], "guest");
    assert!(gj.get("tv").is_none(), "guest tokens carry no token version");
    assert_eq!(gj["exp"].as_u64().unwrap() - gj["iat"].as_u64().unwrap(), 15 * 60);
}

pub(crate) fn b64url_decode(s: &str) -> Vec<u8> {
    // tiny base64url decoder (tests only, avoids another dependency)
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let (mut out, mut buf, mut bits) = (Vec::new(), 0u32, 0u32);
    for c in s.bytes() {
        let v = alphabet.iter().position(|&a| a == c).expect("base64url") as u32;
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    out
}

#[tokio::test]
async fn failures_keep_old_status_and_body() {
    let r = app().await;

    let (st, b) = call(&r, "/any", &[]).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert_eq!(body(&b), json!({ "error": "No token provided.", "code": "NO_TOKEN" }));

    let (st, b) = call(&r, "/any", &bearer_header("garbage")).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert_eq!(body(&b), json!({ "error": "Token invalid or expired.", "code": "TOKEN_INVALID" }));

    // expired beyond the validation leeway
    let (st, b) = call(&r, "/any", &bearer_header(&old_guest_token("g", -3600))).await;
    assert_eq!((st, body(&b)["code"].clone()), (StatusCode::UNAUTHORIZED, json!("TOKEN_INVALID")));

    // signed with another secret
    let forged = old_sign("some-other-secret", &json!({ "sub": "x", "role": "admin", "account_type": "user", "tv": 0, "exp": now() + 600, "iat": now() }));
    let (st, _) = call(&r, "/admin", &bearer_header(&forged)).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // a guest is not registered and not an admin
    let g = old_guest_token("g", 600);
    let (st, b) = call(&r, "/registered", &bearer_header(&g)).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(body(&b), json!({ "error": "Registered account required.", "code": "REGISTERED_REQUIRED" }));
    let (st, b) = call(&r, "/admin", &bearer_header(&g)).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(body(&b), json!({ "error": "Admin access required.", "code": "ADMIN_REQUIRED" }));

    // a regular user is not an admin (rejected before any database lookup)
    let (st, b) = call(&r, "/admin", &bearer_header(&old_user_token("user"))).await;
    assert_eq!((st, body(&b)["code"].clone()), (StatusCode::FORBIDDEN, json!("ADMIN_REQUIRED")));
}

#[tokio::test]
async fn algorithm_none_and_wrong_algorithm_are_rejected() {
    let r = app().await;
    // HS512 with the right secret must not be accepted by an HS256-pinned verifier.
    let hs512 = encode(
        &Header::new(Algorithm::HS512),
        &json!({ "sub": "g", "role": "guest", "tier": "guest", "account_type": "guest", "exp": now() + 600, "iat": now() }),
        &EncodingKey::from_secret(JWT.as_bytes()),
    )
    .unwrap();
    let (st, _) = call(&r, "/any", &bearer_header(&hs512)).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    // `alg: none`
    let none = format!(
        "{}.{}.",
        "eyJhbGciOiJub25lIiwidHlwIjoiSldUIn0", // {"alg":"none","typ":"JWT"}
        "eyJzdWIiOiJ4Iiwicm9sZSI6ImFkbWluIn0"  // {"sub":"x","role":"admin"}
    );
    let (st, _) = call(&r, "/admin", &bearer_header(&none)).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn service_tokens() {
    let r = app().await;
    let ok = old_service_token("service", SVC);
    let (st, b) = call(&r, "/service", &[("x-service-token", ok.clone())]).await;
    assert_eq!((st, b.as_str()), (StatusCode::OK, "gateway"));
    // optional "Bearer " prefix is still accepted
    let (st, _) = call(&r, "/service", &[("x-service-token", format!("Bearer {ok}"))]).await;
    assert_eq!(st, StatusCode::OK);

    let (st, b) = call(&r, "/service", &[]).await;
    assert_eq!((st, body(&b)["error"].clone()), (StatusCode::UNAUTHORIZED, json!("No service token.")));
    let (st, b) = call(&r, "/service", &[("x-service-token", "nope".into())]).await;
    assert_eq!((st, body(&b)["error"].clone()), (StatusCode::UNAUTHORIZED, json!("Service token invalid or expired.")));
    // valid signature, wrong role
    let (st, b) = call(&r, "/service", &[("x-service-token", old_service_token("user", SVC))]).await;
    assert_eq!((st, body(&b)["error"].clone()), (StatusCode::FORBIDDEN, json!("Not a service token.")));
    // a user token (JWT secret) is not a service token, and a service token is not a user token
    let (st, _) = call(&r, "/service", &[("x-service-token", old_guest_token("g", 600))]).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, _) = call(&r, "/any", &bearer_header(&old_service_token("service", SVC))).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn service_token_cache_issues_tokens_the_service_check_accepts() {
    let r = app().await;
    let cache = ServiceTokenCache::new();
    let t1 = cache.get("gateway", SVC).await.unwrap();
    let t2 = cache.get("gateway", SVC).await.unwrap();
    assert_eq!(t1, t2, "the cached token is reused");
    let (st, b) = call(&r, "/service", &[("x-service-token", t1)]).await;
    assert_eq!((st, b.as_str()), (StatusCode::OK, "gateway"));
}

#[tokio::test]
async fn gateway_identity_headers_are_read_as_before() {
    let r = app().await;
    let svc = ("x-service-token", old_service_token("service", SVC));
    let h = [
        svc.clone(),
        ("x-auth-sub", "u1".to_string()),
        ("x-auth-role", "admin".to_string()),
        ("x-auth-tier", "premium".to_string()),
        ("x-auth-features", r#"["x"]"#.to_string()),
        ("x-auth-radii", r#"{"nearby_m":1000,"message_m":500}"#.to_string()),
    ];
    let (st, b) = call(&r, "/gateway", &h).await;
    assert_eq!((st, b.as_str()), (StatusCode::OK, "u1|admin|premium|1000|Some(500)|true"));
    // missing optional headers use the old defaults
    let (st, b) = call(&r, "/gateway", &[svc.clone(), ("x-auth-sub", "u2".to_string())]).await;
    assert_eq!((st, b.as_str()), (StatusCode::OK, "u2|user|regular|0|None|false"));
    // identity headers WITHOUT a valid service token are refused (nobody else may claim an identity)
    let spoof = [("x-auth-sub", "admin-1".to_string()), ("x-auth-role", "admin".to_string())];
    let (st, b) = call(&r, "/gateway", &spoof).await;
    assert_eq!((st, body(&b)["code"].clone()), (StatusCode::UNAUTHORIZED, json!("NO_SERVICE_TOKEN")));
    let bad = [("x-service-token", "nope".to_string()), ("x-auth-sub", "admin-1".to_string()), ("x-auth-role", "admin".to_string())];
    let (st, b) = call(&r, "/gateway", &bad).await;
    assert_eq!((st, body(&b)["code"].clone()), (StatusCode::UNAUTHORIZED, json!("SERVICE_TOKEN_INVALID")));
    // a user token is not a service token either
    let user_as_service = [("x-service-token", old_guest_token("g", 600)), ("x-auth-sub", "admin-1".to_string())];
    let (st, _) = call(&r, "/gateway", &user_as_service).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    // without headers it falls back to the token (guest tokens need no database)
    let (st, b) = call(&r, "/gateway", &bearer_header(&old_guest_token("g9", 600))).await;
    assert_eq!((st, b.as_str()), (StatusCode::OK, "g9|guest|guest|0|None|false"));
    let (st, _) = call(&r, "/gateway", &[]).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn credential_identifier_is_stable() {
    // Known-answer test: HMAC-SHA256 key "pepper", message "abc", computed independently
    // (python hmac). If this changes, every stored emailHash and so every OPAQUE record is lost.
    let client = mongodb::Client::with_uri_str("mongodb://127.0.0.1:1").await.unwrap();
    let setup = new_opaque_setup_b64();
    let o = BbnOpaque::with_pepper(&setup, "pepper", client.database("unused")).unwrap();
    assert_eq!(o.stored_identifier("abc").unwrap(), "95ac8d48c4886bae06029b433c46c419019bf03a65a842069d84b7755b1d08c4");
    let other = BbnOpaque::with_pepper(&setup, "other", client.database("unused")).unwrap();
    assert_ne!(o.stored_identifier("abc").unwrap(), other.stored_identifier("abc").unwrap());
    // an empty pepper is refused
    assert!(BbnOpaque::with_pepper(&setup, "", client.database("unused")).is_err());
    // a service without a pepper cannot derive identifiers (it only handles existing accounts)
    let no_pepper = BbnOpaque::for_existing_accounts(&setup, client.database("unused")).unwrap();
    assert!(no_pepper.stored_identifier("abc").is_err());
}

#[test]
fn stored_token_version_defaults_like_before() {
    assert_eq!(stored_version(None), 0);
    assert_eq!(stored_version(Some(-4)), 0);
    assert_eq!(stored_version(Some(7)), 7);
    assert_eq!(stored_version(Some(i64::MAX)), u32::MAX);
    use mongodb::bson::doc;
    assert_eq!(version_from(&doc! { "tokenVersion": 5_i32 }), Some(5));
    assert_eq!(version_from(&doc! { "tokenVersion": 5_i64 }), Some(5));
    assert_eq!(version_from(&doc! { "tokenVersion": 5.0_f64 }), Some(5));
    assert_eq!(version_from(&doc! { "other": 1 }), None);
}

#[tokio::test]
async fn internal_endpoints_accept_only_the_named_service() {
    let r = app().await;
    // one cache per service, as in the real services (a cache keeps the first token it issued)
    let location = ServiceTokenCache::new().get("location", SVC).await.unwrap();
    let gateway = ServiceTokenCache::new().get("gateway", SVC).await.unwrap();
    let (st, b) = call(&r, "/only-location", &[("x-service-token", location)]).await;
    assert_eq!((st, b.as_str()), (StatusCode::OK, "ok"));
    // a perfectly valid service token from another service (the gateway adds its own to every call it forwards)
    let (st, b) = call(&r, "/only-location", &[("x-service-token", gateway)]).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{b}");
    let (st, _) = call(&r, "/only-location", &[]).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}
