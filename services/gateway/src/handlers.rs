// ── HTTP route handlers ───────────────────────────────────────────────────────
//
// All handlers follow one of three patterns:
//
//   1. Public proxy  — no auth, just rate-limit + proxy.
//   2. Auth proxy    — verified_proxy() handles authority check + header inject.
//   3. Role-gated    — authority_guard() + role_guard() + proxy() with identity.
//
// Tier-gated routes pass the required feature name to verified_proxy().

use std::{sync::Mutex, time::Instant};

use axum::{
    body::Bytes,
    extract::{RawQuery, State},
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Json},
};
use serde_json::json;

use crate::{
    AppState,
    guards::{authority_guard, role_guard},
    proxy::{auth_hdr, bad_gw, proxy, rate_limited, real_ip, verified_proxy},
    rate::{HEALTH_CACHE_TTL, HealthCache, check_lim},
    segments::{NamePath, OidPath},
};

// ── Health ────────────────────────────────────────────────────────────────────

pub async fn health_gateway() -> impl IntoResponse {
    let ts = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis();
    Json(json!({ "ok": true, "ts": ts }))
}

pub async fn health_api(State(state): State<AppState>) -> impl IntoResponse {
    let now = Instant::now();
    {
        let cache = state.health_cache.lock().unwrap();
        if let Some(ref c) = *cache {
            if c.expires_at > now {
                let status = StatusCode::from_u16(c.status).unwrap_or(StatusCode::OK);
                return (status, Json(c.body.clone())).into_response();
            }
        }
    }
    let services = [
        ("authority", format!("{}/health", state.authority_url)),
        ("users", format!("{}/health", state.user_url)),
        ("location", format!("{}/health", state.loc_url)),
        ("messages", format!("{}/health", state.msg_url)),
        ("favourites", format!("{}/health", state.fav_url)),
        ("blocks", format!("{}/health", state.blocks_url)),
        ("verification", format!("{}/health", state.verify_url)),
    ];
    let futs: Vec<_> = services
        .iter()
        .map(|(name, url)| {
            let http = state.http.clone();
            let url = url.clone();
            let name = *name;
            async move {
                match http.get(&url).timeout(std::time::Duration::from_secs(3)).send().await {
                    Ok(r) if r.status().is_success() => (name, "ok"),
                    Ok(_) => (name, "degraded"),
                    Err(_) => (name, "down"),
                }
            }
        })
        .collect();
    let results = futures_util::future::join_all(futs).await;
    let mut statuses = std::collections::HashMap::new();
    for (name, s) in results {
        statuses.insert(name, s);
    }
    let all_ok = statuses.values().all(|s| *s == "ok");
    let ts = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis();
    let body = json!({ "ok": all_ok, "services": statuses, "ts": ts });
    let status = if all_ok { 200u16 } else { 503u16 };
    if all_ok {
        let mut cache = state.health_cache.lock().unwrap();
        *cache = Some(HealthCache { body: body.clone(), status, expires_at: now + HEALTH_CACHE_TTL });
    }
    (StatusCode::from_u16(status).unwrap(), Json(body)).into_response()
}

// ── Auth (public — no authority check needed) ─────────────────────────────────

pub async fn auth_guest(State(s): State<AppState>, headers: HeaderMap, body: Bytes) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_guest, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    proxy(&s, Method::POST, format!("{}/auth/guest", s.authority_url), auth_hdr(&headers), Some(body), None).await
}
pub async fn auth_logout(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    // The authority revokes the very token in the Authorization header.
    proxy(
        &s,
        Method::POST,
        format!("{}/auth/logout", s.authority_url),
        auth_hdr(&headers),
        Some(Bytes::from_static(b"{}")),
        None,
    )
    .await
}
pub async fn users_signout_all(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_login, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    verified_proxy(
        &s,
        &headers,
        Method::POST,
        format!("{}/users/me/signout-all", s.user_url),
        Some(Bytes::from_static(b"{}")),
        None,
    )
    .await
}
pub async fn admin_signout_user(
    State(s): State<AppState>,
    headers: HeaderMap,
    OidPath(uid): OidPath,
) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    admin_guard_then(&s, &headers, |id| {
        proxy(
            &s,
            Method::POST,
            format!("{}/admin/users/{}/signout", s.user_url, uid),
            auth_hdr(&headers),
            Some(Bytes::from_static(b"{}")),
            Some(id),
        )
    })
    .await
}
/// `GET /api/auth/status`: public, the state of the app (open, closed, setup, lockdown) for the page.
pub async fn auth_status(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    proxy(&s, Method::GET, format!("{}/auth/status", s.authority_url), String::new(), None, None).await
}
/// `GET /api/auth/session`: the verified (signature, expiry, token version, revocation) non-secret claims of the
/// bearer token. The public server uses it for `/api/session`.
pub async fn auth_session(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    match authority_guard(&s, &headers, None).await {
        Ok(id) => Json(json!({ "sub": id.sub, "role": id.role, "tier": id.tier, "accountType": id.account_type }))
            .into_response(),
        Err(r) => r,
    }
}
/// `POST /api/auth/ws-ticket`: a script session (bearer token) asks for a one-time ticket to open a socket. The
/// authority decides (api channel only, cap, live session); the ticket is only in this answer.
pub async fn auth_ws_ticket(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    let auth = auth_hdr(&headers);
    let token = auth.strip_prefix("Bearer ").unwrap_or("").trim();
    if token.is_empty() {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "No token provided.", "code": "TOKEN_INVALID" })))
            .into_response();
    }
    let body = Bytes::from(json!({ "token": token }).to_string());
    proxy(&s, Method::POST, format!("{}/authority/ws-ticket", s.authority_url), String::new(), Some(body), None).await
}
pub async fn auth_register_start(State(s): State<AppState>, headers: HeaderMap, body: Bytes) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_register, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    proxy(&s, Method::POST, format!("{}/auth/register/start", s.authority_url), auth_hdr(&headers), Some(body), None)
        .await
}
pub async fn auth_register_finish(State(s): State<AppState>, headers: HeaderMap, body: Bytes) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_register, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    // The authority decides about the live human check from the mode the GATEWAY keeps, never from the browser.
    let Some(stamped) = crate::mode::stamp_register_body(&body, &crate::mode::current(&s.verification_mode)) else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid request." }))).into_response();
    };
    proxy(
        &s,
        Method::POST,
        format!("{}/auth/register/finish", s.authority_url),
        auth_hdr(&headers),
        Some(Bytes::from(stamped)),
        None,
    )
    .await
}
/// Lock this session (server side): every later request is refused until the password is proven again.
pub async fn auth_lock(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    proxy(
        &s,
        Method::POST,
        format!("{}/auth/lock", s.authority_url),
        auth_hdr(&headers),
        Some(Bytes::from_static(b"{}")),
        None,
    )
    .await
}
pub async fn auth_reauth_start(State(s): State<AppState>, headers: HeaderMap, body: Bytes) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_login, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    proxy(&s, Method::POST, format!("{}/auth/reauth/start", s.authority_url), auth_hdr(&headers), Some(body), None)
        .await
}
pub async fn auth_reauth_finish(State(s): State<AppState>, headers: HeaderMap, body: Bytes) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_login, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    proxy(&s, Method::POST, format!("{}/auth/reauth/finish", s.authority_url), auth_hdr(&headers), Some(body), None)
        .await
}
pub async fn auth_login_start(State(s): State<AppState>, headers: HeaderMap, body: Bytes) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_login, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    proxy(&s, Method::POST, format!("{}/auth/login/start", s.authority_url), auth_hdr(&headers), Some(body), None).await
}
pub async fn auth_login_finish(State(s): State<AppState>, headers: HeaderMap, body: Bytes) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_login, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    proxy(&s, Method::POST, format!("{}/auth/login/finish", s.authority_url), auth_hdr(&headers), Some(body), None)
        .await
}

// ── Users ─────────────────────────────────────────────────────────────────────

pub async fn users_get_me(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    verified_proxy(&s, &headers, Method::GET, format!("{}/users/me", s.user_url), None, None).await
}
pub async fn users_put_me(State(s): State<AppState>, headers: HeaderMap, body: Bytes) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    verified_proxy(&s, &headers, Method::PUT, format!("{}/users/me", s.user_url), Some(body), None).await
}
pub async fn users_delete_me(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    // The sealed headshot goes first (it lives in the verification service's own database). A failure there must
    // not keep the account from being deleted: the key that opens the headshot is wrapped in the account record,
    // which is deleted right after, so anything left behind can never be read again. It is only logged.
    let identity = match crate::guards::authority_guard(&s, &headers, None).await {
        Ok(id) => id,
        Err(e) => return e,
    };
    let gone = proxy(
        &s,
        Method::DELETE,
        format!("{}/verify/headshot", s.verify_url),
        auth_hdr(&headers),
        None,
        Some(identity.clone()),
    )
    .await;
    if !gone.status().is_success() && gone.status() != StatusCode::FORBIDDEN && gone.status() != StatusCode::NOT_FOUND {
        eprintln!("[gateway] headshot delete before account deletion answered {}", gone.status());
    }
    proxy(&s, Method::DELETE, format!("{}/users/me", s.user_url), auth_hdr(&headers), None, Some(identity)).await
}
pub async fn users_get_keys(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    verified_proxy(&s, &headers, Method::GET, format!("{}/users/me/keys", s.user_url), None, None).await
}
pub async fn users_put_keys(State(s): State<AppState>, headers: HeaderMap, body: Bytes) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    verified_proxy(&s, &headers, Method::PUT, format!("{}/users/me/keys", s.user_url), Some(body), None).await
}
pub async fn users_get_preferences(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    verified_proxy(&s, &headers, Method::GET, format!("{}/users/me/preferences", s.user_url), None, None).await
}
pub async fn users_put_preferences(State(s): State<AppState>, headers: HeaderMap, body: Bytes) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    verified_proxy(&s, &headers, Method::PUT, format!("{}/users/me/preferences", s.user_url), Some(body), None).await
}
pub async fn users_pw_change_start(State(s): State<AppState>, headers: HeaderMap, body: Bytes) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_login, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    verified_proxy(&s, &headers, Method::POST, format!("{}/users/me/password/start", s.user_url), Some(body), None)
        .await
}
pub async fn users_pw_change_finish(State(s): State<AppState>, headers: HeaderMap, body: Bytes) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_login, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    verified_proxy(&s, &headers, Method::POST, format!("{}/users/me/password/finish", s.user_url), Some(body), None)
        .await
}
pub async fn users_search(State(s): State<AppState>, headers: HeaderMap, RawQuery(q): RawQuery) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    let qs = q.unwrap_or_default();
    verified_proxy(&s, &headers, Method::GET, format!("{}/users/search?{}", s.user_url, qs), None, None).await
}
pub async fn users_profile(State(s): State<AppState>, headers: HeaderMap, OidPath(uid): OidPath) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    verified_proxy(&s, &headers, Method::GET, format!("{}/users/{}/profile", s.user_url, uid), None, None).await
}

// ── Location ──────────────────────────────────────────────────────────────────

pub async fn loc_put(State(s): State<AppState>, headers: HeaderMap, body: Bytes) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    verified_proxy(&s, &headers, Method::PUT, format!("{}/location", s.loc_url), Some(body), None).await
}
pub async fn loc_delete(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    verified_proxy(&s, &headers, Method::DELETE, format!("{}/location", s.loc_url), None, None).await
}
pub async fn loc_nearby(State(s): State<AppState>, headers: HeaderMap, RawQuery(q): RawQuery) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    let qs = q.unwrap_or_default();
    verified_proxy(&s, &headers, Method::GET, format!("{}/location/nearby?{}", s.loc_url, qs), None, None).await
}

// ── Live human check (guests allowed) ────────────────────────────────────────

pub async fn verify_session(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_verify, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    verified_proxy(&s, &headers, Method::POST, format!("{}/verify/session", s.verify_url), None, None).await
}
pub async fn verify_frames(State(s): State<AppState>, headers: HeaderMap, body: Bytes) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_verify, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    verified_proxy(&s, &headers, Method::POST, format!("{}/verify/frames", s.verify_url), Some(body), None).await
}

pub async fn verify_headshot_get(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    verified_proxy(&s, &headers, Method::GET, format!("{}/verify/headshot", s.verify_url), None, None).await
}
pub async fn verify_headshot_put(State(s): State<AppState>, headers: HeaderMap, body: Bytes) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    verified_proxy(&s, &headers, Method::PUT, format!("{}/verify/headshot", s.verify_url), Some(body), None).await
}
pub async fn verify_headshot_delete(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    verified_proxy(&s, &headers, Method::DELETE, format!("{}/verify/headshot", s.verify_url), None, None).await
}

// ── Messages (tier-gated: message_online) ────────────────────────────────────

pub async fn msg_list(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    verified_proxy(&s, &headers, Method::GET, format!("{}/messages", s.msg_url), None, Some("message_online")).await
}
pub async fn msg_thread(State(s): State<AppState>, headers: HeaderMap, OidPath(uid): OidPath) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    verified_proxy(&s, &headers, Method::GET, format!("{}/messages/{}", s.msg_url, uid), None, Some("message_online"))
        .await
}
pub async fn msg_send(
    State(s): State<AppState>,
    headers: HeaderMap,
    OidPath(uid): OidPath,
    body: Bytes,
) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    if let Err(wait) = check_lim(&s.lim_msg, real_ip(&headers)).await {
        return rate_limited(wait);
    } // SEC-1.6: dedicated msg limiter
    verified_proxy(
        &s,
        &headers,
        Method::POST,
        format!("{}/messages/{}", s.msg_url, uid),
        Some(body),
        Some("message_online"),
    )
    .await
}
pub async fn msg_delete(State(s): State<AppState>, headers: HeaderMap, OidPath(id): OidPath) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    verified_proxy(&s, &headers, Method::DELETE, format!("{}/messages/{}", s.msg_url, id), None, Some("message_online"))
        .await
}

// ── Tiers (public info — no auth needed) ──────────────────────────────────────

pub async fn tiers_nearby_radius(
    State(s): State<AppState>,
    headers: HeaderMap,
    NamePath(tier): NamePath,
) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    proxy(&s, Method::GET, format!("{}/tiers/radius/nearby/{}", s.authority_url, tier), auth_hdr(&headers), None, None)
        .await
}
pub async fn tiers_msg_radius(
    State(s): State<AppState>,
    headers: HeaderMap,
    NamePath(tier): NamePath,
) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    proxy(&s, Method::GET, format!("{}/tiers/radius/message/{}", s.authority_url, tier), auth_hdr(&headers), None, None)
        .await
}
/// A registered account presents the live human check's pass; the authority accepts it once and marks the account.
pub async fn auth_verification(State(s): State<AppState>, headers: HeaderMap, body: Bytes) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_verify, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    verified_proxy(&s, &headers, Method::POST, format!("{}/auth/verification", s.authority_url), Some(body), None).await
}
pub async fn config_client(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    let res = proxy(&s, Method::GET, format!("{}/config/client", s.user_url), String::new(), None, None).await;
    // The mode of the live human check comes from the copy kept here (see mode.rs), never from a lookup per request.
    let status = res.status();
    if !status.is_success() {
        return res;
    }
    let Ok(bytes) = axum::body::to_bytes(res.into_body(), 64 * 1024).await else {
        return bad_gw();
    };
    let Ok(mut config) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return bad_gw();
    };
    crate::mode::merge_into_config(&mut config, &crate::mode::current(&s.verification_mode));
    (status, Json(config)).into_response()
}
pub async fn tiers_info(State(s): State<AppState>, headers: HeaderMap, NamePath(tier): NamePath) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    proxy(&s, Method::GET, format!("{}/tiers/{}/info", s.authority_url, tier), auth_hdr(&headers), None, None).await
}

// ── Favourites (tier-gated: manage_favourites) ────────────────────────────────

pub async fn fav_list(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    verified_proxy(&s, &headers, Method::GET, format!("{}/favourites", s.fav_url), None, Some("manage_favourites"))
        .await
}
pub async fn fav_is_mutual(State(s): State<AppState>, headers: HeaderMap, OidPath(uid): OidPath) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    verified_proxy(
        &s,
        &headers,
        Method::GET,
        format!("{}/favourites/is-mutual/{}", s.fav_url, uid),
        None,
        Some("manage_favourites"),
    )
    .await
}
pub async fn fav_add(
    State(s): State<AppState>,
    headers: HeaderMap,
    OidPath(uid): OidPath,
    body: Bytes,
) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    verified_proxy(
        &s,
        &headers,
        Method::POST,
        format!("{}/favourites/{}", s.fav_url, uid),
        Some(body),
        Some("manage_favourites"),
    )
    .await
}
pub async fn fav_remove(State(s): State<AppState>, headers: HeaderMap, OidPath(uid): OidPath) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    verified_proxy(
        &s,
        &headers,
        Method::DELETE,
        format!("{}/favourites/{}", s.fav_url, uid),
        None,
        Some("manage_favourites"),
    )
    .await
}

// ── Blocks ────────────────────────────────────────────────────────────────────

pub async fn blocks_list(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    verified_proxy(&s, &headers, Method::GET, format!("{}/blocks", s.blocks_url), None, None).await
}
pub async fn blocks_add(
    State(s): State<AppState>,
    headers: HeaderMap,
    OidPath(uid): OidPath,
    body: Bytes,
) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    verified_proxy(&s, &headers, Method::POST, format!("{}/blocks/{}", s.blocks_url, uid), Some(body), None).await
}
pub async fn blocks_remove(State(s): State<AppState>, headers: HeaderMap, OidPath(uid): OidPath) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    verified_proxy(&s, &headers, Method::DELETE, format!("{}/blocks/{}", s.blocks_url, uid), None, None).await
}

// ── Notifications ─────────────────────────────────────────────────────────────

pub async fn notif_list(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    verified_proxy(&s, &headers, Method::GET, format!("{}/notifications", s.fav_url), None, None).await
}
pub async fn notif_delete(State(s): State<AppState>, headers: HeaderMap, OidPath(id): OidPath) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    verified_proxy(&s, &headers, Method::DELETE, format!("{}/notifications/{}", s.fav_url, id), None, None).await
}

// ── Admin (role-gated: admin) ─────────────────────────────────────────────────

async fn admin_guard_then<F, Fut>(s: &AppState, headers: &HeaderMap, f: F) -> axum::response::Response
where
    F: FnOnce(crate::guards::VerifyResponse) -> Fut,
    Fut: std::future::Future<Output = axum::response::Response>,
{
    let id = match authority_guard(s, headers, None).await {
        Ok(id) => id,
        Err(e) => return e,
    };
    if let Some(e) = role_guard(&id, bbn_auth::roles::ADMIN) {
        return e;
    }
    f(id).await
}

pub async fn admin_get_settings(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    admin_guard_then(&s, &headers, |id| {
        proxy(&s, Method::GET, format!("{}/admin/settings", s.user_url), auth_hdr(&headers), None, Some(id))
    })
    .await
}
pub async fn admin_put_setting(
    State(s): State<AppState>,
    headers: HeaderMap,
    NamePath(key): NamePath,
    body: Bytes,
) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    admin_guard_then(&s, &headers, |id| {
        proxy(
            &s,
            Method::PUT,
            format!("{}/admin/settings/{}", s.user_url, key),
            auth_hdr(&headers),
            Some(body),
            Some(id),
        )
    })
    .await
}
pub async fn admin_users(State(s): State<AppState>, headers: HeaderMap, RawQuery(q): RawQuery) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    let qs = q.unwrap_or_default();
    admin_guard_then(&s, &headers, |id| {
        proxy(&s, Method::GET, format!("{}/admin/users?{}", s.user_url, qs), auth_hdr(&headers), None, Some(id))
    })
    .await
}
pub async fn admin_get_config(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    admin_guard_then(&s, &headers, |id| {
        proxy(&s, Method::GET, format!("{}/admin/config", s.user_url), auth_hdr(&headers), None, Some(id))
    })
    .await
}
pub async fn admin_loc_config(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    admin_guard_then(&s, &headers, |id| {
        proxy(&s, Method::GET, format!("{}/admin/config", s.loc_url), auth_hdr(&headers), None, Some(id))
    })
    .await
}
pub async fn admin_patch_user(
    State(s): State<AppState>,
    headers: HeaderMap,
    OidPath(uid): OidPath,
    body: Bytes,
) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    admin_guard_then(&s, &headers, |id| {
        proxy(
            &s,
            Method::PATCH,
            format!("{}/admin/users/{}", s.user_url, uid),
            auth_hdr(&headers),
            Some(body),
            Some(id),
        )
    })
    .await
}
pub async fn admin_patch_tier(
    State(s): State<AppState>,
    headers: HeaderMap,
    OidPath(uid): OidPath,
    body: Bytes,
) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    admin_guard_then(&s, &headers, |id| {
        proxy(
            &s,
            Method::PATCH,
            format!("{}/admin/users/{}/tier", s.user_url, uid),
            auth_hdr(&headers),
            Some(body),
            Some(id),
        )
    })
    .await
}
pub async fn admin_patch_role(
    State(s): State<AppState>,
    headers: HeaderMap,
    OidPath(uid): OidPath,
    body: Bytes,
) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    admin_guard_then(&s, &headers, |id| {
        proxy(
            &s,
            Method::PATCH,
            format!("{}/admin/users/{}/role", s.user_url, uid),
            auth_hdr(&headers),
            Some(body),
            Some(id),
        )
    })
    .await
}
pub async fn admin_patch_api_access(
    State(s): State<AppState>,
    headers: HeaderMap,
    OidPath(uid): OidPath,
    body: Bytes,
) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    admin_guard_then(&s, &headers, |id| {
        proxy(
            &s,
            Method::PATCH,
            format!("{}/admin/users/{}/api-access", s.user_url, uid),
            auth_hdr(&headers),
            Some(body),
            Some(id),
        )
    })
    .await
}
pub async fn admin_patch_venue_manager(
    State(s): State<AppState>,
    headers: HeaderMap,
    OidPath(uid): OidPath,
    body: Bytes,
) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    admin_guard_then(&s, &headers, |id| {
        proxy(
            &s,
            Method::PATCH,
            format!("{}/admin/venues/{}/manager", s.user_url, uid),
            auth_hdr(&headers),
            Some(body),
            Some(id),
        )
    })
    .await
}
pub async fn admin_tiers_list(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    admin_guard_then(&s, &headers, |id| {
        proxy(&s, Method::GET, format!("{}/admin/tiers", s.authority_url), auth_hdr(&headers), None, Some(id))
    })
    .await
}
pub async fn admin_tiers_post(State(s): State<AppState>, headers: HeaderMap, body: Bytes) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    admin_guard_then(&s, &headers, |id| {
        proxy(&s, Method::POST, format!("{}/admin/tiers", s.authority_url), auth_hdr(&headers), Some(body), Some(id))
    })
    .await
}
pub async fn admin_tiers_put(
    State(s): State<AppState>,
    headers: HeaderMap,
    NamePath(name): NamePath,
    body: Bytes,
) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    admin_guard_then(&s, &headers, |id| {
        proxy(
            &s,
            Method::PUT,
            format!("{}/admin/tiers/{}", s.authority_url, name),
            auth_hdr(&headers),
            Some(body),
            Some(id),
        )
    })
    .await
}
pub async fn admin_tiers_delete(
    State(s): State<AppState>,
    headers: HeaderMap,
    NamePath(name): NamePath,
) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    admin_guard_then(&s, &headers, |id| {
        proxy(
            &s,
            Method::DELETE,
            format!("{}/admin/tiers/{}", s.authority_url, name),
            auth_hdr(&headers),
            None,
            Some(id),
        )
    })
    .await
}
pub async fn admin_features_list(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    admin_guard_then(&s, &headers, |id| {
        proxy(&s, Method::GET, format!("{}/admin/features", s.authority_url), auth_hdr(&headers), None, Some(id))
    })
    .await
}
pub async fn admin_features_post(State(s): State<AppState>, headers: HeaderMap, body: Bytes) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    admin_guard_then(&s, &headers, |id| {
        proxy(&s, Method::POST, format!("{}/admin/features", s.authority_url), auth_hdr(&headers), Some(body), Some(id))
    })
    .await
}
pub async fn admin_features_put(
    State(s): State<AppState>,
    headers: HeaderMap,
    NamePath(name): NamePath,
    body: Bytes,
) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    admin_guard_then(&s, &headers, |id| {
        proxy(
            &s,
            Method::PUT,
            format!("{}/admin/features/{}", s.authority_url, name),
            auth_hdr(&headers),
            Some(body),
            Some(id),
        )
    })
    .await
}
pub async fn admin_features_delete(
    State(s): State<AppState>,
    headers: HeaderMap,
    NamePath(name): NamePath,
) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    admin_guard_then(&s, &headers, |id| {
        proxy(
            &s,
            Method::DELETE,
            format!("{}/admin/features/{}", s.authority_url, name),
            auth_hdr(&headers),
            None,
            Some(id),
        )
    })
    .await
}

// ── Manager (role-gated: venue_manager) ───────────────────────────────────────

async fn manager_guard_then<F, Fut>(s: &AppState, headers: &HeaderMap, f: F) -> axum::response::Response
where
    F: FnOnce(crate::guards::VerifyResponse) -> Fut,
    Fut: std::future::Future<Output = axum::response::Response>,
{
    let id = match authority_guard(s, headers, None).await {
        Ok(id) => id,
        Err(e) => return e,
    };
    if let Some(e) = role_guard(&id, bbn_auth::roles::VENUE_MANAGER) {
        return e;
    }
    f(id).await
}

pub async fn manager_venues_list(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    manager_guard_then(&s, &headers, |id| {
        proxy(&s, Method::GET, format!("{}/manager/venues", s.user_url), auth_hdr(&headers), None, Some(id))
    })
    .await
}
pub async fn manager_venues_post(State(s): State<AppState>, headers: HeaderMap, body: Bytes) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    manager_guard_then(&s, &headers, |id| {
        proxy(&s, Method::POST, format!("{}/manager/venues", s.user_url), auth_hdr(&headers), Some(body), Some(id))
    })
    .await
}
pub async fn manager_venue_put(
    State(s): State<AppState>,
    headers: HeaderMap,
    OidPath(uid): OidPath,
    body: Bytes,
) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    manager_guard_then(&s, &headers, |id| {
        proxy(
            &s,
            Method::PUT,
            format!("{}/manager/venues/{}", s.user_url, uid),
            auth_hdr(&headers),
            Some(body),
            Some(id),
        )
    })
    .await
}
pub async fn manager_venue_delete(
    State(s): State<AppState>,
    headers: HeaderMap,
    OidPath(uid): OidPath,
) -> impl IntoResponse {
    if let Err(wait) = check_lim(&s.lim_api, real_ip(&headers)).await {
        return rate_limited(wait);
    }
    manager_guard_then(&s, &headers, |id| {
        proxy(&s, Method::DELETE, format!("{}/manager/venues/{}", s.user_url, uid), auth_hdr(&headers), None, Some(id))
    })
    .await
}
