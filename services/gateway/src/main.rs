// ============================================================
// bOOmbOOm.NOW! — gateway (Rust)
//
// Required env vars:
//   USER_TOKEN_PUBLIC_KEYS, SERVICE_TOKEN_SIGNING_KEY, GATEWAY_ASSERTION_* — see auth-adapter/src/config.rs
//   AUTHORITY_SERVICE_URL + AUTHORITY_SERVICE_ALLOWED_HOST
//   USER_SERVICE_URL      + USER_SERVICE_ALLOWED_HOST
//   LOC_SERVICE_URL       + LOC_SERVICE_ALLOWED_HOST
//   MSG_SERVICE_URL       + MSG_SERVICE_ALLOWED_HOST
//   FAV_SERVICE_URL       + FAV_SERVICE_ALLOWED_HOST
//   BLOCKS_SERVICE_URL    + BLOCKS_SERVICE_ALLOWED_HOST
// ============================================================

mod guards;
mod handlers;
mod mode;
mod proxy;
mod rate;
mod segments;
mod ws;

use std::{
    collections::HashMap,
    env,
    sync::{Arc, Mutex, RwLock},
    time::Duration,
};

use axum::{
    Router,
    extract::DefaultBodyLimit,
    http::{Method, header},
    response::{IntoResponse, Json},
    routing::{delete, get, patch, post, put},
};
use bbn_auth::ServiceTokenCache;
use rate::{HealthCache, LiveLimiter, SendBuckets, live_lim};
use reqwest::Url;
use serde_json::json;
use tower_http::cors::{AllowHeaders, AllowMethods, AllowOrigin, CorsLayer};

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

// ── Config ────────────────────────────────────────────────────────────────────

struct Config {
    port: u16,
    cors_origins: Vec<String>,
    authority_url: String,
    user_url: String,
    loc_url: String,
    msg_url: String,
    fav_url: String,
    blocks_url: String,
    verify_url: String,
}

impl Config {
    fn from_env() -> Result<Self, String> {
        let required = [
            "AUTHORITY_SERVICE_URL",
            "AUTHORITY_SERVICE_ALLOWED_HOST",
            "USER_SERVICE_URL",
            "USER_SERVICE_ALLOWED_HOST",
            "LOC_SERVICE_URL",
            "LOC_SERVICE_ALLOWED_HOST",
            "MSG_SERVICE_URL",
            "MSG_SERVICE_ALLOWED_HOST",
            "FAV_SERVICE_URL",
            "FAV_SERVICE_ALLOWED_HOST",
            "BLOCKS_SERVICE_URL",
            "BLOCKS_SERVICE_ALLOWED_HOST",
            "VERIFY_SERVICE_URL",
            "VERIFY_SERVICE_ALLOWED_HOST",
            "CORS_ORIGINS",
        ];
        let missing: Vec<_> = required.iter().filter(|k| env::var(k).is_err()).collect();
        if !missing.is_empty() {
            return Err(format!(
                "FATAL: missing env vars: {}",
                missing.iter().map(|k| **k).collect::<Vec<_>>().join(", ")
            ));
        }
        Ok(Self {
            port: env::var("PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(3000),
            cors_origins: env::var("CORS_ORIGINS")
                .unwrap()
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            authority_url: parse_service_url(
                &env::var("AUTHORITY_SERVICE_URL").unwrap(),
                "AUTHORITY_SERVICE_URL",
                &env::var("AUTHORITY_SERVICE_ALLOWED_HOST").unwrap(),
            )?,
            user_url: parse_service_url(
                &env::var("USER_SERVICE_URL").unwrap(),
                "USER_SERVICE_URL",
                &env::var("USER_SERVICE_ALLOWED_HOST").unwrap(),
            )?,
            loc_url: parse_service_url(
                &env::var("LOC_SERVICE_URL").unwrap(),
                "LOC_SERVICE_URL",
                &env::var("LOC_SERVICE_ALLOWED_HOST").unwrap(),
            )?,
            msg_url: parse_service_url(
                &env::var("MSG_SERVICE_URL").unwrap(),
                "MSG_SERVICE_URL",
                &env::var("MSG_SERVICE_ALLOWED_HOST").unwrap(),
            )?,
            fav_url: parse_service_url(
                &env::var("FAV_SERVICE_URL").unwrap(),
                "FAV_SERVICE_URL",
                &env::var("FAV_SERVICE_ALLOWED_HOST").unwrap(),
            )?,
            blocks_url: parse_service_url(
                &env::var("BLOCKS_SERVICE_URL").unwrap(),
                "BLOCKS_SERVICE_URL",
                &env::var("BLOCKS_SERVICE_ALLOWED_HOST").unwrap(),
            )?,
            verify_url: parse_service_url(
                &env::var("VERIFY_SERVICE_URL").unwrap(),
                "VERIFY_SERVICE_URL",
                &env::var("VERIFY_SERVICE_ALLOWED_HOST").unwrap(),
            )?,
        })
    }
}

// ── App state ─────────────────────────────────────────────────────────────────

#[derive(Clone)]
pub struct AppState {
    pub cors_origins: Vec<String>,
    /// Verifies user tokens (WebSocket handshake). Holds no signing key.
    pub decoder: bbn_auth::TokenDecoder,
    pub authority_url: String,
    pub user_url: String,
    pub loc_url: String,
    pub msg_url: String,
    pub fav_url: String,
    pub blocks_url: String,
    pub verify_url: String,
    pub http: reqwest::Client,
    pub svc_token_cache: Arc<ServiceTokenCache>,
    /// Signs the per-service identity assertions (GATEWAY_ASSERTION_SIGNING_KEY).
    pub assertions: bbn_auth::GatewayAssertions,
    pub lim_login: LiveLimiter,
    pub lim_register: LiveLimiter,
    pub lim_guest: LiveLimiter,
    pub lim_api: LiveLimiter,
    pub lim_msg: LiveLimiter,
    /// The live human check (per client address): a check is two requests.
    pub lim_verify: LiveLimiter,
    /// How the live human check is used (off / required / later): asked from the verification service, kept here and
    /// refreshed every minute (see mode.rs); `required` until the first answer.
    pub verification_mode: Arc<RwLock<String>>,
    pub health_cache: Arc<Mutex<Option<HealthCache>>>,
    pub send_buckets: SendBuckets,
}

/// The largest body of `POST /api/verify/frames` (the service refuses more than this too).
const VERIFY_FRAMES_BODY_LIMIT: usize = 3 * 1024 * 1024;
/// The largest body of `PUT /api/verify/headshot` (one sealed JPEG; the service refuses more than this too).
const VERIFY_HEADSHOT_BODY_LIMIT: usize = 400 * 1024;

// ── Main ──────────────────────────────────────────────────────────────────────

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).init();

    let cfg = Config::from_env().unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(1);
    });
    proxy::set_log_shape(match env::var("LOG_XFF_SHAPE").as_deref() {
        Ok("1") => 1,
        Ok("2") => 2,
        _ => 0,
    });
    // How many proxies in front of the gateway write X-Forwarded-For (see proxy::client_ip).
    proxy::set_trusted_hops(proxy::parse_trusted_hops(env::var("TRUSTED_PROXY_HOPS").ok().as_deref()).unwrap_or_else(
        |e| {
            eprintln!("FATAL: {e}");
            std::process::exit(1);
        },
    ));

    let svc_cache = Arc::new(ServiceTokenCache::from_env(bbn_auth::Role::GATEWAY).unwrap_or_else(|e| {
        eprintln!("FATAL: {e}");
        std::process::exit(1);
    }));
    let http = reqwest::Client::builder()
        .tcp_keepalive(Duration::from_secs(30))
        .pool_max_idle_per_host(50)
        .build()
        .expect("HTTP client");

    // Load initial rate-limit config + body limit from admin_settings
    let mut body_limit_bytes: usize = 65536;
    if let Ok(svc_tok) = svc_cache.get("gateway").await {
        if let Ok(resp) = http
            .get(format!("{}/internal/settings", cfg.user_url))
            .header("X-Service-Token", &svc_tok)
            .timeout(Duration::from_secs(5))
            .send()
            .await
        {
            if let Ok(json) = resp.json::<serde_json::Value>().await {
                body_limit_bytes = json["http_body_limit_bytes"].as_i64().unwrap_or(65536) as usize;
            }
        }
    }

    let decoder = bbn_auth::TokenDecoder::from_env(bbn_auth::Role::GATEWAY).unwrap_or_else(|e| {
        eprintln!("FATAL: {e}");
        std::process::exit(1);
    });
    let assertions = bbn_auth::GatewayAssertions::from_env().unwrap_or_else(|e| {
        eprintln!("FATAL: {e}");
        std::process::exit(1);
    });
    let state = AppState {
        cors_origins: cfg.cors_origins.clone(),
        decoder,
        assertions,
        authority_url: cfg.authority_url,
        user_url: cfg.user_url,
        loc_url: cfg.loc_url,
        msg_url: cfg.msg_url,
        fav_url: cfg.fav_url,
        blocks_url: cfg.blocks_url,
        verify_url: cfg.verify_url,
        http,
        svc_token_cache: svc_cache,
        lim_login: live_lim(10, Duration::from_secs(900)),
        lim_register: live_lim(5, Duration::from_secs(3600)),
        lim_guest: live_lim(40, Duration::from_secs(3600)),
        lim_api: live_lim(120, Duration::from_secs(60)),
        lim_msg: live_lim(30, Duration::from_secs(60)),
        lim_verify: live_lim(60, Duration::from_secs(3600)),
        verification_mode: Arc::new(RwLock::new(mode::DEFAULT.to_string())),
        health_cache: Arc::new(Mutex::new(None)),
        send_buckets: Arc::new(Mutex::new(HashMap::new())),
    };

    // Background: the live human check's mode belongs to the verification service (VERIFICATION_MODE there). Asked for at
    // start and then every 60 s, kept in memory, so a registration never causes a lookup; a failed answer keeps the
    // last good value.
    {
        let s3 = state.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(60));
            loop {
                interval.tick().await;
                let Ok(token) = s3.svc_token_cache.get("gateway").await else { continue };
                let fetched = mode::fetch(&s3.http, &s3.verify_url, &token).await;
                if mode::store(&s3.verification_mode, fetched) {
                    println!("[gateway] verification mode is now {}", mode::current(&s3.verification_mode));
                }
            }
        });
    }

    // Background: refresh rate limiters from admin_settings every 60 s
    {
        let s2 = state.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(60));
            loop {
                interval.tick().await;
                let svc_tok = match s2.svc_token_cache.get("gateway").await {
                    Ok(t) => t,
                    Err(_) => continue,
                };
                let json = match s2
                    .http
                    .get(format!("{}/internal/settings", s2.user_url))
                    .header("X-Service-Token", &svc_tok)
                    .timeout(Duration::from_secs(5))
                    .send()
                    .await
                {
                    Ok(r) if r.status().is_success() => match r.json::<serde_json::Value>().await {
                        Ok(j) => j,
                        Err(_) => continue,
                    },
                    _ => continue,
                };
                let get_u32 = |k: &str, d: u32| json[k].as_i64().unwrap_or(d as i64) as u32;
                let get_u64 = |k: &str, d: u64| json[k].as_i64().unwrap_or(d as i64) as u64;
                macro_rules! refresh {
                    ($lim:expr, $max_k:expr, $win_k:expr, $dm:expr, $dw:expr) => {
                        rate::retune(&$lim, get_u32($max_k, $dm), Duration::from_secs(get_u64($win_k, $dw)));
                    };
                }
                refresh!(s2.lim_login, "login_rate_max", "login_rate_window_secs", 10, 900);
                refresh!(s2.lim_register, "register_rate_max", "register_rate_window_secs", 5, 3600);
                refresh!(s2.lim_guest, "guest_rate_max", "guest_rate_window_secs", 40, 3600);
                refresh!(s2.lim_api, "api_rate_max", "api_rate_window_secs", 120, 60);
                refresh!(s2.lim_msg, "msg_ip_rate_max", "msg_ip_rate_window_secs", 30, 60);
                refresh!(s2.lim_verify, "verify_rate_max", "verify_rate_window_secs", 60, 3600);
            }
        });
    }

    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::list(cfg.cors_origins.iter().filter_map(|o| o.parse().ok()).collect::<Vec<_>>()))
        .allow_methods(AllowMethods::list([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ]))
        .allow_headers(AllowHeaders::list([header::CONTENT_TYPE, header::AUTHORIZATION]));

    use handlers::*;
    let app = Router::new()
        // Health
        .route("/health", get(health_gateway))
        .route("/api/health", get(health_api))
        // Auth (public — proxied to authority-service)
        .route("/api/auth/guest", post(auth_guest))
        .route("/api/auth/register/start", post(auth_register_start))
        .route("/api/auth/register/finish", post(auth_register_finish))
        .route("/api/auth/login/start", post(auth_login_start))
        .route("/api/auth/login/finish", post(auth_login_finish))
        .route("/api/auth/logout", post(auth_logout))
        .route("/api/auth/lock", post(auth_lock))
        .route("/api/auth/reauth/start", post(auth_reauth_start))
        .route("/api/auth/reauth/finish", post(auth_reauth_finish))
        .route("/api/auth/session", get(auth_session))
        .route("/api/auth/ws-ticket", post(auth_ws_ticket))
        .route("/api/auth/status", get(auth_status))
        .route("/api/auth/verification", post(auth_verification))
        // Users
        .route("/api/users/me", get(users_get_me).put(users_put_me).delete(users_delete_me))
        .route("/api/users/me/preferences", get(users_get_preferences).put(users_put_preferences))
        .route("/api/users/me/keys", get(users_get_keys).put(users_put_keys))
        .route("/api/users/me/signout-all", post(users_signout_all))
        .route("/api/users/me/password/start", post(users_pw_change_start))
        .route("/api/users/me/password/finish", post(users_pw_change_finish))
        .route("/api/users/search", get(users_search))
        .route("/api/users/{userId}/profile", get(users_profile))
        // Location
        .route("/api/location", put(loc_put).delete(loc_delete))
        .route("/api/location/nearby", get(loc_nearby))
        // Messages (tier-gated)
        .route("/api/messages", get(msg_list))
        .route("/api/messages/{id}", get(msg_thread).post(msg_send).delete(msg_delete))
        // Tiers (public info)
        .route("/api/tiers/radius/nearby/{tier}", get(tiers_nearby_radius))
        .route("/api/tiers/radius/message/{tier}", get(tiers_msg_radius))
        .route("/api/tiers/{tier}/info", get(tiers_info))
        // Client config (public, read-only)
        .route("/api/config/client", get(config_client))
        // Favourites (tier-gated)
        .route("/api/favourites", get(fav_list))
        .route("/api/favourites/is-mutual/{uid}", get(fav_is_mutual))
        .route("/api/favourites/{uid}", post(fav_add).delete(fav_remove))
        // Blocks
        // Live human check (guests allowed). The frames carry up to 16 sealed images: only this route may be larger
        // than the global body limit, and only up to the bound the verification service itself enforces.
        .route("/api/verify/session", post(verify_session))
        .route("/api/verify/frames", post(verify_frames).layer(DefaultBodyLimit::max(VERIFY_FRAMES_BODY_LIMIT)))
        // The sealed headshot (registered accounts, their own only; the service decides). Also larger than the global limit.
        .route(
            "/api/verify/headshot",
            get(verify_headshot_get)
                .put(verify_headshot_put)
                .delete(verify_headshot_delete)
                .layer(DefaultBodyLimit::max(VERIFY_HEADSHOT_BODY_LIMIT)),
        )
        .route("/api/blocks", get(blocks_list))
        .route("/api/blocks/{uid}", post(blocks_add).delete(blocks_remove))
        // Notifications
        .route("/api/notifications", get(notif_list))
        .route("/api/notifications/{id}", delete(notif_delete))
        // Admin
        .route("/api/admin/config", get(admin_get_config))
        .route("/api/admin/location-config", get(admin_loc_config))
        .route("/api/admin/settings", get(admin_get_settings))
        .route("/api/admin/settings/{key}", put(admin_put_setting))
        .route("/api/admin/users", get(admin_users))
        .route("/api/admin/users/{id}", patch(admin_patch_user))
        .route("/api/admin/users/{id}/tier", patch(admin_patch_tier))
        .route("/api/admin/users/{id}/role", patch(admin_patch_role))
        .route("/api/admin/users/{id}/api-access", patch(admin_patch_api_access))
        .route("/api/admin/users/{id}/signout", post(admin_signout_user))
        .route("/api/admin/venues/{id}/manager", patch(admin_patch_venue_manager))
        .route("/api/admin/tiers", get(admin_tiers_list).post(admin_tiers_post))
        .route("/api/admin/tiers/{name}", put(admin_tiers_put).delete(admin_tiers_delete))
        .route("/api/admin/features", get(admin_features_list).post(admin_features_post))
        .route("/api/admin/features/{name}", put(admin_features_put).delete(admin_features_delete))
        // Manager
        .route("/api/manager/venues", get(manager_venues_list).post(manager_venues_post))
        .route("/api/manager/venues/{id}", put(manager_venue_put).delete(manager_venue_delete))
        // WebSocket
        .route("/ws/location", get(ws::ws_location))
        .route("/ws/messages", get(ws::ws_messages))
        .fallback(|| async { (axum::http::StatusCode::NOT_FOUND, Json(json!({ "error": "Not found." }))) })
        .layer(DefaultBodyLimit::max(body_limit_bytes))
        .layer(cors)
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{}", cfg.port)).await.unwrap();
    println!("[gateway] Running on :{}", cfg.port);
    axum::serve(listener, app).await.unwrap();
}

#[cfg(test)]
mod verify_limit_tests {
    use super::*;
    use axum::{Router, body::Bytes, routing::post};

    /// The same layering as the real router: a global limit, and a larger one on the frames route only.
    fn app() -> Router {
        Router::new()
            .route(
                "/api/verify/frames",
                post(|b: Bytes| async move { b.len().to_string() })
                    .layer(DefaultBodyLimit::max(VERIFY_FRAMES_BODY_LIMIT)),
            )
            .route(
                "/api/verify/headshot",
                post(|b: Bytes| async move { b.len().to_string() })
                    .layer(DefaultBodyLimit::max(VERIFY_HEADSHOT_BODY_LIMIT)),
            )
            .route("/api/other", post(|b: Bytes| async move { b.len().to_string() }))
            .layer(DefaultBodyLimit::max(65536))
    }

    async fn post_len(path: &str, n: usize) -> u16 {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            axum::serve(l, app()).await.unwrap();
        });
        reqwest::Client::new()
            .post(format!("http://127.0.0.1:{port}{path}"))
            .body(vec![0u8; n])
            .send()
            .await
            .unwrap()
            .status()
            .as_u16()
    }

    #[tokio::test]
    async fn only_the_frames_route_may_exceed_the_global_limit_and_only_up_to_its_own() {
        assert_eq!(post_len("/api/other", 60_000).await, 200);
        assert_eq!(post_len("/api/other", 70_000).await, 413, "the global limit still holds elsewhere");
        assert_eq!(post_len("/api/verify/frames", 2 * 1024 * 1024).await, 200);
        assert_eq!(post_len("/api/verify/frames", VERIFY_FRAMES_BODY_LIMIT + 1).await, 413);
        assert_eq!(post_len("/api/verify/headshot", 300 * 1024).await, 200);
        assert_eq!(post_len("/api/verify/headshot", VERIFY_HEADSHOT_BODY_LIMIT + 1).await, 413);
    }

    // Guard: the real router must use that layering for exactly these two routes. The patterns are assembled from
    // pieces so that this test's own text cannot satisfy them.
    #[test]
    fn the_real_router_wires_the_verification_routes_with_their_own_limit() {
        // layout-independent: the formatter may break lines anywhere, so compare without whitespace
        let squash = |t: &str| t.split_whitespace().collect::<String>();
        let src = squash(include_str!("main.rs"));
        let frames = [
            ".route(\"/api/verify/frames\",  ",
            "post(verify_frames)",
            ".layer(DefaultBodyLimit::max(VERIFY_FRAMES_BODY_LIMIT))",
        ]
        .concat();
        let session = [".route(\"/api/verify/session\", ", "post(verify_session))"].concat();
        assert!(src.contains(&squash(&frames)), "the frames route lost its own body limit");
        assert!(src.contains(&squash(&session)), "the session route is not wired");
        let headshot = [
            ".route(\"/api/verify/headshot\", ",
            "get(verify_headshot_get).put(verify_headshot_put).delete(verify_headshot_delete)",
            ".layer(DefaultBodyLimit::max(VERIFY_HEADSHOT_BODY_LIMIT))",
        ]
        .concat();
        assert!(src.contains(&squash(&headshot)), "the headshot route lost its own body limit");
        // and no other route may carry that larger limit
        let larger = [".layer(DefaultBodyLimit::max(", "VERIFY_FRAMES_BODY_LIMIT"].concat();
        assert_eq!(
            src.matches(&squash(&larger)).count(),
            3,
            "the limit belongs to the real frames route only (the other two are this test: its model router and its pattern)"
        );
    }

    // Guard: deleting an account asks the verification service to delete the sealed headshot BEFORE the account itself
    // goes (so nothing of it outlives the request). Patterns are assembled so this test cannot satisfy itself.
    #[test]
    fn account_deletion_removes_the_headshot_first() {
        let src = include_str!("handlers.rs");
        let start = src.find(["pub async fn users_", "delete_me"].concat().as_str()).expect("the delete handler");
        let body = &src[start..start + src[start..].find("\n}\n").unwrap()];
        let headshot = body.find(["/verify/", "headshot"].concat().as_str()).expect("it deletes the headshot");
        let account = body.find(["format!(\"{}/users/", "me\""].concat().as_str()).expect("it deletes the account");
        assert!(headshot < account, "the headshot must be deleted before the account");
    }

    // Guard: the mode is served from the copy kept in memory; the page's config request never causes a lookup.
    // (Patterns are assembled so this test cannot satisfy itself.)
    #[test]
    fn the_mode_is_served_from_memory_and_looked_up_only_by_the_background_task() {
        let handlers = include_str!("handlers.rs");
        let start = handlers.find(["pub async fn config_", "client("].concat().as_str()).expect("the config handler");
        let body = &handlers[start..start + handlers[start..].find("\n}\n").unwrap()];
        assert!(
            body.contains(&["mode::current(&s.", "verification_mode)"].concat()),
            "the config must use the kept mode"
        );
        assert!(!body.contains(&["mode::", "fetch("].concat()), "a request must never ask the verification service");
        let main = include_str!("main.rs");
        assert_eq!(
            main.matches(&["mode::", "fetch(&s3."].concat()).count(),
            1,
            "exactly one place asks, the background task"
        );
    }
}
