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

use crate::AppState;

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

/// May a request that carries its token as an `Authorization` header (the way a script does) go on? Only with a token
/// of the `api` channel (bbn_auth::roles); the website itself never sends that header, it uses the HttpOnly cookie.
pub fn bearer_allowed(channel: bbn_auth::roles::Channel) -> bool {
    bbn_auth::roles::bearer_channel_ok(channel)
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
        Json(json!({ "error": "API access with a token needs an account with API access.", "code": "API_ACCESS_REQUIRED" })),
    )
        .into_response()
}

/// A script (bearer) request for the admin API, or for a path that cannot be judged by its text.
pub fn admin_web_only() -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(json!({ "error": "The admin API can only be used on the admin pages.", "code": "ADMIN_WEB_ONLY" })),
    )
        .into_response()
}

pub fn set_cookie_value(token: &str) -> String {
    format!("{COOKIE_NAME}={token}; HttpOnly; Secure; SameSite=Strict; Path=/")
}

pub fn clear_cookie_value() -> String {
    format!("{COOKIE_NAME}=; Max-Age=0; HttpOnly; Secure; SameSite=Strict; Path=/")
}

/// What to do with a token the authority just issued: for a WEBSITE-channel token the cookie value and the body with
/// the token removed (the page never holds it); for an API-channel token no cookie and the body unchanged (the script
/// keeps the token itself, it never rides a cookie).
pub struct Issued {
    /// The token to put in the HttpOnly cookie: `Some` only for the website channel.
    pub cookie: Option<String>,
    pub body: Vec<u8>,
}

/// The body the caller gets after login/register/guest. `None` when the answer is not a JSON object with a string
/// `token` that verifies (nothing is handed out then).
pub fn strip_token(body: &[u8], state: &AppState) -> Option<Issued> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let token = v.as_object()?.get("token")?.as_str()?.to_owned();
    let claims = state.decoder.decode(&token).ok()?;
    shape_issued(v, &token, &claims.sub, claims.channel)
}

/// The pure part of [`strip_token`]: website channel = cookie and no token in the body; api channel = no cookie and
/// the token stays in the body.
pub fn shape_issued(mut v: Value, token: &str, sub: &str, channel: bbn_auth::roles::Channel) -> Option<Issued> {
    let obj = v.as_object_mut()?;
    obj.insert("userId".into(), json!(sub));
    let cookie = if bbn_auth::roles::cookie_channel_ok(channel) {
        obj.remove("token");
        Some(token.to_owned())
    } else {
        None
    };
    Some(Issued { cookie, body: serde_json::to_vec(&v).ok()? })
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
    let (token, c) = match crate::guards::cookie_token(&headers, &state.decoder) {
        crate::guards::CookieToken::Absent => return unauthenticated(false),
        crate::guards::CookieToken::Web(token, c) => (token, c),
        crate::guards::CookieToken::Unverified(_) | crate::guards::CookieToken::WrongChannel => {
            return unauthenticated(true);
        }
    };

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
    // Only a website-channel cookie is revoked here; a script's token has no business in a cookie (it logs out with
    // its bearer, see proxy::logout).
    if let crate::guards::CookieToken::Web(token, _) | crate::guards::CookieToken::Unverified(token) =
        crate::guards::cookie_token(&headers, &state.decoder)
    {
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
    fn a_bearer_token_is_for_the_api_channel_only() {
        assert!(bearer_allowed(bbn_auth::roles::Channel::Api));
        assert!(!bearer_allowed(bbn_auth::roles::Channel::Web));
    }

    #[test]
    fn a_website_token_goes_to_the_cookie_only_and_a_script_token_to_the_body_only() {
        let answer = || json!({ "token": "T", "nickname": "n" });
        let web = shape_issued(answer(), "T", "u1", bbn_auth::roles::Channel::Web).unwrap();
        assert_eq!(web.cookie.as_deref(), Some("T"));
        let body: Value = serde_json::from_slice(&web.body).unwrap();
        assert!(body.get("token").is_none(), "the page never holds a website token");
        assert_eq!(body["userId"], "u1");
        let api = shape_issued(answer(), "T", "u1", bbn_auth::roles::Channel::Api).unwrap();
        assert!(api.cookie.is_none(), "a script token never becomes a cookie");
        let body: Value = serde_json::from_slice(&api.body).unwrap();
        assert_eq!(body["token"], "T");
    }

    /// The website's cookie is read in ONE place (`guards::cookie_token`), which refuses a token of the api channel,
    /// so no route can take a script's token from a cookie. Every other server source file must not read it.
    #[test]
    fn the_cookie_is_read_in_one_place_only() {
        let files = [
            ("main.rs", include_str!("main.rs")),
            ("proxy.rs", include_str!("proxy.rs")),
            ("session.rs", include_str!("session.rs")),
        ];
        for (name, src) in files {
            let prod = &src[..src.find("#[cfg(test)]").unwrap_or(src.len())];
            assert!(!prod.contains(&["extract_", "cookie("].concat()), "{name} reads the cookie itself");
        }
        let guards = include_str!("guards.rs");
        let prod = &guards[..guards.find("#[cfg(test)]").unwrap_or(guards.len())];
        assert_eq!(prod.matches(&["extract_", "cookie("].concat()).count(), 2, "the definition and the one use");
        assert!(prod.contains(&["cookie_channel_", "ok(c.channel)"].concat()));
    }
    /// The login page can end the account's other sessions, but only on a deliberate tick: the box starts hidden and
    /// unticked, it appears only after the server's SESSION_LIMIT answer, it is read only while visible, one tick is one
    /// use, and the request carries a real `true` or nothing.
    #[test]
    fn the_login_page_ends_old_sessions_only_on_a_deliberate_tick() {
        let squash = |t: &str| t.split_whitespace().collect::<String>();
        let page = squash(include_str!("../../../ui/scripts/boomboom.js"));
        let api = squash(include_str!("../../../ui/scripts/lib/api.js"));
        let html = squash(include_str!("../templates/partials/modal-login.html"));
        let piece = |a: &str, b: &str| squash(&[a, b].concat());
        assert!(html.contains(&piece("class=\"form-checkmb-3d-none\"", "id=\"loginEndOldRow\"")), "hidden at first");
        assert!(
            html.contains(&piece("id=\"loginEndOld\"", "/>")) && !html.contains("id=\"loginEndOld\"checked"),
            "unticked"
        );
        assert!(
            page.contains(&piece(
                "constendOldSessions=!endOldRow.classList.contains('d-none')&&",
                "endOldBox.checked;"
            ))
        );
        assert!(
            page.contains(&piece("atLimit=err.data?.code===", "'SESSION_LIMIT'")),
            "shown only for the limit answer"
        );
        assert!(page.contains(&piece("endOldBox.checked=", "false;")), "one tick is one use");
        assert!(page.contains(&piece("endOldRow.classList.toggle('d-none',", "!atLimit)")));
        assert!(api.contains(&piece("endOldSessions===true?{endOldSessions:", "true}:{}")), "a real true or nothing");
    }
}
