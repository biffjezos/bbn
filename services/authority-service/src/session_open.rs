// ── Opening a session under the limit ─────────────────────────────────────────
//
// Every place that issues a registered account's session token (registration, login) goes through `open`: it claims a
// slot (bbn_auth::slots_open::acquire, the limit per role and channel is `roles::max_sessions`), signs the token with
// the id the slot was claimed for, and extends the slot to the token's expiry. A store error at any step refuses the
// login; a signing failure gives the slot back.

use axum::{
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use bbn_auth::{
    UserTokenParams,
    roles::Channel,
    session_slots::SessionSlots,
    slots_open::{self, MongoStore, Refused, Request},
    slots_plan::GrantMoment,
};
use serde_json::json;

use crate::AppState;

pub const SESSION_LIMIT: &str = "SESSION_LIMIT";
pub const SESSION_STORE: &str = "SESSION_STORE";
pub const SESSION_BUSY: &str = "SESSION_BUSY";

pub struct Who<'a> {
    pub account: &'a str,
    pub role: &'a str,
    pub tier: &'a str,
    pub tv: u32,
    pub account_type: &'a str,
    pub channel: Channel,
    /// The moment the account's API grant was made (whole seconds); only read for the api channel.
    pub grant_secs: Option<u64>,
    /// The person asked to end this channel's old sessions (read after the password proof).
    pub end_old: bool,
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The refusal for a session that could not be opened. No word about the other sessions (which, where, when).
pub fn refusal(why: &Refused) -> Response {
    let (status, error, code) = match why {
        Refused::Limit => {
            (StatusCode::FORBIDDEN, "This account has reached its limit of open sessions.", SESSION_LIMIT)
        }
        Refused::Store => (StatusCode::SERVICE_UNAVAILABLE, "Please try again.", SESSION_STORE),
        Refused::Busy => (StatusCode::SERVICE_UNAVAILABLE, "Please try again.", SESSION_BUSY),
    };
    (status, Json(json!({ "error": error, "code": code }))).into_response()
}

fn internal() -> Response {
    (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response()
}

/// Claim a slot, sign the token for it, extend the slot. `Ok` is the signed token; `Err` is the answer to send.
pub async fn open(state: &AppState, w: &Who<'_>) -> Result<String, Response> {
    let Ok(jti) = bbn_auth::new_jti() else { return Err(internal()) };
    let slots = SessionSlots::new(state.db.clone());
    let now = now_secs();
    let grant = match w.channel {
        Channel::Web => GrantMoment::NotApplicable,
        Channel::Api => w.grant_secs.map_or(GrantMoment::Missing, GrantMoment::At),
    };
    let store = MongoStore { slots: &slots, states: state.auth.sessions() };
    let req = Request {
        account: w.account,
        role: w.role,
        ch: w.channel,
        tv: w.tv,
        jti: &jti,
        iat: now,
        now,
        end_old: w.end_old,
        grant,
    };
    if let Err(why) = slots_open::acquire(&store, &req).await {
        // Counts only: no account, no token id.
        eprintln!("[authority/session] not opened: {why:?}");
        return Err(refusal(&why));
    }
    let release = || async {
        if let Err(e) = slots.release(&jti).await {
            eprintln!("[authority/session] release: {e}");
        }
    };
    let token = match state.auth.issue_user_token(UserTokenParams {
        sub: w.account,
        role: w.role,
        tier: w.tier,
        tv: w.tv,
        account_type: w.account_type,
        channel: w.channel,
        jti: &jti,
        ttl_secs: crate::session_open::ttl_for(state, w.channel),
    }) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("[authority/session] jwt: {e}");
            release().await;
            return Err(internal());
        }
    };
    let Ok(claims) = state.auth.decode_user_token(&token) else {
        release().await;
        return Err(internal());
    };
    if let Err(e) = slots.extend(&jti, claims.exp).await {
        eprintln!("[authority/session] extend: {e}");
        release().await;
        return Err(refusal(&Refused::Store));
    }
    Ok(token)
}

/// The token lifetime for a channel: the website's setting, or the script setting (`jwt_api_ttl_secs`). Login,
/// registration and reauth all ask here, with the channel the session was decided to have.
pub fn ttl_for(state: &AppState, channel: Channel) -> u64 {
    match channel {
        Channel::Web => *state.user_jwt_ttl_secs.read().unwrap(),
        Channel::Api => *state.api_jwt_ttl_secs.read().unwrap(),
    }
}
