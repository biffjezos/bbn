// ============================================================
// bOOmbOOm.NOW! — messages-service (Rust)
// Replaces services/messages-service.js.
// Identical HTTP contract — gateway needs no changes.
// Rebuild: venue_manager accepted by RequireRegistered (common).
// ============================================================

use std::{
    collections::HashMap,
    env,
    sync::{Arc, Mutex, RwLock},
    time::{Duration, Instant},
};

use axum::{
    Router,
    extract::{FromRef, Path, State},
    http::StatusCode,
    response::{IntoResponse, Json},
    routing::get,
};
use bbn_auth::{AuthContext, RegisteredByGateway, ServiceToken, ServiceTokenCache};
use common::{geo::haversine_distance, mongo::safe_object_id};
use futures_util::TryStreamExt;
use mongodb::{
    Client, Database, IndexModel,
    bson::{DateTime as BsonDateTime, Document, doc},
    options::IndexOptions,
};
use reqwest::Url;
use serde::Deserialize;
use serde_json::json;

// ── Config ────────────────────────────────────────────────────────────────────

struct Config {
    port: u16,
    mongo_uri: String,
    db_name: String,
    loc_service_url: Url,
    authority_service_url: Url,
    fav_service_url: Url,
}

/// Parse a service base URL from an env var and verify:
///   1. The scheme is http or https.
///   2. The host exactly matches `allowed_host` (set via a separate env var).
///
/// Fails at startup so misconfigured or attacker-controlled URLs are caught
/// immediately and never reach outbound HTTP calls (CWE-918 / SSRF).
fn parse_service_url(raw: &str, name: &str, allowed_host: &str) -> Result<Url, String> {
    let url = Url::parse(raw).map_err(|e| format!("FATAL: {name} is not a valid URL: {e}"))?;
    match url.scheme() {
        "http" | "https" => {}
        s => return Err(format!("FATAL: {name} scheme must be http or https, got '{s}'")),
    }
    let host = url.host_str().unwrap_or("");
    if host != allowed_host {
        return Err(format!(
            "FATAL: {name} host '{host}' does not match allowed host '{allowed_host}' \
             (set via {name}_ALLOWED_HOST)"
        ));
    }
    Ok(url)
}

impl Config {
    fn from_env() -> Result<Self, String> {
        let required = [
            "MONGO_URI",
            "LOC_SERVICE_URL",
            "LOC_SERVICE_ALLOWED_HOST",
            "AUTHORITY_SERVICE_URL",
            "AUTHORITY_SERVICE_ALLOWED_HOST",
            "FAV_SERVICE_URL",
            "FAV_SERVICE_ALLOWED_HOST",
        ];
        let missing: Vec<_> = required.iter().filter(|k| env::var(k).is_err()).collect();
        if !missing.is_empty() {
            return Err(format!(
                "FATAL: missing env vars: {}",
                missing.iter().map(|k| **k).collect::<Vec<_>>().join(", ")
            ));
        }
        Ok(Self {
            port: env::var("PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(8080),
            mongo_uri: env::var("MONGO_URI").unwrap(),
            db_name: env::var("DB_NAME").unwrap_or_else(|_| "boomboom".to_string()),
            loc_service_url: parse_service_url(
                &env::var("LOC_SERVICE_URL").unwrap(),
                "LOC_SERVICE_URL",
                &env::var("LOC_SERVICE_ALLOWED_HOST").unwrap(),
            )?,
            authority_service_url: parse_service_url(
                &env::var("AUTHORITY_SERVICE_URL").unwrap(),
                "AUTHORITY_SERVICE_URL",
                &env::var("AUTHORITY_SERVICE_ALLOWED_HOST").unwrap(),
            )?,
            fav_service_url: parse_service_url(
                &env::var("FAV_SERVICE_URL").unwrap(),
                "FAV_SERVICE_URL",
                &env::var("FAV_SERVICE_ALLOWED_HOST").unwrap(),
            )?,
        })
    }
}

// ── App state ─────────────────────────────────────────────────────────────────

#[derive(Clone)]
struct AppState {
    db: Database,
    auth: AuthContext,
    loc_service_url: Url,
    authority_service_url: Url,
    fav_service_url: Url,
    http: reqwest::Client,
    svc_token_cache: Arc<ServiceTokenCache>,
    /// Cached runtime settings (refreshed every 60 s).
    settings: Arc<RwLock<MsgSettings>>,
    /// Per-user send rate buckets (SEC-1.2).
    user_buckets: UserBuckets,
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
struct MessageDoc {
    #[serde(rename = "_id")]
    id: mongodb::bson::oid::ObjectId,
    #[serde(rename = "fromUserId")]
    from_user_id: String,
    #[serde(rename = "toUserId")]
    to_user_id: String,
    text: String,
    #[serde(rename = "sentAt")]
    sent_at: Option<BsonDateTime>,
    #[serde(rename = "expiresAt")]
    expires_at: Option<BsonDateTime>,
}

// ── Inter-service response types ──────────────────────────────────────────────

#[derive(Deserialize)]
struct PairStatusResp {
    mutual: bool,
    #[serde(rename = "withinRange")]
    within_range: Option<bool>,
    /// False for a venue that switched messages off.
    #[serde(rename = "acceptsMessages")]
    accepts_messages: bool,
}

#[derive(Deserialize)]
struct LocationCoords {
    lat: f64,
    lon: f64,
}

#[derive(Deserialize)]
struct TierRadiusResp {
    #[serde(rename = "radiusM")]
    radius_m: f64,
}

// ── Dynamic settings (loaded from admin_settings collection) ──────────────────

#[derive(Clone)]
struct MsgSettings {
    /// Per-user send rate limit: max messages per window.
    user_rate_max: u32,
    /// Per-user send rate limit window duration.
    user_rate_window: Duration,
    /// Message TTL in milliseconds.
    message_ttl_ms: i64,
    /// Maximum ciphertext string length per message.
    message_max_chars: usize,
}

async fn load_msg_settings(db: &Database) -> MsgSettings {
    let col = db.collection::<Document>("meta_settings");
    let get = |key: &str, default: i64| {
        let col = col.clone();
        let key = key.to_string();
        async move {
            col.find_one(doc! { "key": &key })
                .await
                .ok()
                .flatten()
                .and_then(|d| d.get_i64("value").ok())
                .unwrap_or(default)
        }
    };
    let rate_max = get("msg_user_rate_max", 10).await as u32;
    let rate_window = get("msg_user_rate_window_secs", 10).await as u64;
    let ttl_ms = get("message_ttl_ms", 4 * 60 * 60 * 1000).await;
    let max_chars = get("message_max_chars", 4096).await as usize;
    MsgSettings {
        user_rate_max: rate_max,
        user_rate_window: Duration::from_secs(rate_window),
        message_ttl_ms: ttl_ms,
        message_max_chars: max_chars,
    }
}

/// Per-user send rate buckets: userId → (count, window_start).
type UserBuckets = Arc<Mutex<HashMap<String, (u32, Instant)>>>;

fn check_user_rate(buckets: &UserBuckets, user_id: &str, max: u32, window: Duration) -> bool {
    let mut b = buckets.lock().unwrap();
    let now = Instant::now();
    let entry = b.entry(user_id.to_string()).or_insert((0, now));
    if now.duration_since(entry.1) >= window {
        *entry = (0, now);
    }
    if entry.0 >= max {
        return false;
    }
    entry.0 += 1;
    true
}

// Default values are now in MsgSettings::default() — no separate constants needed.

// ── E2EE validation ───────────────────────────────────────────────────────────

fn is_base64(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/' || c == '=')
}

fn is_valid_ciphertext(text: &str) -> bool {
    let Ok(p) = serde_json::from_str::<serde_json::Value>(text) else {
        return false;
    };
    let cipher = &p["cipher"];
    let iv_b64 = cipher["ivB64"].as_str().unwrap_or("");
    let cipher_b64 = cipher["cipherB64"].as_str().unwrap_or("");
    is_base64(iv_b64) && is_base64(cipher_b64)
}

// ── Helpers ───────────────────────────────────────────────────────────────────

fn msg_to_json(m: &MessageDoc) -> serde_json::Value {
    json!({
        "_id":        m.id.to_hex(),
        "fromUserId": m.from_user_id,
        "toUserId":   m.to_user_id,
        "text":       m.text,
        "sentAt":     m.sent_at.and_then(|d| d.try_to_rfc3339_string().ok()),
        "expiresAt":  m.expires_at.and_then(|d| d.try_to_rfc3339_string().ok()),
    })
}

fn now_bson() -> BsonDateTime {
    BsonDateTime::now()
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as i64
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

// ── GET /messages ─────────────────────────────────────────────────────────────

async fn get_messages(
    _svc: ServiceToken,
    RegisteredByGateway(identity): RegisteredByGateway,
    State(state): State<AppState>,
) -> impl IntoResponse {
    let now = now_bson();
    let docs: Vec<MessageDoc> = match state
        .db
        .collection::<MessageDoc>("messages")
        .find(doc! {
            "$or": [{ "fromUserId": &identity.sub }, { "toUserId": &identity.sub }],
            "expiresAt": { "$gt": now },
        })
        .sort(doc! { "sentAt": -1 })
        .await
    {
        Ok(c) => c.try_collect().await.unwrap_or_default(),
        Err(e) => {
            eprintln!("[messages GET] {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    };

    let messages: Vec<_> = docs.iter().map(msg_to_json).collect();
    Json(json!({ "messages": messages })).into_response()
}

// ── GET /messages/:userId ─────────────────────────────────────────────────────

async fn get_thread(
    _svc: ServiceToken,
    RegisteredByGateway(identity): RegisteredByGateway,
    State(state): State<AppState>,
    Path(other_id): Path<String>,
) -> impl IntoResponse {
    let other_oid = match safe_object_id(&other_id) {
        Some(id) => id,
        None => return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid userId." }))).into_response(),
    };

    match state
        .db
        .collection::<Document>("users")
        .find_one(doc! { "_id": other_oid })
        .projection(doc! { "_id": 1 })
        .await
    {
        Ok(Some(_)) => {}
        Ok(None) => return (StatusCode::NOT_FOUND, Json(json!({ "error": "User not found." }))).into_response(),
        Err(e) => {
            eprintln!("[messages/thread GET] user lookup: {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    }

    let me = &identity.sub;
    let now = now_bson();
    let docs: Vec<MessageDoc> = match state
        .db
        .collection::<MessageDoc>("messages")
        .find(doc! {
            "$or": [
                { "fromUserId": me,       "toUserId": &other_id },
                { "fromUserId": &other_id, "toUserId": me },
            ],
            "expiresAt": { "$gt": now },
        })
        .sort(doc! { "sentAt": 1 })
        .await
    {
        Ok(c) => c.try_collect().await.unwrap_or_default(),
        Err(e) => {
            eprintln!("[messages/thread GET] {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    };

    let messages: Vec<_> = docs.iter().map(msg_to_json).collect();
    Json(json!({ "messages": messages })).into_response()
}

// ── POST /messages/:userId ────────────────────────────────────────────────────

#[derive(Deserialize)]
struct SendBody {
    text: Option<String>,
}

async fn send_message(
    _svc: ServiceToken,
    RegisteredByGateway(identity): RegisteredByGateway,
    State(state): State<AppState>,
    Path(to_id): Path<String>,
    Json(body): Json<SendBody>,
) -> impl IntoResponse {
    // ── Per-user rate limit (SEC-1.2) ──
    let (rate_max, rate_window) = {
        let s = state.settings.read().unwrap();
        (s.user_rate_max, s.user_rate_window)
    };
    if !check_user_rate(&state.user_buckets, &identity.sub, rate_max, rate_window) {
        return (StatusCode::TOO_MANY_REQUESTS, Json(json!({ "error": "Message rate limit exceeded." })))
            .into_response();
    }

    // ── Validate text ──
    let max_chars = state.settings.read().unwrap().message_max_chars;
    let text = match body.text {
        Some(ref t) if !t.trim().is_empty() => t.trim().to_string(),
        _ => return (StatusCode::BAD_REQUEST, Json(json!({ "error": "text required." }))).into_response(),
    };
    if text.len() > max_chars {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("Message exceeds {} characters.", max_chars) })),
        )
            .into_response();
    }
    if !is_valid_ciphertext(&text) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Message must be a valid E2EE ciphertext envelope." })),
        )
            .into_response();
    }

    let from_id = &identity.sub;
    // Validate from_id is a safe ObjectId hex string. Capture the parsed OID so
    // URL interpolation uses the structured hex form, not the raw JWT string (CWE-918).
    let from_oid = match safe_object_id(from_id) {
        Some(id) => id,
        None => return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "Invalid token subject." }))).into_response(),
    };

    let to_oid = match safe_object_id(&to_id) {
        Some(id) => id,
        None => return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid userId." }))).into_response(),
    };

    // ── Recipient must exist ──
    let to_user = match state
        .db
        .collection::<Document>("users")
        .find_one(doc! { "_id": to_oid })
        .projection(doc! { "_id": 1, "tier": 1 })
        .await
    {
        Ok(Some(u)) => u,
        Ok(None) => return (StatusCode::NOT_FOUND, Json(json!({ "error": "Recipient not found." }))).into_response(),
        Err(e) => {
            eprintln!("[messages POST] user lookup: {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    };

    // ── Self-message shortcut (Reminder to Yourself) ──
    if from_id == &to_id {
        let msg_ttl_ms = state.settings.read().unwrap().message_ttl_ms;
        let now_dt = now_bson();
        let expires = BsonDateTime::from_millis(now_ms() + msg_ttl_ms);
        return match state
            .db
            .collection::<Document>("messages")
            .insert_one(doc! {
                "fromUserId": from_id,
                "toUserId":   &to_id,
                "text":       &text,
                "sentAt":     now_dt,
                "expiresAt":  expires,
            })
            .await
        {
            Ok(r) => (
                StatusCode::CREATED,
                Json(json!({
                    "_id":       r.inserted_id.as_object_id().map(|o| o.to_hex()),
                    "expiresAt": expires.try_to_rfc3339_string().ok(),
                })),
            )
                .into_response(),
            Err(e) => {
                eprintln!("[messages POST] self-insert: {e}");
                (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response()
            }
        };
    }

    // ── Block check (either direction) ──
    let block_coll = state.db.collection::<Document>("blocks");
    match block_coll
        .find_one(doc! {
            "$or": [
                { "blockerUserId": from_id, "blockedUserId": &to_id },
                { "blockerUserId": &to_id,  "blockedUserId": from_id },
            ],
        })
        .await
    {
        Ok(Some(_)) => {
            return (StatusCode::FORBIDDEN, Json(json!({ "error": "You cannot message this user." }))).into_response();
        }
        Ok(None) => {}
        Err(e) => {
            eprintln!("[messages POST] block check: {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    }

    // ── Pair-status (fail closed) ──
    let svc_token = match state.svc_token_cache.get("messages").await {
        Ok(t) => t,
        Err(e) => {
            eprintln!("[messages POST] svc token: {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    };

    let mut fav_url = state.fav_service_url.clone();
    fav_url.set_path("/favourites/pair-status");
    fav_url.query_pairs_mut().append_pair("sender", &from_oid.to_hex()).append_pair("recipient", &to_oid.to_hex());

    let pair_status: PairStatusResp = match state
        .http
        .get(fav_url)
        .header("X-Service-Token", &svc_token)
        .timeout(Duration::from_secs(5))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => match r.json().await {
            Ok(p) => p,
            Err(e) => {
                eprintln!("[messages POST] pair-status parse: {e}");
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({ "error": "Service unavailable. Try again shortly." })),
                )
                    .into_response();
            }
        },
        Ok(r) => {
            eprintln!("[messages POST] favourites-service responded {}", r.status());
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "error": "Service unavailable. Try again shortly." })),
            )
                .into_response();
        }
        Err(e) => {
            eprintln!("[messages POST] favourites-service unreachable: {e}");
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "error": "Service unavailable. Try again shortly." })),
            )
                .into_response();
        }
    };

    if !pair_status.accepts_messages {
        return (StatusCode::FORBIDDEN, Json(json!({ "error": "This venue does not accept messages." })))
            .into_response();
    }

    if !pair_status.mutual {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "Both users must have each other as favourites to message." })),
        )
            .into_response();
    }

    // ── Sender must be sharing location ──
    let mut loc_from_url = state.loc_service_url.clone();
    loc_from_url.set_path(&format!("/location/user/{}", from_oid.to_hex()));
    let from_resp = match state
        .http
        .get(loc_from_url)
        .header("X-Service-Token", &svc_token)
        .timeout(Duration::from_secs(5))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("[messages POST] location (sender): {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    };

    if from_resp.status() != 200 {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "You must be sharing your location to send messages." })),
        )
            .into_response();
    }

    let from_loc: LocationCoords = match from_resp.json().await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("[messages POST] location (sender) parse: {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    };

    // ── Recipient location + proximity ──
    let mut loc_to_url = state.loc_service_url.clone();
    loc_to_url.set_path(&format!("/location/user/{}", to_oid.to_hex()));
    let to_resp = match state
        .http
        .get(loc_to_url)
        .header("X-Service-Token", &svc_token)
        .timeout(Duration::from_secs(5))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("[messages POST] location (recipient): {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    };

    if to_resp.status() == 200 {
        // Recipient online — bidirectional proximity check
        let to_loc: LocationCoords = match to_resp.json().await {
            Ok(l) => l,
            Err(e) => {
                eprintln!("[messages POST] location (recipient) parse: {e}");
                return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." })))
                    .into_response();
            }
        };

        let sender_tier = identity.tier.as_str();
        let recipient_tier = to_user.get_str("tier").unwrap_or("regular");

        // Guard against SSRF: tier strings must be safe path segments before
        // being interpolated into internal service URLs (CodeQL alert #25).
        fn is_valid_tier(t: &str) -> bool {
            !t.is_empty() && t.len() <= 64 && t.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        }
        if !is_valid_tier(sender_tier) || !is_valid_tier(recipient_tier) {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid tier value." }))).into_response();
        }

        let mut tiers_sender_url = state.authority_service_url.clone();
        let mut tiers_recipient_url = state.authority_service_url.clone();
        tiers_sender_url.set_path(&format!("/tiers/radius/message/{}", sender_tier));
        tiers_recipient_url.set_path(&format!("/tiers/radius/message/{}", recipient_tier));

        let (s_res, r_res) = tokio::join!(
            state
                .http
                .get(tiers_sender_url)
                .header("X-Service-Token", &svc_token)
                .timeout(Duration::from_secs(5))
                .send(),
            state
                .http
                .get(tiers_recipient_url)
                .header("X-Service-Token", &svc_token)
                .timeout(Duration::from_secs(5))
                .send(),
        );

        let (s_resp, r_resp) = match (s_res, r_res) {
            (Ok(s), Ok(r)) if s.status().is_success() && r.status().is_success() => (s, r),
            _ => {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({ "error": "Tier service unavailable. Try again shortly." })),
                )
                    .into_response();
            }
        };

        let (s_tier, r_tier) = match tokio::join!(s_resp.json::<TierRadiusResp>(), r_resp.json::<TierRadiusResp>(),) {
            (Ok(s), Ok(r)) => (s, r),
            _ => {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({ "error": "Tier service unavailable. Try again shortly." })),
                )
                    .into_response();
            }
        };

        let dist = haversine_distance(from_loc.lat, from_loc.lon, to_loc.lat, to_loc.lon);
        let sender_ok = s_tier.radius_m == -1.0 || dist <= s_tier.radius_m;
        let recipient_ok = r_tier.radius_m == -1.0 || dist <= r_tier.radius_m;

        if !sender_ok || !recipient_ok {
            return (StatusCode::FORBIDDEN, Json(json!({ "error": "You are too far away to message this user." })))
                .into_response();
        }
    } else {
        // Recipient offline — fall back to stored withinRange flag
        if pair_status.within_range != Some(true) {
            return (StatusCode::FORBIDDEN, Json(json!({ "error": "Recipient is out of range." }))).into_response();
        }
    }

    // ── Insert message ──
    let now_dt = now_bson();
    let expires = BsonDateTime::from_millis(now_ms() + state.settings.read().unwrap().message_ttl_ms);

    let result = match state
        .db
        .collection::<Document>("messages")
        .insert_one(doc! {
            "fromUserId": from_id,
            "toUserId":   &to_id,
            "text":       &text,
            "sentAt":     now_dt,
            "expiresAt":  expires,
        })
        .await
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("[messages POST] insert: {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    };

    (
        StatusCode::CREATED,
        Json(json!({
            "_id":       result.inserted_id.as_object_id().map(|o| o.to_hex()),
            "expiresAt": expires.try_to_rfc3339_string().ok(),
        })),
    )
        .into_response()
}

// ── DELETE /messages/:id ──────────────────────────────────────────────────────

async fn delete_message(
    _svc: ServiceToken,
    RegisteredByGateway(identity): RegisteredByGateway,
    State(state): State<AppState>,
    Path(msg_id_str): Path<String>,
) -> impl IntoResponse {
    let msg_oid = match safe_object_id(&msg_id_str) {
        Some(id) => id,
        None => return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid message id." }))).into_response(),
    };

    let msg = match state.db.collection::<Document>("messages").find_one(doc! { "_id": msg_oid }).await {
        Ok(Some(m)) => m,
        Ok(None) => return (StatusCode::NOT_FOUND, Json(json!({ "error": "Message not found." }))).into_response(),
        Err(e) => {
            eprintln!("[messages DELETE] lookup: {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    };

    if msg.get_str("fromUserId").unwrap_or("") != identity.sub {
        return (StatusCode::FORBIDDEN, Json(json!({ "error": "Not your message." }))).into_response();
    }

    match state.db.collection::<Document>("messages").delete_one(doc! { "_id": msg_oid }).await {
        Ok(_) => Json(json!({ "ok": true })).into_response(),
        Err(e) => {
            eprintln!("[messages DELETE] delete: {e}");
            (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response()
        }
    }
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
    println!("[messages] DB connected.");

    // Ensure messages TTL index on expiresAt (idempotent, non-fatal).
    if let Err(e) = db
        .collection::<Document>("messages")
        .create_index(
            IndexModel::builder()
                .keys(doc! { "expiresAt": 1 })
                .options(IndexOptions::builder().expire_after(Duration::from_secs(0)).build())
                .build(),
        )
        .await
    {
        eprintln!("[messages] expiresAt TTL index: {e}");
    }

    let initial_settings = load_msg_settings(&db).await;
    let settings = Arc::new(RwLock::new(initial_settings));
    let user_buckets = Arc::new(Mutex::new(HashMap::new()));

    let state = AppState {
        auth: AuthContext::configure(bbn_auth::Role::MESSAGES, db.clone()).unwrap_or_else(|e| {
            eprintln!("FATAL: {e}");
            std::process::exit(1);
        }),
        db,
        loc_service_url: cfg.loc_service_url,
        authority_service_url: cfg.authority_service_url,
        fav_service_url: cfg.fav_service_url,
        http: reqwest::Client::new(),
        svc_token_cache: Arc::new(ServiceTokenCache::from_env(bbn_auth::Role::MESSAGES).unwrap_or_else(|e| {
            eprintln!("FATAL: {e}");
            std::process::exit(1);
        })),
        settings,
        user_buckets,
    };

    // Background task: refresh message settings from admin_settings every 60 s.
    {
        let state2 = state.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(60));
            interval.tick().await; // skip first tick (already loaded)
            loop {
                interval.tick().await;
                let s = load_msg_settings(&state2.db).await;
                *state2.settings.write().unwrap() = s;
            }
        });
    }

    let app = Router::new()
        .route("/health", get(health))
        .route("/messages", get(get_messages))
        .route("/messages/{id}", get(get_thread).post(send_message).delete(delete_message))
        .fallback(|| async { (StatusCode::NOT_FOUND, Json(json!({ "error": "Not found." }))) })
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{}", cfg.port)).await.unwrap();
    println!("[messages] Running on :{}", cfg.port);
    axum::serve(listener, app).await.unwrap();
}

#[cfg(test)]
mod venue_messages_tests {
    /// A venue that switched messages off is refused before the mutual and range checks.
    #[test]
    fn a_venue_without_messages_is_refused_before_the_mutual_check() {
        let src = include_str!("main.rs");
        let body = src.split("#[cfg(test)]").next().unwrap();
        let accepts = body.find("!pair_status.accepts_messages").expect("the venue refusal");
        let mutual = body.find("!pair_status.mutual").expect("the mutual check");
        assert!(accepts < mutual);
    }
}
