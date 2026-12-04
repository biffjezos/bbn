//! The gateway's signed identity assertion: issued per service, believed alone, never replaced by plain headers.

use axum::{
    Router,
    body::Body,
    extract::FromRef,
    http::{Request, StatusCode},
    routing::get,
};
use hmmly_auth_core::{Assertion, Claims, Forwarded, Signer};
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

/// A service with the given role (it believes the gateway key of `keys`).
async fn service(keys: &Keys, role: Role) -> Router {
    let auth = keys.ctx(role).await;
    Router::new()
        .route(
            "/who",
            get(|AuthedByGateway(i): AuthedByGateway| async move {
                format!(
                    "{}|{}|{}|{}|{}|{}|{:?}",
                    i.sub,
                    i.role,
                    i.account_type,
                    i.tier,
                    i.tv,
                    i.features.join(","),
                    i.radii.message_m
                )
            }),
        )
        .route("/registered", get(|RegisteredByGateway(i): RegisteredByGateway| async move { i.sub }))
        .with_state(State { auth })
}

fn gateway(keys: &Keys) -> GatewayAssertions {
    GatewayAssertions::from_config(&keys.config(Role::GATEWAY)).unwrap()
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
    AssertionExt {
        account_type: "user".into(),
        tier: "regular".into(),
        features: vec![],
        radii: GatewayRadii { nearby_m: 1, message_m: None },
    }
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

fn svc_token(keys: &Keys) -> (&'static str, String) {
    ("x-service-token", keys.service_token("gateway"))
}

fn plain_headers(sub: &str, role: &str) -> Vec<(&'static str, String)> {
    vec![("x-auth-sub", sub.into()), ("x-auth-role", role.into()), ("x-auth-tier", "regular".into())]
}

const WHO_USERS: &str = "65f0000000000000000000a1|user|user|premium|7|message_online,manage_favourites|Some(900)";

#[tokio::test]
async fn an_assertion_names_the_user_for_one_service_only() {
    let keys = Keys::new();
    let gw = gateway(&keys);
    let users = service(&keys, Role::USERS).await;
    let messages = service(&keys, Role::MESSAGES).await;

    let for_users = gw.issue(&identity("65f0000000000000000000a1", "user"), "users").unwrap();
    let (st, body) = call(&users, "/who", &[svc_token(&keys), ("x-hmmly-assertion", for_users.clone())]).await;
    assert_eq!((st, body.as_str()), (StatusCode::OK, WHO_USERS), "all fields round trip");

    // the very same assertion is useless at another service
    let (st, _) = call(&messages, "/who", &[svc_token(&keys), ("x-hmmly-assertion", for_users)]).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn the_assertion_wins_over_plain_headers() {
    let keys = Keys::new();
    let users = service(&keys, Role::USERS).await;
    let token = gateway(&keys).issue(&identity("65f0000000000000000000a1", "user"), "users").unwrap();
    // the headers claim an admin; the signed assertion says who the user really is
    let mut h = plain_headers("65f0000000000000000000ff", "admin");
    h.push(svc_token(&keys));
    h.push(("x-hmmly-assertion", token));
    let (st, body) = call(&users, "/who", &h).await;
    assert_eq!((st, body.as_str()), (StatusCode::OK, WHO_USERS));
}

#[tokio::test]
async fn a_bad_assertion_is_refused_and_never_replaced_by_the_headers() {
    let keys = Keys::new();
    let users = service(&keys, Role::USERS).await;
    let mut h = plain_headers("65f0000000000000000000ff", "admin");
    h.push(svc_token(&keys));
    let with = |h: &Vec<(&'static str, String)>, token: String| {
        let mut v = h.clone();
        v.push(("x-hmmly-assertion", token));
        v
    };
    let signer = |key: &[u8], issuer: Option<&str>| {
        let s = Signer::<Forwarded>::ed25519(key, "gw1").unwrap();
        match issuer {
            Some(i) => s.issuer(i),
            None => s,
        }
    };
    let make = |exp_offset: i64, aud: &str| {
        let mut a = Assertion::from_claims(
            Claims::new("65f0000000000000000000a1", "user", Some(1), std::time::Duration::from_secs(30), ext()),
            aud,
            std::time::Duration::from_secs(30),
        );
        a.exp = (now() as i64 + exp_offset) as u64;
        a
    };
    let private = &keys.gateway_assertion.private;
    let stranger = pair().private;
    let cases = [
        ("garbage".to_string(), "garbage"),
        (signer(private, Some("gateway")).issue(&make(-100, "users")).unwrap(), "expired"),
        (signer(&stranger, Some("gateway")).issue(&make(20, "users")).unwrap(), "stranger's key"),
        (signer(private, None).issue(&make(20, "users")).unwrap(), "no issuer"),
        (signer(private, Some("gateway")).issue(&make(20, "messages")).unwrap(), "another audience"),
        (signer(private, Some("someone-else")).issue(&make(20, "users")).unwrap(), "wrong issuer"),
    ];
    for (token, what) in cases {
        let (st, body) = call(&users, "/who", &with(&h, token)).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED, "{what}: {body}");
        assert!(!body.contains("ff|admin"), "{what}: the headers must not take over");
    }
    // sanity: the good one passes, with the same headers around it
    let good = signer(private, Some("gateway")).issue(&make(20, "users")).unwrap();
    assert_eq!(call(&users, "/who", &with(&h, good)).await.0, StatusCode::OK);

    // a user's login token in the assertion header is no assertion
    let user_token = keys.user_token("user").await;
    assert_eq!(call(&users, "/who", &with(&h, user_token)).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn an_assertion_needs_a_service_token() {
    let keys = Keys::new();
    let token = gateway(&keys).issue(&identity("65f0000000000000000000a1", "user"), "users").unwrap();
    let users = service(&keys, Role::USERS).await;
    // nobody outside the services may bring one
    let (st, _) = call(&users, "/who", &[("x-hmmly-assertion", token)]).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

/// Only the gateway may bring an assertion: another trusted service holding a valid assertion is refused.
#[tokio::test]
async fn an_assertion_is_only_accepted_from_the_gateway() {
    let keys = Keys::new();
    let users = service(&keys, Role::USERS).await;
    let token = gateway(&keys).issue(&identity("65f0000000000000000000a1", "user"), "users").unwrap();
    let from = |name: &str| [("x-service-token", keys.service_token(name)), ("x-hmmly-assertion", token.clone())];
    assert_eq!(call(&users, "/who", &from("gateway")).await.0, StatusCode::OK);
    for other in ["location", "messages", "favourites"] {
        assert_eq!(call(&users, "/who", &from(other)).await.0, StatusCode::FORBIDDEN, "{other}");
    }
}

/// The plain `X-Auth-*` headers are gone for good: even with a valid service token they name nobody.
#[tokio::test]
async fn plain_headers_identify_nobody() {
    let keys = Keys::new();
    let users = service(&keys, Role::USERS).await;
    let mut h = plain_headers("65f0000000000000000000a1", "user");
    h.push(svc_token(&keys));
    let (st, _) = call(&users, "/who", &h).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_guest_assertion_is_not_a_registered_user() {
    let keys = Keys::new();
    let gw = gateway(&keys);
    let users = service(&keys, Role::USERS).await;
    let guest = gw.issue(&identity("guest-1", "guest"), "users").unwrap();
    let (st, _) = call(&users, "/registered", &[svc_token(&keys), ("x-hmmly-assertion", guest)]).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let user = gw.issue(&identity("65f0000000000000000000a1", "user"), "users").unwrap();
    let (st, body) = call(&users, "/registered", &[svc_token(&keys), ("x-hmmly-assertion", user)]).await;
    assert_eq!((st, body.as_str()), (StatusCode::OK, "65f0000000000000000000a1"));
}

#[tokio::test]
async fn bad_gateway_key_configuration_stops_the_service_at_start() {
    let keys = Keys::new();
    let with = |f: &dyn Fn(&mut KeyVars)| {
        let mut v = keys.vars(Role::GATEWAY);
        f(&mut v);
        AuthConfig::from_vars(Role::GATEWAY, &v)
    };
    assert!(with(&|v| v.assertion_public = None).err().unwrap().contains("GATEWAY_ASSERTION_PUBLIC_KEYS"));
    assert!(with(&|v| v.assertion_signing = None).err().unwrap().contains("GATEWAY_ASSERTION_SIGNING_KEY"));
    assert!(with(&|v| v.assertion_public = Some("gw1".into())).err().unwrap().contains("kid:base64"));
    assert!(with(&|v| v.assertion_public = Some("gw1:AAAA".into())).err().unwrap().contains("32 bytes"));
    assert!(with(&|v| v.assertion_signing = Some("%%%".into())).err().unwrap().contains("not valid base64"));
    // a signing key whose public key is not on the list
    let other = pair();
    let mismatch = with(&|v| v.assertion_public = Some(format!("gw1:{}", other.public))).unwrap();
    assert!(GatewayAssertions::from_config(&mismatch).err().unwrap().contains("public key"));
    // junk is no key
    let junk = with(&|v| v.assertion_signing = Some(wire::encode(b"not a pkcs8 key"))).unwrap();
    assert!(GatewayAssertions::from_config(&junk).err().unwrap().contains("GATEWAY_ASSERTION_SIGNING_KEY"));
    // a good pair works; no other service may hold the signing key
    assert!(GatewayAssertions::from_config(&keys.config(Role::GATEWAY)).is_ok());
    let mut v = keys.vars(Role::USERS);
    v.assertion_signing = Some(wire::encode(&keys.gateway_assertion.private));
    assert!(AuthConfig::from_vars(Role::USERS, &v).err().unwrap().contains("must not be set"));
}
