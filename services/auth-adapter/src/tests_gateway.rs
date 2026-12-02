//! The gateway's signed identity assertion: issued per service, believed alone, never replaced by plain headers.

use axum::{
    body::Body,
    extract::FromRef,
    http::{Request, StatusCode},
    routing::get,
    Router,
};
use hmmly_auth_core::{generate_ed25519, Assertion, Claims, Forwarded, Signer};
use hmmly_auth_opaque::wire;
use tower::ServiceExt;

use super::tests::now;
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

/// (PKCS#8 private key, base64 public key)
fn keypair() -> (Vec<u8>, String) {
    let (private, public) = generate_ed25519().unwrap();
    (private.to_vec(), wire::encode(public))
}

fn cfg(signing: Option<&str>, public: Option<&str>, headers: Option<&str>) -> Result<AuthConfig, String> {
    AuthConfig::from_values(JWT, SVC, None, None, None, None)?.with_gateway_values(signing, None, public, headers)
}

fn keys_of(public: &str) -> String {
    format!("gw1:{public}")
}

/// A service named `audience`; it believes the gateway key in `public` (if any).
async fn service(audience: &str, public: Option<&str>, headers: Option<&str>) -> Router {
    let keys = public.map(keys_of);
    let cfg = cfg(None, keys.as_deref(), headers).unwrap();
    let auth = AuthContext::with_config_for(&cfg, audience, db().await).expect("valid config");
    Router::new()
        .route(
            "/who",
            get(|AuthedByGateway(i): AuthedByGateway| async move {
                format!("{}|{}|{}|{}|{}|{}|{:?}", i.sub, i.role, i.account_type, i.tier, i.tv, i.features.join(","), i.radii.message_m)
            }),
        )
        .route("/registered", get(|RegisteredByGateway(i): RegisteredByGateway| async move { i.sub }))
        .with_state(State { auth })
}

/// The gateway with its own key (checked against the public list at start, as in production).
fn gateway(private: &[u8], public: &str) -> GatewayAssertions {
    let keys = keys_of(public);
    let c = cfg(Some(&wire::encode(private)), Some(&keys), None).unwrap();
    GatewayAssertions::from_config(&c).unwrap().expect("a signer")
}

fn identity(sub: &str, role: &str) -> GatewayIdentity {
    GatewayIdentity {
        sub: sub.into(),
        role: role.into(),
        account_type: if role == "guest" { "guest".into() } else { "user".into() },
        tier: "premium".into(),
        tv: 7,
        features: vec!["message_online".into(), "manage_favourites".into()],
        radii: GatewayRadii { nearby_m: 1500, message_m: Some(900) },
    }
}

fn ext() -> AssertionExt {
    AssertionExt { account_type: "user".into(), tier: "regular".into(), features: vec![], radii: GatewayRadii { nearby_m: 1, message_m: None } }
}

async fn call(r: &Router, path: &str, headers: &[(&str, String)]) -> (StatusCode, String) {
    let mut req = Request::builder().uri(path);
    for (k, v) in headers {
        req = req.header(*k, v);
    }
    let res = r.clone().oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
    let st = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
    (st, String::from_utf8_lossy(&bytes).to_string())
}

async fn svc_token() -> (&'static str, String) {
    ("x-service-token", ServiceTokenCache::with_signing_key(None).get("gateway", SVC).await.unwrap())
}

fn plain_headers(sub: &str, role: &str) -> Vec<(&'static str, String)> {
    vec![("x-auth-sub", sub.into()), ("x-auth-role", role.into()), ("x-auth-tier", "regular".into())]
}

const WHO_USERS: &str = "65f0000000000000000000a1|user|user|premium|7|message_online,manage_favourites|Some(900)";

#[tokio::test]
async fn an_assertion_names_the_user_for_one_service_only() {
    let (private, public) = keypair();
    let gw = gateway(&private, &public);
    let users = service("users", Some(&public), None).await;
    let messages = service("messages", Some(&public), None).await;

    let for_users = gw.issue(&identity("65f0000000000000000000a1", "user"), "users").unwrap();
    let (st, body) = call(&users, "/who", &[svc_token().await, ("x-hmmly-assertion", for_users.clone())]).await;
    assert_eq!((st, body.as_str()), (StatusCode::OK, WHO_USERS), "all fields round trip");

    // the very same assertion is useless at another service (a confused or hostile caller cannot replay it there)
    let (st, _) = call(&messages, "/who", &[svc_token().await, ("x-hmmly-assertion", for_users)]).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn the_assertion_wins_over_plain_headers() {
    let (private, public) = keypair();
    let gw = gateway(&private, &public);
    let users = service("users", Some(&public), None).await;
    let token = gw.issue(&identity("65f0000000000000000000a1", "user"), "users").unwrap();
    // the headers claim an admin; the signed assertion says who the user really is
    let mut h = plain_headers("65f0000000000000000000ff", "admin");
    h.push(svc_token().await);
    h.push(("x-hmmly-assertion", token));
    let (st, body) = call(&users, "/who", &h).await;
    assert_eq!((st, body.as_str()), (StatusCode::OK, WHO_USERS));
}

#[tokio::test]
async fn a_bad_assertion_is_refused_and_never_replaced_by_the_headers() {
    let (private, public) = keypair();
    let users = service("users", Some(&public), None).await;
    let mut h = plain_headers("65f0000000000000000000ff", "admin");
    h.push(svc_token().await);
    let with = |h: &Vec<(&'static str, String)>, token: String| {
        let mut v = h.clone();
        v.push(("x-hmmly-assertion", token));
        v
    };
    let signer = |key: &[u8], issuer: Option<&str>| {
        let s = Signer::<Forwarded>::ed25519(key, "gw1").unwrap();
        match issuer { Some(i) => s.issuer(i), None => s }
    };
    let make = |exp_offset: i64, aud: &str| {
        let mut a = Assertion::from_claims(Claims::new("65f0000000000000000000a1", "user", Some(1), std::time::Duration::from_secs(30), ext()), aud, std::time::Duration::from_secs(30));
        a.exp = (now() as i64 + exp_offset) as u64;
        a
    };

    // garbage, an expired assertion, one signed by a stranger, one without the gateway issuer, one for another audience
    let (stranger, _) = keypair();
    let cases = [
        ("garbage".to_string(), "garbage"),
        (signer(&private, Some("gateway")).issue(&make(-100, "users")).unwrap(), "expired"),
        (signer(&stranger, Some("gateway")).issue(&make(20, "users")).unwrap(), "stranger's key"),
        (signer(&private, None).issue(&make(20, "users")).unwrap(), "no issuer"),
        (signer(&private, Some("gateway")).issue(&make(20, "messages")).unwrap(), "another audience"),
        (signer(&private, Some("someone-else")).issue(&make(20, "users")).unwrap(), "wrong issuer"),
    ];
    for (token, what) in cases {
        let (st, body) = call(&users, "/who", &with(&h, token)).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED, "{what}: {body}");
        assert!(!body.contains("ff|admin"), "{what}: the headers must not take over");
    }
    // sanity: the good one passes, with the same headers around it
    let good = signer(&private, Some("gateway")).issue(&make(20, "users")).unwrap();
    assert_eq!(call(&users, "/who", &with(&h, good)).await.0, StatusCode::OK);

    // a user's login token in the assertion header is no assertion
    let user_token = AuthContext::new(JWT, SVC, db().await)
        .issue_user_token(UserTokenParams { sub: "65f0000000000000000000a1", role: "user", tier: "regular", tv: 1, account_type: "user", ttl_secs: 600 })
        .unwrap();
    assert_eq!(call(&users, "/who", &with(&h, user_token)).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn an_assertion_needs_a_service_token_and_a_configured_verifier() {
    let (private, public) = keypair();
    let gw = gateway(&private, &public);
    let token = gw.issue(&identity("65f0000000000000000000a1", "user"), "users").unwrap();
    let users = service("users", Some(&public), None).await;
    // nobody outside the services may bring one
    let (st, _) = call(&users, "/who", &[("x-hmmly-assertion", token.clone())]).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    // a service that has no gateway key yet refuses an assertion (it must not fall back to the plain headers)
    let unconfigured = service("users", None, None).await;
    let mut h = plain_headers("65f0000000000000000000ff", "admin");
    h.push(svc_token().await);
    h.push(("x-hmmly-assertion", token));
    assert_eq!(call(&unconfigured, "/who", &h).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn plain_headers_work_until_they_are_switched_off() {
    let (private, public) = keypair();
    let gw = gateway(&private, &public);
    let mut h = plain_headers("65f0000000000000000000a1", "user");
    h.push(svc_token().await);

    let on = service("users", Some(&public), None).await;
    assert_eq!(call(&on, "/who", &h).await.0, StatusCode::OK, "default: the old headers still work");
    let nothing = service("users", None, None).await;
    assert_eq!(call(&nothing, "/who", &h).await.0, StatusCode::OK, "nothing configured: exactly the old behaviour");

    let off = service("users", Some(&public), Some("off")).await;
    let (st, _) = call(&off, "/who", &h).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED, "headers off: a plain header names nobody");
    let token = gw.issue(&identity("65f0000000000000000000a1", "user"), "users").unwrap();
    let (st, body) = call(&off, "/who", &[svc_token().await, ("x-hmmly-assertion", token)]).await;
    assert_eq!((st, body.as_str()), (StatusCode::OK, WHO_USERS));
}

#[tokio::test]
async fn a_guest_assertion_is_not_a_registered_user() {
    let (private, public) = keypair();
    let gw = gateway(&private, &public);
    let users = service("users", Some(&public), None).await;
    let guest = gw.issue(&identity("guest-1", "guest"), "users").unwrap();
    let (st, _) = call(&users, "/registered", &[svc_token().await, ("x-hmmly-assertion", guest)]).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let user = gw.issue(&identity("65f0000000000000000000a1", "user"), "users").unwrap();
    let (st, body) = call(&users, "/registered", &[svc_token().await, ("x-hmmly-assertion", user)]).await;
    assert_eq!((st, body.as_str()), (StatusCode::OK, "65f0000000000000000000a1"));
}

#[tokio::test]
async fn bad_gateway_key_configuration_stops_the_service_at_start() {
    let (private, public) = keypair();
    let keys = keys_of(&public);
    assert!(cfg(None, None, Some("off")).unwrap_err().contains("GATEWAY_ASSERTION_PUBLIC_KEYS"));
    assert!(cfg(None, None, Some("maybe")).unwrap_err().contains("on or off"));
    assert!(cfg(None, Some("gw1"), None).unwrap_err().contains("kid:base64"));
    assert!(cfg(None, Some("gw1:AAAA"), None).unwrap_err().contains("32 bytes"));
    assert!(cfg(Some("%%%"), None, None).unwrap_err().contains("not valid base64"));
    // a signing key whose public key is not on the list, or no list at all
    let (_, other_public) = keypair();
    let mismatch = cfg(Some(&wire::encode(&private)), Some(&keys_of(&other_public)), None).unwrap();
    assert!(GatewayAssertions::from_config(&mismatch).err().unwrap().contains("public key"));
    let no_list = cfg(Some(&wire::encode(&private)), None, None).unwrap();
    assert!(GatewayAssertions::from_config(&no_list).err().unwrap().contains("GATEWAY_ASSERTION_PUBLIC_KEYS"));
    // junk is no key
    let junk = cfg(Some(&wire::encode(b"not a pkcs8 key")), Some(&keys), None).unwrap();
    assert!(GatewayAssertions::from_config(&junk).err().unwrap().contains("GATEWAY_ASSERTION_SIGNING_KEY"));
    // a good pair works, and the services that only verify have no signer at all
    let good = cfg(Some(&wire::encode(&private)), Some(&keys), None).unwrap();
    assert!(GatewayAssertions::from_config(&good).unwrap().is_some());
    assert!(GatewayAssertions::from_config(&cfg(None, Some(&keys), None).unwrap()).unwrap().is_none());
}
