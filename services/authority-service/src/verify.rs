// ── POST /authority/verify ────────────────────────────────────────────────────
//
// The central identity-resolution endpoint consumed by the gateway.
// Verifies the JWT, checks tokenVersion, resolves tier features + radii,
// and optionally enforces a feature requirement.
//
// Request  (X-Service-Token required):
//   { "token": "<bearer JWT>", "feature": "<optional feature name>" }
//
// Response 200:
//   { sub, role, account_type, tier, tv, features: [...], radii: { nearby_m, message_m } }
//
// Response 401 / 403 on invalid token, revoked token, or insufficient tier.

use axum::{
    Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Json},
    routing::post,
};
use bbn_auth::ServiceToken;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    AppState,
    tiers::{can, features_for_tier, load_features, load_tiers},
};

#[derive(Deserialize)]
pub struct VerifyBody {
    pub token: String,
    pub feature: Option<String>,
}

#[derive(Serialize)]
pub struct VerifyResponse {
    pub sub: String,
    pub role: String,
    pub account_type: String,
    pub tier: String,
    pub tv: u32,
    /// Where the session lives (`web` or `api`): the gateway's admin rule reads it.
    pub channel: bbn_auth::roles::Channel,
    pub features: Vec<String>,
    pub radii: Radii,
}

#[derive(Serialize)]
pub struct Radii {
    pub nearby_m: u32,
    pub message_m: Option<u32>,
}

pub async fn authority_verify(
    svc: ServiceToken,
    State(state): State<AppState>,
    Json(body): Json<VerifyBody>,
) -> impl IntoResponse {
    if let Err(r) = svc.require_caller(&["gateway"]) {
        return r.into_response();
    }
    // ── 1. Decode JWT ─────────────────────────────────────────────────────────
    let claims = match state.auth.decode_user_token(&body.token) {
        Ok(c) => c,
        Err(_) => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "Token invalid or expired.", "code": "TOKEN_INVALID" })),
            )
                .into_response();
        }
    };

    // ── 1a. is the app open for this token? (gate.rs) and was the token issued before the sessions were voided ───
    let view = match state.gate.view(&state.db).await {
        Ok(v) => v,
        Err(e) => {
            eprintln!("[authority/verify] gate: {e}");
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "error": "Service unavailable.", "code": "APP_CLOSED" })),
            )
                .into_response();
        }
    };
    if !view.mode.allows_token_of(&claims.role) {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "The app is closed.", "code": "APP_CLOSED" })))
            .into_response();
    }
    if i64::try_from(claims.iat).unwrap_or(i64::MAX) < view.not_before {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "Token revoked.", "code": "TOKEN_REVOKED" })))
            .into_response();
    }

    // ── 1b. revoked (logged-out) token ────────────────────────────────────────
    // One lookup says revoked / locked / active. A LOCKED session is refused here, for everything behind the gateway
    // (the page then asks for the password, see /auth/reauth/*).
    match state.auth.session_status(&claims).await {
        Ok(bbn_auth::SessionStatus::Active) => {}
        Ok(bbn_auth::SessionStatus::Locked) => {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "error": "Session locked. Enter your password to continue.", "code": "SESSION_LOCKED" })),
            )
                .into_response();
        }
        Ok(_) => {
            return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "Token revoked.", "code": "TOKEN_REVOKED" })))
                .into_response();
        }
        Err(e) => {
            eprintln!("[authority/verify] session state: {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    }

    // ── 2. tokenVersion check for registered users (the one shared implementation) ────────────────────
    match state.auth.check_token_version(&claims).await {
        Ok(()) => {}
        Err(bbn_auth::AuthError::TokenRevoked) => {
            return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "Token revoked.", "code": "TOKEN_REVOKED" })))
                .into_response();
        }
        Err(e) => {
            eprintln!("[authority/verify] db: {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    }

    // ── 2a. an api-user must be verified (live human check); checked on every request, so a token outlives neither
    // a removed verification nor a role that was changed to api-user later ────────────────────────────────────────
    if bbn_auth::roles::needs_verification(&claims.role) {
        // an unparsable sub counts as not verified
        let verified = match mongodb::bson::oid::ObjectId::parse_str(&claims.sub) {
            Ok(oid) => bbn_auth::verified::is_verified(&state.db, oid).await,
            Err(_) => Ok(false),
        };
        match verified {
            Ok(true) => {}
            Ok(false) => return (StatusCode::FORBIDDEN, Json(json!({ "error": "This account is not verified.", "code": bbn_auth::verified::ACCOUNT_NOT_VERIFIED }))).into_response(),
            Err(e) => { eprintln!("[authority/verify] verified: {e}"); return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response(); }
        }
    }

    // ── 2b. a script (api) session holds only while the account has the API grant AND is verified; asked on every
    // request, so clearing the grant (or the verification) ends the account's script sessions at once and leaves its
    // website sessions alone. Fail closed: an unparsable sub or a database error is a refusal. ───────────────────────
    if claims.channel == bbn_auth::roles::Channel::Api {
        let usable = match mongodb::bson::oid::ObjectId::parse_str(&claims.sub) {
            Ok(oid) => bbn_auth::api_access::is_usable(&state.db, oid).await,
            Err(_) => Ok(false),
        };
        match usable {
            Ok(true) => {}
            Ok(false) => {
                return (
                    StatusCode::FORBIDDEN,
                    Json(json!({ "error": "This account has no API access.", "code": bbn_auth::api_access::API_ACCESS_REQUIRED })),
                )
                    .into_response();
            }
            Err(e) => {
                eprintln!("[authority/verify] api access: {e}");
                return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." })))
                    .into_response();
            }
        }
    }

    let tier = claims.tier.as_deref().unwrap_or("guest").to_string();
    let tv = claims.tv.unwrap_or(0);

    // ── 3. Load tiers and features from cache ─────────────────────────────────
    let tiers = load_tiers(&state.tiers_cache, &state.db).await;
    let features = load_features(&state.features_cache, &state.db).await;

    // ── 4. Feature check (optional) ───────────────────────────────────────────
    if let Some(ref feature) = body.feature {
        if !can(&tier, feature, &features) {
            let min_tier = features.get(feature.as_str()).map_or("unknown".to_string(), |f| f.min_tier.clone());
            return (
                StatusCode::FORBIDDEN,
                Json(json!({
                    "error":    format!("This feature requires the '{min_tier}' tier or above."),
                    "yourTier": tier,
                    "required": min_tier,
                    "code":     "TIER_REQUIRED",
                })),
            )
                .into_response();
        }
    }

    // ── 5. Resolve tier data ──────────────────────────────────────────────────
    // DB tiers take priority; fall back to static definitions so a partially-seeded
    // meta_tiers collection never silently caps a premium user to the guest radius.
    let static_fallback = crate::tiers::static_tiers();
    let (nearby_m, message_m) = tiers
        .get(&tier)
        .or_else(|| static_fallback.get(&tier))
        .map(|t| (t.nearby_radius_m, t.message_radius_m))
        .unwrap_or((500, None));

    Json(VerifyResponse {
        sub: claims.sub,
        role: claims.role,
        account_type: claims.account_type,
        tier,
        tv,
        channel: claims.channel,
        features: features_for_tier(claims.tier.as_deref().unwrap_or("guest"), &features),
        radii: Radii { nearby_m, message_m },
    })
    .into_response()
}

// ── Router ────────────────────────────────────────────────────────────────────

pub fn router() -> Router<AppState> {
    Router::new().route("/authority/verify", post(authority_verify))
}

#[cfg(test)]
mod locked_tests {
    /// A locked session is refused by the gateway's verification, before the token version and the features.
    #[test]
    fn a_locked_session_is_refused_before_anything_else_is_resolved() {
        let src = include_str!("verify.rs");
        let body = src.split("#[cfg(test)]").next().unwrap();
        let locked = body.find(&["SESSION_", "LOCKED"].concat()).expect("verify must refuse a locked session");
        let version = body.find("check_token_version").expect("version check");
        let features = body.find("load_features(").expect("features");
        assert!(locked < version && locked < features);
        assert!(body.contains(&["session_", "status(&claims)"].concat()));
    }
}

#[cfg(test)]
mod api_user_verified_tests {
    /// Owner decision (2026-12-03): an api-user must be verified, on every request, before anything is resolved for it.
    #[test]
    fn the_api_user_must_be_verified_before_the_tier_and_features_are_resolved() {
        let src = include_str!("verify.rs");
        let body = src.split("#[cfg(test)]").next().unwrap();
        let check = body
            .find(&["roles::needs_", "verification(&claims.role)"].concat())
            .expect("the verification rule must be applied");
        let refused = body.find("verified::ACCOUNT_NOT_VERIFIED").expect("and refuse");
        let tiers = body.find("load_tiers(&state").expect("tiers");
        let features = body.find("load_features(&state").expect("features");
        assert!(check < refused && refused < tiers && refused < features);
        assert!(body.contains("bbn_auth::verified::is_verified("));
        assert!(!body.contains(&["\"verified", "At\""].concat()), "the rule lives in bbn_auth::verified only");
    }
}

#[cfg(test)]
mod api_channel_tests {
    /// A script (api) session is checked against the grant and the verified date on EVERY request, before the tier
    /// and features are resolved, and the answer carries the channel on to the gateway.
    #[test]
    fn the_api_channel_is_checked_on_every_request_before_the_answer() {
        let src = include_str!("verify.rs");
        let body = src.split("#[cfg(test)]").next().unwrap();
        let squash = |t: &str| t.split_whitespace().collect::<String>();
        let b = squash(body);
        let piece = |a: &str, c: &str| squash(&[a, c].concat());
        let gate = b.find(&piece("claims.channel==bbn_auth::roles::", "Channel::Api")).expect("the channel test");
        let usable = b.find(&piece("api_access::is_", "usable(")).expect("the grant lookup");
        let refuse = b.find(&piece("API_ACCESS_", "REQUIRED")).expect("the refusal");
        let tiers = b.find(&piece("load_", "tiers(")).expect("tiers");
        let answer = b.find(&piece("Json(Verify", "Response{")).expect("the answer");
        assert!(gate < usable && usable < refuse && refuse < tiers && tiers < answer);
        assert!(b[answer..].contains(&piece("channel:claims.", "channel,")), "the channel goes to the gateway");
    }
}
