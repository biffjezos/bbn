// ============================================================
// server — the session cookie
//
// The login token never reaches JavaScript: the browser keeps it only in the HttpOnly cookie `bbn_tok`, set here
// from the answers of the authority (guest, register finish, login finish) and removed from the JSON the browser
// gets. Calls to /api/* carry the cookie; the proxy turns it into `Authorization: Bearer` for the gateway.
//
// Cross-site request forgery is refused three ways: the cookie is SameSite=Strict, every request that changes
// something must carry the header `X-Requested-With: bbn` (a cross-site page cannot add it without a CORS
// preflight, which this server never allows), and `Origin` / `Sec-Fetch-Site`, when the browser sends them, must
// say same-origin.
// ============================================================

use axum::{
    Json,
    extract::State,
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use std::sync::Arc;

use crate::{AppState, guards::extract_cookie};

pub const COOKIE_NAME: &str = "bbn_tok";
/// Required value of the `X-Requested-With` header on every request that is not GET/HEAD/OPTIONS.
pub const CSRF_HEADER_VALUE: &str = "bbn";

/// The authority answers whose `token` moves into the cookie.
pub fn is_token_issuing_path(path: &str) -> bool {
    matches!(
        path,
        "/api/auth/guest" | "/api/auth/register/finish" | "/api/auth/login/finish" | "/api/auth/reauth/finish"
    )
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

/// Host part of an `Origin` value (`https://boom.up.railway.app` -> `boom.up.railway.app`), `None` for `null`/garbage.
fn origin_authority(origin: &str) -> Option<&str> {
    let rest = origin.strip_prefix("https://").or_else(|| origin.strip_prefix("http://"))?;
    let authority = rest.split('/').next()?;
    (!authority.is_empty()).then_some(authority)
}

/// `true` when a request may go on. Safe methods always pass (they change nothing and carry no body).
pub fn csrf_ok(method: &Method, headers: &HeaderMap) -> bool {
    if matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
        return true;
    }
    if header_str(headers, "x-requested-with") != Some(CSRF_HEADER_VALUE) {
        return false;
    }
    if let Some(site) = header_str(headers, "sec-fetch-site") {
        if !matches!(site, "same-origin" | "none") {
            return false;
        }
    }
    origin_matches_host(headers)
}

/// `Origin`, when present, names this server's own host. No `Origin` header (some same-origin requests) passes:
/// the custom header and SameSite already apply.
pub fn origin_matches_host(headers: &HeaderMap) -> bool {
    match header_str(headers, "origin") {
        None => true,
        Some(origin) => match origin_authority(origin) {
            // Behind a proxy the public name may arrive as X-Forwarded-Host.
            Some(o) => ["host", "x-forwarded-host"]
                .iter()
                .any(|n| header_str(headers, n).is_some_and(|h| o.eq_ignore_ascii_case(h))),
            None => false,
        },
    }
}

/// May a request that carries its token as an `Authorization` header (the way a script does) go on? Only for the
/// api-user role (bbn_auth::roles); the website itself never sends that header, it uses the HttpOnly cookie.
pub fn bearer_allowed(role: &str) -> bool {
    bbn_auth::roles::may_use_script_api(role)
}

/// Does the request look like it comes from this website's own pages? Browsers set these headers themselves and a
/// page cannot change them; a script can send anything, so this keeps out casual use, not a determined imitator.
/// `Sec-Fetch-Site` decides when the browser sends it (only `same-origin` counts), else `Origin`, else `Referer`.
pub fn from_website(headers: &HeaderMap) -> bool {
    if let Some(site) = header_str(headers, "sec-fetch-site") {
        return site == "same-origin";
    }
    let host_matches = |authority: &str| {
        ["host", "x-forwarded-host"]
            .iter()
            .any(|n| header_str(headers, n).is_some_and(|h| authority.eq_ignore_ascii_case(h)))
    };
    if let Some(origin) = header_str(headers, "origin") {
        return origin_authority(origin).is_some_and(host_matches);
    }
    header_str(headers, "referer").and_then(origin_authority).is_some_and(host_matches)
}

/// WebSocket handshakes: browsers always send `Origin`, and it must be this site.
pub fn websocket_from_website(headers: &HeaderMap) -> bool {
    header_str(headers, "origin").is_some() && origin_matches_host(headers)
}

pub fn website_only() -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(json!({ "error": "This API can only be used through the website.", "code": "WEBSITE_ONLY" })),
    )
        .into_response()
}

pub fn api_access_required() -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(json!({ "error": "API access with a token needs an API-user account.", "code": "API_ACCESS_REQUIRED" })),
    )
        .into_response()
}

pub fn set_cookie_value(token: &str) -> String {
    format!("{COOKIE_NAME}={token}; HttpOnly; Secure; SameSite=Strict; Path=/")
}

pub fn clear_cookie_value() -> String {
    format!("{COOKIE_NAME}=; Max-Age=0; HttpOnly; Secure; SameSite=Strict; Path=/")
}

/// The body the browser gets after login/register/guest: the token removed, the user id added. `None` when the
/// answer is not a JSON object with a string `token`.
pub fn strip_token(body: &[u8], state: &AppState) -> Option<(String, Vec<u8>)> {
    let mut v: Value = serde_json::from_slice(body).ok()?;
    let obj = v.as_object_mut()?;
    let token = obj.get("token")?.as_str()?.to_owned();
    let claims = state.decoder.decode(&token);
    if let Ok(c) = &claims {
        obj.insert("userId".into(), json!(c.sub));
    }
    // An api-user is a script account and asks for its token: it stays in the answer (besides the cookie). The
    // website's accounts get theirs only as the HttpOnly cookie.
    if !claims.as_ref().is_ok_and(|c| bearer_allowed(&c.role)) {
        obj.remove("token");
    }
    Some((token, serde_json::to_vec(&v).ok()?))
}

fn with_cookie(mut r: Response, cookie: &str) -> Response {
    if let Ok(v) = HeaderValue::from_str(cookie) {
        r.headers_mut().append(header::SET_COOKIE, v);
    }
    r
}

fn no_store(mut r: Response) -> Response {
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

/// `GET /api/session`: the non-secret claims of the cookie's token, for the page. The token is checked here (signature,
/// expiry) and then by the authority through the gateway (account version, revocation): a token that was signed
/// out, revoked or whose account is gone reads as "not authenticated" and its cookie is removed. If the gateway cannot
/// answer, the locally checked claims are returned (they only steer the UI: every data call is verified again).
pub async fn session(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if !from_website(&headers) {
        return website_only();
    }
    let unauthenticated = |clear: bool| {
        let r = no_store(Json(json!({ "authenticated": false })).into_response());
        if clear { with_cookie(r, &clear_cookie_value()) } else { r }
    };
    let Some(token) = extract_cookie(&headers, COOKIE_NAME) else { return unauthenticated(false) };
    let Ok(c) = state.decoder.decode(&token) else { return unauthenticated(true) };

    let verified = state
        .http_client
        .get(format!("{}/api/auth/session", state.gateway_url))
        .bearer_auth(&token)
        .timeout(std::time::Duration::from_secs(3))
        .send()
        .await;
    match verified {
        Ok(r) if r.status() == StatusCode::UNAUTHORIZED => return unauthenticated(true),
        Ok(r) if r.status().is_success() => {}
        Ok(r) => tracing::warn!("session: the gateway could not verify the token ({})", r.status()),
        Err(e) => tracing::warn!("session: the gateway could not verify the token ({e})"),
    }
    no_store(
        Json(json!({
            "authenticated": true,
            "userId": c.sub,
            "role": c.role,
            "tier": c.tier,
            "accountType": c.account_type,
            // What the role means is decided here (bbn_auth::roles), so the page never lists role names itself.
            "registered": bbn_auth::roles::is_registered(&c.role),
            "admin": bbn_auth::roles::is_admin(&c.role),
            "venueManager": bbn_auth::roles::is_venue_manager(&c.role),
        }))
        .into_response(),
    )
}

/// `POST /api/auth/logout`: the token is revoked at the authority (through the gateway) and the cookie removed.
/// JavaScript cannot remove an HttpOnly cookie, so the server does. If the revocation call fails the cookie is
/// removed anyway (the user's intent) and the failure is logged: the token then lives until it expires.
pub async fn logout(State(state): State<Arc<AppState>>, method: Method, headers: HeaderMap) -> Response {
    if !from_website(&headers) {
        return website_only();
    }
    if !csrf_ok(&method, &headers) {
        return forbidden();
    }
    if let Some(token) = extract_cookie(&headers, COOKIE_NAME) {
        let sent = state
            .http_client
            .post(format!("{}/api/auth/logout", state.gateway_url))
            .bearer_auth(&token)
            .timeout(std::time::Duration::from_secs(3))
            .send()
            .await;
        match sent {
            Ok(r) if r.status().is_success() => {}
            Ok(r) => tracing::warn!("logout: the token could not be revoked ({})", r.status()),
            Err(e) => tracing::warn!("logout: the token could not be revoked ({e})"),
        }
    }
    with_cookie(no_store((StatusCode::OK, Json(json!({ "ok": true }))).into_response()), &clear_cookie_value())
}

pub fn forbidden() -> Response {
    (StatusCode::FORBIDDEN, Json(json!({ "error": "Forbidden.", "code": "CSRF" }))).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut m = HeaderMap::new();
        for (k, v) in pairs {
            m.insert(axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(), HeaderValue::from_str(v).unwrap());
        }
        m
    }

    #[test]
    fn safe_methods_need_nothing() {
        assert!(csrf_ok(&Method::GET, &h(&[])));
        assert!(csrf_ok(&Method::HEAD, &h(&[])));
    }

    #[test]
    fn a_change_needs_the_custom_header() {
        assert!(!csrf_ok(&Method::POST, &h(&[("host", "a.example")])));
        assert!(!csrf_ok(&Method::POST, &h(&[("x-requested-with", "XMLHttpRequest")])));
        assert!(csrf_ok(&Method::POST, &h(&[("x-requested-with", "bbn")])));
        assert!(csrf_ok(&Method::DELETE, &h(&[("x-requested-with", "bbn")])));
    }

    #[test]
    fn a_foreign_origin_or_site_is_refused_even_with_the_header() {
        let base = [("x-requested-with", "bbn"), ("host", "boom.example")];
        let with = |extra: (&str, &str)| h(&[base[0], base[1], extra]);
        assert!(csrf_ok(&Method::POST, &with(("origin", "https://boom.example"))));
        assert!(!csrf_ok(&Method::POST, &with(("origin", "https://evil.example"))));
        assert!(!csrf_ok(&Method::POST, &with(("origin", "null"))));
        assert!(!csrf_ok(&Method::POST, &with(("origin", "https://boom.example.evil.example"))));
        assert!(csrf_ok(&Method::POST, &with(("sec-fetch-site", "same-origin"))));
        assert!(!csrf_ok(&Method::POST, &with(("sec-fetch-site", "cross-site"))));
        assert!(!csrf_ok(&Method::POST, &with(("sec-fetch-site", "same-site"))));
    }

    #[test]
    fn the_cookie_is_httponly_secure_and_strict() {
        let c = set_cookie_value("abc");
        for needle in ["bbn_tok=abc", "HttpOnly", "Secure", "SameSite=Strict", "Path=/"] {
            assert!(c.contains(needle), "{c}");
        }
        assert!(clear_cookie_value().contains("Max-Age=0") && clear_cookie_value().contains("HttpOnly"));
    }

    #[test]
    fn only_the_three_issuing_paths_move_a_token() {
        assert!(is_token_issuing_path("/api/auth/login/finish"));
        assert!(is_token_issuing_path("/api/auth/guest"));
        assert!(!is_token_issuing_path("/api/auth/login/start"));
        assert!(!is_token_issuing_path("/api/users/me"));
    }

    #[test]
    fn only_the_websites_own_pages_count_as_the_website() {
        let host = ("host", "boom.example");
        let w = |extra: &[(&str, &str)]| from_website(&h(&[&[host][..], extra].concat()));
        assert!(w(&[("sec-fetch-site", "same-origin")]));
        assert!(
            !w(&[("sec-fetch-site", "cross-site")])
                && !w(&[("sec-fetch-site", "same-site")])
                && !w(&[("sec-fetch-site", "none")])
        );
        // a browser that sends Sec-Fetch-Site is judged by it alone, whatever else is claimed
        assert!(!w(&[("sec-fetch-site", "cross-site"), ("origin", "https://boom.example")]));
        // without it: Origin, then Referer
        assert!(
            w(&[("origin", "https://boom.example")])
                && !w(&[("origin", "https://evil.example")])
                && !w(&[("origin", "null")])
        );
        assert!(
            w(&[("referer", "https://boom.example/profile/")])
                && !w(&[("referer", "https://evil.example/boom.example")])
        );
        // curl: nothing at all
        assert!(!w(&[]));
    }

    #[test]
    fn websocket_handshakes_need_an_origin_that_is_this_site() {
        let host = ("host", "boom.example");
        assert!(websocket_from_website(&h(&[host, ("origin", "https://boom.example")])));
        assert!(!websocket_from_website(&h(&[host])));
        assert!(!websocket_from_website(&h(&[host, ("origin", "https://evil.example")])));
    }

    #[test]
    fn a_bearer_token_is_for_api_users_only() {
        assert!(bearer_allowed("api-user"));
        for r in ["user", "admin", "venue_manager", "guest", "API-USER", "api_user", ""] {
            assert!(!bearer_allowed(r), "{r:?}");
        }
    }
}
