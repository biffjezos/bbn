// ── Authentication handlers ───────────────────────────────────────────────────
//
// The OPAQUE protocol itself (messages, one-time login state, identifier derivation) is the
// `hmmly-auth` library, reached only through `bbn_auth::BbnOpaque`. What stays here is bbn's:
// input validation, the first-account registration gate, guest-to-account merge and the
// account document. EMAIL_PEPPER / OPAQUE_SERVER_SETUP are unchanged env vars.

use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Json},
    routing::{get, post},
    Router,
};
use base64::prelude::*;
use bbn_auth::{ApiRejection, AuthToken, ServiceToken, UserTokenParams};
use mongodb::bson::{doc, spec::BinarySubtype, Binary, DateTime};
use rand::Rng;
use serde::Deserialize;
use serde_json::json;

use crate::{gate::View, AppState};

/// The app is closed for this action (see gate.rs). `APP_CLOSED` also makes the browser sign the user out.
fn closed() -> axum::response::Response {
    (StatusCode::FORBIDDEN, Json(json!({ "error": "The app is closed.", "code": "APP_CLOSED" }))).into_response()
}

/// The current state of the gate; while it cannot be read the app counts as closed (503).
async fn gate_view(state: &AppState) -> Result<View, axum::response::Response> {
    state.gate.view(&state.db).await.map_err(|e| {
        eprintln!("[authority/gate] {e}");
        (StatusCode::SERVICE_UNAVAILABLE, Json(json!({ "error": "Service unavailable.", "code": "APP_CLOSED" }))).into_response()
    })
}

// ── Input validation ──────────────────────────────────────────────────────────

pub fn is_valid_email_hash(h: &str) -> bool {
    h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit())
}

// ── Valid tiers / roles ───────────────────────────────────────────────────────

const VALID_USER_TIERS: &[&str] = &["regular", "premium", "unrestricted"];
/// "api-user" = a registered account that may also use the API from scripts with a bearer token (server/src/session.rs).
/// It is independent of the tier (an api-user can be regular, premium, unrestricted or even guest tier).
const VALID_USER_ROLES: &[&str] = &["user", "admin", "venue_manager", "api-user"];

fn sanitize_tier(tier: Option<&str>) -> &str {
    tier.filter(|t| VALID_USER_TIERS.contains(t)).unwrap_or("regular")
}

fn sanitize_role(role: Option<&str>) -> &str {
    role.filter(|r| VALID_USER_ROLES.contains(r)).unwrap_or("user")
}

// ── DB projection for login ───────────────────────────────────────────────────

#[derive(serde::Deserialize)]
pub struct UserForLogin {
    #[serde(rename = "_id")]
    pub id:            mongodb::bson::oid::ObjectId,
    pub nickname:      String,
    pub sex:           Option<String>,
    pub tier:          Option<String>,
    pub role:          Option<String>,
    #[serde(rename = "accountType")]
    pub account_type:  String,
    #[serde(rename = "tokenVersion")]
    pub token_version: Option<i32>,
}

const GUEST_TTL_MS: u64 = 15 * 60 * 1000;

// ── POST /auth/guest ──────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct GuestBody {
    #[serde(rename = "guestId")]
    guest_id: Option<String>,
}

async fn auth_guest(
    _: ServiceToken,
    State(state): State<AppState>,
    Json(body): Json<GuestBody>,
) -> impl IntoResponse {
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
    let upsert = state.db
        .collection::<mongodb::bson::Document>("sessions")
        .update_one(
            doc! { "guestId": &guest_id },
            doc! { "$set": { "guestId": &guest_id, "createdAt": DateTime::now() } },
        )
        .upsert(true).await;
    if let Err(e) = upsert {
        eprintln!("[authority/guest] session upsert: {e}");
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
    }
    match state.auth.issue_guest_token(&guest_id) {
        Ok(token) => Json(json!({ "token": token, "expiresIn": GUEST_TTL_MS })).into_response(),
        Err(e)    => { eprintln!("[authority/guest] jwt sign: {e}"); (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response() }
    }
}

// ── POST /auth/register/start ─────────────────────────────────────────────────

#[derive(Deserialize)]
struct RegisterStartBody {
    #[serde(rename = "emailHash")]
    email_hash:           String,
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
        Err(e)       => ApiRejection(e).into_response(),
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
        match lock.insert_one(doc! {
            "_id": FIRST_ACCOUNT_ID, "userId": new_id, "createdAt": DateTime::now(),
        }).await {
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
    let _ = db.collection::<mongodb::bson::Document>("meta_registration")
        .delete_one(doc! { "_id": FIRST_ACCOUNT_ID, "userId": id }).await;
}

// ── POST /auth/register/finish ────────────────────────────────────────────────

#[derive(Deserialize)]
struct RegisterFinishBody {
    #[serde(rename = "emailHash")]
    email_hash:          String,
    #[serde(rename = "registrationUpload")]
    registration_upload: String,
    nickname:            Option<String>,
    age:                 Option<serde_json::Value>,
    sex:                 Option<String>,
    #[serde(rename = "guestId")]
    guest_id:            Option<String>,
    /// Only used (and required) while the app waits for its first admin (state SetupOpen).
    #[serde(rename = "adminSetupCode")]
    admin_setup_code:    Option<String>,
}

async fn auth_register_finish(
    _: ServiceToken,
    State(state): State<AppState>,
    Json(body): Json<RegisterFinishBody>,
) -> impl IntoResponse {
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
                return (StatusCode::TOO_MANY_REQUESTS, Json(json!({ "error": "Too many wrong codes. Try again later.", "code": "SETUP_LOCKED" }))).into_response();
            }
            if !body.admin_setup_code.as_deref().is_some_and(|given| code.matches(given)) {
                state.gate.attempts.failed();
                return (StatusCode::FORBIDDEN, Json(json!({ "error": "The admin setup code is wrong.", "code": "SETUP_CODE_INVALID" }))).into_response();
            }
            true
        }
        Ok(_) => return closed(),
    };
    let record_bytes = match state.opaque.register_finish(&body.registration_upload) {
        Ok(r)  => r,
        Err(e) => return ApiRejection(e).into_response(),
    };
    let db_email_hash = match state.opaque.stored_identifier(&body.email_hash) {
        Ok(h)  => h,
        Err(e) => return ApiRejection(e).into_response(),
    };
    let opaque_binary = Binary { subtype: BinarySubtype::Generic, bytes: record_bytes };

    let (Some(nickname_raw), Some(age_val), Some(sex)) = (body.nickname, body.age, body.sex) else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "nickname, age, sex required." }))).into_response();
    };
    let nickname = nickname_raw.trim().to_string();
    if nickname.len() < 2 || nickname.len() > 32 {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Nickname must be 2–32 characters." }))).into_response();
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
            Err(e) => { eprintln!("[authority/register/finish] slot: {e}"); return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response(); }
        }
    } else {
        false
    };
    let new_role = if admin_registration { "admin" } else { "user" };

    let insert_result = state.db.collection::<mongodb::bson::Document>("users").insert_one(doc! {
        "_id": new_id,
        "emailHash": &db_email_hash, "emailSalt": &email_salt_b64,
        "nickname": &nickname, "opaqueRecord": opaque_binary,
        "age": age as i32, "sex": &sex,
        "tier": "regular", "role": new_role, "accountType": "user",
        "tokenVersion": 0_i32, "createdAt": DateTime::now(),
    }).await;

    if insert_result.is_err() && claimed {
        release_first_account_claim(&state.db, new_id).await;
    }
    let inserted_id = match insert_result {
        Ok(r)  => match r.inserted_id.as_object_id() {
            Some(oid) => oid.to_hex(),
            None => { eprintln!("[authority/register/finish] non-ObjectId _id"); return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response(); }
        },
        Err(e) if e.to_string().contains("11000") => return (StatusCode::CONFLICT, Json(json!({ "error": "Email already in use." }))).into_response(),
        Err(e) => { eprintln!("[authority/register/finish] insert: {e}"); return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response(); }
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

    let token = match state.auth.issue_user_token(UserTokenParams {
        sub: &inserted_id,
        role: new_role, tier: "regular", tv: 0, account_type: "user",
        ttl_secs: *state.user_jwt_ttl_secs.read().unwrap(),
    }) {
        Ok(t)  => t,
        Err(e) => { eprintln!("[authority/register/finish] jwt: {e}"); return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response(); }
    };
    if admin_registration {
        // The app has its admin: its state changes now (to Lockdown while the setup code is still set).
        state.gate.invalidate();
    }
    (StatusCode::CREATED, Json(json!({ "token": token, "nickname": nickname, "sex": sex, "tier": "regular", "role": new_role }))).into_response()
}

// ── POST /auth/login/start ────────────────────────────────────────────────────

#[derive(Deserialize)]
struct LoginStartBody {
    #[serde(rename = "emailHash")]
    email_hash:         String,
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
        Ok(c)  => Json(json!({ "credentialResponse": c.response, "stateToken": c.state_token })).into_response(),
        Err(e) => ApiRejection(e).into_response(),
    }
}

// ── POST /auth/login/finish ───────────────────────────────────────────────────

#[derive(Deserialize)]
struct LoginFinishBody {
    #[serde(rename = "emailHash")]
    email_hash:              String,
    #[serde(rename = "credentialFinalization")]
    credential_finalization: String,
    #[serde(rename = "stateToken")]
    state_token:             String,
    #[serde(rename = "guestId")]
    guest_id:                Option<String>,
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
        Ok(a)  => a,
        Err(e) => return ApiRejection(e).into_response(),
    };
    let Ok(account_oid) = mongodb::bson::oid::ObjectId::parse_str(&account) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "Invalid credentials." }))).into_response();
    };
    let user = match state.db.collection::<UserForLogin>("users").find_one(doc! { "_id": account_oid }).await {
        Ok(Some(u)) => u,
        Ok(None)    => return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "Invalid credentials." }))).into_response(),
        Err(e)      => { eprintln!("[authority/login/finish] db: {e}"); return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response(); }
    };
    let tier = sanitize_tier(user.tier.as_deref()).to_string();
    let role = sanitize_role(user.role.as_deref()).to_string();
    let tv   = user.token_version.unwrap_or(0).max(0) as u32;
    // Checked after the password proof, so the answer does not tell who has which account. With an admin and a
    // setup code still set (Lockdown) only the admin gets in.
    match gate_view(&state).await {
        Ok(v) if v.mode.allows_login_of(&role) => {}
        Ok(_) => return closed(),
        Err(r) => return r,
    }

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

    let token = match state.auth.issue_user_token(UserTokenParams {
        sub: &user.id.to_hex(),
        role: &role, tier: &tier, tv, account_type: &user.account_type,
        ttl_secs: *state.user_jwt_ttl_secs.read().unwrap(),
    }) {
        Ok(t)  => t,
        Err(e) => { eprintln!("[authority/login/finish] jwt: {e}"); return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response(); }
    };
    Json(json!({ "token": token, "nickname": user.nickname, "sex": user.sex.as_deref().unwrap_or(""), "tier": tier, "role": role, "accountType": user.account_type })).into_response()
}

// ── POST /auth/logout ─────────────────────────────────────────────────────────
//
// Revokes THIS token (its id goes on the deny list until the token would have expired anyway). Called by the
// public server's logout, with the user's own token as bearer. Guests and tokens without an id have nothing
// to revoke.

pub async fn auth_logout(svc: ServiceToken, AuthToken(claims): AuthToken, State(state): State<AppState>) -> impl IntoResponse {
    if let Err(r) = svc.require_caller(&["gateway"]) { return r.into_response(); }
    if let (Some(jti), true) = (&claims.jti, bbn_auth::REGISTERED_ROLES.contains(&claims.role.as_str())) {
        if let Err(e) = state.auth.revocations().revoke(jti, claims.exp).await {
            eprintln!("[authority/logout] revoke: {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    }
    Json(json!({ "ok": true })).into_response()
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
        .route("/auth/guest",           post(auth_guest))
        .route("/auth/register/start",  post(auth_register_start))
        .route("/auth/register/finish", post(auth_register_finish))
        .route("/auth/login/start",     post(auth_login_start))
        .route("/auth/login/finish",    post(auth_login_finish))
        .route("/auth/logout",          post(auth_logout))
        .route("/auth/status",          get(auth_status))
}
