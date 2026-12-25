// ============================================================
// bOOmbOOm.NOW! — users-service (Rust)
// Replaces services/users-service.js.
// Identical HTTP contract — gateway needs no changes.
// ============================================================

use std::env;
use std::sync::Arc;

use axum::{
    Router,
    extract::{FromRef, Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json},
    routing::{delete, get, patch, post, put},
};
use bbn_auth::{ApiRejection, AuthContext, AuthError, AuthToken, BbnOpaque, RequireRegistered, ServiceToken};
use common::mongo::safe_object_id;
use futures_util::TryStreamExt;
use mongodb::{
    Client, Database, IndexModel,
    bson::spec::BinarySubtype,
    bson::{Binary, DateTime as BsonDateTime, Document, doc},
    options::{IndexOptions, ReturnDocument},
};
use serde::{Deserialize, Serialize};
use serde_json::json;

// ── Config ────────────────────────────────────────────────────────────────────

struct Config {
    port: u16,
    mongo_uri: String,
    db_name: String,
    opaque_server_setup_b64: String,
}

impl Config {
    fn from_env() -> Result<Self, String> {
        let required = ["MONGO_URI", "OPAQUE_SERVER_SETUP"];
        let missing: Vec<_> = required.iter().filter(|k| env::var(k).is_err()).collect();
        if !missing.is_empty() {
            return Err(format!(
                "FATAL: missing env vars: {}",
                missing.iter().map(|k| **k).collect::<Vec<_>>().join(", ")
            ));
        }
        Ok(Self {
            port: env::var("PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(3002),
            mongo_uri: env::var("MONGO_URI").unwrap(),
            db_name: env::var("DB_NAME").unwrap_or_else(|_| "boomboom".to_string()),
            opaque_server_setup_b64: env::var("OPAQUE_SERVER_SETUP").unwrap(),
        })
    }
}

// ── App state ─────────────────────────────────────────────────────────────────

#[derive(Clone)]
struct AppState {
    db: Database,
    auth: AuthContext,
    opaque: Arc<BbnOpaque>,
    /// SELF_PROMOTION_GUARD (default on): an admin cannot change their own tier or role.
    self_promotion_guard: bool,
}

impl FromRef<AppState> for AuthContext {
    fn from_ref(state: &AppState) -> Self {
        state.auth.clone()
    }
}
impl FromRef<AppState> for Database {
    fn from_ref(state: &AppState) -> Self {
        state.db.clone()
    }
}

// ── DB document types ─────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct SearchUserDoc {
    #[serde(rename = "_id")]
    id: mongodb::bson::oid::ObjectId,
    nickname: Option<String>,
    age: Option<i32>,
    sex: Option<String>,
    #[serde(rename = "accountType")]
    account_type: String,
}

#[derive(Deserialize)]
struct ProfileDoc {
    nickname: Option<String>,
    age: Option<i32>,
    sex: Option<String>,
    #[serde(rename = "publicKey")]
    public_key: Option<String>,
    #[serde(rename = "accountType")]
    account_type: String,
    #[serde(rename = "managerId")]
    manager_id: Option<String>,
    #[serde(rename = "venueName")]
    venue_name: Option<String>,
    description: Option<String>,
    #[serde(rename = "openingHours")]
    opening_hours: Option<String>,
    #[serde(rename = "locationType")]
    location_type: Option<String>,
    address: Option<String>,
    #[serde(rename = "canReceiveMessages")]
    can_receive_messages: Option<bool>,
    /// When the account passed the live human check (set by the authority); the page only learns the yes/no.
    #[serde(rename = "verifiedAt")]
    verified_at: Option<mongodb::bson::DateTime>,
}

#[derive(Deserialize)]
struct AdminUserDoc {
    #[serde(rename = "_id")]
    id: mongodb::bson::oid::ObjectId,
    nickname: Option<String>,
    age: Option<i32>,
    sex: Option<String>,
    tier: Option<String>,
    role: Option<String>,
    #[serde(rename = "accountType")]
    account_type: String,
    #[serde(rename = "managerId")]
    manager_id: Option<String>,
    #[serde(rename = "tokenVersion")]
    token_version: Option<i32>,
    #[serde(rename = "createdAt")]
    created_at: Option<BsonDateTime>,
    /// The API grant (`users.apiAccess`).
    #[serde(rename = "apiAccess")]
    api_access: Option<bool>,
    /// Read as a raw value so one odd stored value cannot make the whole admin list fail to load; the meaning
    /// (a stored date) is decided by `bbn_auth::verified`.
    #[serde(rename = "verifiedAt")]
    verified_at: Option<mongodb::bson::Bson>,
}

#[derive(Deserialize)]
struct TvDoc {
    #[serde(rename = "tokenVersion")]
    token_version: Option<i32>,
}

// ── Helpers ───────────────────────────────────────────────────────────────────

/// Escape regex special characters (matches JS behaviour).
fn regex_escape(s: &str) -> String {
    s.chars()
        .flat_map(|c| match c {
            '.' | '+' | '?' | '^' | '$' | '{' | '}' | '(' | ')' | '|' | '[' | ']' | '\\' | '*' => {
                vec!['\\', c]
            }
            _ => vec![c],
        })
        .collect()
}

/// `SELF_PROMOTION_GUARD`: on by default (unset, empty, `on` or `1`), off only with `off` or `0`. Anything else stops the
/// service at start: a typo (`true`, `yes`) used to read as "off" without a word, and the value was re-read from the
/// environment on every request.
fn parse_self_promotion_guard(raw: Option<&str>) -> Result<bool, String> {
    match raw.map(|r| r.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") | Some("on") | Some("1") => Ok(true),
        Some("off") | Some("0") => Ok(false),
        Some(other) => Err(format!("SELF_PROMOTION_GUARD must be on, off, 1 or 0, got '{other}'")),
    }
}

/// With the guard on, an admin may not change their own tier or role (no self-promotion, and no self-demotion that
/// could leave the app without an admin).
fn self_change_forbidden(guard: bool, actor: &str, target: &str) -> bool {
    guard && actor == target
}

/// The last admin cannot delete their own account: without any admin, registration stays closed (the first-admin
/// gate) and nobody could manage tiers, roles or settings. Another admin has to exist first.
fn may_delete_account(role: &str, admin_count: u64) -> bool {
    !bbn_auth::roles::is_admin(role) || admin_count > 1
}

// ── Handlers ──────────────────────────────────────────────────────────────────

async fn health(State(state): State<AppState>) -> impl IntoResponse {
    match state.db.run_command(doc! { "ping": 1 }).await {
        Ok(_) => Json(json!({ "ok": true })).into_response(),
        Err(_) => {
            (StatusCode::SERVICE_UNAVAILABLE, Json(json!({ "ok": false, "error": "DB unreachable" }))).into_response()
        }
    }
}

// ── GET /users/me ─────────────────────────────────────────────────────────────

async fn get_me(
    _svc: ServiceToken,
    RequireRegistered(claims): RequireRegistered,
    State(state): State<AppState>,
) -> impl IntoResponse {
    let oid = match safe_object_id(&claims.sub) {
        Some(id) => id,
        None => return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid user id." }))).into_response(),
    };

    let user: Option<Document> = match state
        .db
        .collection::<Document>("users")
        .find_one(doc! { "_id": oid })
        .projection(doc! { "passwordHash": 0 })
        .await
    {
        Ok(u) => u,
        Err(e) => {
            eprintln!("[users/me GET] {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    };

    match user {
        None => (StatusCode::NOT_FOUND, Json(json!({ "error": "User not found." }))).into_response(),
        Some(d) => Json(me_view(&d)).into_response(),
    }
}

/// The own account as the page gets it: the whole document, except that the live human check shows as a yes/no
/// (`verified`), never when it happened or by which challenge.
fn me_view(d: &Document) -> serde_json::Value {
    let verified = bbn_auth::verified::is_set_in(d);
    let mut v: serde_json::Value = mongodb::bson::to_document(d)
        .ok()
        .and_then(|doc| serde_json::to_value(&doc).ok())
        .unwrap_or(serde_json::Value::Null);
    if let Some(o) = v.as_object_mut() {
        o.remove("verifiedAt");
        o.remove("verifiedChallenge");
        o.insert("verified".into(), json!(verified));
    }
    v
}

// ── PUT /users/me ─────────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct UpdateMeBody {
    nickname: Option<String>,
    #[serde(rename = "venueName")]
    venue_name: Option<String>,
    age: Option<serde_json::Value>,
    sex: Option<String>,
    tier: Option<serde_json::Value>,
    /// Preferred interface language, e.g. "en", "de", "de-AT" (the server picks the closest available one).
    language: Option<String>,
}

/// A language code like "de" or "de-AT": letters/digits and single dashes only, max 12 characters.
fn is_valid_language_code(code: &str) -> bool {
    !code.is_empty()
        && code.len() <= 12
        && code.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && code.split('-').all(|p| !p.is_empty() && p.len() <= 8 && p.chars().all(|c| c.is_ascii_alphanumeric()))
}

async fn put_me(
    _svc: ServiceToken,
    RequireRegistered(claims): RequireRegistered,
    State(state): State<AppState>,
    Json(body): Json<UpdateMeBody>,
) -> impl IntoResponse {
    if body.tier.is_some() {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "tier cannot be modified." }))).into_response();
    }

    let oid = match safe_object_id(&claims.sub) {
        Some(id) => id,
        None => {
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    };

    let mut update = doc! {};

    if let Some(nick) = body.nickname {
        let nick = nick.trim().to_string();
        if nick.len() < 2 || nick.len() > 32 {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Nickname must be 2–32 characters." })))
                .into_response();
        }
        update.insert("nickname", &nick);
    }

    if let Some(vname) = body.venue_name {
        let vname = vname.trim().to_string();
        if vname.len() < 2 || vname.len() > 64 {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Venue name must be 2–64 characters." })))
                .into_response();
        }
        update.insert("venueName", &vname);
        // Keep nickname in sync so map/favourites display the venue name
        update.insert("nickname", &vname);
    }

    if let Some(age_val) = body.age {
        let age: i32 = match &age_val {
            serde_json::Value::Number(n) => n.as_i64().unwrap_or(0) as i32,
            serde_json::Value::String(s) => s.parse().unwrap_or(0),
            _ => 0,
        };
        if !(18..=120).contains(&age) {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Age must be 18-120." }))).into_response();
        }
        update.insert("age", age);
    }

    if let Some(sex) = body.sex {
        if !matches!(sex.as_str(), "m" | "f") {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": "sex must be 'm' or 'f'." }))).into_response();
        }
        update.insert("sex", sex);
    }

    if let Some(lang) = body.language {
        let lang = lang.trim().to_string();
        if !is_valid_language_code(&lang) {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid language code." }))).into_response();
        }
        update.insert("language", lang);
    }

    // Keys are NOT accepted here: the public key is fixed once set and only PUT /users/me/keys and the password
    // change (both through `key_unchanged_filter`) may write it. Unknown fields in the body are ignored.

    if update.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Nothing to update." }))).into_response();
    }

    if let Err(e) =
        state.db.collection::<Document>("users").update_one(doc! { "_id": oid }, doc! { "$set": update.clone() }).await
    {
        eprintln!("[users/me PUT] update: {e}");
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
    }

    // Keep location doc in sync
    let mut loc_update = doc! {};
    if let Ok(sex) = update.get_str("sex") {
        loc_update.insert("sex", sex);
    }
    if let Ok(nick) = update.get_str("nickname") {
        loc_update.insert("nickname", nick);
    }
    if let Ok(vname) = update.get_str("venueName") {
        loc_update.insert("venueName", vname);
    }
    if !loc_update.is_empty() {
        let _ = state
            .db
            .collection::<Document>("locations")
            .update_one(doc! { "userId": &claims.sub }, doc! { "$set": loc_update })
            .await;
    }

    Json(json!({ "ok": true })).into_response()
}

// ── DELETE /users/me ──────────────────────────────────────────────────────────

async fn cascade_delete_venue(db: &mongodb::Database, venue_id_str: &str) {
    let c_messages = db.collection::<Document>("messages");
    let c_favourites = db.collection::<Document>("favourites");
    let c_blocks = db.collection::<Document>("blocks");
    let c_users = db.collection::<Document>("users");
    let oid = match safe_object_id(venue_id_str) {
        Some(id) => id,
        None => return,
    };
    let _ = tokio::join!(
        c_messages.delete_many(doc! { "$or": [{ "fromUserId": venue_id_str }, { "toUserId": venue_id_str }] }),
        c_favourites
            .delete_many(doc! { "$or": [{ "ownerUserId": venue_id_str }, { "favouriteUserId": venue_id_str }] }),
        c_blocks.delete_many(doc! { "$or": [{ "blockerUserId": venue_id_str }, { "blockedUserId": venue_id_str }] }),
        c_users.delete_one(doc! { "_id": oid }),
    );
}

async fn delete_me(
    _svc: ServiceToken,
    RequireRegistered(claims): RequireRegistered,
    State(state): State<AppState>,
) -> impl IntoResponse {
    let oid = match safe_object_id(&claims.sub) {
        Some(id) => id,
        None => {
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    };
    let id = &claims.sub;

    if bbn_auth::roles::is_admin(&claims.role) {
        let admins = match state
            .db
            .collection::<Document>("users")
            .count_documents(doc! { "role": bbn_auth::roles::ADMIN })
            .await
        {
            Ok(n) => n,
            Err(e) => {
                eprintln!("[users/me DELETE] admin count: {e}");
                return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." })))
                    .into_response();
            }
        };
        if !may_delete_account(&claims.role, admins) {
            return (StatusCode::CONFLICT, Json(json!({ "error": "The last admin cannot delete the account: make another account admin first.", "code": "LAST_ADMIN" }))).into_response();
        }
    }

    // If this is a venue manager, cascade-delete all linked venues first.
    if bbn_auth::roles::is_venue_manager(&claims.role) {
        #[derive(Deserialize)]
        struct VenueIdDoc {
            #[serde(rename = "_id")]
            id: mongodb::bson::oid::ObjectId,
        }
        let venue_ids: Vec<String> = match state
            .db
            .collection::<VenueIdDoc>("users")
            .find(doc! { "accountType": "venue", "managerId": id })
            .projection(doc! { "_id": 1 })
            .await
        {
            Ok(cursor) => {
                cursor.try_collect::<Vec<_>>().await.unwrap_or_default().into_iter().map(|v| v.id.to_hex()).collect()
            }
            Err(e) => {
                eprintln!("[users/me DELETE] venue lookup: {e}");
                return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." })))
                    .into_response();
            }
        };
        for vid in venue_ids {
            cascade_delete_venue(&state.db, &vid).await;
        }
    }

    let c_users = state.db.collection::<Document>("users");
    let c_locs = state.db.collection::<Document>("locations");
    let c_messages = state.db.collection::<Document>("messages");
    let c_favourites = state.db.collection::<Document>("favourites");
    let (r1, r2, r3, r4) = tokio::join!(
        c_users.delete_one(doc! { "_id": oid }),
        c_locs.delete_one(doc! { "userId": id }),
        c_messages.delete_many(doc! { "$or": [{ "fromUserId": id }, { "toUserId": id }] }),
        c_favourites.delete_many(doc! { "$or": [{ "ownerUserId": id }, { "favouriteUserId": id }] }),
    );

    if r1.is_err() || r2.is_err() || r3.is_err() || r4.is_err() {
        eprintln!("[users/me DELETE] partial failure");
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
    }

    Json(json!({ "ok": true })).into_response()
}

// ── GET /users/search ─────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct SearchQuery {
    nickname: Option<String>,
    #[serde(rename = "ageMin")]
    age_min: Option<i32>,
    #[serde(rename = "ageMax")]
    age_max: Option<i32>,
    sex: Option<String>,
    online: Option<String>,
    #[serde(rename = "accountType")]
    account_type: Option<String>,
}

async fn search_users(
    _svc: ServiceToken,
    RequireRegistered(claims): RequireRegistered,
    State(state): State<AppState>,
    Query(q): Query<SearchQuery>,
) -> impl IntoResponse {
    let mut filter = doc! {};

    if let Some(nick) = q.nickname.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let esc = regex_escape(nick);
        filter.insert("nickname", doc! { "$regex": esc, "$options": "i" });
    }

    if let Some(sex) = &q.sex
        && matches!(sex.as_str(), "m" | "f")
    {
        filter.insert("sex", sex.as_str());
    }

    if let Some(at) = &q.account_type
        && matches!(at.as_str(), "user" | "venue")
    {
        filter.insert("accountType", at.as_str());
    }

    let mut age_filter = doc! {};
    if let Some(min) = q.age_min {
        age_filter.insert("$gte", min);
    }
    if let Some(max) = q.age_max {
        age_filter.insert("$lte", max);
    }
    if !age_filter.is_empty() {
        filter.insert("age", age_filter);
    }

    let users: Vec<SearchUserDoc> = match state
        .db
        .collection::<SearchUserDoc>("users")
        .find(filter)
        .projection(doc! { "nickname": 1, "age": 1, "sex": 1, "accountType": 1 })
        .limit(50)
        .await
    {
        Ok(c) => c.try_collect().await.unwrap_or_default(),
        Err(e) => {
            eprintln!("[users/search] {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    };

    if users.is_empty() {
        return Json(json!({ "users": [] })).into_response();
    }

    let user_ids: Vec<String> = users.iter().map(|u| u.id.to_hex()).collect();
    let online_set = common::activity::active_ids(&state.db, &user_ids).await;

    let mut results: Vec<_> = users
        .iter()
        .map(|u| {
            let uid = u.id.to_hex();
            let is_online = common::activity::is_online(&u.account_type, &uid, &claims.sub, &online_set);
            json!({
                "userId":      uid,
                "nickname":    u.nickname.as_deref(),
                "age":         u.age,
                "sex":         u.sex.as_deref(),
                "online":      is_online,
                "accountType": u.account_type,
            })
        })
        .collect();

    if let Some(ref online_filter) = q.online {
        results.retain(|r| {
            let is_online = r["online"].as_bool().unwrap_or(false);
            if online_filter == "yes" {
                is_online
            } else if online_filter == "no" {
                !is_online
            } else {
                true
            }
        });
    }

    Json(json!({ "users": results })).into_response()
}

// ── GET /users/:userId/profile ────────────────────────────────────────────────

async fn get_profile(
    _svc: ServiceToken,
    AuthToken(claims): AuthToken,
    State(state): State<AppState>,
    Path(user_id): Path<String>,
) -> impl IntoResponse {
    let oid = match safe_object_id(&user_id) {
        Some(id) => id,
        None => return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid userId." }))).into_response(),
    };

    // Block check — registered viewers only (guests cannot block or be blocked)
    // registered viewers except admins (as before: an admin sees profiles regardless of blocks)
    if bbn_auth::roles::is_registered(&claims.role) && !bbn_auth::roles::admin_may_act(&claims.role, claims.channel) {
        let viewer_id = &claims.sub;
        let target_id = &user_id;
        let block = match state
            .db
            .collection::<Document>("blocks")
            .find_one(doc! {
                "$or": [
                    { "blockerUserId": viewer_id, "blockedUserId": target_id },
                    { "blockerUserId": target_id, "blockedUserId": viewer_id },
                ],
            })
            .await
        {
            Ok(b) => b,
            Err(e) => {
                eprintln!("[users/profile GET] block check: {e}");
                return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." })))
                    .into_response();
            }
        };

        if let Some(ref b) = block {
            // Target blocked the viewer — 404 (no info leak)
            if b.get_str("blockerUserId").unwrap_or("") == target_id {
                return (StatusCode::NOT_FOUND, Json(json!({ "error": "User not found." }))).into_response();
            }
            // Viewer blocked the target — return profile with flag
            let user = match state.db.collection::<ProfileDoc>("users")
                .find_one(doc! { "_id": oid })
                .projection(doc! { "nickname": 1, "age": 1, "sex": 1, "publicKey": 1, "accountType": 1, "managerId": 1, "venueName": 1, "description": 1, "openingHours": 1, "locationType": 1, "address": 1, "canReceiveMessages": 1, "verifiedAt": 1, "_id": 0 })
                .await
            {
                Ok(Some(u)) => u,
                Ok(None)    => return (StatusCode::NOT_FOUND, Json(json!({ "error": "User not found." }))).into_response(),
                Err(e)      => { eprintln!("[users/profile GET] {e}"); return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response(); }
            };
            return Json(json!({
                "nickname":            user.nickname.as_deref(),
                "age":                 user.age,
                "sex":                 user.sex.as_deref(),
                "publicKey":           user.public_key.as_deref(),
                "accountType":         user.account_type,
                "managerId":           user.manager_id.as_deref(),
                "venueName":           user.venue_name.as_deref(),
                "description":         user.description.as_deref(),
                "openingHours":        user.opening_hours.as_deref(),
                "locationType":        user.location_type.as_deref(),
                "address":             user.address.as_deref(),
                "canReceiveMessages":  user.can_receive_messages.unwrap_or(true),
                "verified":            bbn_auth::verified::is_set(&user.verified_at),
                "blockedByViewer":     true,
            }))
            .into_response();
        }
    }

    let user = match state.db.collection::<ProfileDoc>("users")
        .find_one(doc! { "_id": oid })
        .projection(doc! { "nickname": 1, "age": 1, "sex": 1, "publicKey": 1, "accountType": 1, "managerId": 1, "venueName": 1, "description": 1, "openingHours": 1, "locationType": 1, "address": 1, "canReceiveMessages": 1, "verifiedAt": 1, "_id": 0 })
        .await
    {
        Ok(Some(u)) => u,
        Ok(None)    => return (StatusCode::NOT_FOUND, Json(json!({ "error": "User not found." }))).into_response(),
        Err(e)      => { eprintln!("[users/profile GET] {e}"); return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response(); }
    };

    Json(json!({
        "nickname":           user.nickname.as_deref(),
        "age":                user.age,
        "sex":                user.sex.as_deref(),
        "publicKey":          user.public_key.as_deref(),
        "accountType":        user.account_type,
        "managerId":          user.manager_id.as_deref(),
        "venueName":          user.venue_name.as_deref(),
        "description":        user.description.as_deref(),
        "openingHours":       user.opening_hours.as_deref(),
        "locationType":       user.location_type.as_deref(),
        "address":            user.address.as_deref(),
        "canReceiveMessages": user.can_receive_messages.unwrap_or(true),
        "verified":           bbn_auth::verified::is_set(&user.verified_at),
    }))
    .into_response()
}

// ── PUT /users/me/keys ────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct KeysBody {
    #[serde(rename = "publicKey")]
    public_key: Option<String>,
    #[serde(rename = "encryptedPrivateKey")]
    encrypted_private_key: Option<serde_json::Value>,
}

async fn put_keys(
    _svc: ServiceToken,
    RequireRegistered(claims): RequireRegistered,
    State(state): State<AppState>,
    Json(body): Json<KeysBody>,
) -> impl IntoResponse {
    let (Some(pk), Some(epk)) = (body.public_key, body.encrypted_private_key) else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "publicKey and encryptedPrivateKey required." })))
            .into_response();
    };
    let epk_bson = match mongodb::bson::to_bson(&epk) {
        Ok(b) => b,
        Err(_) => {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid encryptedPrivateKey." }))).into_response();
        }
    };

    let oid = match safe_object_id(&claims.sub) {
        Some(id) => id,
        None => {
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    };

    // The public key is fixed once set (contacts pin it). Setting it for the first time, or re-sending the same
    // key with a new wrapped private key, is allowed; any other key is refused.
    let filter = doc! { "$and": [ doc! { "_id": oid }, key_unchanged_filter(&pk) ] };
    match state
        .db
        .collection::<Document>("users")
        .update_one(filter, doc! { "$set": { "publicKey": pk, "encryptedPrivateKey": epk_bson } })
        .await
    {
        Ok(r) if r.matched_count == 1 => Json(json!({ "ok": true })).into_response(),
        Ok(_) => key_locked(),
        Err(e) => {
            eprintln!("[users/me/keys PUT] {e}");
            (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response()
        }
    }
}

// ── GET /users/me/keys ────────────────────────────────────────────────────────

async fn get_keys(
    _svc: ServiceToken,
    RequireRegistered(claims): RequireRegistered,
    State(state): State<AppState>,
) -> impl IntoResponse {
    let oid = match safe_object_id(&claims.sub) {
        Some(id) => id,
        None => {
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    };

    match state
        .db
        .collection::<Document>("users")
        .find_one(doc! { "_id": oid })
        .projection(doc! { "publicKey": 1, "encryptedPrivateKey": 1, "_id": 0 })
        .await
    {
        Ok(Some(d)) => {
            let pk: Option<&str> = d.get_str("publicKey").ok();
            let epk: Option<serde_json::Value> =
                d.get("encryptedPrivateKey").and_then(|b| mongodb::bson::from_bson(b.clone()).ok());
            Json(json!({ "publicKey": pk, "encryptedPrivateKey": epk })).into_response()
        }
        Ok(None) => (StatusCode::NOT_FOUND, Json(json!({ "error": "User not found." }))).into_response(),
        Err(e) => {
            eprintln!("[users/me/keys GET] {e}");
            (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response()
        }
    }
}

// ── GET /users/me/preferences ────────────────────────────────────────────────

async fn get_preferences(
    _svc: ServiceToken,
    RequireRegistered(claims): RequireRegistered,
    State(state): State<AppState>,
) -> impl IntoResponse {
    let oid = match safe_object_id(&claims.sub) {
        Some(id) => id,
        None => return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid user id." }))).into_response(),
    };

    let user: Option<Document> = match state
        .db
        .collection::<Document>("users")
        .find_one(doc! { "_id": oid })
        .projection(doc! { "preferences": 1 })
        .await
    {
        Ok(u) => u,
        Err(e) => {
            eprintln!("[users/me/preferences GET] {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    };

    let prefs = user.as_ref().and_then(|d| d.get_document("preferences").ok());
    let map_zoom = prefs.and_then(|p| p.get_i32("mapZoom").ok()).unwrap_or(17);
    let show_fav_pins = prefs.and_then(|p| p.get_bool("showFavPins").ok()).unwrap_or(true);

    Json(json!({ "mapZoom": map_zoom, "showFavPins": show_fav_pins })).into_response()
}

// ── PUT /users/me/preferences ────────────────────────────────────────────────

#[derive(Deserialize)]
struct PreferencesBody {
    #[serde(rename = "mapZoom")]
    map_zoom: Option<serde_json::Value>,
    #[serde(rename = "showFavPins")]
    show_fav_pins: Option<bool>,
}

async fn put_preferences(
    _svc: ServiceToken,
    RequireRegistered(claims): RequireRegistered,
    State(state): State<AppState>,
    Json(body): Json<PreferencesBody>,
) -> impl IntoResponse {
    let oid = match safe_object_id(&claims.sub) {
        Some(id) => id,
        None => return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid user id." }))).into_response(),
    };

    let mut update = doc! {};

    if let Some(zoom_val) = body.map_zoom {
        let zoom: i32 = match &zoom_val {
            serde_json::Value::Number(n) => n.as_i64().unwrap_or(17) as i32,
            serde_json::Value::String(s) => s.parse().unwrap_or(17),
            _ => 17,
        };
        if !(1..=19).contains(&zoom) {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": "mapZoom must be 1–19." }))).into_response();
        }
        update.insert("preferences.mapZoom", zoom);
    }

    if let Some(show) = body.show_fav_pins {
        update.insert("preferences.showFavPins", show);
    }

    if update.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Nothing to update." }))).into_response();
    }

    match state.db.collection::<Document>("users").update_one(doc! { "_id": oid }, doc! { "$set": update }).await {
        Ok(_) => Json(json!({ "ok": true })).into_response(),
        Err(e) => {
            eprintln!("[users/me/preferences PUT] {e}");
            (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response()
        }
    }
}

// ── GET /admin/users ──────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct AdminSearchQuery {
    q: Option<String>,
    by: Option<String>,
    #[serde(rename = "accountType")]
    account_type: Option<String>,
}

async fn admin_get_users(
    _svc: ServiceToken,
    AuthToken(claims): AuthToken,
    State(state): State<AppState>,
    Query(q): Query<AdminSearchQuery>,
) -> impl IntoResponse {
    if !bbn_auth::roles::admin_may_act(&claims.role, claims.channel) {
        return (StatusCode::FORBIDDEN, Json(json!({ "error": "Admin access required.", "code": "ADMIN_REQUIRED" })))
            .into_response();
    }

    let mut filter = doc! {};
    if let Some(ref query_str) = q.q {
        let trimmed = query_str.trim();
        if !trimmed.is_empty() {
            match q.by.as_deref() {
                Some("id") => match safe_object_id(trimmed) {
                    Some(oid) => {
                        filter.insert("_id", oid);
                    }
                    None => return Json(json!({ "users": [] })).into_response(),
                },
                Some("role") => {
                    filter.insert("role", trimmed);
                }
                _ => {
                    let esc = regex_escape(trimmed);
                    filter.insert("nickname", doc! { "$regex": esc, "$options": "i" });
                }
            }
        }
    }

    if let Some(at) = &q.account_type
        && matches!(at.as_str(), "user" | "venue")
    {
        filter.insert("accountType", at.as_str());
    }

    let users: Vec<AdminUserDoc> = match state
        .db
        .collection::<AdminUserDoc>("users")
        .find(filter)
        .projection(doc! { "passwordHash": 0, "publicKey": 0, "encryptedPrivateKey": 0 })
        .limit(50)
        .await
    {
        Ok(c) => c.try_collect().await.unwrap_or_default(),
        Err(e) => {
            eprintln!("[admin/users GET] {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    };

    if users.is_empty() {
        return Json(json!({ "users": [] })).into_response();
    }

    let user_ids: Vec<String> = users.iter().map(|u| u.id.to_hex()).collect();
    let online_set = common::activity::active_ids(&state.db, &user_ids).await;

    let result: Vec<_> = users
        .iter()
        .map(|u| {
            let uid = u.id.to_hex();
            let is_online = common::activity::is_online(&u.account_type, &uid, &claims.sub, &online_set);
            json!({
                "userId":       uid,
                "nickname":     u.nickname.as_deref(),
                "age":          u.age,
                "sex":          u.sex.as_deref(),
                "tier":         u.tier.as_deref().unwrap_or("regular"),
                "role":         u.role.as_deref().unwrap_or(bbn_auth::roles::USER),
                "tokenVersion": u.token_version.unwrap_or(0),
                "accountType":  u.account_type,
                "managerId":    u.manager_id.as_deref(),
                "online":       is_online,
                "createdAt":    u.created_at.and_then(|d| d.try_to_rfc3339_string().ok()),
                "apiAccess":    u.api_access == Some(true),
                "verified":     bbn_auth::verified::is_set_value(u.verified_at.as_ref()),
            })
        })
        .collect();

    Json(json!({ "users": result })).into_response()
}

// ── GET /admin/config ─────────────────────────────────────────────────────────

async fn admin_get_config(
    _svc: ServiceToken,
    AuthToken(claims): AuthToken,
    State(state): State<AppState>,
) -> impl IntoResponse {
    if !bbn_auth::roles::admin_may_act(&claims.role, claims.channel) {
        return (StatusCode::FORBIDDEN, Json(json!({ "error": "Admin access required.", "code": "ADMIN_REQUIRED" })))
            .into_response();
    }
    Json(json!({ "selfPromotionGuard": state.self_promotion_guard })).into_response()
}

// ── Admin settings (admin_settings collection) ────────────────────────────────

#[derive(Deserialize, Serialize)]
struct AdminSettingDoc {
    key: String,
    value: i64,
    section: String,
    label: String,
    description: String,
    #[serde(rename = "restartRequired")]
    restart_required: bool,
}

/// Ensure the `meta_settings` unique index and seed default settings.
/// Idempotent ($setOnInsert only; never overwrites existing docs) and non-fatal.
async fn seed_default_settings(db: &Database) {
    let col = db.collection::<Document>("meta_settings");
    if let Err(e) = col
        .create_index(
            IndexModel::builder().keys(doc! { "key": 1 }).options(IndexOptions::builder().unique(true).build()).build(),
        )
        .await
    {
        eprintln!("[users] meta_settings index: {e}");
    }

    // (key, value, section, label, description, restart_required)
    let seeds: &[(&str, i64, &str, &str, &str, bool)] = &[
        (
            "login_rate_max",
            10,
            "rate_limits",
            "Login: max requests",
            "Maximum login attempts per window (per IP).",
            false,
        ),
        (
            "login_rate_window_secs",
            900,
            "rate_limits",
            "Login: window (s)",
            "Window size in seconds for login rate limiter.",
            false,
        ),
        (
            "register_rate_max",
            5,
            "rate_limits",
            "Register: max requests",
            "Maximum registration attempts per window (per IP).",
            false,
        ),
        (
            "register_rate_window_secs",
            3600,
            "rate_limits",
            "Register: window (s)",
            "Window size in seconds for register rate limiter.",
            false,
        ),
        (
            "verify_rate_max",
            60,
            "rate_limits",
            "Verification: max requests",
            "Maximum live human check requests per window (per IP); one check is two requests. Default 60 (30 tries per hour); raise it while testing.",
            false,
        ),
        (
            "verify_rate_window_secs",
            3600,
            "rate_limits",
            "Verification: window (s)",
            "Window size in seconds for the live human check limiter.",
            false,
        ),
        (
            "api_rate_max",
            120,
            "rate_limits",
            "API: max requests",
            "Maximum general API requests per window (per IP).",
            false,
        ),
        (
            "api_rate_window_secs",
            60,
            "rate_limits",
            "API: window (s)",
            "Window size in seconds for general API rate limiter.",
            false,
        ),
        (
            "guest_rate_max",
            40,
            "rate_limits",
            "Guest session: max requests",
            "Maximum guest-session creations per window (per IP).",
            false,
        ),
        (
            "guest_rate_window_secs",
            3600,
            "rate_limits",
            "Guest session: window (s)",
            "Window size in seconds for guest rate limiter.",
            false,
        ),
        (
            "msg_ip_rate_max",
            30,
            "rate_limits",
            "Msg send: max (per IP)",
            "Maximum message-send requests per window at the gateway (per IP).",
            false,
        ),
        (
            "msg_ip_rate_window_secs",
            60,
            "rate_limits",
            "Msg send: window (s)",
            "Window size in seconds for gateway message-send rate limiter.",
            false,
        ),
        (
            "msg_user_rate_max",
            10,
            "rate_limits",
            "Msg send: max (per user)",
            "Maximum message sends per window per authenticated user.",
            false,
        ),
        (
            "msg_user_rate_window_secs",
            10,
            "rate_limits",
            "Msg send: user window (s)",
            "Window size in seconds for per-user message-send rate limiter.",
            false,
        ),
        (
            "jwt_user_ttl_secs",
            86400,
            "auth",
            "User JWT TTL (s)",
            "Lifetime of issued user JWTs in seconds. Default: 86 400 (24 h).",
            false,
        ),
        (
            "jwt_api_ttl_secs",
            3600,
            "auth",
            "Script (API) token lifetime (s)",
            "Lifetime of tokens issued to scripts with API access, in seconds. Default: 3600 (1 h). Allowed: 60 and up (cut to the maximum).",
            false,
        ),
        (
            "message_ttl_ms",
            14400000,
            "messages",
            "Message TTL (ms)",
            "Time before stored messages are auto-deleted. Default: 4 h.",
            false,
        ),
        (
            "message_max_chars",
            4096,
            "messages",
            "Message max length (chars)",
            "Maximum length of the E2EE ciphertext string per message.",
            false,
        ),
        (
            "http_body_limit_bytes",
            65536,
            "requests",
            "HTTP body limit (bytes)",
            "Maximum allowed request body size at the gateway. Requires restart.",
            true,
        ),
        (
            "lock_inactivity_secs",
            900,
            "security",
            "Auto-lock: inactivity (s)",
            "Seconds without any activity before the encryption key is locked and the unlock dialog appears. Default: 900 (15 min). Allowed: 10-86400.",
            false,
        ),
        (
            "lock_hidden_secs",
            300,
            "security",
            "Auto-lock: tab hidden (s)",
            "Seconds after the tab or app is hidden (tab switch, screen off) before the encryption key is locked. Default: 300 (5 min). Allowed: 10-86400.",
            false,
        ),
        (
            "ip_location_fallback",
            1,
            "security",
            "IP-based location fallback",
            "1 = when the browser cannot give a position (no permission or no location service), the visitor's approximate position is looked up from their IP address with a third-party service (ipwho.org, iplocate.io or api.ipapi.is, one at a time, in random order). 0 = no third-party service is ever called: such users send no position and are not shown on the map. Default: 1 (on).",
            false,
        ),
        (
            "meet_max_targets",
            5,
            "meeting",
            "Max tracked people per user",
            "Upper limit of favourites a user can track at once with the compass (distance pill on the map). It is only a maximum: users track nobody until they choose to, and one person is enough to use the tracker. Default: 5. Allowed: 1-50.",
            false,
        ),
    ];

    for (key, value, section, label, description, restart_required) in seeds {
        if let Err(e) = col
            .update_one(
                doc! { "key": *key },
                // The value is only written when the setting is first created, so values
                // edited by an admin are never touched. Section, label, description and
                // the restart flag follow the code, so wording changes reach existing databases.
                doc! {
                    "$setOnInsert": doc! { "key": *key, "value": *value },
                    "$set": doc! {
                        "section":         *section,
                        "label":           *label,
                        "description":     *description,
                        "restartRequired": *restart_required,
                    },
                },
            )
            .upsert(true)
            .await
        {
            eprintln!("[users] seed setting '{key}': {e}");
        }
    }
}

/// Read one admin setting value from the collection (returns default on any error).
async fn read_setting(db: &Database, key: &str, default: i64) -> i64 {
    db.collection::<Document>("meta_settings")
        .find_one(doc! { "key": key })
        .await
        .ok()
        .flatten()
        .and_then(|d| d.get_i64("value").ok())
        .unwrap_or(default)
}

/// Read all admin settings and return them as a flat JSON object `{ key: value }`.
async fn load_all_settings_flat(db: &Database) -> serde_json::Value {
    let cursor = db.collection::<AdminSettingDoc>("meta_settings").find(doc! {}).await;
    let mut map = serde_json::Map::new();
    if let Ok(cursor) = cursor
        && let Ok(docs) = cursor.try_collect::<Vec<_>>().await
    {
        for d in docs {
            map.insert(d.key, serde_json::Value::Number(serde_json::Number::from(d.value)));
        }
    }
    serde_json::Value::Object(map)
}

/// GET /admin/settings — returns all admin settings (admin auth).
async fn admin_get_settings(
    _svc: ServiceToken,
    AuthToken(claims): AuthToken,
    State(state): State<AppState>,
) -> impl IntoResponse {
    if !bbn_auth::roles::admin_may_act(&claims.role, claims.channel) {
        return (StatusCode::FORBIDDEN, Json(json!({ "error": "Admin access required.", "code": "ADMIN_REQUIRED" })))
            .into_response();
    }
    let cursor = state.db.collection::<AdminSettingDoc>("meta_settings").find(doc! {}).await;
    match cursor {
        Ok(c) => match c.try_collect::<Vec<_>>().await {
            Ok(docs) => Json(json!({ "settings": docs })).into_response(),
            Err(e) => {
                eprintln!("[admin/settings GET] collect: {e}");
                (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response()
            }
        },
        Err(e) => {
            eprintln!("[admin/settings GET] find: {e}");
            (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response()
        }
    }
}

#[derive(Deserialize)]
struct SettingValueBody {
    value: i64,
}

/// PUT /admin/settings/:key — update one admin setting (admin auth).
async fn admin_put_setting(
    _svc: ServiceToken,
    AuthToken(claims): AuthToken,
    State(state): State<AppState>,
    Path(key): Path<String>,
    Json(body): Json<SettingValueBody>,
) -> impl IntoResponse {
    if !bbn_auth::roles::admin_may_act(&claims.role, claims.channel) {
        return (StatusCode::FORBIDDEN, Json(json!({ "error": "Admin access required.", "code": "ADMIN_REQUIRED" })))
            .into_response();
    }
    if body.value < 0 {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "value must be non-negative." }))).into_response();
    }
    if key == "ip_location_fallback" && !matches!(body.value, 0 | 1) {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "ip_location_fallback must be 0 (off) or 1 (on)." })))
            .into_response();
    }
    if key == "meet_max_targets" && !(MEET_MAX_MIN..=MEET_MAX_MAX).contains(&body.value) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": format!("Max tracked people must be between {MEET_MAX_MIN} and {MEET_MAX_MAX}."),
            })),
        )
            .into_response();
    }
    if key.starts_with("lock_") && !(LOCK_SECS_MIN..=LOCK_SECS_MAX).contains(&body.value) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": format!("Lock timeouts must be between {LOCK_SECS_MIN} and {LOCK_SECS_MAX} seconds."),
            })),
        )
            .into_response();
    }
    if key == bbn_auth::session_slots::API_TTL_KEY
        && !(i64::try_from(bbn_auth::session_slots::API_TTL_MIN_SECS).unwrap_or(i64::MAX)
            ..=i64::try_from(bbn_auth::MAX_USER_TOKEN_TTL_SECS).unwrap_or(i64::MAX))
            .contains(&body.value)
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": format!(
                    "The script token lifetime must be between {} and {} seconds.",
                    bbn_auth::session_slots::API_TTL_MIN_SECS,
                    bbn_auth::MAX_USER_TOKEN_TTL_SECS
                ),
            })),
        )
            .into_response();
    }
    // Only allow updating keys that exist in the collection (reject unknown keys).
    let col = state.db.collection::<Document>("meta_settings");
    let exists = col.find_one(doc! { "key": &key }).await.ok().flatten().is_some();
    if !exists {
        return (StatusCode::NOT_FOUND, Json(json!({ "error": "Unknown setting key." }))).into_response();
    }
    match col.update_one(doc! { "key": &key }, doc! { "$set": { "value": body.value } }).await {
        Ok(_) => Json(json!({ "ok": true })).into_response(),
        Err(e) => {
            eprintln!("[admin/settings PUT] {e}");
            (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response()
        }
    }
}

const LOCK_SECS_MIN: i64 = 10;
const LOCK_SECS_MAX: i64 = 86_400;
const MEET_MAX_MIN: i64 = 1;
const MEET_MAX_MAX: i64 = 50;

/// GET /config/client — the few settings the browser needs, readable without
/// login (service token only; the gateway exposes it as /api/config/client).
async fn client_config(_svc: ServiceToken, State(state): State<AppState>) -> impl IntoResponse {
    let inactivity = read_setting(&state.db, "lock_inactivity_secs", 900).await.clamp(LOCK_SECS_MIN, LOCK_SECS_MAX);
    let hidden = read_setting(&state.db, "lock_hidden_secs", 300).await.clamp(LOCK_SECS_MIN, LOCK_SECS_MAX);
    let meet_max = read_setting(&state.db, "meet_max_targets", 5).await.clamp(MEET_MAX_MIN, MEET_MAX_MAX);
    // Anything but an explicit 0 means on (the default), so a missing or odd value never switches it off by accident.
    let ip_fallback = read_setting(&state.db, "ip_location_fallback", 1).await != 0;
    Json(json!({ "lockInactivitySecs": inactivity, "lockHiddenSecs": hidden, "meetMaxTargets": meet_max, "ipLocationFallback": ip_fallback })).into_response()
}

/// GET /internal/settings — returns all admin settings as flat JSON (service token auth).
async fn internal_get_settings(svc: ServiceToken, State(state): State<AppState>) -> impl IntoResponse {
    // Only the gateway reads these (it applies the rate limits); it must not hand them to a user's request.
    if let Err(r) = svc.require_caller(&["gateway"]) {
        return r.into_response();
    }
    Json(load_all_settings_flat(&state.db).await).into_response()
}

// ── PATCH /admin/users/:id/tier ───────────────────────────────────────────────

#[derive(Deserialize)]
struct TierBody {
    tier: Option<String>,
}

async fn admin_patch_tier(
    _svc: ServiceToken,
    AuthToken(claims): AuthToken,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<TierBody>,
) -> impl IntoResponse {
    if !bbn_auth::roles::admin_may_act(&claims.role, claims.channel) {
        return (StatusCode::FORBIDDEN, Json(json!({ "error": "Admin access required.", "code": "ADMIN_REQUIRED" })))
            .into_response();
    }

    if self_change_forbidden(state.self_promotion_guard, &claims.sub, &id) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "Cannot modify your own tier.", "code": "SELF_MODIFICATION_FORBIDDEN" })),
        )
            .into_response();
    }

    let oid = match safe_object_id(&id) {
        Some(o) => o,
        None => return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid userId." }))).into_response(),
    };

    let tier = match body.tier {
        Some(t) if !t.is_empty() && t.len() <= 64 => t,
        _ => return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Valid tier name required." }))).into_response(),
    };

    let result = match state
        .db
        .collection::<TvDoc>("users")
        .find_one_and_update(doc! { "_id": oid }, doc! { "$set": { "tier": &tier }, "$inc": { "tokenVersion": 1 } })
        .return_document(ReturnDocument::After)
        .projection(doc! { "tokenVersion": 1 })
        .await
    {
        Ok(Some(u)) => u,
        Ok(None) => return (StatusCode::NOT_FOUND, Json(json!({ "error": "User not found." }))).into_response(),
        Err(e) => {
            eprintln!("[admin/tier PATCH] {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    };

    // Reset withinRange for all favourites involving this user so range-sync
    // recalculates with the new tier's radius on the next location push.
    let _ = state
        .db
        .collection::<Document>("favourites")
        .update_many(
            doc! { "$or": [{ "ownerUserId": &id }, { "favouriteUserId": &id }] },
            doc! { "$unset": { "withinRange": "" } },
        )
        .await;

    Json(json!({ "ok": true, "tokenVersion": result.token_version.unwrap_or(0) })).into_response()
}

// ── PATCH /admin/users/:id/role ───────────────────────────────────────────────

#[derive(Deserialize)]
struct RoleBody {
    role: Option<String>,
}

async fn admin_patch_role(
    _svc: ServiceToken,
    AuthToken(claims): AuthToken,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<RoleBody>,
) -> impl IntoResponse {
    if !bbn_auth::roles::admin_may_act(&claims.role, claims.channel) {
        return (StatusCode::FORBIDDEN, Json(json!({ "error": "Admin access required.", "code": "ADMIN_REQUIRED" })))
            .into_response();
    }

    if self_change_forbidden(state.self_promotion_guard, &claims.sub, &id) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "Cannot modify your own role.", "code": "SELF_MODIFICATION_FORBIDDEN" })),
        )
            .into_response();
    }

    let oid = match safe_object_id(&id) {
        Some(o) => o,
        None => return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid userId." }))).into_response(),
    };

    let role = match body.role.as_deref() {
        Some(r) if bbn_auth::roles::is_assignable(r) => body.role.unwrap(),
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "role must be 'user', 'admin', 'venue_manager'." })),
            )
                .into_response();
        }
    };

    let result = match state
        .db
        .collection::<TvDoc>("users")
        .find_one_and_update(doc! { "_id": oid }, doc! { "$set": { "role": &role }, "$inc": { "tokenVersion": 1 } })
        .return_document(ReturnDocument::After)
        .projection(doc! { "tokenVersion": 1 })
        .await
    {
        Ok(Some(u)) => u,
        Ok(None) => return (StatusCode::NOT_FOUND, Json(json!({ "error": "User not found." }))).into_response(),
        Err(e) => {
            eprintln!("[admin/role PATCH] {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    };

    Json(json!({ "ok": true, "tokenVersion": result.token_version.unwrap_or(0) })).into_response()
}

// ── PATCH /admin/users/:id/api-access ─────────────────────────────────────────
//
// The API grant (`users.apiAccess`) lets an account use the API from scripts (the `api` channel), whatever its role.
// Only an admin sets it, through the website. It may be set only on a registered AND verified account; clearing is
// always allowed and needs no session clean-up: every api-channel request checks the grant again (authority), so a
// cleared grant ends the account's script sessions at their next request and leaves its website sessions alone. An
// admin may flag their own account: that promotes nobody, so the self-modification guard does not apply here.

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApiAccessBody {
    #[serde(rename = "apiAccess")]
    api_access: bool,
}

async fn admin_patch_api_access(
    _svc: ServiceToken,
    AuthToken(claims): AuthToken,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<ApiAccessBody>,
) -> impl IntoResponse {
    if !bbn_auth::roles::admin_may_act(&claims.role, claims.channel) {
        return (StatusCode::FORBIDDEN, Json(json!({ "error": "Admin access required.", "code": "ADMIN_REQUIRED" })))
            .into_response();
    }
    let Some(oid) = safe_object_id(&id) else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid userId." }))).into_response();
    };
    let filter = if body.api_access {
        // Set: the account must exist, be registered and be verified, all in the one write (no gap between check and set).
        let mut f = bbn_auth::verified::verified_filter(oid);
        f.insert("role", doc! { "$in": bbn_auth::roles::ASSIGNABLE.to_vec() });
        f
    } else {
        doc! { "_id": oid }
    };
    // Set: a pipeline update that stamps `apiGrantedAt` on the false-to-true transition only (so a token issued under
    // an earlier grant is not revived by setting it again); clear: just the flag.
    let users = state.db.collection::<mongodb::bson::Document>("users");
    let result = if body.api_access {
        users.update_one(filter, bbn_auth::api_access::set_grant_pipeline()).await
    } else {
        users.update_one(filter, doc! { "$set": { bbn_auth::api_access::FIELD: false } }).await
    };
    match result {
        Ok(r) if r.matched_count == 1 => Json(json!({ "ok": true, "apiAccess": body.api_access })).into_response(),
        Ok(_) if body.api_access => match bbn_auth::verified::is_verified(&state.db, oid).await {
            Ok(false) => (StatusCode::CONFLICT, Json(json!({ "error": "This account is not verified. It must pass the camera check before it can have API access.", "code": bbn_auth::verified::ACCOUNT_NOT_VERIFIED }))).into_response(),
            Ok(true) => (StatusCode::CONFLICT, Json(json!({ "error": "This account cannot have API access.", "code": "API_ACCESS_NOT_ALLOWED" }))).into_response(),
            Err(e) => { eprintln!("[admin/api-access] verified lookup: {e}"); (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response() }
        },
        Ok(_) => (StatusCode::NOT_FOUND, Json(json!({ "error": "User not found." }))).into_response(),
        Err(e) => {
            eprintln!("[admin/api-access PATCH] {e}");
            (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response()
        }
    }
}

// ── POST /users/me/signout-all and POST /admin/users/:id/signout ──────────────
//
// Bumping the token version invalidates every token of the account at once (every device, every browser). The
// user does it for themselves; an admin can do it for anybody (for example after a lost device or abuse). An admin
// signing out their own account is allowed: it promotes nobody.

async fn bump_token_version(
    state: &AppState,
    oid: mongodb::bson::oid::ObjectId,
    who: &str,
) -> axum::response::Response {
    match state
        .db
        .collection::<TvDoc>("users")
        .find_one_and_update(doc! { "_id": oid }, doc! { "$inc": { "tokenVersion": 1 } })
        .projection(doc! { "tokenVersion": 1 })
        .await
    {
        Ok(Some(_)) => Json(json!({ "ok": true })).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, Json(json!({ "error": "User not found." }))).into_response(),
        Err(e) => {
            eprintln!("[{who} signout] {e}");
            (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response()
        }
    }
}

async fn signout_all_me(
    _svc: ServiceToken,
    RequireRegistered(claims): RequireRegistered,
    State(state): State<AppState>,
) -> impl IntoResponse {
    let Some(oid) = safe_object_id(&claims.sub) else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid userId." }))).into_response();
    };
    bump_token_version(&state, oid, "me").await
}

async fn admin_signout_user(
    _svc: ServiceToken,
    AuthToken(claims): AuthToken,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    if !bbn_auth::roles::admin_may_act(&claims.role, claims.channel) {
        return (StatusCode::FORBIDDEN, Json(json!({ "error": "Admin access required.", "code": "ADMIN_REQUIRED" })))
            .into_response();
    }
    let Some(oid) = safe_object_id(&id) else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid userId." }))).into_response();
    };
    bump_token_version(&state, oid, "admin").await
}

// ── PATCH /admin/users/:id ────────────────────────────────────────────────────
// Atomically update tier and/or role in one request. When an admin patches their
// own account a fresh JWT is returned so their session stays valid.

#[derive(Deserialize)]
struct AdminPatchBody {
    tier: Option<String>,
    role: Option<String>,
}

async fn admin_patch_user(
    _svc: ServiceToken,
    AuthToken(claims): AuthToken,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<AdminPatchBody>,
) -> impl IntoResponse {
    if !bbn_auth::roles::admin_may_act(&claims.role, claims.channel) {
        return (StatusCode::FORBIDDEN, Json(json!({ "error": "Admin access required.", "code": "ADMIN_REQUIRED" })))
            .into_response();
    }
    if self_change_forbidden(state.self_promotion_guard, &claims.sub, &id) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "Cannot modify your own tier or role.", "code": "SELF_MODIFICATION_FORBIDDEN" })),
        )
            .into_response();
    }

    let oid = match safe_object_id(&id) {
        Some(o) => o,
        None => return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid userId." }))).into_response(),
    };

    let mut set_doc = Document::new();
    if let Some(ref tier) = body.tier {
        if tier.is_empty() || tier.len() > 64 {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Valid tier name required." }))).into_response();
        }
        set_doc.insert("tier", tier.as_str());
    }
    if let Some(ref role) = body.role {
        match role.as_str() {
            r if bbn_auth::roles::is_assignable(r) => {
                set_doc.insert("role", role.as_str());
            }
            _ => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "role must be 'user', 'admin', 'venue_manager'." })),
                )
                    .into_response();
            }
        }
    }
    if set_doc.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "No changes provided." }))).into_response();
    }

    let result = match state
        .db
        .collection::<TvDoc>("users")
        .find_one_and_update(doc! { "_id": oid }, doc! { "$set": set_doc, "$inc": { "tokenVersion": 1 } })
        .return_document(ReturnDocument::After)
        .projection(doc! { "tokenVersion": 1 })
        .await
    {
        Ok(Some(u)) => u,
        Ok(None) => return (StatusCode::NOT_FOUND, Json(json!({ "error": "User not found." }))).into_response(),
        Err(e) => {
            eprintln!("[admin/users PATCH] {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    };

    let tv = result.token_version.unwrap_or(0).max(0) as u32;

    // Reset withinRange for all favourites so range-sync recalculates with the new tier.
    if body.tier.is_some() {
        let _ = state
            .db
            .collection::<Document>("favourites")
            .update_many(
                doc! { "$or": [{ "ownerUserId": &id }, { "favouriteUserId": &id }] },
                doc! { "$unset": { "withinRange": "" } },
            )
            .await;
    }

    // Only the authority issues tokens. An admin who changes their OWN tier or role is signed out (the token
    // version moved) and logs in again; no token is returned from here.
    Json(json!({ "ok": true, "tokenVersion": tv })).into_response()
}

// ── PATCH /admin/venues/:id/manager ──────────────────────────────────────────

#[derive(Deserialize)]
struct ReassignManagerBody {
    #[serde(rename = "newManagerId")]
    new_manager_id: Option<String>,
}

#[derive(Deserialize)]
struct RoleOnlyDoc {
    role: Option<String>,
}

async fn admin_patch_venue_manager(
    _svc: ServiceToken,
    AuthToken(claims): AuthToken,
    State(state): State<AppState>,
    Path(venue_id): Path<String>,
    Json(body): Json<ReassignManagerBody>,
) -> impl IntoResponse {
    if !bbn_auth::roles::admin_may_act(&claims.role, claims.channel) {
        return (StatusCode::FORBIDDEN, Json(json!({ "error": "Admin access required.", "code": "ADMIN_REQUIRED" })))
            .into_response();
    }

    let venue_oid = match safe_object_id(&venue_id) {
        Some(o) => o,
        None => return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid venue id." }))).into_response(),
    };

    let new_manager_id = match body.new_manager_id.as_deref().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        Some(id) => id.to_string(),
        None => {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": "newManagerId is required." }))).into_response();
        }
    };

    let manager_oid = match safe_object_id(&new_manager_id) {
        Some(o) => o,
        None => return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid newManagerId." }))).into_response(),
    };

    // Verify new manager exists and has the venue_manager role.
    let manager_doc = match state
        .db
        .collection::<RoleOnlyDoc>("users")
        .find_one(doc! { "_id": manager_oid })
        .projection(doc! { "role": 1 })
        .await
    {
        Ok(Some(u)) => u,
        Ok(None) => {
            return (StatusCode::NOT_FOUND, Json(json!({ "error": "New manager account not found." }))).into_response();
        }
        Err(e) => {
            eprintln!("[admin/venues PATCH manager] manager lookup: {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    };
    if !manager_doc.role.as_deref().is_some_and(bbn_auth::roles::is_venue_manager) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Target account does not have the venue_manager role." })),
        )
            .into_response();
    }

    // The new manager may not end up with more than the limit (the venue being moved does not count).
    match count_manager_venues(&state.db, &new_manager_id, Some(venue_oid)).await {
        Ok(n) if venue_limit_reached(n) => {
            return (StatusCode::CONFLICT, Json(json!({ "error": "Venue limit reached.", "code": "VENUE_LIMIT" })))
                .into_response();
        }
        Ok(_) => {}
        Err(e) => {
            eprintln!("[admin/venues PATCH manager] count: {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    }

    // Verify venue exists.
    match state
        .db
        .collection::<Document>("users")
        .update_one(
            doc! { "_id": venue_oid, "accountType": "venue" },
            doc! { "$set": { "managerId": &new_manager_id } },
        )
        .await
    {
        Ok(r) if r.matched_count == 0 => {
            return (StatusCode::NOT_FOUND, Json(json!({ "error": "Venue not found." }))).into_response();
        }
        Ok(_) => {}
        Err(e) => {
            eprintln!("[admin/venues PATCH manager] update: {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    }

    Json(json!({ "ok": true })).into_response()
}

// ── Manager venue endpoints ───────────────────────────────────────────────────

/// How many venues one venue manager may manage at most (owner decision, 2026-12-04).
const MAX_VENUES_PER_MANAGER: u64 = 10;

// Length limits of a venue's free texts (in characters, after trimming); the venue form uses the same numbers.
const VENUE_DESCRIPTION_MAX: usize = 500;
const VENUE_HOURS_MAX: usize = 128;
const VENUE_ADDRESS_MAX: usize = 128;
const VENUE_TYPE_MAX: usize = 64;

/// The trimmed text, or the refusal when it is longer than `max` characters.
#[expect(clippy::result_large_err, reason = "the refusal is the ready HTTP response")]
fn venue_text(value: &str, max: usize, field: &str) -> Result<String, axum::response::Response> {
    let v = value.trim();
    if v.chars().count() > max {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("{field} must be at most {max} characters.") })),
        )
            .into_response());
    }
    Ok(v.to_string())
}

/// Does a manager who already manages `existing` venues have to be refused one more?
fn venue_limit_reached(existing: u64) -> bool {
    existing >= MAX_VENUES_PER_MANAGER
}

/// How many venues does this manager manage (not counting `except`, the venue about to be moved)? The ONE count
/// behind the limit: creating a venue and reassigning one both ask it.
async fn count_manager_venues(
    db: &mongodb::Database,
    manager_id: &str,
    except: Option<mongodb::bson::oid::ObjectId>,
) -> Result<u64, mongodb::error::Error> {
    let mut filter = doc! { "accountType": "venue", "managerId": manager_id };
    if let Some(id) = except {
        filter.insert("_id", doc! { "$ne": id });
    }
    db.collection::<Document>("users").count_documents(filter).await
}

#[derive(Deserialize)]
struct VenueCreateBody {
    #[serde(rename = "venueName")]
    venue_name: Option<String>,
    address: Option<String>,
    #[serde(rename = "fixedLat")]
    fixed_lat: Option<f64>,
    #[serde(rename = "fixedLon")]
    fixed_lon: Option<f64>,
}

#[derive(Deserialize)]
struct VenueUpdateBody {
    description: Option<String>,
    #[serde(rename = "openingHours")]
    opening_hours: Option<String>,
    #[serde(rename = "locationType")]
    location_type: Option<String>,
    #[serde(rename = "canReceiveMessages")]
    can_receive_messages: Option<bool>,
}

#[derive(Deserialize)]
struct VenueDoc2 {
    #[serde(rename = "_id")]
    id: mongodb::bson::oid::ObjectId,
    #[serde(rename = "venueName")]
    venue_name: Option<String>,
    address: Option<String>,
    #[serde(rename = "fixedLat")]
    fixed_lat: f64,
    #[serde(rename = "fixedLon")]
    fixed_lon: f64,
    tier: Option<String>,
    description: Option<String>,
    #[serde(rename = "openingHours")]
    opening_hours: Option<String>,
    #[serde(rename = "locationType")]
    location_type: Option<String>,
    #[serde(rename = "managerId")]
    manager_id: Option<String>,
    #[serde(rename = "canReceiveMessages")]
    can_receive_messages: Option<bool>,
}

// ── GET /manager/venues ───────────────────────────────────────────────────────

async fn get_manager_venues(
    _svc: ServiceToken,
    RequireRegistered(claims): RequireRegistered,
    State(state): State<AppState>,
) -> impl IntoResponse {
    if !bbn_auth::roles::is_venue_manager(&claims.role) {
        return (StatusCode::FORBIDDEN, Json(json!({ "error": "Venue manager role required." }))).into_response();
    }

    let venues: Vec<VenueDoc2> = match state
        .db
        .collection::<VenueDoc2>("users")
        .find(doc! { "accountType": "venue", "managerId": &claims.sub })
        .await
    {
        Ok(c) => c.try_collect().await.unwrap_or_default(),
        Err(e) => {
            eprintln!("[manager/venues GET] {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    };

    let list: Vec<_> = venues
        .iter()
        .map(|v| {
            json!({
                "id":                 v.id.to_hex(),
                "venueName":          v.venue_name.as_deref(),
                "address":            v.address.as_deref(),
                "fixedLat":           v.fixed_lat,
                "fixedLon":           v.fixed_lon,
                "tier":               v.tier.as_deref().unwrap_or("regular"),
                "description":        v.description.as_deref(),
                "openingHours":       v.opening_hours.as_deref(),
                "locationType":       v.location_type.as_deref(),
                "canReceiveMessages": v.can_receive_messages.unwrap_or(true),
            })
        })
        .collect();

    Json(json!({ "venues": list })).into_response()
}

// ── POST /manager/venues ──────────────────────────────────────────────────────

async fn post_manager_venues(
    _svc: ServiceToken,
    RequireRegistered(claims): RequireRegistered,
    State(state): State<AppState>,
    Json(body): Json<VenueCreateBody>,
) -> impl IntoResponse {
    if !bbn_auth::roles::is_venue_manager(&claims.role) {
        return (StatusCode::FORBIDDEN, Json(json!({ "error": "Venue manager role required." }))).into_response();
    }

    let venue_name = match body.venue_name.as_ref().map(|s| s.trim().to_string()) {
        Some(s) if s.len() >= 2 && s.len() <= 64 => s,
        _ => {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": "venueName must be 2–64 characters." })))
                .into_response();
        }
    };
    let fixed_lat = match body.fixed_lat {
        Some(v) if (-90.0..=90.0).contains(&v) => v,
        _ => return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Valid fixedLat required." }))).into_response(),
    };
    let fixed_lon = match body.fixed_lon {
        Some(v) if (-180.0..=180.0).contains(&v) => v,
        _ => return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Valid fixedLon required." }))).into_response(),
    };
    let address = match venue_text(&body.address.unwrap_or_default(), VENUE_ADDRESS_MAX, "address") {
        Ok(a) => a,
        Err(r) => return r,
    };

    // Venue limit per manager (owner, 2026-12-04: 10 at most). Count-then-insert is not atomic, so the count is
    // taken AGAIN after the insert and the new venue is taken back if it pushed the manager above the limit (parallel
    // requests may then both be refused, but the limit holds).
    let existing_count = match count_manager_venues(&state.db, &claims.sub, None).await {
        Ok(n) => n,
        Err(e) => {
            eprintln!("[manager/venues POST] count: {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    };
    if venue_limit_reached(existing_count) {
        return (StatusCode::CONFLICT, Json(json!({ "error": "Venue limit reached.", "code": "VENUE_LIMIT" })))
            .into_response();
    }

    let result = match state
        .db
        .collection::<Document>("users")
        .insert_one(doc! {
            "accountType":        "venue",
            "venueName":          &venue_name,
            "nickname":           &venue_name,
            "address":            &address,
            "fixedLat":           fixed_lat,
            "fixedLon":           fixed_lon,
            "managerId":          &claims.sub,
            "tier":               "regular",
            "canReceiveMessages": true,
        })
        .await
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("[manager/venues POST] insert: {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    };

    let id = result.inserted_id.as_object_id().map(|o| o.to_hex()).unwrap_or_default();

    // Recount after the insert (see above): over the limit means this venue goes again.
    let over = match count_manager_venues(&state.db, &claims.sub, None).await {
        Ok(n) => n > MAX_VENUES_PER_MANAGER,
        Err(e) => {
            eprintln!("[manager/venues POST] recount: {e}");
            true // cannot tell: take it back rather than risk passing the limit
        }
    };
    if over {
        if let Err(e) = state.db.collection::<Document>("users").delete_one(doc! { "_id": &result.inserted_id }).await {
            eprintln!("[manager/venues POST] undo: {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
        return (StatusCode::CONFLICT, Json(json!({ "error": "Venue limit reached.", "code": "VENUE_LIMIT" })))
            .into_response();
    }
    (StatusCode::CREATED, Json(json!({ "ok": true, "id": id }))).into_response()
}

// ── PUT /manager/venues/:id ───────────────────────────────────────────────────

async fn put_manager_venue(
    _svc: ServiceToken,
    RequireRegistered(claims): RequireRegistered,
    State(state): State<AppState>,
    Path(venue_id): Path<String>,
    Json(body): Json<VenueUpdateBody>,
) -> impl IntoResponse {
    if !bbn_auth::roles::is_venue_manager(&claims.role) {
        return (StatusCode::FORBIDDEN, Json(json!({ "error": "Venue manager role required." }))).into_response();
    }

    let oid = match safe_object_id(&venue_id) {
        Some(id) => id,
        None => return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid venue id." }))).into_response(),
    };

    // Ownership check
    let existing =
        match state.db.collection::<VenueDoc2>("users").find_one(doc! { "_id": oid, "accountType": "venue" }).await {
            Ok(Some(v)) => v,
            Ok(None) => return (StatusCode::NOT_FOUND, Json(json!({ "error": "Venue not found." }))).into_response(),
            Err(e) => {
                eprintln!("[manager/venues PUT] find: {e}");
                return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." })))
                    .into_response();
            }
        };
    if existing.manager_id.as_deref() != Some(&claims.sub) {
        return (StatusCode::FORBIDDEN, Json(json!({ "error": "Not your venue." }))).into_response();
    }

    let mut update = doc! {};
    if let Some(d) = body.description {
        match venue_text(&d, VENUE_DESCRIPTION_MAX, "description") {
            Ok(v) => update.insert("description", v),
            Err(r) => return r,
        };
    }
    if let Some(o) = body.opening_hours {
        match venue_text(&o, VENUE_HOURS_MAX, "openingHours") {
            Ok(v) => update.insert("openingHours", v),
            Err(r) => return r,
        };
    }
    if let Some(t) = body.location_type {
        match venue_text(&t, VENUE_TYPE_MAX, "locationType") {
            Ok(v) => update.insert("locationType", v),
            Err(r) => return r,
        };
    }
    if let Some(m) = body.can_receive_messages {
        update.insert("canReceiveMessages", m);
    }

    if update.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Nothing to update." }))).into_response();
    }

    match state.db.collection::<Document>("users").update_one(doc! { "_id": oid }, doc! { "$set": update }).await {
        Ok(_) => Json(json!({ "ok": true })).into_response(),
        Err(e) => {
            eprintln!("[manager/venues PUT] update: {e}");
            (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response()
        }
    }
}

// ── DELETE /manager/venues/:id ────────────────────────────────────────────────

async fn delete_manager_venue(
    _svc: ServiceToken,
    RequireRegistered(claims): RequireRegistered,
    State(state): State<AppState>,
    Path(venue_id): Path<String>,
) -> impl IntoResponse {
    if !bbn_auth::roles::is_venue_manager(&claims.role) {
        return (StatusCode::FORBIDDEN, Json(json!({ "error": "Venue manager role required." }))).into_response();
    }

    let oid = match safe_object_id(&venue_id) {
        Some(id) => id,
        None => return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid venue id." }))).into_response(),
    };

    // Ownership check
    let existing =
        match state.db.collection::<VenueDoc2>("users").find_one(doc! { "_id": oid, "accountType": "venue" }).await {
            Ok(Some(v)) => v,
            Ok(None) => return (StatusCode::NOT_FOUND, Json(json!({ "error": "Venue not found." }))).into_response(),
            Err(e) => {
                eprintln!("[manager/venues DELETE] find: {e}");
                return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." })))
                    .into_response();
            }
        };
    if existing.manager_id.as_deref() != Some(&claims.sub) {
        return (StatusCode::FORBIDDEN, Json(json!({ "error": "Not your venue." }))).into_response();
    }

    cascade_delete_venue(&state.db, &venue_id).await;
    Json(json!({ "ok": true })).into_response()
}

// ── POST /users/me/password/start + /finish ──────────────────────────────────
//
// Changing the password requires proof of the CURRENT password, verified here
// with an OPAQUE login (never the password itself):
//   start : client sends a login request for the old password and a
//           registration request for the new one. The server answers both.
//   finish: client sends the login finalization (the proof) and the new
//           registration upload. The new record is stored ONLY if the proof
//           verifies.
// The OPAQUE credential identifier is the user's stored (peppered) `emailHash`,
// identical to what authority-service uses for register and login.

fn pw_error(e: AuthError) -> axum::response::Response {
    match e {
        AuthError::LoginSessionExpired => {
            pw_err(StatusCode::BAD_REQUEST, "Password change session expired or not found.")
        }
        AuthError::NoCredential => {
            pw_err(StatusCode::BAD_REQUEST, "Password change is not available for this account.")
        }
        AuthError::InvalidCurrentPassword => (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "Current password is incorrect.", "code": "INVALID_CURRENT_PASSWORD" })),
        )
            .into_response(),
        // Too many attempts (429), malformed messages (400), internal errors (500, logged).
        other => ApiRejection(other).into_response(),
    }
}

fn pw_err(status: StatusCode, msg: &str) -> axum::response::Response {
    (status, Json(json!({ "error": msg }))).into_response()
}

#[derive(Deserialize)]
struct PwChangeStartBody {
    #[serde(rename = "registrationRequest")]
    registration_request: String, // base64 RegistrationRequest (new password)
    #[serde(rename = "credentialRequest")]
    credential_request: String, // base64 CredentialRequest (current password)
}

async fn users_me_password_start(
    _svc: ServiceToken,
    RequireRegistered(claims): RequireRegistered,
    State(state): State<AppState>,
    Json(body): Json<PwChangeStartBody>,
) -> impl IntoResponse {
    match state.opaque.change_password_start(&claims.sub, &body.credential_request, &body.registration_request).await {
        Ok(c) => Json(json!({
            "credentialResponse":   c.credential_response,
            "registrationResponse": c.registration_response,
            "stateToken":           c.state_token,
        }))
        .into_response(),
        Err(e) => pw_error(e),
    }
}

#[derive(Deserialize)]
struct PwChangeFinishBody {
    #[serde(rename = "stateToken")]
    state_token: String,
    #[serde(rename = "credentialFinalization")]
    credential_finalization: String, // base64 proof of the current password
    #[serde(rename = "registrationUpload")]
    registration_upload: String, // base64 RegistrationUpload (new password)
    /// Wrapped private key for the NEW record (hmmly-keys `hw1:` blob). Stored in the same update as the
    /// record: the blob is wrapped with the export key of the new record, so one without the other
    /// would lock the user out. Both or neither.
    #[serde(rename = "publicKey", default)]
    public_key: Option<String>,
    #[serde(rename = "encryptedPrivateKey", default)]
    encrypted_private_key: Option<String>,
}

/// An `hw1:` blob is one short ASCII string; anything else is refused before it is stored.
fn valid_wrapped_key(blob: &str) -> bool {
    blob.len() <= 24 * 1024
        && blob.starts_with("hw1:")
        && blob[4..].bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
}

/// Filter part that keeps an account's public key fixed: the update only matches while the account has no public
/// key yet or already has exactly this one. A different key never matches (nothing is written).
fn key_unchanged_filter(public_key: &str) -> Document {
    doc! { "$or": [
        { "publicKey": { "$exists": false } },
        { "publicKey": mongodb::bson::Bson::Null },
        { "publicKey": public_key },
    ] }
}

fn key_locked() -> axum::response::Response {
    (
        StatusCode::CONFLICT,
        Json(json!({ "error": "The account's public key cannot be changed.", "code": "KEY_LOCKED" })),
    )
        .into_response()
}

async fn users_me_password_finish(
    _svc: ServiceToken,
    RequireRegistered(claims): RequireRegistered,
    State(state): State<AppState>,
    Json(body): Json<PwChangeFinishBody>,
) -> impl IntoResponse {
    // Both parts of the key pair, or none (a client that does not wrap keys yet).
    let new_keys = match (&body.public_key, &body.encrypted_private_key) {
        (None, None) => None,
        (Some(pk), Some(blob)) if !pk.is_empty() && pk.len() <= 256 && valid_wrapped_key(blob) => {
            Some((pk.clone(), blob.clone()))
        }
        _ => return pw_err(StatusCode::BAD_REQUEST, "Invalid key data."),
    };

    // The library returns the new record ONLY if the current password was proven; the one-time
    // state is bound to this account and expires after 120 s.
    let record_bytes = match state
        .opaque
        .change_password_finish(
            &claims.sub,
            &body.state_token,
            &body.credential_finalization,
            &body.registration_upload,
        )
        .await
    {
        Ok(r) => r,
        Err(e) => return pw_error(e),
    };
    let opaque_record = Binary { subtype: BinarySubtype::Generic, bytes: record_bytes };

    let oid = match safe_object_id(&claims.sub) {
        Some(id) => id,
        None => return pw_err(StatusCode::INTERNAL_SERVER_ERROR, "Internal error."),
    };

    // Update the record (and the wrapped key, if sent) in ONE update and bump tokenVersion
    // (invalidates all existing sessions).
    let mut set = doc! { "opaqueRecord": opaque_record };
    let mut filter = doc! { "_id": oid };
    if let Some((pk, blob)) = new_keys {
        // The public key stays what it is: the update does not match (and changes nothing) for any other key.
        filter = doc! { "$and": [ doc! { "_id": oid }, key_unchanged_filter(&pk) ] };
        set.insert("publicKey", pk);
        set.insert("encryptedPrivateKey", blob);
    }
    match state
        .db
        .collection::<Document>("users")
        .update_one(filter, doc! { "$set": set, "$inc": { "tokenVersion": 1 } })
        .await
    {
        Ok(r) if r.matched_count == 1 => {}
        Ok(_) => return key_locked(),
        Err(e) => {
            eprintln!("[users/me/password/finish] DB update: {e}");
            return pw_err(StatusCode::INTERNAL_SERVER_ERROR, "Internal error.");
        }
    }

    // No token comes back from here: only the authority issues tokens, and the app signs the user out after a
    // password change (the old tokens are revoked by the token version bump).
    Json(json!({ "ok": true })).into_response()
}

// ── Main ──────────────────────────────────────────────────────────────────────

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).init();

    let cfg = Config::from_env().unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(1);
    });

    let db = Client::with_uri_str(&cfg.mongo_uri).await.expect("Failed to connect to MongoDB").database(&cfg.db_name);
    println!("[users] DB connected.");

    seed_default_settings(&db).await;

    let opaque =
        Arc::new(BbnOpaque::for_existing_accounts(&cfg.opaque_server_setup_b64, db.clone()).unwrap_or_else(|e| {
            eprintln!("FATAL: OPAQUE_SERVER_SETUP rejected: {e}");
            std::process::exit(1);
        }));

    let self_promotion_guard = parse_self_promotion_guard(env::var("SELF_PROMOTION_GUARD").ok().as_deref())
        .unwrap_or_else(|e| {
            eprintln!("FATAL: {e}");
            std::process::exit(1);
        });

    let state = AppState {
        auth: AuthContext::configure(bbn_auth::Role::USERS, db.clone()).unwrap_or_else(|e| {
            eprintln!("FATAL: {e}");
            std::process::exit(1);
        }),
        db,
        opaque,
        self_promotion_guard,
    };

    let app = Router::new()
        .route("/health", get(health))
        .route("/users/me", get(get_me))
        .route("/users/me", put(put_me))
        .route("/users/me", delete(delete_me))
        .route("/users/search", get(search_users))
        .route("/users/{user_id}/profile", get(get_profile))
        .route("/users/me/keys", put(put_keys))
        .route("/users/me/keys", get(get_keys))
        .route("/users/me/preferences", get(get_preferences).put(put_preferences))
        .route("/users/me/signout-all", post(signout_all_me))
        .route("/users/me/password/start", post(users_me_password_start))
        .route("/users/me/password/finish", post(users_me_password_finish))
        .route("/admin/config", get(admin_get_config))
        .route("/admin/settings", get(admin_get_settings))
        .route("/admin/settings/{key}", put(admin_put_setting))
        .route("/admin/users", get(admin_get_users))
        .route("/admin/users/{id}", patch(admin_patch_user))
        .route("/admin/users/{id}/tier", patch(admin_patch_tier))
        .route("/admin/users/{id}/role", patch(admin_patch_role))
        .route("/admin/users/{id}/api-access", patch(admin_patch_api_access))
        .route("/admin/users/{id}/signout", post(admin_signout_user))
        .route("/admin/venues/{id}/manager", patch(admin_patch_venue_manager))
        .route("/manager/venues", get(get_manager_venues).post(post_manager_venues))
        .route("/manager/venues/{id}", put(put_manager_venue).delete(delete_manager_venue))
        .route("/internal/settings", get(internal_get_settings))
        .route("/config/client", get(client_config))
        .fallback(|| async { (StatusCode::NOT_FOUND, Json(json!({ "error": "Not found." }))) })
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{}", cfg.port)).await.unwrap();
    println!("[users] Running on :{}", cfg.port);
    axum::serve(listener, app).await.unwrap();
}

#[cfg(test)]
mod language_tests {
    use super::is_valid_language_code;

    #[test]
    fn language_codes() {
        for ok in ["en", "de", "fil", "de-AT", "zh-Hans"] {
            assert!(is_valid_language_code(ok), "{ok}");
        }
        for bad in ["", "1de", "de_AT", "../x", "de--AT", "-de", "de-", "abcdefghijklm", "de AT", "<s>"] {
            assert!(!is_valid_language_code(bad), "{bad}");
        }
    }
}

#[cfg(test)]
mod wrapped_key_tests {
    use super::valid_wrapped_key;

    #[test]
    fn only_hw1_base64_blobs_pass() {
        assert!(valid_wrapped_key("hw1:AQABAAAAAAADAAAAARAREhMU+/0="));
        for bad in ["", "hw1:", "hw2:AAAA", "{\"saltB64\":\"x\"}", "hw1:AA AA", "hw1:AA\nAA", "hw1:<script>"] {
            // "hw1:" alone is an empty payload; the library rejects it on unwrap, here only the alphabet and size matter
            if bad == "hw1:" {
                assert!(valid_wrapped_key(bad));
                continue;
            }
            assert!(!valid_wrapped_key(bad), "{bad}");
        }
        assert!(!valid_wrapped_key(&format!("hw1:{}", "A".repeat(24 * 1024))));
    }
}

#[cfg(test)]
mod key_lock_tests {
    use super::key_unchanged_filter;

    #[test]
    fn filter_allows_unset_null_or_same_key_only() {
        let f = key_unchanged_filter("PUB");
        let branches = f.get_array("$or").expect("$or");
        assert_eq!(branches.len(), 3);
        let text = format!("{f:?}");
        assert!(text.contains("$exists") && text.contains("Null") && text.contains("PUB"), "{text}");
    }
}

#[cfg(test)]
mod key_write_sites {
    // Guard: the only places that write `publicKey` are PUT /users/me/keys and the password change, and both go
    // through key_unchanged_filter. A third writer (the profile update used to be one) would bypass the lock.
    #[test]
    fn public_key_has_two_guarded_writers() {
        let src = include_str!("main.rs");
        let prod = &src[..src.find("#[cfg(test)]").expect("test module")];
        let writes = prod
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .filter(|l| l.contains("insert(\"publicKey\"") || l.contains("\"$set\": { \"publicKey\""))
            .count();
        assert_eq!(writes, 2, "unexpected writer of publicKey");
        let uses = prod.matches("key_unchanged_filter(").count();
        assert!(uses >= 3, "both writers must use key_unchanged_filter (definition + 2 uses), found {uses}");
    }
}

#[cfg(test)]
mod admin_safety_tests {
    use super::{may_delete_account, parse_self_promotion_guard as parse, self_change_forbidden};

    #[test]
    fn the_guard_is_on_by_default_and_a_typo_stops_the_service() {
        for on in [None, Some(""), Some("1"), Some("on"), Some(" ON ")] {
            assert_eq!(parse(on), Ok(true), "{on:?}");
        }
        for off in [Some("0"), Some("off"), Some("OFF")] {
            assert_eq!(parse(off), Ok(false), "{off:?}");
        }
        for bad in ["true", "yes", "false", "2", "of"] {
            assert!(parse(Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn an_admin_cannot_change_themselves_with_the_guard_on() {
        assert!(self_change_forbidden(true, "a1", "a1"));
        assert!(!self_change_forbidden(true, "a1", "u2"), "changing someone else is fine");
        assert!(!self_change_forbidden(false, "a1", "a1"), "guard off: the old behaviour");
    }

    #[test]
    fn the_last_admin_cannot_delete_the_account() {
        assert!(!may_delete_account("admin", 1));
        assert!(!may_delete_account("admin", 0));
        assert!(may_delete_account("admin", 2));
        assert!(may_delete_account("user", 1));
        assert!(may_delete_account("venue_manager", 0));
    }
}

#[cfg(test)]
mod me_view_tests {
    use super::*;

    #[test]
    fn a_verified_account_shows_yes_and_nothing_more() {
        let d = doc! { "nickname": "n", "verifiedAt": mongodb::bson::DateTime::now(), "verifiedChallenge": "blink" };
        let v = me_view(&d);
        assert_eq!(v["verified"], json!(true));
        assert_eq!(v["nickname"], json!("n"));
        assert!(v.get("verifiedAt").is_none() && v.get("verifiedChallenge").is_none(), "{v}");
    }

    #[test]
    fn an_account_that_never_verified_shows_no() {
        assert_eq!(me_view(&doc! { "nickname": "n" })["verified"], json!(false));
    }
}

#[cfg(test)]
mod verification_mode_moved_tests {
    // The mode of the live human check is NOT an admin setting any more: the verification service owns it
    // (env VERIFICATION_MODE) and the gateway serves it to the page. A second source would disagree with the first.
    #[test]
    fn the_users_service_has_no_verification_mode_setting_and_does_not_put_one_in_the_public_config() {
        let src = include_str!("main.rs");
        let prod = &src[..src.find("#[cfg(test)]").expect("test module")];
        assert!(!prod.contains(&["\"verification", "_mode\""].concat()), "the setting must not come back");
        assert!(
            !prod.contains(&["\"verification", "Mode\""].concat()),
            "the public config gets the mode from the gateway"
        );
    }
}

#[cfg(test)]
mod online_source_tests {
    // Online comes from ONE place (common::activity: active within the window; venues and the caller always online).
    #[test]
    fn both_lists_ask_the_shared_activity_rule_and_nothing_here_reads_locations_for_it() {
        let src = include_str!("main.rs");
        let prod = &src[..src.find("#[cfg(test)]").expect("test module")];
        assert_eq!(prod.matches("common::activity::active_ids(").count(), 2, "both lists read the activity");
        assert_eq!(prod.matches("common::activity::is_online(").count(), 2, "both lists use the one rule");
        assert!(!prod.contains("OnlineLocDoc"), "no second source of truth");
        assert!(!prod.contains("fn is_online("), "no second copy of the rule");
        assert!(
            !prod.contains(&["collection::<Document>(\"", "activity\")"].concat()),
            "this service never writes the activity"
        );
    }
}

#[cfg(test)]
mod api_access_grant_tests {
    use super::ApiAccessBody;

    #[test]
    fn the_body_is_one_real_boolean_and_nothing_else() {
        assert!(serde_json::from_str::<ApiAccessBody>(r#"{"apiAccess":true}"#).is_ok());
        assert!(serde_json::from_str::<ApiAccessBody>(r#"{"apiAccess":false}"#).is_ok());
        for bad in [
            r#"{"apiAccess":"true"}"#,
            r#"{"apiAccess":1}"#,
            r#"{"apiAccess":null}"#,
            r#"{}"#,
            r#"{"apiAccess":true,"role":"admin"}"#,
        ] {
            assert!(serde_json::from_str::<ApiAccessBody>(bad).is_err(), "{bad}");
        }
    }

    /// Source tripwire: the grant is written only here, after the admin check, setting it needs the verified filter
    /// and a registered role in the same write, and the self-modification guard is deliberately not used (owner
    /// 2026-12-04: an admin may flag themselves). NOT executed against MongoDB in the sandbox.
    #[test]
    fn the_grant_route_is_admin_only_and_sets_only_verified_registered_accounts() {
        let src = include_str!("main.rs");
        let prod = &src[..src.find("#[cfg(test)]").expect("test module")];
        let at = prod.find("async fn admin_patch_api_access(").expect("handler");
        let h = &prod[at..at + prod[at..].find("\n}\n").unwrap()];
        let admin = h.find(&["roles::admin_may_", "act(&claims.role, claims.channel)"].concat()).expect("admin check");
        let write = h.find("update_one(").expect("the write");
        assert!(admin < write, "admin check before the write");
        assert!(h.contains(&["verified::verified_", "filter(oid)"].concat()), "set needs the verified filter");
        assert!(h.contains(&["api_access::set_grant_", "pipeline()"].concat()), "set stamps the grant moment");
        assert!(h.contains(&["roles::ASSIGN", "ABLE"].concat()), "set needs a registered role");
        assert!(!h.contains(&["self_change_", "forbidden"].concat()), "an admin may flag their own account");
        assert_eq!(prod.matches(&["api_access::", "FIELD"].concat()).count(), 1, "one writer of the field");
        // the rule and the code live in bbn_auth only (the users service reads the date only to strip it)
        assert!(!prod.contains(&["\"verified", "At\": { \"$exists"].concat()), "no second copy of the filter");
        assert!(!prod.contains(&["\"ACCOUNT_NOT_", "VERIFIED\""].concat()), "no second spelling of the code");
        assert!(!prod.contains(&["refuse_unverified_", "for_role"].concat()), "no role needs verification any more");
    }

    /// Every admin route of this service checks `roles::admin_may_act` (role AND website channel) in its own handler,
    /// so an admin's script session is refused even if a request reached this service some other way. The routes are
    /// read from the router below, so a new `/admin/...` route without the check fails this test.
    #[test]
    fn every_admin_route_of_the_users_service_checks_the_channel_rule() {
        let src = include_str!("main.rs");
        let prod = &src[..src.find("#[cfg(test)]").expect("test module")];
        let mut handlers = Vec::new();
        for line in prod.lines().filter(|l| l.trim_start().starts_with(".route(\"/admin")) {
            let after = line.split_once(',').expect("route line").1;
            for word in after.split(|c: char| !(c.is_alphanumeric() || c == '_')).filter(|w| w.starts_with("admin_")) {
                handlers.push(word.to_owned());
            }
        }
        assert!(handlers.len() >= 10, "found the admin routes: {handlers:?}");
        for name in handlers {
            let at = prod.find(&format!("async fn {name}(")).unwrap_or_else(|| panic!("handler {name}"));
            let body = &prod[at..at + prod[at..].find("\n}\n").unwrap()];
            let check = body.find(&["roles::admin_may_", "act("].concat());
            assert!(check.is_some(), "{name} must call roles::admin_may_act");
        }
    }
}

#[cfg(test)]
mod api_ttl_setting_tests {
    /// The script token lifetime is seeded (default one hour) and the admin route refuses values outside the same
    /// bounds the authority applies, before anything is saved.
    #[test]
    fn the_script_token_lifetime_is_seeded_and_bounded_on_save() {
        let src = include_str!("main.rs");
        let prod = &src[..src.find("#[cfg(test)]").expect("test module")];
        let squash = |t: &str| t.split_whitespace().collect::<String>();
        let b = squash(prod);
        let piece = |a: &str, c: &str| squash(&[a, c].concat());
        assert!(b.contains(&piece("\"jwt_api_ttl_secs\",3600,", "\"auth\"")), "seeded with the one-hour default");
        let check = b.find(&piece("key==bbn_auth::session_slots::API_TTL_", "KEY&&")).expect("the bounds check");
        let save = b.find(&piece("col.update_one(doc!{\"key\":&key}", ",doc!{\"$set\"")).expect("the save");
        assert!(check < save, "bounds are checked before saving");
        assert!(
            b[check..save].contains(&piece("API_TTL_MIN_", "SECS"))
                && b[check..save].contains("MAX_USER_TOKEN_TTL_SECS")
        );
    }
}

#[cfg(test)]
mod venue_limit_tests {
    use super::*;

    #[test]
    fn a_manager_may_have_ten_venues_and_not_an_eleventh() {
        assert_eq!(MAX_VENUES_PER_MANAGER, 10);
        assert!(!venue_limit_reached(0) && !venue_limit_reached(9));
        assert!(venue_limit_reached(10) && venue_limit_reached(11) && venue_limit_reached(u64::MAX));
    }

    #[test]
    fn both_ways_to_get_a_venue_ask_the_one_rule() {
        let src: String = include_str!("main.rs").split_whitespace().collect();
        let needle = ["venue_limit", "_reached(existing_count)"].concat();
        assert!(src.contains(&needle), "creating a venue must ask the limit");
        let reassign = ["venue_limit", "_reached(n)=>"].concat();
        assert!(src.contains(&reassign), "reassigning a venue must ask the limit");
        // one count for both, and no second copy of the query text
        let call = ["count_manager_", "venues(&state.db,"].concat();
        assert!(src.matches(&call).count() >= 3, "create (before and after the insert) and reassign use the helper");
        let query = ["\"accountType\":\"venue\",", "\"managerId\":manager_id"].concat();
        assert_eq!(src.matches(&query).count(), 1, "the count query exists once");
        let undo = ["n>MAX_VENUES_PER_", "MANAGER"].concat();
        assert!(src.contains(&undo), "a venue that pushed the manager over the limit is taken back");
        let old = ["existing_count", ">=9999"].concat();
        assert!(!src.contains(&old));
    }
}

#[cfg(test)]
mod venue_text_limit_tests {
    use super::*;

    #[test]
    fn a_venue_text_is_trimmed_and_limited_in_characters_not_bytes() {
        assert_eq!(venue_text("  Mo-Su 11:00-24:00 ", VENUE_HOURS_MAX, "openingHours").unwrap(), "Mo-Su 11:00-24:00");
        assert!(venue_text(&"x".repeat(500), VENUE_DESCRIPTION_MAX, "description").is_ok());
        assert!(venue_text(&"x".repeat(501), VENUE_DESCRIPTION_MAX, "description").is_err());
        // 500 two-byte characters are within the limit (it counts characters).
        assert!(venue_text(&"ä".repeat(500), VENUE_DESCRIPTION_MAX, "description").is_ok());
        assert!(venue_text(&"x".repeat(129), VENUE_HOURS_MAX, "openingHours").is_err());
    }

    /// The limits match the venue form, and every free text of a venue is written only through the helper.
    #[test]
    fn every_venue_text_goes_through_the_limit() {
        assert_eq!((VENUE_DESCRIPTION_MAX, VENUE_HOURS_MAX, VENUE_ADDRESS_MAX, VENUE_TYPE_MAX), (500, 128, 128, 64));
        let src = include_str!("main.rs");
        let prod: String = src.split("#[cfg(test)]").next().unwrap().split_whitespace().collect();
        for call in [
            "venue_text(&d,VENUE_DESCRIPTION_MAX,\"description\")",
            "venue_text(&o,VENUE_HOURS_MAX,\"openingHours\")",
            "venue_text(&t,VENUE_TYPE_MAX,\"locationType\")",
            "venue_text(&body.address.unwrap_or_default(),VENUE_ADDRESS_MAX,\"address\")",
        ] {
            assert_eq!(prod.matches(call).count(), 1, "{call}");
        }
        assert!(!prod.contains("d.trim().to_string()"), "no write around the limit");
    }
}
