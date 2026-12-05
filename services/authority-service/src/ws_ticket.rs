// ── WebSocket tickets for script (api) sessions ───────────────────────────────
//
// `POST /authority/ws-ticket`         { token }   -> { ticket, expiresIn }   (gateway only)
// `POST /authority/ws-ticket/redeem`  { ticket }  -> { token }               (gateway only)
//
// A script that holds a bearer token asks for a ticket, opens the socket and sends the ticket as the first frame. The
// gateway redeems it here: ONE atomic delete (bbn_auth::ws_ticket), then the SAME session verification every request
// goes through (`verify::check_session`), then a token for that very session (same token id and claims, never longer
// than the session) that only the gateway receives and only the socket task holds. The ticket has no slot of its own:
// the account's one session covers the socket. A website session never gets a ticket.

use axum::{
    Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Json, Response},
    routing::post,
};
use bbn_auth::{
    SecretToken, ServiceToken,
    session_slots::SessionSlots,
    ws_ticket::{self, WsTickets},
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{AppState, verify::check_session};

#[derive(Deserialize)]
pub struct CreateBody {
    pub token: String,
}

#[derive(Deserialize)]
pub struct RedeemBody {
    pub ticket: String,
}

#[derive(Serialize)]
struct RedeemAnswer {
    token: SecretToken,
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn internal() -> Response {
    (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response()
}

/// A ticket that is wrong, expired, already used, or of a session that is gone: one answer for all of them.
fn invalid() -> Response {
    (StatusCode::UNAUTHORIZED, Json(json!({ "error": "Invalid ticket.", "code": "TICKET_INVALID" }))).into_response()
}

pub async fn ws_ticket_create(
    svc: ServiceToken,
    State(state): State<AppState>,
    Json(body): Json<CreateBody>,
) -> Response {
    if let Err(r) = svc.require_caller(&["gateway"]) {
        return r.into_response();
    }
    let Ok(claims) = state.auth.decode_user_token(&body.token) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "Token invalid or expired.", "code": "TOKEN_INVALID" })),
        )
            .into_response();
    };
    if let Err(r) = check_session(&state, &claims).await {
        return r;
    }
    if !ws_ticket::may_have_ticket(claims.channel) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "Only a script session can open a socket with a ticket.", "code": "API_CHANNEL_REQUIRED" })),
        )
            .into_response();
    }
    let tickets = WsTickets::new(state.db.clone());
    let now = now_secs();
    match tickets.live_count(&claims.sub, now).await {
        Ok(n) if n >= ws_ticket::MAX_LIVE_PER_ACCOUNT => {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({ "error": "Too many open tickets. Use one or wait.", "code": "TICKET_LIMIT" })),
            )
                .into_response();
        }
        Ok(_) => {}
        Err(e) => {
            eprintln!("[authority/ws-ticket] count: {e}");
            return internal();
        }
    }
    let ticket = ws_ticket::new_ticket();
    if let Err(e) = tickets.insert(&ticket, &claims, now).await {
        eprintln!("[authority/ws-ticket] insert: {e}");
        return internal();
    }
    Json(json!({ "ticket": ticket, "expiresIn": ws_ticket::TICKET_TTL_SECS })).into_response()
}

pub async fn ws_ticket_redeem(
    svc: ServiceToken,
    State(state): State<AppState>,
    Json(body): Json<RedeemBody>,
) -> Response {
    if let Err(r) = svc.require_caller(&["gateway"]) {
        return r.into_response();
    }
    let now = now_secs();
    let claims = match WsTickets::new(state.db.clone()).redeem(&body.ticket, now).await {
        Ok(Some(c)) => c,
        Ok(None) => return invalid(),
        Err(e) => {
            eprintln!("[authority/ws-ticket] redeem: {e}");
            return internal();
        }
    };
    if !ws_ticket::may_have_ticket(claims.channel) {
        return invalid();
    }
    // The session must still be good, by the one verification every request uses.
    if let Err(r) = check_session(&state, &claims).await {
        return r;
    }
    // ...and must still hold its place; the socket's token never outlives either.
    let Some(jti) = claims.jti.as_deref() else { return invalid() };
    let live_exp = match SessionSlots::new(state.db.clone()).expiry_of(jti, now).await {
        Ok(Some(e)) => e,
        Ok(None) => return invalid(),
        Err(e) => {
            eprintln!("[authority/ws-ticket] slot: {e}");
            return internal();
        }
    };
    let exp = ws_ticket::token_exp(claims.exp, live_exp);
    if exp <= now {
        return invalid();
    }
    match state.auth.issue_ws_session_token(&claims, exp) {
        Ok(token) => Json(RedeemAnswer { token }).into_response(),
        Err(e) => {
            eprintln!("[authority/ws-ticket] sign: {e}");
            internal()
        }
    }
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/authority/ws-ticket", post(ws_ticket_create))
        .route("/authority/ws-ticket/redeem", post(ws_ticket_redeem))
}

#[cfg(test)]
mod tests {
    fn squash(t: &str) -> String {
        t.split_whitespace().collect()
    }
    fn prod(src: &str) -> String {
        squash(src.split("#[cfg(test)]").next().unwrap())
    }

    /// Creating a ticket: the session is verified by the shared function, only a script session gets one, and the
    /// count is checked before anything is stored.
    #[test]
    fn a_ticket_is_made_only_for_a_verified_script_session_and_within_the_cap() {
        let b = prod(include_str!("ws_ticket.rs"));
        let piece = |a: &str, c: &str| squash(&[a, c].concat());
        let start = b.find("pubasyncfnws_ticket_create(").expect("create");
        let end = b.find("pubasyncfnws_ticket_redeem(").expect("redeem");
        let h = &b[start..end];
        let decode = h.find(&piece("decode_user_", "token(")).expect("decode");
        let check = h.find(&piece("check_", "session(&state,&claims)")).expect("shared verification");
        let channel = h.find(&piece("may_have_", "ticket(claims.channel)")).expect("channel rule");
        let cap = h.find(&piece("MAX_LIVE_PER_", "ACCOUNT")).expect("cap");
        let insert = h.find(&piece("tickets.", "insert(")).expect("insert");
        assert!(decode < check && check < channel && channel < cap && cap < insert, "verify, channel, cap, then store");
        assert!(h.contains(&piece("API_CHANNEL_", "REQUIRED")));
    }

    /// Redeeming: the atomic delete comes first, the same verification follows, the slot must still hold, the token's
    /// expiry is the shortest of the three, and nothing but the token goes out.
    #[test]
    fn a_ticket_is_redeemed_once_verified_like_a_request_and_never_outlives_the_session() {
        let b = prod(include_str!("ws_ticket.rs"));
        let piece = |a: &str, c: &str| squash(&[a, c].concat());
        let start = b.find("pubasyncfnws_ticket_redeem(").expect("redeem");
        let h = &b[start..];
        let redeem = h.find(&piece(".", "redeem(&body.ticket,now)")).expect("redeem call");
        let check = h.find(&piece("check_", "session(&state,&claims)")).expect("shared verification");
        let slot = h.find(&piece("expiry_", "of(jti,now)")).expect("the slot is read");
        let exp = h.find(&piece("ws_ticket::token_", "exp(claims.exp,live_exp)")).expect("expiry rule");
        let sign = h.find(&piece("issue_ws_session_", "token(&claims,exp)")).expect("sign with that expiry");
        assert!(redeem < check && check < slot && slot < exp && exp < sign, "delete, verify, slot, expiry, sign");
        assert!(h.contains("Json(RedeemAnswer{token})"), "the answer is the token and nothing else");
        // the ticket text is never logged or answered
        assert!(!b.contains(&piece("eprintln!(\"", "{ticket")), "the ticket is never logged");
        assert!(!h.contains("body.ticket}"), "the ticket is never printed");
    }

    /// The socket token has ONE maker: this file's redeem route calls the signing function, no other file of the
    /// service does (named exception to 'no issuer outside session_open').
    #[test]
    fn the_socket_token_has_exactly_one_caller() {
        let needle = squash(&["issue_ws_session_", "token("].concat());
        for (name, src) in [
            ("auth.rs", include_str!("auth.rs")),
            ("verify.rs", include_str!("verify.rs")),
            ("main.rs", include_str!("main.rs")),
            ("gate.rs", include_str!("gate.rs")),
            ("session_open.rs", include_str!("session_open.rs")),
            ("tiers.rs", include_str!("tiers.rs")),
            ("verification.rs", include_str!("verification.rs")),
        ] {
            assert!(!prod(src).contains(&needle), "{name} makes a socket token");
        }
        assert_eq!(prod(include_str!("ws_ticket.rs")).matches(&needle).count(), 1);
    }
}
