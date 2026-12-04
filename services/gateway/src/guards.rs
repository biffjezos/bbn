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
pub async fn token_check(state: &AppState, token: &str) -> TokenCheck {
    let mut h = HeaderMap::new();
    let Ok(v) = format!("Bearer {token}").parse() else { return TokenCheck::Invalid };
    h.insert(axum::http::header::AUTHORIZATION, v);
    match authority_guard(state, &h, None).await {
        Ok(_) => TokenCheck::Valid,
        Err(r) => token_check_of(r.status()),
    }
}

pub async fn token_is_valid(state: &AppState, token: &str) -> bool {
    token_check(state, token).await == TokenCheck::Valid
}

/// Call authority-service to verify the Bearer token and optionally enforce a
/// feature requirement. Returns the full verified identity on success.
pub async fn authority_guard(
    state: &AppState,
    headers: &HeaderMap,
    feature: Option<&str>,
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
    if identity.role != required {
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
