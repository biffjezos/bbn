// ============================================================
// bOOmbOOm.NOW! — server route guards
//
// Reads the `bbn_tok` cookie, validates the token (bbn-auth's verifier), and
// returns an AuthContext for template injection.
//
// Guard functions return Err(redirect) on auth failure so
// page handlers can early-return without boilerplate.
// ============================================================

use axum::{
    http::HeaderMap,
    response::{IntoResponse, Redirect, Response},
};
use bbn_auth::{TokenDecoder, UserClaims};

// ── Template-facing auth context ──────────────────────────────

/// Auth fields injected into every Tera template context.
/// Use `AuthContext::guest()` for unauthenticated / public pages.
/// `raw_token` carries the original JWT string so handlers can forward it
/// as `Authorization: Bearer <token>` to the gateway for SSR data fetches.
#[derive(Debug)]
pub struct AuthContext {
    pub is_logged_in: bool,
    pub nickname: Option<String>,
    pub tier: Option<String>,
    pub role: Option<String>,
    pub sex: Option<String>,
    pub raw_token: Option<String>,
}

impl AuthContext {
    pub fn guest() -> Self {
        Self { is_logged_in: false, nickname: None, tier: None, role: None, sex: None, raw_token: None }
    }
}

// ── Cookie helpers ────────────────────────────────────────────

/// Extract the value of a named cookie from the `Cookie` request header.
pub fn extract_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    let raw = headers.get("cookie")?.to_str().ok()?;
    raw.split(';').find_map(|part| {
        let part = part.trim();
        let (k, v) = part.split_once('=')?;
        if k.trim() == name { Some(v.trim().to_owned()) } else { None }
    })
}

/// What the website's cookie holds. The ONE place in this server that reads the cookie (a test pins it): a token of
/// the `api` channel is never accepted from a cookie, whatever else it is.
#[derive(Debug)]
pub enum CookieToken {
    /// No cookie (or not ours).
    Absent,
    /// A valid website-channel token.
    Web(String, UserClaims),
    /// A token that does not verify (signature, expiry): passed on so the gateway refuses it in its own words.
    Unverified(String),
    /// A valid token of another channel (a script's token placed in the cookie by hand): refused.
    WrongChannel,
}

/// Read the session cookie and decide what it is (verified with the one shared verifier from `bbn-auth`: no
/// token-decoding code of its own lives here).
pub fn cookie_token(headers: &HeaderMap, decoder: &TokenDecoder) -> CookieToken {
    let Some(token) = extract_cookie(headers, crate::session::COOKIE_NAME) else { return CookieToken::Absent };
    match decoder.decode(&token) {
        Ok(c) if bbn_auth::roles::cookie_channel_ok(c.channel) => CookieToken::Web(token, c),
        Ok(_) => CookieToken::WrongChannel,
        Err(_) => CookieToken::Unverified(token),
    }
}

/// Decode and validate the `bbn_tok` cookie token for the page guards: `Some((raw_token, claims))` only for a valid
/// website-channel token.
fn decode_bbn_tok(headers: &HeaderMap, decoder: &TokenDecoder) -> Option<(String, UserClaims)> {
    match cookie_token(headers, decoder) {
        CookieToken::Web(token, claims) => Some((token, claims)),
        _ => None,
    }
}

// ── Public API ────────────────────────────────────────────────

/// Read the bbn_tok cookie and return an AuthContext.
/// Always succeeds — falls back to `AuthContext::guest()` if the cookie is
/// absent, invalid, or expired.
pub fn check_auth(headers: &HeaderMap, decoder: &TokenDecoder) -> AuthContext {
    match decode_bbn_tok(headers, decoder) {
        Some((token, c)) => AuthContext {
            is_logged_in: true,
            // Tokens carry no personal data; the page fills the nickname in the browser.
            nickname: None,
            tier: c.tier,
            role: Some(c.role),
            sex: None,
            raw_token: Some(token),
        },
        None => AuthContext::guest(),
    }
}

/// Guard: require a valid JWT with role in [user, admin, venue_manager].
/// Returns `Err(302 → /)` if the cookie is missing, expired, or role is wrong.
#[expect(clippy::result_large_err, reason = "the refusal is the ready HTTP response")]
pub fn require_user(headers: &HeaderMap, decoder: &TokenDecoder) -> Result<AuthContext, Response> {
    let ctx = check_auth(headers, decoder);
    if ctx.is_logged_in && ctx.role.as_deref().is_some_and(bbn_auth::roles::is_registered) {
        Ok(ctx)
    } else {
        Err(Redirect::to("/").into_response())
    }
}

/// Guard: require a valid JWT with role == admin.
/// Returns `Err(302 → /)` otherwise.
#[expect(clippy::result_large_err, reason = "the refusal is the ready HTTP response")]
pub fn require_admin(headers: &HeaderMap, decoder: &TokenDecoder) -> Result<AuthContext, Response> {
    let ctx = check_auth(headers, decoder);
    if ctx.is_logged_in && ctx.role.as_deref().is_some_and(bbn_auth::roles::is_admin) {
        Ok(ctx)
    } else {
        Err(Redirect::to("/").into_response())
    }
}
