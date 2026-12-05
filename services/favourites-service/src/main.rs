// ============================================================
// bOOmbOOm.NOW! — favourites-service (Rust)
// Replaces services/favourites-service.js.
// Identical HTTP contract — gateway needs no changes.
// Rebuild: venue_manager accepted by RequireRegistered (common).
// ============================================================

use std::{
    collections::{HashMap, HashSet},
    env,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    Router,
    extract::{FromRef, Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Json},
    routing::{delete, get, post},
};
use bbn_auth::{AuthContext, RegisteredByGateway, ServiceToken, ServiceTokenCache};
use common::{geo::haversine_distance, mongo::safe_object_id};
use futures_util::TryStreamExt;
use mongodb::{
    Client, Database, IndexModel,
    bson::{Bson, DateTime as BsonDateTime, Document, doc},
    options::IndexOptions,
};
use reqwest::Url;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::RwLock;

// ── Config ────────────────────────────────────────────────────────────────────

fn parse_service_url(raw: &str, name: &str, allowed_host: &str) -> Result<String, String> {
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
    Ok(raw.trim_end_matches('/').to_string())
}

struct Config {
    port: u16,
    mongo_uri: String,
    db_name: String,
    authority_service_url: String,
}

impl Config {
    fn from_env() -> Result<Self, String> {
        let required = ["MONGO_URI", "AUTHORITY_SERVICE_URL", "AUTHORITY_SERVICE_ALLOWED_HOST"];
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
            authority_service_url: parse_service_url(
                &env::var("AUTHORITY_SERVICE_URL").unwrap(),
                "AUTHORITY_SERVICE_URL",
                &env::var("AUTHORITY_SERVICE_ALLOWED_HOST").unwrap(),
            )?,
        })
    }
}

// ── App state ─────────────────────────────────────────────────────────────────

#[derive(Clone)]
struct AppState {
    db: Database,
    auth: AuthContext,
    authority_service_url: String,
    http: reqwest::Client,
    svc_token_cache: Arc<ServiceTokenCache>,
    /// Permanent message-radius cache — tiers are treated as static at runtime.
    /// Matches the JS behaviour. Cleared only on service restart.
    radius_cache: Arc<RwLock<HashMap<String, f64>>>,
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
struct FavouriteDoc {
    #[serde(rename = "favouriteUserId")]
    favourite_user_id: String,
    #[serde(rename = "addedAt")]
    added_at: Option<BsonDateTime>,
    #[serde(rename = "withinRange")]
    within_range: Option<bool>,
    #[serde(rename = "withinRangeAt")]
    within_range_at: Option<BsonDateTime>,
}

#[derive(Deserialize)]
struct RangeSyncFavDoc {
    #[serde(rename = "ownerUserId")]
    owner_user_id: String,
    #[serde(rename = "favouriteUserId")]
    favourite_user_id: String,
}

#[derive(Deserialize)]
struct UserProfile {
    #[serde(rename = "_id")]
    id: mongodb::bson::oid::ObjectId,
    nickname: Option<String>,
    sex: Option<String>,
    #[serde(rename = "accountType")]
    account_type: String,
    #[serde(rename = "canReceiveMessages")]
    can_receive_messages: Option<bool>,
}

#[derive(Deserialize)]
struct UserTier {
    #[serde(rename = "_id")]
    id: mongodb::bson::oid::ObjectId,
    tier: Option<String>,
}

#[derive(Deserialize)]
struct LocationEntry {
    #[serde(rename = "userId")]
    user_id: String,
    lat: f64,
    lon: f64,
}

#[derive(Deserialize)]
struct VenuePosition {
    #[serde(rename = "_id")]
    id: mongodb::bson::oid::ObjectId,
    #[serde(rename = "fixedLat")]
    fixed_lat: f64,
    #[serde(rename = "fixedLon")]
    fixed_lon: f64,
}

#[derive(Deserialize)]
struct NotificationDoc {
    #[serde(rename = "_id")]
    id: mongodb::bson::oid::ObjectId,
    #[serde(rename = "fromUserId")]
    from_user_id: String,
    #[serde(rename = "fromNickname")]
    from_nickname: Option<String>,
    #[serde(rename = "fromSex")]
    from_sex: Option<String>,
    #[serde(rename = "type")]
    type_: String,
    #[serde(rename = "createdAt")]
    created_at: Option<BsonDateTime>,
}

// ── Helpers ───────────────────────────────────────────────────────────────────

/// Fetch the message radius for a tier from tiers-service.
/// Permanently cached — tiers treated as static at runtime (matches JS).
/// Returns `None` if the call fails (caller should skip the pair).
async fn get_message_radius(state: &AppState, tier: &str) -> Option<f64> {
    {
        let cache = state.radius_cache.read().await;
        if let Some(r) = cache.get(tier) {
            return Some(*r);
        }
    }

    // Guard against SSRF: tier must be a safe path segment (CodeQL #25).
    if tier.is_empty() || tier.len() > 64 || !tier.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        eprintln!("[favourites] get_message_radius: invalid tier string");
        return None;
    }

    let svc_token = state.svc_token_cache.get("favourites").await.ok()?;

    let resp = state
        .http
        .get(format!("{}/tiers/radius/message/{tier}", state.authority_service_url))
        .header("X-Service-Token", &svc_token)
        .timeout(Duration::from_secs(3))
        .send()
        .await
        .ok()?;

    if !resp.status().is_success() {
        eprintln!("[favourites] tiers-service message radius: HTTP {}", resp.status());
        return None;
    }

    let radius_m = resp.json::<serde_json::Value>().await.ok().and_then(|v| v["radiusM"].as_f64())?;

    state.radius_cache.write().await.insert(tier.to_string(), radius_m);
    Some(radius_m)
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

// ── GET /favourites/ids ───────────────────────────────────────────────────────
// Internal: called by location-service to get fav IDs for limit bypass.

async fn get_favourite_ids(_svc: ServiceToken, headers: HeaderMap, State(state): State<AppState>) -> impl IntoResponse {
    let user_id = match headers.get("x-user-id").and_then(|v| v.to_str().ok()) {
        Some(id) if !id.is_empty() => id.to_string(),
        _ => return (StatusCode::BAD_REQUEST, Json(json!({ "error": "X-User-Id required." }))).into_response(),
    };
    let ids: Vec<String> = match state
        .db
        .collection::<FavouriteDoc>("favourites")
        .find(doc! { "ownerUserId": &user_id })
        .projection(doc! { "favouriteUserId": 1 })
        .await
    {
        Ok(c) => c
            .try_collect::<Vec<FavouriteDoc>>()
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|d| d.favourite_user_id)
            .collect(),
        Err(e) => {
            eprintln!("[favourites/ids] find: {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    };
    Json(json!({ "userIds": ids })).into_response()
}

// ── GET /favourites ───────────────────────────────────────────────────────────

async fn get_favourites(
    _svc: ServiceToken,
    RegisteredByGateway(identity): RegisteredByGateway,
    State(state): State<AppState>,
) -> impl IntoResponse {
    let entries: Vec<FavouriteDoc> = match state
        .db
        .collection::<FavouriteDoc>("favourites")
        .find(doc! { "ownerUserId": &identity.sub })
        .sort(doc! { "addedAt": -1 })
        .await
    {
        Ok(c) => c.try_collect().await.unwrap_or_default(),
        Err(e) => {
            eprintln!("[favourites GET] find: {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    };

    if entries.is_empty() {
        return Json(json!({ "favourites": [] })).into_response();
    }

    // Enrich with nickname/sex
    let oids: Vec<_> = entries.iter().filter_map(|e| safe_object_id(&e.favourite_user_id)).collect();
    let users: Vec<UserProfile> = match state
        .db
        .collection::<UserProfile>("users")
        .find(doc! { "_id": { "$in": &oids } })
        .projection(doc! { "_id": 1, "nickname": 1, "sex": 1, "accountType": 1, "canReceiveMessages": 1 })
        .await
    {
        Ok(c) => c.try_collect().await.unwrap_or_default(),
        Err(_) => vec![],
    };
    let user_map: HashMap<String, &UserProfile> = users.iter().map(|u| (u.id.to_hex(), u)).collect();

    // Online comes from the one shared activity rule (common::activity), the same as every other list.
    let fav_ids: Vec<String> = entries.iter().map(|e| e.favourite_user_id.clone()).collect();
    let online_set = common::activity::active_ids(&state.db, &fav_ids).await;

    // Who has favourited the caller back: messaging needs it (mutual favourites); the map popup asks the list.
    let mutual_set: HashSet<String> = match state
        .db
        .collection::<Document>("favourites")
        .find(doc! { "ownerUserId": { "$in": &fav_ids }, "favouriteUserId": &identity.sub })
        .projection(doc! { "ownerUserId": 1 })
        .await
    {
        Ok(c) => c
            .try_collect::<Vec<Document>>()
            .await
            .unwrap_or_default()
            .iter()
            .filter_map(|d| d.get_str("ownerUserId").ok().map(String::from))
            .collect(),
        Err(_) => HashSet::new(),
    };

    let favourites: Vec<_> = entries
        .iter()
        .filter(|e| user_map.contains_key(&e.favourite_user_id))
        .map(|e| {
            let u = &user_map[&e.favourite_user_id];
            {
                let is_venue = u.account_type == "venue";
                json!({
                    "userId":              e.favourite_user_id,
                    "nickname":            u.nickname.as_deref().unwrap_or(&e.favourite_user_id),
                    "sex":                 u.sex.as_deref(),
                    "accountType":         u.account_type,
                    "online":              common::activity::is_online(&u.account_type, &e.favourite_user_id, &identity.sub, &online_set),
                    "mutual":              mutual_set.contains(&e.favourite_user_id),
                    "addedAt":             e.added_at.and_then(|d| d.try_to_rfc3339_string().ok()),
                    "withinRange":         e.within_range,
                    "withinRangeAt":       e.within_range_at.and_then(|d| d.try_to_rfc3339_string().ok()),
                    // Venues with canReceiveMessages:false are not messageable by anyone.
                    "canReceiveMessages":  if is_venue { Some(accepts_messages(Some(&u.account_type), u.can_receive_messages)) } else { None },
                })
            }
        })
        .collect();

    Json(json!({ "favourites": favourites })).into_response()
}

// ── POST /favourites/:userId ──────────────────────────────────────────────────

async fn post_favourite(
    _svc: ServiceToken,
    RegisteredByGateway(identity): RegisteredByGateway,
    State(state): State<AppState>,
    Path(favourite_user_id): Path<String>,
) -> impl IntoResponse {
    if identity.sub == favourite_user_id {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Cannot favourite yourself." }))).into_response();
    }

    let oid = match safe_object_id(&favourite_user_id) {
        Some(id) => id,
        None => return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid user id." }))).into_response(),
    };

    match state.db.collection::<Document>("users").find_one(doc! { "_id": oid }).projection(doc! { "_id": 1 }).await {
        Ok(Some(_)) => {}
        Ok(None) => return (StatusCode::NOT_FOUND, Json(json!({ "error": "User not found." }))).into_response(),
        Err(e) => {
            eprintln!("[favourites POST] user lookup: {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    }

    match state
        .db
        .collection::<Document>("favourites")
        .insert_one(doc! {
            "ownerUserId":     &identity.sub,
            "favouriteUserId": &favourite_user_id,
            "addedAt":         BsonDateTime::now(),
        })
        .await
    {
        Err(e) if e.to_string().contains("11000") => {
            return (StatusCode::CONFLICT, Json(json!({ "error": "Already in favourites." }))).into_response();
        }
        Err(e) => {
            eprintln!("[favourites POST] insert: {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
        Ok(_) => {}
    }

    // Notify the favourited user — upsert so remove+re-add doesn't stack up
    let notif_result: anyhow::Result<()> = async {
        let owner_oid = safe_object_id(&identity.sub).ok_or_else(|| anyhow::anyhow!("bad oid"))?;
        let owner = state
            .db
            .collection::<UserProfile>("users")
            .find_one(doc! { "_id": owner_oid })
            .projection(doc! { "_id": 1, "nickname": 1, "sex": 1, "accountType": 1 })
            .await?
            .ok_or_else(|| anyhow::anyhow!("owner not found"))?;
        let from_sex = owner.sex.as_deref().map(Bson::from).unwrap_or(Bson::Null);
        state
            .db
            .collection::<Document>("notifications")
            .replace_one(
                doc! {
                    "recipientUserId": &favourite_user_id,
                    "fromUserId":      &identity.sub,
                    "type":            "new_favourite",
                },
                doc! {
                    "recipientUserId": &favourite_user_id,
                    "fromUserId":      &identity.sub,
                    "fromNickname":    owner.nickname.as_deref().unwrap_or(""),
                    "fromSex":         from_sex,
                    "type":            "new_favourite",
                    "createdAt":       BsonDateTime::now(),
                },
            )
            .upsert(true)
            .await?;
        Ok(())
    }
    .await;

    if let Err(e) = notif_result {
        eprintln!("[favourites POST] notification: {e}");
    }

    (StatusCode::CREATED, Json(json!({ "ok": true }))).into_response()
}

/// The ONE rule for who takes messages: a venue that switched them off takes none from anyone; everything else does.
/// Used by the favourites list (the UI hint) and by pair-status (what messages-service enforces).
fn accepts_messages(account_type: Option<&str>, can_receive: Option<bool>) -> bool {
    !(account_type == Some("venue") && can_receive == Some(false))
}

// ── GET /favourites/pair-status ───────────────────────────────────────────────
// Internal: service-token only. Called by messages-service.

#[derive(Deserialize)]
struct PairStatusQuery {
    sender: Option<String>,
    recipient: Option<String>,
}

async fn get_pair_status(
    svc: ServiceToken,
    State(state): State<AppState>,
    Query(q): Query<PairStatusQuery>,
) -> impl IntoResponse {
    // Only messages-service asks this; the gateway's token (added to every forwarded user request) is not enough.
    if let Err(r) = svc.require_caller(&["messages"]) {
        return r.into_response();
    }
    let (Some(sender), Some(recipient)) = (q.sender, q.recipient) else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "sender and recipient query params required." })))
            .into_response();
    };

    let fav_coll = state.db.collection::<Document>("favourites");
    let (sender_doc, recip_doc) = tokio::join!(
        fav_coll.find_one(doc! { "ownerUserId": &sender,    "favouriteUserId": &recipient }),
        fav_coll.find_one(doc! { "ownerUserId": &recipient, "favouriteUserId": &sender }),
    );

    let (Ok(sender_doc), Ok(recip_doc)) = (sender_doc, recip_doc) else {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
    };

    let mutual = sender_doc.is_some() && recip_doc.is_some();
    let within_range = sender_doc.and_then(|d| d.get_bool("withinRange").ok());

    // A venue that switched messages off takes none from anyone (the one place this is decided).
    let Some(recipient_oid) = safe_object_id(&recipient) else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid recipient." }))).into_response();
    };
    let recipient_user = match state
        .db
        .collection::<Document>("users")
        .find_one(doc! { "_id": recipient_oid })
        .projection(doc! { "accountType": 1, "canReceiveMessages": 1 })
        .await
    {
        Ok(u) => u,
        Err(e) => {
            eprintln!("[pair-status] recipient lookup: {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    };
    let accepts = recipient_user
        .is_none_or(|u| accepts_messages(u.get_str("accountType").ok(), u.get_bool("canReceiveMessages").ok()));

    Json(json!({ "mutual": mutual, "withinRange": within_range, "acceptsMessages": accepts })).into_response()
}

// ── POST /favourites/internal/range-sync ──────────────────────────────────────
// Internal: service-token only. Called by location-service on each location push.

#[derive(Deserialize)]
struct RangeSyncBody {
    #[serde(rename = "userId")]
    user_id: Option<String>,
    lat: Option<f64>,
    lon: Option<f64>,
}

async fn post_range_sync(
    svc: ServiceToken,
    State(state): State<AppState>,
    Json(body): Json<RangeSyncBody>,
) -> impl IntoResponse {
    // Only location-service reports positions; the gateway's token (added to every forwarded user request) is not
    // enough, otherwise a user could post any userId and coordinates here.
    if let Err(r) = svc.require_caller(&["location"]) {
        return r.into_response();
    }
    let (Some(user_id), Some(lat), Some(lon)) = (body.user_id, body.lat, body.lon) else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "userId, lat, lon required." }))).into_response();
    };

    if safe_object_id(&user_id).is_none() {
        return Json(json!({ "ok": true, "updated": 0 })).into_response();
    }

    // Find all favourite pairs involving this user
    let docs: Vec<RangeSyncFavDoc> = match state
        .db
        .collection::<RangeSyncFavDoc>("favourites")
        .find(doc! { "$or": [{ "ownerUserId": &user_id }, { "favouriteUserId": &user_id }] })
        .await
    {
        Ok(c) => c.try_collect().await.unwrap_or_default(),
        Err(e) => {
            eprintln!("[range-sync] find favourites: {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    };

    if docs.is_empty() {
        return Json(json!({ "ok": true, "updated": 0 })).into_response();
    }

    // Unique IDs of the other parties
    let other_ids: Vec<String> = docs
        .iter()
        .map(|d| if d.owner_user_id == user_id { d.favourite_user_id.clone() } else { d.owner_user_id.clone() })
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();

    // Fetch active locations for the other users directly from DB (same instance)
    let location_ttl_ms = 10 * 60 * 1000_i64;
    let cutoff = BsonDateTime::from_millis(
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as i64 - location_ttl_ms,
    );
    let live_locs: Vec<LocationEntry> = match state
        .db
        .collection::<LocationEntry>("locations")
        .find(doc! { "userId": { "$in": &other_ids }, "updatedAt": { "$gt": cutoff } })
        .projection(doc! { "userId": 1, "lat": 1, "lon": 1 })
        .await
    {
        Ok(c) => c.try_collect().await.unwrap_or_default(),
        Err(e) => {
            eprintln!("[range-sync] find locations: {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    };

    // Also include venue accounts (fixed location, not in live-locations collection).
    let live_ids: std::collections::HashSet<&str> = live_locs.iter().map(|l| l.user_id.as_str()).collect();
    let venue_oids: Vec<_> =
        other_ids.iter().filter(|id| !live_ids.contains(id.as_str())).filter_map(|id| safe_object_id(id)).collect();
    let venue_locs: Vec<LocationEntry> = if venue_oids.is_empty() {
        vec![]
    } else {
        match state
            .db
            .collection::<VenuePosition>("users")
            .find(doc! { "_id": { "$in": &venue_oids }, "accountType": "venue", "fixedLat": { "$exists": true } })
            .projection(doc! { "_id": 1, "fixedLat": 1, "fixedLon": 1 })
            .await
        {
            Ok(c) => c
                .try_collect::<Vec<_>>()
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|v| LocationEntry { user_id: v.id.to_hex(), lat: v.fixed_lat, lon: v.fixed_lon })
                .collect(),
            Err(e) => {
                eprintln!("[range-sync] venue positions: {e}");
                vec![]
            }
        }
    };

    let other_locs: Vec<LocationEntry> = live_locs.into_iter().chain(venue_locs).collect();

    if other_locs.is_empty() {
        return Json(json!({ "ok": true, "updated": 0 })).into_response();
    }

    // Fetch user's own tier
    let user_tier = {
        let oid = safe_object_id(&user_id).unwrap(); // already checked above
        state
            .db
            .collection::<Document>("users")
            .find_one(doc! { "_id": oid })
            .projection(doc! { "tier": 1 })
            .await
            .ok()
            .flatten()
            .and_then(|d| d.get_str("tier").ok().map(String::from))
            .unwrap_or_else(|| "regular".to_string())
    };

    // Fetch tiers for all other users in one query
    let other_oids: Vec<_> = other_locs.iter().filter_map(|l| safe_object_id(&l.user_id)).collect();
    let other_users: Vec<UserTier> = match state
        .db
        .collection::<UserTier>("users")
        .find(doc! { "_id": { "$in": &other_oids } })
        .projection(doc! { "_id": 1, "tier": 1 })
        .await
    {
        Ok(c) => c.try_collect().await.unwrap_or_default(),
        Err(_) => vec![],
    };
    let tier_map: HashMap<String, String> =
        other_users.iter().map(|u| (u.id.to_hex(), u.tier.clone().unwrap_or_else(|| "regular".to_string()))).collect();

    let mut updated = 0u32;

    for other_loc in &other_locs {
        let other_tier = tier_map.get(&other_loc.user_id).map(String::as_str).unwrap_or("regular");

        let (radius_a, radius_b) =
            tokio::join!(get_message_radius(&state, &user_tier), get_message_radius(&state, other_tier),);

        let (Some(radius_a), Some(radius_b)) = (radius_a, radius_b) else {
            continue; // skip pair if tiers-service is unreachable
        };

        let dist = haversine_distance(lat, lon, other_loc.lat, other_loc.lon);
        let within_range = (radius_a == -1.0 || dist <= radius_a) && (radius_b == -1.0 || dist <= radius_b);

        let range_set = if within_range {
            doc! { "withinRange": within_range, "withinRangeAt": BsonDateTime::now() }
        } else {
            doc! { "withinRange": within_range }
        };

        let fav_coll = state.db.collection::<Document>("favourites");
        let _ = tokio::join!(
            fav_coll.update_one(
                doc! { "ownerUserId": &user_id,       "favouriteUserId": &other_loc.user_id },
                doc! { "$set": range_set.clone() },
            ),
            fav_coll.update_one(
                doc! { "ownerUserId": &other_loc.user_id, "favouriteUserId": &user_id },
                doc! { "$set": range_set },
            ),
        );
        updated += 1;
    }

    Json(json!({ "ok": true, "updated": updated })).into_response()
}

// ── DELETE /favourites/:userId ────────────────────────────────────────────────

async fn delete_favourite(
    _svc: ServiceToken,
    RegisteredByGateway(identity): RegisteredByGateway,
    State(state): State<AppState>,
    Path(favourite_user_id): Path<String>,
) -> impl IntoResponse {
    match state
        .db
        .collection::<Document>("favourites")
        .delete_one(doc! { "ownerUserId": &identity.sub, "favouriteUserId": &favourite_user_id })
        .await
    {
        Ok(r) if r.deleted_count == 0 => {
            (StatusCode::NOT_FOUND, Json(json!({ "error": "Favourite not found." }))).into_response()
        }
        Ok(_) => Json(json!({ "ok": true })).into_response(),
        Err(e) => {
            eprintln!("[favourites DELETE] {e}");
            (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response()
        }
    }
}

// ── GET /notifications ────────────────────────────────────────────────────────

async fn get_notifications(
    _svc: ServiceToken,
    RegisteredByGateway(identity): RegisteredByGateway,
    State(state): State<AppState>,
) -> impl IntoResponse {
    let items: Vec<NotificationDoc> = match state
        .db
        .collection::<NotificationDoc>("notifications")
        .find(doc! { "recipientUserId": &identity.sub })
        .sort(doc! { "createdAt": -1 })
        .limit(20)
        .await
    {
        Ok(c) => c.try_collect().await.unwrap_or_default(),
        Err(e) => {
            eprintln!("[notifications GET] {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "Internal error." }))).into_response();
        }
    };

    // Check which senders are already in the recipient's favourites (single query).
    let sender_ids: Vec<&str> = items.iter().map(|n| n.from_user_id.as_str()).collect();
    let already_fav_ids: HashSet<String> = if sender_ids.is_empty() {
        HashSet::new()
    } else {
        match state
            .db
            .collection::<Document>("favourites")
            .find(doc! { "ownerUserId": &identity.sub, "favouriteUserId": { "$in": &sender_ids } })
            .projection(doc! { "favouriteUserId": 1 })
            .await
        {
            Ok(cursor) => {
                let docs: Vec<Document> = cursor.try_collect().await.unwrap_or_default();
                docs.into_iter().filter_map(|d| d.get_str("favouriteUserId").ok().map(String::from)).collect()
            }
            Err(_) => HashSet::new(),
        }
    };

    let notifications: Vec<_> = items
        .iter()
        .map(|n| {
            json!({
                "id":           n.id.to_hex(),
                "fromUserId":   n.from_user_id,
                "fromNickname": n.from_nickname.as_deref(),
                "fromSex":      n.from_sex.as_deref(),
                "type":         n.type_,
                "createdAt":    n.created_at.and_then(|d| d.try_to_rfc3339_string().ok()),
                "alreadyFav":   already_fav_ids.contains(&n.from_user_id),
            })
        })
        .collect();

    Json(json!({ "notifications": notifications })).into_response()
}

// ── DELETE /notifications/:id ─────────────────────────────────────────────────

async fn delete_notification(
    _svc: ServiceToken,
    RegisteredByGateway(identity): RegisteredByGateway,
    State(state): State<AppState>,
    Path(notif_id): Path<String>,
) -> impl IntoResponse {
    let oid = match safe_object_id(&notif_id) {
        Some(id) => id,
        None => return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid notification id." }))).into_response(),
    };

    match state
        .db
        .collection::<Document>("notifications")
        .delete_one(doc! { "_id": oid, "recipientUserId": &identity.sub })
        .await
    {
        Ok(r) if r.deleted_count == 0 => {
            (StatusCode::NOT_FOUND, Json(json!({ "error": "Notification not found." }))).into_response()
        }
        Ok(_) => Json(json!({ "ok": true })).into_response(),
        Err(e) => {
            eprintln!("[notifications DELETE] {e}");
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
    println!("[favourites] DB connected.");

    // Ensure unique (ownerUserId, favouriteUserId) index on favourites (idempotent, non-fatal).
    if let Err(e) = db
        .collection::<Document>("favourites")
        .create_index(
            IndexModel::builder()
                .keys(doc! { "ownerUserId": 1, "favouriteUserId": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await
    {
        eprintln!("[favourites] favourites index: {e}");
    }

    // Ensure notifications TTL index (auto-expire after 30 days)
    let ttl_index = IndexModel::builder()
        .keys(doc! { "createdAt": 1 })
        .options(IndexOptions::builder().expire_after(Duration::from_secs(30 * 24 * 3600)).build())
        .build();
    if let Err(e) = db.collection::<Document>("notifications").create_index(ttl_index).await {
        eprintln!("[favourites] TTL index: {e}");
    } else {
        println!("[favourites] Notifications TTL index ensured.");
    }

    let state = AppState {
        auth: AuthContext::configure(bbn_auth::Role::FAVOURITES, db.clone()).unwrap_or_else(|e| {
            eprintln!("FATAL: {e}");
            std::process::exit(1);
        }),
        db,
        authority_service_url: cfg.authority_service_url,
        http: reqwest::Client::new(),
        svc_token_cache: Arc::new(ServiceTokenCache::from_env(bbn_auth::Role::FAVOURITES).unwrap_or_else(|e| {
            eprintln!("FATAL: {e}");
            std::process::exit(1);
        })),
        radius_cache: Arc::new(RwLock::new(HashMap::new())),
    };

    let app = Router::new()
        .route("/health", get(health))
        .route("/favourites/ids", get(get_favourite_ids))
        .route("/favourites", get(get_favourites))
        .route("/favourites/{user_id}", post(post_favourite))
        .route("/favourites/{user_id}", delete(delete_favourite))
        .route("/favourites/pair-status", get(get_pair_status))
        .route("/favourites/internal/range-sync", post(post_range_sync))
        .route("/notifications", get(get_notifications))
        .route("/notifications/{notif_id}", delete(delete_notification))
        .fallback(|| async { (StatusCode::NOT_FOUND, Json(json!({ "error": "Not found." }))) })
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{}", cfg.port)).await.unwrap();
    println!("[favourites] Running on :{}", cfg.port);
    axum::serve(listener, app).await.unwrap();
}

#[cfg(test)]
mod online_source_tests {
    // Online comes from ONE place (common::activity), read here; this service never asks location-service for it.
    #[test]
    fn the_list_says_who_favourited_the_caller_back_with_one_query() {
        let src = include_str!("main.rs");
        let prod: String = src.split("#[cfg(test)]").next().unwrap().split_whitespace().collect();
        assert!(prod.contains("find(doc!{\"ownerUserId\":{\"$in\":&fav_ids},\"favouriteUserId\":&identity.sub})"));
        assert_eq!(prod.matches("\"mutual\":mutual_set.contains(&e.favourite_user_id)").count(), 1);
    }

    #[test]
    fn the_list_reads_the_shared_activity_rule() {
        let src = include_str!("main.rs");
        let prod = &src[..src.find("#[cfg(test)]").expect("test module")];
        assert_eq!(prod.matches("common::activity::active_ids(").count(), 1);
        assert_eq!(prod.matches("common::activity::is_online(").count(), 1);
        assert!(!prod.contains(&["online", "-batch"].concat()), "no call to location-service for online");
        assert!(
            !prod.contains(&["collection::<Document>(\"", "activity\")"].concat()),
            "this service never writes the activity"
        );
    }
}

#[cfg(test)]
mod accepts_messages_tests {
    /// pair-status answers `acceptsMessages` from the recipient's account (venue flag), the one place it is decided.
    #[test]
    fn pair_status_reports_whether_the_recipient_accepts_messages() {
        let src = include_str!("main.rs");
        let body = src.split("#[cfg(test)]").next().unwrap();
        let start = body.find("async fn get_pair_status").expect("route");
        let route = &body
            [start..body[start..].find("// ── POST /favourites/internal/range-sync").map_or(body.len(), |i| start + i)];
        assert!(route.contains("\"acceptsMessages\""));
        assert!(route.contains("accepts_messages("));
    }

    /// The rule exists once: nothing outside `accepts_messages` decides on the flag's value.
    #[test]
    fn the_messages_rule_exists_once() {
        let src = include_str!("main.rs");
        let body = src.split("#[cfg(test)]").next().unwrap();
        assert_eq!(body.matches("unwrap_or(true)").count(), 0, "a second copy of the default");
        assert_eq!(body.matches("== Some(false)").count(), 1, "a second copy of the rule");
        assert_eq!(body.matches("accepts_messages(").count(), 3, "definition + list + pair-status");
    }

    /// Favourites does not talk to the location service (online comes from `common::activity`): it must not need its
    /// address to start.
    #[test]
    fn favourites_does_not_need_the_location_service_address() {
        let src = include_str!("main.rs");
        let body = src.split("#[cfg(test)]").next().unwrap();
        assert!(!body.contains(&["LOC_", "SERVICE"].concat()));
    }

    #[test]
    fn only_a_venue_that_switched_messages_off_refuses() {
        assert!(!super::accepts_messages(Some("venue"), Some(false)));
        assert!(super::accepts_messages(Some("venue"), Some(true)));
        assert!(super::accepts_messages(Some("venue"), None));
        assert!(super::accepts_messages(Some("registered"), Some(false)));
        assert!(super::accepts_messages(None, None));
    }
}
