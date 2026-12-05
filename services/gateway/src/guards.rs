// ── Identity guards ───────────────────────────────────────────────────────────
//
// `authority_guard` is the primary entry point: it calls authority-service,
// gets back a fully-verified identity (tokenVersion checked, features resolved),
// and returns it. Handlers can then check role or pass identity to proxy().
//
// `role_guard` is a thin helper for admin / manager routes.

use std::time::Duration;

use axum::{
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Json},
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    AppState,
    proxy::{auth_hdr, bad_gw, get_svc_token},
};

// ── Identity returned by /authority/verify ────────────────────────────────────

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Radii {
    pub nearby_m: u32,
    pub message_m: Option<u32>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct VerifyResponse {
    pub sub: String,
    pub role: String,
    pub account_type: String,
    pub tier: String,
    pub tv: u32,
    /// Where the session lives: REQUIRED (the authority always sends it).
    pub channel: bbn_auth::roles::Channel,
    pub features: Vec<String>,
    pub radii: Radii,
}

// ── authority_guard ───────────────────────────────────────────────────────────

/// What the authority says about a token right now.
#[derive(Debug, PartialEq, Eq)]
pub enum TokenCheck {
    Valid,
    /// 403: the session is locked (the page asks for the password).
    Locked,
    /// 401 and the like: expired, revoked, app closed.
    Invalid,
    /// The authority could not be asked (transport error, 5xx): nobody is cut off for that.
    Unavailable,
}

pub fn token_check_of(status: StatusCode) -> TokenCheck {
    match status.as_u16() {
        403 => TokenCheck::Locked,
        401 => TokenCheck::Invalid,
        _ => TokenCheck::Unavailable,
    }
}

/// Is this token acceptable right now (signature, expiry, account version, revocation, lock, and whether the app is
/// open for it)? Used when a WebSocket connects and again while it stays open: the socket's own decode only checks
/// the signature.
///
/// This is the socket's BACKGROUND re-check: it is passive, it never counts as the account's activity.
pub async fn token_check(state: &AppState, token: &str) -> TokenCheck {
    check_token(state, token, true).await
}

/// The check when a socket connects: a person opening the app, so it counts as activity.
pub async fn token_is_valid(state: &AppState, token: &str) -> bool {
    check_token(state, token, false).await == TokenCheck::Valid
}

async fn check_token(state: &AppState, token: &str, passive: bool) -> TokenCheck {
    let mut h = HeaderMap::new();
    let Ok(v) = format!("Bearer {token}").parse() else { return TokenCheck::Invalid };
    h.insert(axum::http::header::AUTHORIZATION, v);
    match verify_with_authority(state, &h, None, passive).await {
        Ok(_) => TokenCheck::Valid,
        Err(r) => token_check_of(r.status()),
    }
}

/// Call authority-service to verify the Bearer token and optionally enforce a
/// feature requirement. Returns the full verified identity on success.
pub async fn authority_guard(
    state: &AppState,
    headers: &HeaderMap,
    feature: Option<&str>,
) -> Result<VerifyResponse, axum::response::Response> {
    verify_with_authority(state, headers, feature, false).await
}

async fn verify_with_authority(
    state: &AppState,
    headers: &HeaderMap,
    feature: Option<&str>,
    passive: bool,
) -> Result<VerifyResponse, axum::response::Response> {
    let auth = auth_hdr(headers);
    let token = auth.strip_prefix("Bearer ").unwrap_or(&auth).trim();
    if token.is_empty() {
        return Err((StatusCode::UNAUTHORIZED, Json(json!({ "error": "No token provided." }))).into_response());
    }

    let svc = match get_svc_token(state).await {
        Some(t) => t,
        None => return Err(bad_gw()),
    };

    let mut body = json!({ "token": token });
    if passive {
        body["passive"] = json!(true);
    }
    if let Some(f) = feature {
        body["feature"] = json!(f);
    }

    match state
        .http
        .post(format!("{}/authority/verify", state.authority_url))
        .header("X-Service-Token", &svc)
        .json(&body)
        .timeout(Duration::from_secs(3))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r.json::<VerifyResponse>().await.map_err(|_| bad_gw()),
        Ok(r) => {
            let status = StatusCode::from_u16(r.status().as_u16()).unwrap_or(StatusCode::FORBIDDEN);
            let data = r.json::<serde_json::Value>().await.unwrap_or(json!({}));
            Err((status, Json(data)).into_response())
        }
        Err(e) => {
            eprintln!("[gateway] authority_guard: {e}");
            Err(bad_gw())
        }
    }
}

// ── role_guard ────────────────────────────────────────────────────────────────

/// Returns an error response if the identity's role doesn't match `required`.
pub fn role_guard(identity: &VerifyResponse, required: &str) -> Option<axum::response::Response> {
    // The admin role counts only on the website channel: an admin's script session is refused (`admin_may_act`).
    let allowed = if required == bbn_auth::roles::ADMIN {
        bbn_auth::roles::admin_may_act(&identity.role, identity.channel)
    } else {
        identity.role == required
    };
    if !allowed {
        let (msg, code) = if required == bbn_auth::roles::ADMIN {
            ("Admin access required.", "ADMIN_REQUIRED")
        } else if required == bbn_auth::roles::VENUE_MANAGER {
            ("Venue manager role required.", "MANAGER_REQUIRED")
        } else {
            ("Insufficient role.", "ROLE_REQUIRED")
        };
        Some((StatusCode::FORBIDDEN, Json(json!({ "error": msg, "code": code }))).into_response())
    } else {
        None
    }
}

#[cfg(test)]
mod token_check_tests {
    use super::*;

    /// 403 is the lock (the page asks for the password), 401 ends the session, anything else is "cannot tell":
    /// an unreachable authority must never cut a socket off.
    #[test]
    fn what_the_authority_status_means_for_an_open_socket() {
        assert_eq!(token_check_of(StatusCode::FORBIDDEN), TokenCheck::Locked);
        assert_eq!(token_check_of(StatusCode::UNAUTHORIZED), TokenCheck::Invalid);
        for s in [
            StatusCode::BAD_GATEWAY,
            StatusCode::SERVICE_UNAVAILABLE,
            StatusCode::INTERNAL_SERVER_ERROR,
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::NOT_FOUND,
        ] {
            assert_eq!(token_check_of(s), TokenCheck::Unavailable, "{s}");
        }
    }
}

#[cfg(test)]
mod admin_channel_tests {
    use super::*;
    use bbn_auth::roles::Channel;

    fn identity(role: &str, channel: Channel) -> VerifyResponse {
        serde_json::from_value(serde_json::json!({
            "sub": "a", "role": role, "account_type": "user", "tier": "regular", "tv": 0,
            "channel": channel, "features": [], "radii": { "nearby_m": 1, "message_m": null }
        }))
        .expect("identity")
    }

    #[test]
    fn the_admin_guard_refuses_an_admins_script_session() {
        assert!(role_guard(&identity("admin", Channel::Web), bbn_auth::roles::ADMIN).is_none());
        assert!(role_guard(&identity("admin", Channel::Api), bbn_auth::roles::ADMIN).is_some());
        assert!(role_guard(&identity("user", Channel::Web), bbn_auth::roles::ADMIN).is_some());
        // other roles keep their plain check, on either channel
        assert!(role_guard(&identity("venue_manager", Channel::Api), bbn_auth::roles::VENUE_MANAGER).is_none());
        assert!(role_guard(&identity("venue_manager", Channel::Web), bbn_auth::roles::VENUE_MANAGER).is_none());
    }

    #[test]
    fn a_verify_answer_without_a_channel_is_refused() {
        let no_channel = serde_json::json!({
            "sub": "a", "role": "admin", "account_type": "user", "tier": "regular", "tv": 0,
            "features": [], "radii": { "nearby_m": 1, "message_m": null }
        });
        assert!(serde_json::from_value::<VerifyResponse>(no_channel).is_err());
    }

    /// Every `/api/admin` route goes through `admin_guard_then` (which calls `role_guard(.., ADMIN)`, the channel-aware
    /// check); the routes are read from the router, so a new admin route with another guard fails this test.
    #[test]
    fn every_admin_route_goes_through_the_admin_guard() {
        let main = include_str!("main.rs");
        let handlers = include_str!("handlers.rs");
        let mut names = Vec::new();
        for line in main.lines().filter(|l| l.trim_start().starts_with(".route(\"/api/admin")) {
            let after = line.split_once(',').expect("route line").1;
            for w in after.split(|c: char| !(c.is_alphanumeric() || c == '_')).filter(|w| w.starts_with("admin_")) {
                names.push(w.to_owned());
            }
        }
        assert!(names.len() >= 14, "found the admin routes: {names:?}");
        for name in names {
            let at = handlers.find(&format!("pub async fn {name}(")).unwrap_or_else(|| panic!("handler {name}"));
            let body = &handlers[at..at + handlers[at..].find("\n}\n").unwrap()];
            assert!(body.contains("admin_guard_then("), "{name} must use admin_guard_then");
        }
        let at = handlers.find("async fn admin_guard_then<").expect("admin_guard_then");
        let guard = &handlers[at..at + handlers[at..].find("\n}\n").unwrap()];
        assert!(guard.contains(&["role_guard(&id, bbn_auth::roles::", "ADMIN)"].concat()));
        let all: Vec<&str> = main.lines().filter(|l| l.contains("\"/api/admin")).collect();
        assert!(all.iter().all(|l| l.trim_start().starts_with(".route(")), "admin paths appear only as routes");
    }
}

#[cfg(test)]
mod passive_tests {
    /// Only the socket's background re-check is passive; every other path (requests, the connect check) counts.
    #[test]
    fn only_the_background_recheck_is_passive() {
        let src = include_str!("guards.rs").split("#[cfg(test)]").next().unwrap();
        let squash: String = src.split_whitespace().collect();
        assert_eq!(squash.matches("check_token(state,token,true)").count(), 1);
        assert_eq!(squash.matches("check_token(state,token,false)").count(), 1);
        assert!(squash.contains("verify_with_authority(state,headers,feature,false)"));
        assert_eq!(squash.matches("verify_with_authority(state,&h,None,passive)").count(), 1);
    }
}
