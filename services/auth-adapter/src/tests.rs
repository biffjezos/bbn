//! The extractors: statuses and `{ error, code }` bodies, and what is refused (HS256 tokens, forged tokens,
//! plain identity headers). (MongoDB is not needed: the client connects lazily and none of these paths reads from it.)

use axum::{
    Router,
    body::Body,
    extract::FromRef,
    http::{Request, StatusCode},
    routing::get,
};
use serde_json::{Value, json};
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

async fn app(keys: &Keys) -> Router {
    let auth = keys.ctx(Role::LOCATION).await;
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
                format!(
                    "{}|{}|{}|{}|{:?}|{}",
                    i.sub,
                    i.role,
                    i.tier,
                    i.radii.nearby_m,
                    i.radii.message_m,
                    i.has_feature("x")
                )
            }),
        )
        .with_state(State { auth })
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
async fn a_guest_token_is_accepted() {
    let keys = Keys::new();
    let r = app(&keys).await;
    let (st, b) = call(&r, "/any", &bearer_header(&keys.guest_token("guest-1").await)).await;
    assert_eq!((st, b.as_str()), (StatusCode::OK, "guest-1"));
}

#[tokio::test]
async fn a_user_token_decodes_with_all_fields() {
    let keys = Keys::new();
    let decoder = TokenDecoder::from_config(&keys.config(Role::SERVER)).unwrap();
    let c = decoder.decode(&keys.user_token("user").await).unwrap();
    assert_eq!(c.sub, "65f000000000000000000001");
    assert_eq!((c.role.as_str(), c.tv), ("user", Some(3)));
    assert_eq!((c.tier.as_deref(), c.account_type.as_str()), (Some("regular"), "user"));
}

#[tokio::test]
async fn issued_tokens_carry_no_personal_data() {
    let keys = Keys::new();
    let ctx = keys.issuer().await;
    let t = keys.user_token("user").await;
    let json: Value = serde_json::from_slice(&b64url_decode(t.split('.').nth(1).unwrap())).unwrap();
    for k in ["sub", "role", "tv", "iat", "exp", "tier", "account_type"] {
        assert!(json.get(k).is_some(), "missing claim {k}: {json}");
    }
    for k in ["nickname", "age", "sex"] {
        assert!(json.get(k).is_none(), "personal data {k} must not be in the token: {json}");
    }
    assert_eq!(json["tv"], 3);
    assert_eq!(ctx.decode_user_token(&t).unwrap().tv, Some(3));

    let g = ctx.issue_guest_token("g-1").unwrap();
    let gj: Value = serde_json::from_slice(&b64url_decode(g.split('.').nth(1).unwrap())).unwrap();
    assert_eq!(
        (gj["role"].as_str(), gj["tier"].as_str(), gj["account_type"].as_str()),
        (Some("guest"), Some("guest"), Some("guest"))
    );
    assert!(gj.get("tv").is_none(), "guest tokens carry no token version");
    assert_eq!(gj["exp"].as_u64().unwrap() - gj["iat"].as_u64().unwrap(), 15 * 60);
}

#[tokio::test]
async fn failures_have_the_expected_status_and_body() {
    let keys = Keys::new();
    let r = app(&keys).await;

    let (st, b) = call(&r, "/any", &[]).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert_eq!(body(&b), json!({ "error": "No token provided.", "code": "NO_TOKEN" }));

    let (st, b) = call(&r, "/any", &bearer_header("garbage")).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert_eq!(body(&b), json!({ "error": "Token invalid or expired.", "code": "TOKEN_INVALID" }));

    // a guest is not registered and not an admin
    let g = keys.guest_token("g").await;
    let (st, b) = call(&r, "/registered", &bearer_header(&g)).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(body(&b), json!({ "error": "Registered account required.", "code": "REGISTERED_REQUIRED" }));
    let (st, b) = call(&r, "/admin", &bearer_header(&g)).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(body(&b), json!({ "error": "Admin access required.", "code": "ADMIN_REQUIRED" }));

    // a regular user is not an admin (rejected before any database lookup)
    let (st, b) = call(&r, "/admin", &bearer_header(&keys.user_token("user").await)).await;
    assert_eq!((st, body(&b)["code"].clone()), (StatusCode::FORBIDDEN, json!("ADMIN_REQUIRED")));
}

#[tokio::test]
async fn an_expired_token_is_refused() {
    let keys = Keys::new();
    let r = app(&keys).await;
    let signer = Signer::<User>::ed25519(&keys.user.private, "k1").unwrap();
    let ext = BbnExt { tier: Some("guest".into()), account_type: "guest".into(), channel: crate::roles::Channel::Web };
    let mut claims = Claims::new("g", "guest", None, Duration::from_secs(60), ext);
    claims.iat = now() - 7200;
    claims.exp = now() - 3600;
    let (st, b) = call(&r, "/any", &bearer_header(&signer.issue(&claims).unwrap())).await;
    assert_eq!((st, body(&b)["code"].clone()), (StatusCode::UNAUTHORIZED, json!("TOKEN_INVALID")));
}

/// The legacy HS256 path is gone: whatever secret signed it, such a token verifies nowhere.
#[tokio::test]
async fn hs256_tokens_are_refused_whatever_the_secret() {
    let keys = Keys::new();
    let r = app(&keys).await;
    let claims = json!({ "sub": "x", "role": "admin", "tier": "regular", "account_type": "user", "tv": 0, "exp": now() + 600, "iat": now() });
    for secret in ["some-secret", "", &keys.user.public] {
        let forged = hs256_sign(secret, &claims);
        let (st, _) = call(&r, "/admin", &bearer_header(&forged)).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED, "HS256 token with secret '{secret}'");
    }
    // HS256 as a service token and as an identity header carrier
    let svc =
        hs256_sign("some-secret", &json!({ "sub": "gateway", "role": "service", "exp": now() + 60, "iat": now() }));
    let (st, _) = call(&r, "/service", &[("x-service-token", svc)]).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn alg_none_and_foreign_keys_are_refused() {
    let keys = Keys::new();
    let r = app(&keys).await;
    let none = format!("{}.{}.", "eyJhbGciOiJub25lIiwidHlwIjoiSldUIn0", "eyJzdWIiOiJ4Iiwicm9sZSI6ImFkbWluIn0");
    let (st, _) = call(&r, "/admin", &bearer_header(&none)).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    // signed with another Ed25519 key under the right key id
    let other = pair();
    let signer = Signer::<User>::ed25519(&other.private, "k1").unwrap();
    let ext = BbnExt { tier: Some("regular".into()), account_type: "user".into(), channel: crate::roles::Channel::Web };
    let claims = Claims::new("x", "admin", Some(0), Duration::from_secs(600), ext);
    let (st, _) = call(&r, "/admin", &bearer_header(&signer.issue(&claims).unwrap())).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn service_tokens() {
    let keys = Keys::new();
    let r = app(&keys).await;
    let ok = keys.service_token("gateway");
    let (st, b) = call(&r, "/service", &[("x-service-token", ok.clone())]).await;
    assert_eq!((st, b.as_str()), (StatusCode::OK, "gateway"));
    let (st, _) = call(&r, "/service", &[("x-service-token", format!("Bearer {ok}"))]).await;
    assert_eq!(st, StatusCode::OK, "the optional Bearer prefix is accepted");

    let (st, b) = call(&r, "/service", &[]).await;
    assert_eq!((st, body(&b)["error"].clone()), (StatusCode::UNAUTHORIZED, json!("No service token.")));
    let (st, b) = call(&r, "/service", &[("x-service-token", "nope".into())]).await;
    assert_eq!((st, body(&b)["error"].clone()), (StatusCode::UNAUTHORIZED, json!("Service token invalid or expired.")));
    // a user token is not a service token, and a service token is not a user token
    let (st, _) = call(&r, "/service", &[("x-service-token", keys.guest_token("g").await)]).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, _) = call(&r, "/any", &bearer_header(&keys.service_token("gateway"))).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn the_service_token_cache_issues_tokens_the_service_check_accepts() {
    let keys = Keys::new();
    let r = app(&keys).await;
    let cache = ServiceTokenCache::with_signing_key(keys.gateway.private.clone());
    let t1 = cache.get("gateway").await.unwrap();
    assert_eq!(t1, cache.get("gateway").await.unwrap(), "the cached token is reused");
    let (st, b) = call(&r, "/service", &[("x-service-token", t1)]).await;
    assert_eq!((st, b.as_str()), (StatusCode::OK, "gateway"));
}

/// Plain `X-Auth-*` headers name nobody, not even from a caller with a valid service token.
#[tokio::test]
async fn plain_identity_headers_are_never_believed() {
    let keys = Keys::new();
    let r = app(&keys).await;
    let spoof = [
        ("x-service-token", keys.service_token("gateway")),
        ("x-auth-sub", "admin-1".to_string()),
        ("x-auth-role", "admin".to_string()),
    ];
    let (st, _) = call(&r, "/gateway", &spoof).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED, "headers without a token or assertion identify nobody");
    // with a token the TOKEN decides, whatever the headers claim
    let mut h = spoof.to_vec();
    h.push(("authorization", format!("Bearer {}", keys.guest_token("g9").await)));
    let (st, b) = call(&r, "/gateway", &h).await;
    assert_eq!((st, b.as_str()), (StatusCode::OK, "g9|guest|guest|0|None|false"));
    let (st, _) = call(&r, "/gateway", &[]).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn every_registered_token_has_its_own_id_and_a_guest_has_none() {
    let keys = Keys::new();
    let ctx = keys.issuer().await;
    let a = ctx.decode_user_token(&keys.user_token("user").await).unwrap();
    let b = ctx.decode_user_token(&keys.user_token("user").await).unwrap();
    let (ja, jb) = (a.jti.clone().unwrap(), b.jti.clone().unwrap());
    assert!(ja.len() == 32 && ja.bytes().all(|c| c.is_ascii_hexdigit()) && ja != jb, "{ja} {jb}");
    assert!(a.exp > now(), "the claims carry the expiry (the deny list entry lives until then)");
    // A guest has nothing to revoke, and a token with an id costs a revocation lookup on every request that verifies it.
    assert!(ctx.decode_user_token(&keys.guest_token("g").await).unwrap().jti.is_none());
}

/// The revocation check: guests and tokens without an id are not looked up; a registered token IS, and a database
/// that cannot answer is an error, never "not revoked" (fails closed).
#[tokio::test]
async fn the_revocation_check_fails_closed_for_registered_tokens() {
    let keys = Keys::new();
    let ctx = keys.ctx(Role::USERS).await; // its database is unreachable in tests
    let claims = |role: &str, jti: Option<&str>| UserClaims {
        sub: "65f000000000000000000001".into(),
        role: role.into(),
        tier: None,
        tv: Some(1),
        account_type: "user".into(),
        channel: crate::roles::Channel::Web,
        jti: jti.map(String::from),
        exp: now() + 600,
        iat: now(),
    };
    assert!(ctx.check_not_revoked(&claims("guest", Some("j"))).await.is_ok(), "guests are not revocable");
    assert!(ctx.check_not_revoked(&claims("user", None)).await.is_ok(), "a token without an id cannot be looked up");
    for role in ["user", "admin", "venue_manager"] {
        assert!(
            ctx.check_not_revoked(&claims(role, Some("j"))).await.is_err(),
            "{role}: unknown state is not 'not revoked'"
        );
    }
}

#[test]
fn a_session_state_document_carries_its_expiry() {
    let d = state_doc("abc", "locked", 1_800_000_000);
    assert_eq!(d.get_str("_id").unwrap(), "abc");
    assert_eq!(d.get_str("state").unwrap(), "locked");
    assert_eq!(d.get_datetime("expiresAt").unwrap().timestamp_millis(), 1_800_000_000_000);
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
    let keys = Keys::new();
    let r = app(&keys).await;
    // one cache per service, as in the real services (a cache keeps the first token it issued)
    let location = ServiceTokenCache::with_signing_key(keys.location.private.clone()).get("location").await.unwrap();
    let gateway = ServiceTokenCache::with_signing_key(keys.gateway.private.clone()).get("gateway").await.unwrap();
    let (st, b) = call(&r, "/only-location", &[("x-service-token", location)]).await;
    assert_eq!((st, b.as_str()), (StatusCode::OK, "ok"));
    // a perfectly valid service token from another service (the gateway adds its own to every call it forwards)
    let (st, b) = call(&r, "/only-location", &[("x-service-token", gateway)]).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{b}");
    let (st, _) = call(&r, "/only-location", &[]).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

// ── locked sessions ───────────────────────────────────────────────────────────

fn sample_claims(role: &str) -> Claims<BbnExt> {
    Claims::new(
        "acct",
        role,
        Some(0),
        Duration::from_secs(60),
        BbnExt { tier: None, account_type: "user".into(), channel: crate::roles::Channel::Web },
    )
}

/// Nobody may opt in to locked sessions by a policy any more (the library removed `allow_locked`): a locked session
/// passes only through the library's `MaybeLocked` extractor, used in exactly two places in this file (logout, and
/// what a locked session needs: lock, re-authenticate, status); every other extractor goes through `Auth`.
#[test]
fn a_locked_session_passes_only_through_maybe_locked_in_exactly_two_places() {
    let src = include_str!("lib.rs");
    let body = src.split("#[cfg(test)]").next().unwrap();
    assert!(!body.contains(&["allow_", "locked"].concat()), "no policy opts in to locked sessions");
    assert_eq!(body.matches("MaybeLocked::<Bbn,").count(), 2, "logout and the registered-only lock routes");
    assert_eq!(body.matches("Auth::<Bbn,").count(), 1, "every other extractor refuses a locked session");
}

/// The library's `Reauthenticated::new` is public, so any handler could forge a proof. Only the library itself makes
/// one (`reauth_finish`, after the password proof verified): the text appears in NO production source of any service,
/// files named `tests*.rs` excepted.
#[test]
fn nobody_forges_a_proof_of_reauthentication_in_production_code() {
    fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                if p.file_name().is_some_and(|n| n != "target") {
                    walk(&p, out);
                }
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }
    let services = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut files = Vec::new();
    for krate in std::fs::read_dir(services).unwrap().flatten() {
        let src = krate.path().join("src");
        if src.is_dir() {
            walk(&src, &mut files);
        }
    }
    assert!(files.len() > 20, "the walk found the services' sources");
    let needle = ["Reauthenticated", "::new"].concat();
    for f in files {
        let name = f.file_name().unwrap().to_string_lossy().into_owned();
        if name.starts_with("tests") {
            continue;
        }
        // The whole file, not only the part before a test module: code after one must not hide a forged proof.
        let text = std::fs::read_to_string(&f).unwrap();
        assert!(!text.contains(&needle), "{} forges a proof of re-authentication", f.display());
    }
}

#[tokio::test]
async fn a_session_with_a_token_id_is_looked_up_and_a_guest_is_not() {
    // A guest or a token without an id is never "locked": nothing to look up (and nothing that could fail).
    let keys = Keys::new();
    let ctx = keys.ctx(Role::USERS).await; // its database is unreachable in tests
    let mut c = UserClaims {
        sub: "g".into(),
        role: "guest".into(),
        tier: None,
        tv: None,
        account_type: "guest".into(),
        channel: crate::roles::Channel::Web,
        jti: Some("j".into()),
        exp: 0,
        iat: 0,
    };
    assert_eq!(ctx.session_status(&c).await.unwrap(), SessionStatus::Active);
    c.role = "user".into();
    c.jti = None;
    assert_eq!(ctx.session_status(&c).await.unwrap(), SessionStatus::Active);
    c.jti = Some("a".repeat(32));
    assert!(ctx.session_status(&c).await.is_err(), "a database that cannot answer is an error, never Active");
}

// ── a session's state must outlive every token of that session ───────────────

/// A re-authentication keeps the token id and gives a fresh lifetime. A revoke or lock arriving with an OLDER token
/// must still be remembered until the NEWEST possible token of that session has expired, or the session comes back.
#[test]
fn a_state_outlives_every_token_of_the_session_even_after_a_reauthentication() {
    let keys_ctx_now = now_secs();
    let ext = || BbnExt { tier: None, account_type: "user".into(), channel: crate::roles::Channel::Web };
    // T1: issued long ago (short life); T2: the same session, re-authenticated just now with the longest allowed life
    let t1 = Claims {
        jti: Some("j".repeat(32)),
        iat: keys_ctx_now - 3 * 86_400,
        exp: keys_ctx_now - 2 * 86_400,
        ..Claims::new("a", "user", Some(0), Duration::from_secs(60), ext())
    };
    let t2 = t1
        .reauthenticated(hmmly_auth_core::Reauthenticated::new("a"), Duration::from_secs(MAX_USER_TOKEN_TTL_SECS))
        .unwrap();
    assert_eq!(t2.jti, t1.jti, "same session");
    let expiry = state_expiry(now_secs());
    assert!(expiry >= t2.exp, "the state must not be forgotten before T2 expires ({expiry} < {})", t2.exp);
    assert!(expiry > t1.exp, "nor before T1");
    // the stored document uses exactly that
    let d = state_doc("j", "revoked", expiry);
    assert_eq!(d.get_datetime("expiresAt").unwrap().timestamp_millis() / 1000, i64::try_from(expiry).unwrap());
}

#[test]
fn no_token_can_outlive_the_bound_a_state_is_kept_for() {
    // an admin setting far above the cap is clamped when the token is issued
    let src = include_str!("lib.rs");
    let body = src.split("#[cfg(test)]").next().unwrap();
    assert_eq!(
        body.matches(&["ttl_secs.min(MAX_USER_TOKEN_", "TTL_SECS)"].concat()).count(),
        2,
        "both issuing paths clamp the lifetime"
    );
    assert!(state_expiry(0) == MAX_USER_TOKEN_TTL_SECS && state_expiry(u64::MAX) == u64::MAX);
}

#[test]
fn a_token_extension_without_a_valid_channel_does_not_decode() {
    let ok = r#"{"tier":"regular","account_type":"user","ch":"web"}"#;
    assert!(serde_json::from_str::<BbnExt>(ok).is_ok());
    for bad in [
        r#"{"tier":"regular","account_type":"user"}"#,
        r#"{"tier":"regular","account_type":"user","ch":""}"#,
        r#"{"tier":"regular","account_type":"user","ch":"API"}"#,
        r#"{"tier":"regular","account_type":"user","ch":"script"}"#,
        r#"{"tier":"regular","account_type":"user","ch":null}"#,
    ] {
        assert!(serde_json::from_str::<BbnExt>(bad).is_err(), "{bad}");
    }
}

/// A token that must not be printed cannot be: `Debug` and `Display` show a placeholder, and `serde` still carries it.
#[test]
fn a_secret_token_prints_as_a_placeholder_and_is_a_plain_string_on_the_wire() {
    let t: crate::SecretToken = serde_json::from_str("\"abc.def.ghi\"").unwrap();
    assert_eq!(t.expose(), "abc.def.ghi");
    for shown in [format!("{t:?}"), format!("{t}"), format!("{:?}", Some(&t))] {
        assert!(!shown.contains("abc") && !shown.contains("def"), "{shown}");
    }
    assert_eq!(serde_json::to_string(&t).unwrap(), "\"abc.def.ghi\"");
}
