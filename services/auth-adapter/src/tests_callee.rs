//! A service without a database: only the gateway may call it, and only with the gateway's assertion made for it.

use axum::{
    Router,
    body::Body,
    extract::FromRef,
    http::{Request, StatusCode},
    routing::get,
};
use tower::ServiceExt;

use super::tests_support::*;
use super::*;

#[derive(Clone)]
struct State {
    auth: CalleeContext,
}
impl FromRef<State> for CalleeContext {
    fn from_ref(s: &State) -> Self {
        s.auth.clone()
    }
}

fn service(keys: &Keys) -> Router {
    let auth = CalleeContext::with_config(&keys.config(Role::VERIFICATION)).expect("valid context");
    Router::new()
        .route("/who", get(|FromGateway(i): FromGateway| async move { format!("{}|{}", i.sub, i.role) }))
        .with_state(State { auth })
}

fn gateway(keys: &Keys) -> GatewayAssertions {
    GatewayAssertions::from_config(&keys.config(Role::GATEWAY)).unwrap()
}

fn guest() -> GatewayIdentity {
    GatewayIdentity {
        sub: "guest-1".into(),
        role: "guest".into(),
        account_type: "guest".into(),
        tier: "guest".into(),
        tv: 0,
        features: vec![],
        radii: GatewayRadii { nearby_m: 1, message_m: None },
    }
}

async fn call(r: &Router, headers: &[(&str, String)]) -> (StatusCode, String) {
    let mut req = Request::builder().uri("/who");
    for (k, v) in headers {
        req = req.header(*k, v);
    }
    let res = r.clone().oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
    let st = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
    (st, String::from_utf8_lossy(&bytes).to_string())
}

#[tokio::test]
async fn the_gateway_may_call_with_an_assertion_made_for_this_service() {
    let keys = Keys::new();
    let r = service(&keys);
    let a = gateway(&keys).issue(&guest(), "verification").unwrap();
    let (st, body) = call(&r, &[("x-service-token", keys.service_token("gateway")), ("x-hmmly-assertion", a)]).await;
    assert_eq!((st, body.as_str()), (StatusCode::OK, "guest-1|guest"));
}

#[tokio::test]
async fn no_assertion_means_no_identity_even_with_a_valid_service_token_and_user_token() {
    let keys = Keys::new();
    let r = service(&keys);
    let user = keys.guest_token("guest-1").await;
    let (st, _) =
        call(&r, &[("x-service-token", keys.service_token("gateway")), ("authorization", format!("Bearer {user}"))])
            .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn an_assertion_made_for_another_service_is_refused() {
    let keys = Keys::new();
    let r = service(&keys);
    for other in ["location", "messages", "favourites", "users", "authority", "blocks"] {
        let a = gateway(&keys).issue(&guest(), other).unwrap();
        let (st, _) = call(&r, &[("x-service-token", keys.service_token("gateway")), ("x-hmmly-assertion", a)]).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED, "assertion for {other}");
    }
}

#[tokio::test]
async fn only_the_gateway_may_call() {
    let keys = Keys::new();
    let r = service(&keys);
    let a = gateway(&keys).issue(&guest(), "verification").unwrap();
    // another service's valid token, with a valid assertion
    let (st, _) =
        call(&r, &[("x-service-token", keys.service_token("location")), ("x-hmmly-assertion", a.clone())]).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    // no service token at all
    let (st, _) = call(&r, &[("x-hmmly-assertion", a.clone())]).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    // a token signed by a stranger
    let stranger = Keys::new();
    let (st, _) = call(&r, &[("x-service-token", stranger.service_token("gateway")), ("x-hmmly-assertion", a)]).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_tampered_or_foreign_assertion_is_refused() {
    let keys = Keys::new();
    let r = service(&keys);
    let a = gateway(&keys).issue(&guest(), "verification").unwrap();
    let mut bytes = a.clone().into_bytes();
    let i = bytes.len() - 3;
    bytes[i] = if bytes[i] == b'A' { b'B' } else { b'A' };
    let tampered = String::from_utf8(bytes).unwrap();
    let (st, _) =
        call(&r, &[("x-service-token", keys.service_token("gateway")), ("x-hmmly-assertion", tampered)]).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    // made by a gateway key this service does not believe
    let stranger = Keys::new();
    let foreign = gateway(&stranger).issue(&guest(), "verification").unwrap();
    let (st, _) = call(&r, &[("x-service-token", keys.service_token("gateway")), ("x-hmmly-assertion", foreign)]).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_role_that_does_not_receive_gateway_calls_has_no_callee_context() {
    let keys = Keys::new();
    for role in [Role::GATEWAY, Role::SERVER] {
        assert!(CalleeContext::with_config(&keys.config(role)).is_err(), "{}", role.audience);
    }
}

// ── a call that belongs to no user ────────────────────────────────────────────

fn service_only(keys: &Keys) -> Router {
    let auth = CalleeContext::with_config(&keys.config(Role::VERIFICATION)).expect("valid context");
    Router::new().route("/svc", get(|_: GatewayService| async { "ok" })).with_state(State { auth })
}

async fn call_svc(r: &Router, headers: &[(&str, String)]) -> StatusCode {
    let mut req = Request::builder().uri("/svc");
    for (k, v) in headers {
        req = req.header(*k, v);
    }
    r.clone().oneshot(req.body(Body::empty()).unwrap()).await.unwrap().status()
}

#[tokio::test]
async fn a_service_only_call_needs_the_gateways_service_token_and_nothing_else() {
    let keys = Keys::new();
    let r = service_only(&keys);
    assert_eq!(
        call_svc(&r, &[("x-service-token", keys.service_token("gateway"))]).await,
        StatusCode::OK,
        "no assertion needed"
    );
    assert_eq!(
        call_svc(&r, &[("x-service-token", keys.service_token("location"))]).await,
        StatusCode::FORBIDDEN,
        "another service"
    );
    assert_eq!(call_svc(&r, &[]).await, StatusCode::UNAUTHORIZED, "no token");
    let stranger = Keys::new();
    assert_eq!(
        call_svc(&r, &[("x-service-token", stranger.service_token("gateway"))]).await,
        StatusCode::UNAUTHORIZED,
        "a token nobody here believes"
    );
    // a user's token is not a service token
    let user = keys.guest_token("g").await;
    assert_eq!(call_svc(&r, &[("authorization", format!("Bearer {user}"))]).await, StatusCode::UNAUTHORIZED);
}
