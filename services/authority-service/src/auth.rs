// ── Authentication handlers ───────────────────────────────────────────────────
//
// The OPAQUE protocol itself (messages, one-time login state, identifier derivation) is the
// `hmmly-auth` library, reached only through `bbn_auth::BbnOpaque`. What stays here is bbn's:
// input validation, the first-account registration gate, guest-to-account merge and the
// account document. EMAIL_PEPPER / OPAQUE_SERVER_SETUP are unchanged env vars.

use axum::{
    Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Json},
    routing::{get, post},
};
use base64::prelude::*;
use bbn_auth::{ApiRejection, AuthTokenAllowLocked, RequireRegisteredAllowLocked, ServiceToken};
use mongodb::bson::{Binary, DateTime, doc, spec::BinarySubtype};
use rand::Rng;
use serde::Deserialize;
use serde_json::json;

use crate::{AppState, gate::View};

/// The app is closed for this action (see gate.rs). `APP_CLOSED` also makes the browser sign the user out.
fn closed() -> axum::response::Response {
    (StatusCode::FORBIDDEN, Json(json!({ "error": "The app is closed.", "code": "APP_CLOSED" }))).into_response()
}

/// The current state of the gate; while it cannot be read the app counts as closed (503).
async fn gate_view(state: &AppState) -> Result<View, axum::response::Response> {
    state.gate.view(&state.db).await.map_err(|e| {
        eprintln!("[authority/gate] {e}");
        (StatusCode::SERVICE_UNAVAILABLE, Json(json!({ "error": "Service unavailable.", "code": "APP_CLOSED" })))
            .into_response()
    })
}

// ── Input validation ──────────────────────────────────────────────────────────

pub fn is_valid_email_hash(h: &str) -> bool {
    h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit())
}

// ── Valid tiers / roles ───────────────────────────────────────────────────────

const VALID_USER_TIERS: &[&str] = &["regular", "premium", "unrestricted"];

fn sanitize_tier(tier: Option<&str>) -> &str {
    tier.filter(|t| VALID_USER_TIERS.contains(t)).unwrap_or("regular")
}

fn sanitize_role(role: Option<&str>) -> &str {
    role.filter(|r| bbn_auth::roles::is_assignable(r)).unwrap_or(bbn_auth::roles::USER)
}

// ── DB projection for login ───────────────────────────────────────────────────

#[derive(serde::Deserialize)]
pub struct UserForLogin {
    #[serde(rename = "_id")]
    pub id: mongodb::bson::oid::ObjectId,
    pub nickname: String,
    pub sex: Option<String>,
    pub tier: Option<String>,
    pub role: Option<String>,
    #[serde(rename = "accountType")]
    pub account_type: String,
    #[serde(rename = "tokenVersion")]
    pub token_version: Option<i32>,
    #[serde(rename = "verifiedAt")]
    pub verified_at: Option<mongodb::bson::DateTime>,
    /// The API grant (`users.apiAccess`, set by an admin).
    #[serde(rename = "apiAccess")]
    pub api_access: Option<bool>,
    /// When the grant was last set (a grant without it is not usable: the per-request check refuses its tokens).
    #[serde(rename = "apiGrantedAt")]
    pub api_granted_at: Option<mongodb::bson::DateTime>,
}

const GUEST_TTL_MS: u64 = 15 * 60 * 1000;

// ── POST /auth/guest ──────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct GuestBody {
    #[serde(rename = "guestId")]
    guest_id: Option<String>,
}

async fn auth_guest(_: ServiceToken, State(state): State<AppState>, Json(body): Json<GuestBody>) -> impl IntoResponse {
    match gate_view(&state).await {
        Ok(v) if v.mode.allows_guest() => {}
        Ok(_) => return closed(),
        Err(r) => return r,
    }
    let Some(guest_id) = body.guest_id else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid guestId." }))).into_response();
    };
    if guest_id.is_empty() || guest_id.len() > 64 {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid guestId." }))).into_response();
    }
    let upsert = state
        .db
        .collection::<mongodb::bson::Document>("sessions")
        .update_one(
            doc! { "guestId": &guest_id },
            doc! { "$set": { "guestId": &guest_id, "createdAt": DateTime::now() } },
        )
        .upsert(true)
        .await;
    if let Err(e) = upsert {
        eprintln!("[authority/guest] session upsert: {e}");
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
    }
    match state.auth.issue_guest_token(&guest_id) {
        Ok(token) => Json(json!({ "token": token, "expiresIn": GUEST_TTL_MS })).into_response(),
        Err(e) => {
            eprintln!("[authority/guest] jwt sign: {e}");
            (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response()
        }
    }
}

// ── POST /auth/register/start ─────────────────────────────────────────────────

#[derive(Deserialize)]
struct RegisterStartBody {
    #[serde(rename = "emailHash")]
    email_hash: String,
    #[serde(rename = "registrationRequest")]
    registration_request: String,
}

async fn auth_register_start(
    _: ServiceToken,
    State(state): State<AppState>,
    Json(body): Json<RegisterStartBody>,
) -> impl IntoResponse {
    if !is_valid_email_hash(&body.email_hash) {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid emailHash." }))).into_response();
    }
    match gate_view(&state).await {
        Ok(v) if v.mode.allows_public_registration() || v.mode.allows_admin_registration() => {}
        Ok(_) => return closed(),
        Err(r) => return r,
    }
    match state.opaque.register_start(&body.email_hash, &body.registration_request) {
        Ok(response) => Json(json!({ "registrationResponse": response })).into_response(),
        Err(e) => ApiRejection(e).into_response(),
    }
}

// ── The first admin's single registration slot ───────────────────────────────
//
// In state SetupOpen (no admin, ADMIN_SETUP_CODE set, see gate.rs) exactly ONE registration may create the admin.
// The slot is claimed by inserting a document with a fixed _id, so MongoDB's uniqueness makes the claim atomic.

const FIRST_ACCOUNT_ID: &str = "first_account";
/// A claim younger than this is treated as a registration still in flight.
const CLAIM_IN_FLIGHT_MS: i64 = 60_000;

/// `Ok(true)` = this registration owns the slot, `Ok(false)` = somebody else does.
async fn claim_first_admin_slot(
    db: &mongodb::Database,
    new_id: mongodb::bson::oid::ObjectId,
) -> Result<bool, mongodb::error::Error> {
    use mongodb::bson::Document;
    let users = db.collection::<Document>("users");
    let lock = db.collection::<Document>("meta_registration");
    for _ in 0..2 {
        match lock
            .insert_one(doc! {
                "_id": FIRST_ACCOUNT_ID, "userId": new_id, "createdAt": DateTime::now(),
            })
            .await
        {
            Ok(_) => return Ok(true),
            Err(e) if e.to_string().contains("11000") => {
                let Some(held) = lock.find_one(doc! { "_id": FIRST_ACCOUNT_ID }).await? else { continue };
                let age_ms = DateTime::now().timestamp_millis()
                    - held.get_datetime("createdAt").map(|d| d.timestamp_millis()).unwrap_or(0);
                let Ok(owner) = held.get_object_id("userId") else { return Ok(false) };
                if age_ms < CLAIM_IN_FLIGHT_MS || users.find_one(doc! { "_id": owner }).await?.is_some() {
                    return Ok(false);
                }
                // Stale claim (that account was never created or has been deleted): free it and retry.
                let _ = lock.delete_one(doc! { "_id": FIRST_ACCOUNT_ID, "userId": owner }).await;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(false)
}

async fn release_first_account_claim(db: &mongodb::Database, id: mongodb::bson::oid::ObjectId) {
    let _ = db
        .collection::<mongodb::bson::Document>("meta_registration")
        .delete_one(doc! { "_id": FIRST_ACCOUNT_ID, "userId": id })
        .await;
}

// ── POST /auth/register/finish ────────────────────────────────────────────────

#[derive(Deserialize)]
struct RegisterFinishBody {
    #[serde(rename = "emailHash")]
    email_hash: String,
    #[serde(rename = "registrationUpload")]
    registration_upload: String,
    nickname: Option<String>,
    age: Option<serde_json::Value>,
    sex: Option<String>,
    #[serde(rename = "guestId")]
    guest_id: Option<String>,
    /// Only used (and required) while the app waits for its first admin (state SetupOpen).
    #[serde(rename = "adminSetupCode")]
    admin_setup_code: Option<String>,
    /// The pass from the live human check (verification service), single use.
    attestation: Option<String>,
    /// Stamped by the GATEWAY from its kept copy of the verification mode (it overwrites whatever the browser sent).
    /// Missing or unknown counts as `required`: a registration is never let through unchecked by accident.
    #[serde(rename = "verificationMode")]
    verification_mode: Option<String>,
}

async fn auth_register_finish(
    svc: ServiceToken,
    State(state): State<AppState>,
    Json(body): Json<RegisterFinishBody>,
) -> impl IntoResponse {
    // `verificationMode` in the body is trusted only because ONLY the gateway may call this (it stamps the value).
    if let Err(r) = svc.require_caller(&["gateway"]) {
        return r.into_response();
    }
    if !is_valid_email_hash(&body.email_hash) {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid emailHash." }))).into_response();
    }
    // Who may register now (gate.rs): everybody when the app is open; only with the setup code (and as the admin)
    // while it waits for its first admin; nobody otherwise.
    let admin_registration = match gate_view(&state).await {
        Err(r) => return r,
        Ok(v) if v.mode.allows_public_registration() => false,
        Ok(v) if v.mode.allows_admin_registration() => {
            let Some(code) = &state.gate.setup_code else { return closed() };
            if !state.gate.attempts.allowed() {
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(json!({ "error": "Too many wrong codes. Try again later.", "code": "SETUP_LOCKED" })),
                )
                    .into_response();
            }
            if !body.admin_setup_code.as_deref().is_some_and(|given| code.matches(given)) {
                state.gate.attempts.failed();
                return (
                    StatusCode::FORBIDDEN,
                    Json(json!({ "error": "The admin setup code is wrong.", "code": "SETUP_CODE_INVALID" })),
                )
                    .into_response();
            }
            true
        }
        Ok(_) => return closed(),
    };
    // The live human check (mode `required`): no pass, no account. A pass given in any other mode is accepted too.
    // It is consumed (single use) before the account is made, so a pass can never open two accounts.
    let mut verified_challenge: Option<String> = None;
    // The first admin (registration with the setup code) needs no camera check: the app is closed then, nobody has a
    // guest token to start one, and the setup code is the proof. Everybody else follows the mode.
    let needs_pass =
        !admin_registration && bbn_auth::VerificationMode::registration_needs_pass(body.verification_mode.as_deref());
    if needs_pass || body.attestation.as_deref().is_some_and(|p| !p.is_empty()) {
        let Some(consumer) = state.attestations.clone() else {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "error": "Verification is not available right now.", "code": "NOT_CONFIGURED" })),
            )
                .into_response();
        };
        let pass = body.attestation.as_deref().unwrap_or("");
        if pass.is_empty() || pass.len() > 4096 {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "error": "Verify with the camera first.", "code": "VERIFICATION_REQUIRED" })),
            )
                .into_response();
        }
        match consumer.consume_pass(pass).await {
            Ok(p) => verified_challenge = Some(p.challenge),
            Err(bbn_auth::AuthError::AttestationInvalid) => {
                return (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({ "error": "The check is not valid. Start again.", "code": "ATTESTATION_INVALID" })),
                )
                    .into_response();
            }
            Err(bbn_auth::AuthError::AttestationUsed) => {
                return (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({ "error": "The check was already used. Start again.", "code": "ATTESTATION_USED" })),
                )
                    .into_response();
            }
            Err(e) => {
                eprintln!("[authority/register/finish] pass: {e}");
                return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." })))
                    .into_response();
            }
        }
    }
    let record_bytes = match state.opaque.register_finish(&body.registration_upload) {
        Ok(r) => r,
        Err(e) => return ApiRejection(e).into_response(),
    };
    let db_email_hash = match state.opaque.stored_identifier(&body.email_hash) {
        Ok(h) => h,
        Err(e) => return ApiRejection(e).into_response(),
    };
    let opaque_binary = Binary { subtype: BinarySubtype::Generic, bytes: record_bytes };

    let (Some(nickname_raw), Some(age_val), Some(sex)) = (body.nickname, body.age, body.sex) else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "nickname, age, sex required." }))).into_response();
    };
    let nickname = nickname_raw.trim().to_string();
    if nickname.len() < 2 || nickname.len() > 32 {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Nickname must be 2–32 characters." })))
            .into_response();
    }
    if !["m", "f"].contains(&sex.as_str()) {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "sex must be 'm' or 'f'." }))).into_response();
    }
    let age: u32 = match age_val.as_u64().and_then(|n| u32::try_from(n).ok()) {
        Some(n) if (18..=120).contains(&n) => n,
        _ => return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Age must be 18–120." }))).into_response(),
    };

    let email_salt_bytes: [u8; 16] = rand::thread_rng().r#gen();
    let email_salt_b64 = BASE64_STANDARD.encode(email_salt_bytes);

    let new_id = mongodb::bson::oid::ObjectId::new();
    let claimed = if admin_registration {
        match claim_first_admin_slot(&state.db, new_id).await {
            Ok(true) => true,
            Ok(false) => return closed(),
            Err(e) => {
                eprintln!("[authority/register/finish] slot: {e}");
                return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." })))
                    .into_response();
            }
        }
    } else {
        false
    };
    let new_role = if admin_registration { bbn_auth::roles::ADMIN } else { bbn_auth::roles::USER };

    let mut new_user = doc! {
        "_id": new_id,
        "emailHash": &db_email_hash, "emailSalt": &email_salt_b64,
        "nickname": &nickname, "opaqueRecord": opaque_binary,
        "age": age as i32, "sex": &sex,
        "tier": "regular", "role": new_role, "accountType": "user",
        "tokenVersion": 0_i32, "createdAt": DateTime::now(),
    };
    if let Some(challenge) = verified_challenge {
        new_user.insert("verifiedAt", DateTime::now());
        new_user.insert("verifiedChallenge", challenge);
    }
    let insert_result = state.db.collection::<mongodb::bson::Document>("users").insert_one(new_user).await;

    if insert_result.is_err() && claimed {
        release_first_account_claim(&state.db, new_id).await;
    }
    let inserted_id = match insert_result {
        Ok(r) => match r.inserted_id.as_object_id() {
            Some(oid) => oid.to_hex(),
            None => {
                eprintln!("[authority/register/finish] non-ObjectId _id");
                return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." })))
                    .into_response();
            }
        },
        Err(e) if e.to_string().contains("11000") => {
            return (StatusCode::CONFLICT, Json(json!({ "error": "Email already in use." }))).into_response();
        }
        Err(e) => {
            eprintln!("[authority/register/finish] insert: {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    };

    if let Some(ref guest_id) = body.guest_id {
        if !guest_id.is_empty() {
            let c_locs = state.db.collection::<mongodb::bson::Document>("locations");
            let c_sess = state.db.collection::<mongodb::bson::Document>("sessions");
            let _ = tokio::join!(
                c_locs.update_one(doc! { "userId": guest_id }, doc! { "$set": { "userId": &inserted_id, "isRegistered": true, "nickname": &nickname, "sex": &sex } }),
                c_sess.delete_one(doc! { "guestId": guest_id }),
            );
        }
    }

    let token = match crate::session_open::open(
        &state,
        &crate::session_open::Who {
            account: &inserted_id,
            role: new_role,
            tier: "regular",
            tv: 0,
            account_type: "user",
            channel: bbn_auth::roles::Channel::Web,
            grant_secs: None,
        },
    )
    .await
    {
        Ok(t) => t,
        Err(r) => return r,
    };
    if admin_registration {
        // The app has its admin: its state changes now (to Lockdown while the setup code is still set).
        state.gate.invalidate();
    }
    (
        StatusCode::CREATED,
        Json(json!({ "token": token, "nickname": nickname, "sex": sex, "tier": "regular", "role": new_role })),
    )
        .into_response()
}

// ── POST /auth/login/start ────────────────────────────────────────────────────

#[derive(Deserialize)]
struct LoginStartBody {
    #[serde(rename = "emailHash")]
    email_hash: String,
    #[serde(rename = "credentialRequest")]
    credential_request: String,
}

async fn auth_login_start(
    _: ServiceToken,
    State(state): State<AppState>,
    Json(body): Json<LoginStartBody>,
) -> impl IntoResponse {
    if !is_valid_email_hash(&body.email_hash) {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid emailHash." }))).into_response();
    }
    match gate_view(&state).await {
        Ok(v) if v.mode.allows_login_start() => {}
        Ok(_) => return closed(),
        Err(r) => return r,
    }
    match state.opaque.login_start(&body.email_hash, &body.credential_request).await {
        Ok(c) => Json(json!({ "credentialResponse": c.response, "stateToken": c.state_token })).into_response(),
        Err(e) => ApiRejection(e).into_response(),
    }
}

// ── POST /auth/login/finish ───────────────────────────────────────────────────

#[derive(Deserialize)]
struct LoginFinishBody {
    #[serde(rename = "emailHash")]
    email_hash: String,
    #[serde(rename = "credentialFinalization")]
    credential_finalization: String,
    #[serde(rename = "stateToken")]
    state_token: String,
    #[serde(rename = "guestId")]
    guest_id: Option<String>,
    /// Where the session will live: the website (default) or a script. A strict enum: any other word is refused.
    #[serde(default)]
    channel: Option<bbn_auth::roles::Channel>,
}

async fn auth_login_finish(
    _: ServiceToken,
    State(state): State<AppState>,
    Json(body): Json<LoginFinishBody>,
) -> impl IntoResponse {
    if !is_valid_email_hash(&body.email_hash) {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid emailHash." }))).into_response();
    }
    // The library verifies the proof and returns the account that was bound at login/start.
    let account = match state.opaque.login_finish(&body.state_token, &body.credential_finalization).await {
        Ok(a) => a,
        Err(e) => return ApiRejection(e).into_response(),
    };
    let Ok(account_oid) = mongodb::bson::oid::ObjectId::parse_str(&account) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "Invalid credentials." }))).into_response();
    };
    let user = match state.db.collection::<UserForLogin>("users").find_one(doc! { "_id": account_oid }).await {
        Ok(Some(u)) => u,
        Ok(None) => {
            return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "Invalid credentials." }))).into_response();
        }
        Err(e) => {
            eprintln!("[authority/login/finish] db: {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    };
    let tier = sanitize_tier(user.tier.as_deref()).to_string();
    let role = sanitize_role(user.role.as_deref()).to_string();
    let tv = user.token_version.unwrap_or(0).max(0) as u32;
    // Checked after the password proof, so the answer does not tell who has which account. With an admin and a
    // setup code still set (Lockdown) only the admin gets in.
    match gate_view(&state).await {
        Ok(v) if v.mode.allows_login_of(&role) => {}
        Ok(_) => return closed(),
        Err(r) => return r,
    }

    // A script session needs the API grant and the live human check, decided after the proof by the one rule in
    // `api_access::channel_login`; the same two conditions are checked again on every request (verify.rs).
    let channel = body.channel.unwrap_or(bbn_auth::roles::Channel::Web);
    if let Err(why) = bbn_auth::api_access::channel_login(
        channel,
        &role,
        user.api_access == Some(true) && user.api_granted_at.is_some(),
        bbn_auth::verified::is_set(&user.verified_at),
    ) {
        let (error, code) = match why {
            bbn_auth::api_access::Refusal::NoGrant => {
                ("This account has no API access.", bbn_auth::api_access::API_ACCESS_REQUIRED)
            }
            bbn_auth::api_access::Refusal::NotVerified => {
                ("This account is not verified.", bbn_auth::verified::ACCOUNT_NOT_VERIFIED)
            }
        };
        return (StatusCode::FORBIDDEN, Json(json!({ "error": error, "code": code }))).into_response();
    }

    // The grant moment counts only while the grant stands: without `apiAccess` the account's script sessions are dead.
    let grant_secs = if user.api_access == Some(true) {
        user.api_granted_at.and_then(|d| u64::try_from(d.timestamp_millis() / 1000).ok())
    } else {
        None
    };
    let token = match crate::session_open::open(
        &state,
        &crate::session_open::Who {
            account: &user.id.to_hex(),
            role: &role,
            tier: &tier,
            tv,
            account_type: &user.account_type,
            channel,
            grant_secs,
        },
    )
    .await
    {
        Ok(t) => t,
        Err(r) => return r,
    };

    // The guest's leftovers go only once the login has really succeeded.
    if let Some(ref guest_id) = body.guest_id {
        if !guest_id.is_empty() {
            let c_locs = state.db.collection::<mongodb::bson::Document>("locations");
            let c_sess = state.db.collection::<mongodb::bson::Document>("sessions");
            let _ = tokio::join!(
                c_locs.delete_one(doc! { "userId": guest_id }),
                c_sess.delete_one(doc! { "guestId": guest_id }),
            );
        }
    }
    Json(json!({ "token": token, "nickname": user.nickname, "sex": user.sex.as_deref().unwrap_or(""), "tier": tier, "role": role, "accountType": user.account_type })).into_response()
}

// ── POST /auth/logout ─────────────────────────────────────────────────────────
//
// Revokes THIS token (its id goes on the deny list until the token would have expired anyway). Called by the
// public server's logout, with the user's own token as bearer. Guests and tokens without an id have nothing
// to revoke.

pub async fn auth_logout(
    svc: ServiceToken,
    AuthTokenAllowLocked(claims): AuthTokenAllowLocked,
    State(state): State<AppState>,
) -> impl IntoResponse {
    if let Err(r) = svc.require_caller(&["gateway"]) {
        return r.into_response();
    }
    if let (Some(jti), true) = (&claims.jti, bbn_auth::roles::is_registered(&claims.role)) {
        if let Err(e) = state.auth.sessions().revoke(jti).await {
            eprintln!("[authority/logout] revoke: {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
        // The slot is given back; if this fails the revoked token already counts as a dead slot (planner), so the
        // account is not stuck.
        if let Err(e) = bbn_auth::session_slots::SessionSlots::new(state.db.clone()).release(jti).await {
            eprintln!("[authority/logout] slot release: {e}");
        }
    }
    Json(json!({ "ok": true })).into_response()
}

// ── Lock, re-authenticate, unlock ─────────────────────────────────────────────
//
// A session (token id) is `active`, `locked` or `revoked` in `session_states`. `POST /auth/lock` locks THIS session
// at once (every request after it is refused with SESSION_LOCKED, except these routes and logout). The only way back
// is `/auth/reauth/start` + `/auth/reauth/finish`: the password is proven again for the session's own account (the
// person does not type the email); only then is the session unlocked and its token reissued (same id, fresh
// `auth_time`). Only the gateway may call these.

#[derive(Deserialize)]
struct ReauthStartBody {
    #[serde(rename = "credentialRequest")]
    credential_request: String,
}

#[derive(Deserialize)]
struct ReauthFinishBody {
    #[serde(rename = "credentialFinalization")]
    credential_finalization: String,
    #[serde(rename = "stateToken")]
    state_token: String,
}

fn internal_error() -> axum::response::Response {
    (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response()
}

async fn auth_lock(
    svc: ServiceToken,
    RequireRegisteredAllowLocked(claims, _locked): RequireRegisteredAllowLocked,
    State(state): State<AppState>,
) -> impl IntoResponse {
    if let Err(r) = svc.require_caller(&["gateway"]) {
        return r.into_response();
    }
    // A token without an id cannot be locked: refuse loudly, never pretend.
    let Some(jti) = &claims.jti else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "This session cannot be locked.", "code": "NOT_LOCKABLE" })),
        )
            .into_response();
    };
    match state.auth.sessions().lock(jti).await {
        Ok(()) => Json(json!({ "locked": true })).into_response(),
        Err(e) => {
            eprintln!("[authority/lock] {e}");
            internal_error()
        }
    }
}

async fn auth_reauth_start(
    svc: ServiceToken,
    RequireRegisteredAllowLocked(claims, _locked): RequireRegisteredAllowLocked,
    State(state): State<AppState>,
    Json(body): Json<ReauthStartBody>,
) -> impl IntoResponse {
    if let Err(r) = svc.require_caller(&["gateway"]) {
        return r.into_response();
    }
    match state.opaque.reauth_start(&claims.sub, &body.credential_request).await {
        Ok(c) => Json(json!({ "credentialResponse": c.response, "stateToken": c.state_token })).into_response(),
        Err(e) => ApiRejection(e).into_response(),
    }
}

async fn auth_reauth_finish(
    svc: ServiceToken,
    RequireRegisteredAllowLocked(claims, locked): RequireRegisteredAllowLocked,
    State(state): State<AppState>,
    Json(body): Json<ReauthFinishBody>,
) -> impl IntoResponse {
    if let Err(r) = svc.require_caller(&["gateway"]) {
        return r.into_response();
    }
    let Some(jti) = claims.jti.clone() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "This session cannot be re-authenticated.", "code": "NOT_LOCKABLE" })),
        )
            .into_response();
    };
    // The password must be proven again for THIS session's account, before anything changes.
    let proof = match state.opaque.reauth_finish(&claims.sub, &body.state_token, &body.credential_finalization).await {
        Ok(p) => p,
        Err(e) => return ApiRejection(e).into_response(),
    };
    // Issue the fresh token first: if that fails the session stays locked.
    let ttl = crate::session_open::ttl_for(&state, claims.channel);
    let token = match state.auth.issue_reauthenticated_token(&claims, proof, ttl) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("[authority/reauth] token: {e}");
            return internal_error();
        }
    };
    // This write is the only unlock.
    if locked {
        if let Err(e) = state.auth.sessions().unlock(&jti).await {
            eprintln!("[authority/reauth] unlock: {e}");
            return internal_error();
        }
    }
    // The session lives on with the new expiry: its slot may only move forward. A failure here is not fatal (the old
    // expiry stays; the slot then ends at the old time, which only frees the place earlier).
    if let Ok(fresh) = state.auth.decode_user_token(&token) {
        if let Err(e) =
            bbn_auth::session_slots::SessionSlots::new(state.db.clone()).extend_forward(&jti, fresh.exp).await
        {
            eprintln!("[authority/reauth] slot extend: {e}");
        }
    }
    Json(json!({ "token": token })).into_response()
}

// ── GET /auth/status ──────────────────────────────────────────────────────────
//
// Public (through the gateway): which state the app is in, so the page can show the setup-code field or the
// "app is closed" notice. It never contains the code.

async fn auth_status(_: ServiceToken, State(state): State<AppState>) -> impl IntoResponse {
    match gate_view(&state).await {
        Ok(v) => Json(json!({ "mode": v.mode })).into_response(),
        Err(r) => r,
    }
}

// ── Router ────────────────────────────────────────────────────────────────────

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/auth/guest", post(auth_guest))
        .route("/auth/register/start", post(auth_register_start))
        .route("/auth/register/finish", post(auth_register_finish))
        .route("/auth/login/start", post(auth_login_start))
        .route("/auth/login/finish", post(auth_login_finish))
        .route("/auth/logout", post(auth_logout))
        .route("/auth/lock", post(auth_lock))
        .route("/auth/reauth/start", post(auth_reauth_start))
        .route("/auth/reauth/finish", post(auth_reauth_finish))
        .route("/auth/status", get(auth_status))
}

#[cfg(test)]
mod register_pass_tests {
    /// The pass is consumed BEFORE the account is made, and the account gets verifiedAt only from a consumed pass.
    #[test]
    fn the_pass_is_consumed_before_the_account_is_inserted() {
        let src = include_str!("auth.rs");
        let body = src.split("#[cfg(test)]").next().unwrap();
        let consume =
            body.find(&["consumer.", "consume_pass"].concat()).expect("register/finish must consume the pass");
        let insert = body.find(&["insert_one(", "new_user)"].concat()).expect("the account insert");
        assert!(consume < insert, "the pass must be consumed before the account exists");
        assert!(body.contains(&["new_user.insert(\"verified", "At\""].concat()));
    }

    /// The first admin (setup code) registers while the app is closed and cannot start a camera check.
    #[test]
    fn the_first_admin_needs_no_pass_but_everybody_else_does() {
        let src = include_str!("auth.rs");
        let body = src.split("#[cfg(test)]").next().unwrap();
        // layout-independent: the formatter may break the line anywhere
        let squash = |t: &str| t.split_whitespace().collect::<String>();
        assert!(squash(body).contains(&squash(&["let needs_pass = !admin_", "registration &&"].concat())));
    }

    /// Owner decision (2026-12-03): the camera check is waived ONLY for the first admin, i.e. while the app is closed
    /// with no admin (SetupOpen) AND the setup code was given correctly. So the exemption flag may be set `true` in
    /// exactly one place, in the SetupOpen arm, after the setup code was checked.
    #[test]
    fn the_exemption_is_only_for_setup_open_after_the_code_matched() {
        let src = include_str!("auth.rs");
        let body = src.split("#[cfg(test)]").next().unwrap();
        let start = body.find(&["let admin_", "registration = match"].concat()).expect("flag");
        let end = start + body[start..].find("    };\n").expect("end of the match");
        let m = &body[start..end];
        let trues = m.lines().filter(|l| l.trim() == "true").count();
        assert_eq!(trues, 1, "the flag may be set true in one place only");
        assert!(!m.contains(&["=> ", "true"].concat()), "no other arm may exempt");
        let arm = m.find(&["allows_admin_", "registration() =>"].concat()).expect("SetupOpen arm");
        let matched = m.find(&["code.", "matches("].concat()).expect("code check");
        let set = m.lines().position(|l| l.trim() == "true").unwrap();
        let set_at: usize = m.lines().take(set).map(|l| l.len() + 1).sum();
        assert!(arm < matched && matched < set_at, "true only after the setup code matched, inside the SetupOpen arm");
    }

    /// A script (api) session is decided after the password proof and before the token exists, by the one rule in
    /// `api_access::channel_login`, and the token carries the channel that was decided (never a hard-coded one).
    #[test]
    fn the_channel_is_decided_after_the_proof_and_before_the_token_and_the_token_carries_it() {
        let src = include_str!("auth.rs");
        let body = src.split("#[cfg(test)]").next().unwrap();
        let squash = |t: &str| t.split_whitespace().collect::<String>();
        let start = body.find("async fn auth_login_finish(").expect("login finish");
        let h = squash(&body[start..start + body[start..].find("\n}\n").unwrap()]);
        let piece = |a: &str, b: &str| squash(&[a, b].concat());
        let proof = h.find(&piece("opaque.login_", "finish(")).expect("proof");
        let rule = h.find(&piece("api_access::channel_", "login(")).expect("rule");
        let token = h.find(&piece("session_open::", "open(")).expect("token");
        assert!(proof < rule && rule < token, "proof, then the channel rule, then the token");
        assert!(h[token..].contains(&piece("channel", ",grant_secs")), "the token carries the decided channel");
        assert!(!h[token..].contains(&piece("Channel::", "Web,grant_secs")), "no hard-coded channel in login/finish");
    }

    /// The grant moment handed to the slots (it decides which script sessions are still alive) exists only while
    /// `apiAccess` is true: a grant that was taken away must not keep script sessions alive.
    #[test]
    fn the_grant_moment_counts_only_while_the_grant_stands() {
        let src = include_str!("auth.rs");
        let body = src.split("#[cfg(test)]").next().unwrap();
        let squash = |t: &str| t.split_whitespace().collect::<String>();
        let start = body.find("async fn auth_login_finish(").expect("login finish");
        let h = squash(&body[start..start + body[start..].find("\n}\n").unwrap()]);
        let piece = |a: &str, b: &str| squash(&[a, b].concat());
        let at = h.find(&piece("let grant_", "secs=")).expect("grant_secs is decided in login/finish");
        let cond = h[at..].find(&piece("user.api_access", "==Some(true)")).expect("condition on apiAccess");
        let used = h.find(&piece("session_open::", "open(")).expect("open");
        assert!(at < at + cond && at + cond < used, "decided from apiAccess before the session is opened");
        assert!(h[at..used].contains("else{None}"), "no grant means no grant moment");
    }

    /// Every registered account's token is issued through `session_open::open` (which claims a slot first), so no
    /// issuer can bypass the session limit: `issue_user_token(` is called nowhere else in this service, and `open`
    /// claims the slot BEFORE it signs and extends AFTER.
    #[test]
    fn no_session_token_is_issued_without_a_slot() {
        let squash = |t: &str| t.split_whitespace().collect::<String>();
        let piece = |a: &str, b: &str| squash(&[a, b].concat());
        let issue = piece("issue_user_", "token(");
        for (name, src) in [
            ("auth.rs", include_str!("auth.rs")),
            ("verify.rs", include_str!("verify.rs")),
            ("main.rs", include_str!("main.rs")),
            ("gate.rs", include_str!("gate.rs")),
        ] {
            let body = squash(src.split("#[cfg(test)]").next().unwrap());
            assert!(!body.contains(&issue), "{name} issues a user token outside session_open");
        }
        let open = squash(include_str!("session_open.rs").split("#[cfg(test)]").next().unwrap());
        let acquire = open.find(&piece("slots_open::", "acquire(")).expect("acquire");
        let sign = open.find(&issue).expect("sign");
        let extend = open.find(&piece("slots.", "extend(")).expect("extend");
        assert!(acquire < sign && sign < extend, "claim, sign, extend");
        assert!(open.contains(&piece("release", "().await")), "a failed signing gives the slot back");
    }

    /// A login replaces the account's session (owner, 2026-12-04): there is no switch to read, the request carries no
    /// "end old sessions" field, and the guest's data goes only after the session was opened.
    #[test]
    fn a_login_has_no_end_old_sessions_switch_and_the_guests_data_goes_after_the_session_opened() {
        let src = include_str!("auth.rs");
        let body = src.split("#[cfg(test)]").next().unwrap();
        let squash = |t: &str| t.split_whitespace().collect::<String>();
        let piece = |a: &str, b: &str| squash(&[a, b].concat());
        assert!(!squash(body).contains(&piece("end_old", "_sessions")), "no such field");
        assert!(!squash(body).contains(&piece("end", "_old")), "no such switch");
        assert!(!squash(include_str!("session_open.rs")).contains(&piece("end", "_old")), "no such switch in open");
        let start = body.find("async fn auth_login_finish(").expect("login finish");
        let h = squash(&body[start..start + body[start..].find("\n}\n").unwrap()]);
        let open = h.find(&piece("session_open::", "open(")).expect("open");
        let guest = h.find(&piece("c_locs.delete_", "one(")).expect("guest cleanup");
        assert!(open < guest, "the guest's data goes only after the login succeeded");
    }

    /// The token lifetime comes from `session_open::ttl_for` (by channel) everywhere; the website's setting is not
    /// read directly in the handlers, so a script session's reauth cannot get the website's lifetime.
    #[test]
    fn every_token_lifetime_is_chosen_by_channel() {
        let src = include_str!("auth.rs");
        let body = src.split("#[cfg(test)]").next().unwrap();
        let squash = |t: &str| t.split_whitespace().collect::<String>();
        let b = squash(body);
        assert!(!b.contains(&["user_jwt_ttl_", "secs"].concat()), "a handler reads the website lifetime directly");
        assert!(
            b.contains(&squash(&["session_open::ttl_for(&state,claims.", "channel)"].concat())),
            "reauth keeps its channel"
        );
        let open = squash(include_str!("session_open.rs").split("#[cfg(test)]").next().unwrap());
        assert!(open.contains(&squash(&["ttl_secs:crate::session_open::ttl_for(state,w.", "channel)"].concat())));
        assert!(open.contains(&squash(&["Channel::Api=>*state.api_jwt_ttl_", "secs.read()"].concat())));
    }

    /// Logout gives the slot back only after the token was revoked.
    #[test]
    fn logout_releases_the_slot_after_the_revoke() {
        let src = include_str!("auth.rs");
        let body = src.split("#[cfg(test)]").next().unwrap();
        let start = body.find("pub async fn auth_logout(").expect("logout");
        let h = &body[start..start + body[start..].find("\n}\n").unwrap()];
        let revoke = h.find(".revoke(jti)").expect("revoke");
        let release = h.find(".release(jti)").expect("release");
        assert!(revoke < release);
    }

    #[test]
    fn the_login_channel_is_a_strict_enum_with_web_as_the_default() {
        let base = r#""emailHash":"a","credentialFinalization":"b","stateToken":"c""#;
        let parse = |extra: &str| serde_json::from_str::<super::LoginFinishBody>(&format!("{{{base}{extra}}}"));
        assert!(parse("").is_ok_and(|b| b.channel.is_none()));
        assert!(parse(r#","channel":"api""#).is_ok_and(|b| b.channel == Some(bbn_auth::roles::Channel::Api)));
        assert!(parse(r#","channel":"web""#).is_ok());
        for bad in ["\"API\"", "\"script\"", "\"\"", "1", "true"] {
            assert!(parse(&format!(",\"channel\":{bad}")).is_err(), "{bad}");
        }
    }

    /// `verificationMode` comes in the body and is trusted only because the gateway stamps it: so ONLY the gateway
    /// may call register/finish, and the caller check comes before the body is used.
    #[test]
    fn only_the_gateway_may_call_register_finish() {
        let src = include_str!("auth.rs");
        let body = src.split("#[cfg(test)]").next().unwrap();
        let start = body.find("async fn auth_register_finish(").expect("handler");
        let handler = &body[start..];
        let caller = handler.find(&["require_caller(&[", "\"gateway\"])"].concat()).expect("caller check");
        let first_use = handler.find(&["body.", "email_hash"].concat()).expect("first use of the body");
        assert!(caller < first_use, "the caller check must come before the body is used");
    }

    /// Lock, re-authentication and unlock: gateway only, the password proof comes BEFORE the unlock write, and the
    /// fresh token is issued before the session is unlocked (a failure leaves it locked).
    #[test]
    fn unlock_only_after_the_password_was_proven() {
        let src = include_str!("auth.rs");
        let body = src.split("#[cfg(test)]").next().unwrap();
        for name in ["async fn auth_lock(", "async fn auth_reauth_start(", "async fn auth_reauth_finish("] {
            let h = &body[body.find(name).expect(name)..];
            let h = &h[..h.find("\n}\n").unwrap()];
            assert!(h.contains(&["require_caller(&[", "\"gateway\"])"].concat()), "{name}: gateway only");
            assert!(
                h.contains(&["RequireRegistered", "AllowLocked"].concat()),
                "{name}: a registered account's own session"
            );
        }
        let f = &body[body.find("async fn auth_reauth_finish(").unwrap()..];
        let proof = f.find(&["opaque.reauth_", "finish("].concat()).expect("the proof");
        let token = f.find(&["issue_reauthenticated_", "token("].concat()).expect("the fresh token");
        let unlock = f.find(&["sessions().un", "lock("].concat()).expect("the unlock");
        assert!(proof < token && token < unlock, "proof, then token, then unlock");
        // and nothing else in the authority unlocks a session
        assert_eq!(body.matches(&["sessions().un", "lock("].concat()).count(), 1);
    }
}
