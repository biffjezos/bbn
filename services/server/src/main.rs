// ============================================================
// bOOmbOOm.NOW! — server
//
// HTML server (Tera SSR) + reverse proxy facade to gateway.
// Replaces Jekyll / GitHub Pages. See T-28.
//
// Required env vars:
//   GATEWAY_URL            — full URL of the gateway service
//   GATEWAY_ALLOWED_HOST   — hostname validation for GATEWAY_URL
//   USER_TOKEN_PUBLIC_KEYS — Ed25519 public keys of the login tokens (see auth-adapter/src/config.rs)
//
// Optional env vars:
//   PORT          — listen port (default 8080)
//   STATIC_DIR    — path to static assets (default ./static)
//   TEMPLATES_DIR — path to Tera templates dir (default ./templates)
//   I18N_DIR      — path to the language folders i18n/<lang>/*.toml (default ./i18n)
//   ASSET_VERSION — cache-bust string injected into template asset hrefs
//   MAP_TILE_URL         — Leaflet tile URL template, https only
//                          (default https://tile.openstreetmap.org/{z}/{x}/{y}.png)
//   MAP_TILE_ATTRIBUTION — attribution HTML shown on the map (default: OpenStreetMap)
//   MAP_TILE_MAX_ZOOM    — max zoom of the tile provider (default 19)
//   MAP_TILE_DARK_FILTER — "1" darkens the tiles with a CSS filter (default off)
//   CSP_MODE             — "off" | "report" (default) | "enforce": Content-Security-Policy, see security.rs
//   KEY_FINGERPRINT      — `on` (default) or `off`: the optional fingerprint (safety number) panel in message
//                          threads. Key pinning and the block after an unexpected key change are always on.
//   PASSWORD_MIN_LENGTH  — minimum length of a NEW password, 8–128 (default 8). The server never sees
//                          passwords (OPAQUE), so it defines the rule here once and every page hands it
//                          to the browser, which enforces it for registration and password change.
// ============================================================

mod guards;
mod i18n;
mod proxy;
mod security;
mod session;

use std::{collections::HashMap, env, path::Path as FsPath, sync::Arc, time::Duration};

use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{Html, IntoResponse, Json, Response},
    routing::{any, get, post},
    Router,
};
use guards::AuthContext;
use serde::{Deserialize, Serialize};
use tera::{Context, Tera};
use tower_http::services::{ServeDir, ServeFile};

// ── SSR data ──────────────────────────────────────────────────

/// Fields from GET /api/users/me used for SSR pre-population.
/// All optional so graceful degradation is automatic.
#[derive(Debug, Serialize, Deserialize, Default)]
struct MeData {
    nickname:     Option<String>,
    age:          Option<u32>,
    sex:          Option<String>,
    bio:          Option<String>,
    tier:         Option<String>,
    account_type: Option<String>,
    email:        Option<String>,
}

/// Call GET {gateway_url}/api/users/me on behalf of the logged-in user.
/// Returns None on any error (network, timeout, 4xx/5xx, parse failure).
/// Timeout is 3 s — page still renders if the gateway is slow or down.
async fn fetch_me(
    client: &reqwest::Client,
    gateway_url: &str,
    token: &str,
) -> Option<MeData> {
    let res = client
        .get(format!("{gateway_url}/api/users/me"))
        .header("Authorization", format!("Bearer {token}"))
        .timeout(Duration::from_secs(3))
        .send()
        .await
        .ok()?;
    if !res.status().is_success() {
        return None;
    }
    res.json::<MeData>().await.ok()
}

pub struct AppState {
    pub gateway_url:   String,
    pub http_client:   reqwest::Client,
    /// One template engine per language: each has its own `t()` function.
    pub tera:          HashMap<String, Tera>,
    pub i18n:          i18n::I18n,
    pub asset_version: String,
    /// Verifies the `bbn_tok` cookie. Holds no signing key.
    pub decoder:       bbn_auth::TokenDecoder,
    pub map: MapConfig,
    /// The one password rule (see PASSWORD_MIN_LENGTH).
    pub password_min_length: usize,
    /// KEY_FINGERPRINT: show the optional fingerprint panel (safety number) in message threads.
    pub key_fingerprint: bool,
    /// ATTESTATION_PUBLIC_KEYS (`kid:base64`): the public key the page pins to check that the key it seals the camera
    /// frames to really came from the verification service. `None`: the page cannot open a verification channel.
    pub verification_keys: Option<String>,
}

/// Map tile settings exposed to the browser via <meta> tags in base.html.
#[derive(Clone)]
pub struct MapConfig {
    pub tile_url:     String,
    pub attribution:  String,
    pub max_zoom:     u8,
    pub dark_filter:  bool,
}

const DEFAULT_TILE_URL: &str = "https://tile.openstreetmap.org/{z}/{x}/{y}.png";
const DEFAULT_TILE_ATTR: &str =
    "&copy; <a href=\"https://www.openstreetmap.org/copyright\">OpenStreetMap</a> contributors";

impl MapConfig {
    fn from_env() -> Self {
        let url = env::var("MAP_TILE_URL").unwrap_or_else(|_| DEFAULT_TILE_URL.into());
        let tile_url = if url.starts_with("https://") {
            url
        } else {
            tracing::warn!("MAP_TILE_URL must start with https:// — using the default tile URL");
            DEFAULT_TILE_URL.to_string()
        };
        MapConfig {
            tile_url,
            attribution: env::var("MAP_TILE_ATTRIBUTION").unwrap_or_else(|_| DEFAULT_TILE_ATTR.into()),
            max_zoom: env::var("MAP_TILE_MAX_ZOOM").ok().and_then(|v| v.parse().ok()).unwrap_or(19),
            dark_filter: env::var("MAP_TILE_DARK_FILTER").map(|v| v == "1").unwrap_or(false),
        }
    }
}

// ── Template rendering ────────────────────────────────────────

fn render(state: &AppState, headers: &HeaderMap, template: &str, mut ctx: Context, auth: AuthContext) -> Response {
    let lang = state.i18n.resolve(headers);
    // The page title comes from the language file (handlers pass its key).
    if let Some(key) = ctx.get("page_title_key").and_then(|v| v.as_str()).map(str::to_string) {
        let title = state.i18n.messages(&lang).and_then(|m| m.get(&key).cloned()).unwrap_or(key);
        ctx.insert("page_title", &title);
    }
    ctx.insert("lang",           &lang);
    ctx.insert("languages",      state.i18n.available());
    ctx.insert("asset_version",  &state.asset_version);
    ctx.insert("password_min",   &state.password_min_length);
    ctx.insert("key_fingerprint", &state.key_fingerprint);
    ctx.insert("verification_keys", &state.verification_keys);
    ctx.insert("map_tile_url",   &state.map.tile_url);
    ctx.insert("map_tile_attr",  &state.map.attribution);
    ctx.insert("map_max_zoom",   &state.map.max_zoom);
    ctx.insert("map_dark_filter", &state.map.dark_filter);
    ctx.insert("is_logged_in",   &auth.is_logged_in);
    ctx.insert("nickname",       &auth.nickname);
    ctx.insert("tier",           &auth.tier);
    ctx.insert("role",           &auth.role);
    ctx.insert("sex",            &auth.sex);
    let tera = state.tera.get(&lang).or_else(|| state.tera.get(i18n::DEFAULT_LANG)).expect("default language engine");
    match tera.render(template, &ctx) {
        Ok(html) => Html(html).into_response(),
        Err(e) => {
            tracing::error!("template render error for {template}: {e}");
            (StatusCode::INTERNAL_SERVER_ERROR, "Template error").into_response()
        }
    }
}

// GET /i18n/<lang>.json — the same messages as the pages use, for the browser scripts.
async fn i18n_json(State(state): State<Arc<AppState>>, Path(file): Path<String>) -> Response {
    let Some(code) = file.strip_suffix(".json") else { return StatusCode::NOT_FOUND.into_response() };
    match state.i18n.messages(code) {
        Some(m) => (
            [(axum::http::header::CACHE_CONTROL, "no-cache")],
            Json(&*m),
        ).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

// ── Handlers ──────────────────────────────────────────────────

async fn health() -> impl IntoResponse {
    "OK"
}

// Public pages — guard optional (serves everyone, injects auth context if present)

async fn page_index(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let auth = guards::check_auth(&headers, &state.decoder);
    let mut ctx = Context::new();
    ctx.insert("page_title", "");
    render(&state, &headers, "pages/index.html", ctx, auth)
}

async fn page_donate(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let auth = guards::check_auth(&headers, &state.decoder);
    let mut ctx = Context::new();
    ctx.insert("page_title_key", "donate.page.title");
    render(&state, &headers, "pages/donate.html", ctx, auth)
}

async fn page_profile_view(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let auth = guards::check_auth(&headers, &state.decoder);
    let mut ctx = Context::new();
    ctx.insert("page_title_key", "profile_view.page.title");
    render(&state, &headers, "pages/profile-view.html", ctx, auth)
}

// Protected pages — require valid user JWT

async fn page_messages(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    match guards::require_user(&headers, &state.decoder) {
        Ok(auth) => {
            let mut ctx = Context::new();
            ctx.insert("page_title_key", "messages.page.title");
            render(&state, &headers, "pages/messages.html", ctx, auth)
        }
        Err(redirect) => redirect,
    }
}

async fn page_messages_thread(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    match guards::require_user(&headers, &state.decoder) {
        Ok(auth) => {
            let mut ctx = Context::new();
            ctx.insert("page_title_key", "thread.page.title");
            render(&state, &headers, "pages/messages-thread.html", ctx, auth)
        }
        Err(redirect) => redirect,
    }
}

async fn page_profile(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    match guards::require_user(&headers, &state.decoder) {
        Ok(auth) => {
            let me = match &auth.raw_token {
                Some(t) => fetch_me(&state.http_client, &state.gateway_url, t).await,
                None    => None,
            };
            let mut ctx = Context::new();
            ctx.insert("page_title_key", "profile.page.title");
            ctx.insert("ssr_me", &me);
            render(&state, &headers, "pages/profile.html", ctx, auth)
        }
        Err(redirect) => redirect,
    }
}

async fn page_favourites(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    match guards::require_user(&headers, &state.decoder) {
        Ok(auth) => {
            let mut ctx = Context::new();
            ctx.insert("page_title_key", "favourites.page.title");
            render(&state, &headers, "pages/favourites.html", ctx, auth)
        }
        Err(redirect) => redirect,
    }
}

async fn page_settings(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    match guards::require_user(&headers, &state.decoder) {
        Ok(auth) => {
            let me = match &auth.raw_token {
                Some(t) => fetch_me(&state.http_client, &state.gateway_url, t).await,
                None    => None,
            };
            let mut ctx = Context::new();
            ctx.insert("page_title_key", "settings.page.title");
            ctx.insert("ssr_me", &me);
            render(&state, &headers, "pages/settings.html", ctx, auth)
        }
        Err(redirect) => redirect,
    }
}

// Admin-only page

async fn page_admin(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    match guards::require_admin(&headers, &state.decoder) {
        Ok(auth) => {
            let mut ctx = Context::new();
            ctx.insert("page_title_key", "admin.page.title");
            render(&state, &headers, "pages/admin.html", ctx, auth)
        }
        Err(redirect) => redirect,
    }
}

// ── Password policy ───────────────────────────────────────────

const PASSWORD_MIN_DEFAULT: usize = 8;
const PASSWORD_MIN_FLOOR:   usize = 8;
const PASSWORD_MIN_CEIL:    usize = 128;

/// `KEY_FINGERPRINT`: `on` (default, also when unset or empty) or `off`. Anything else stops the server at start,
/// so a typo cannot silently switch the option off. It only controls the optional fingerprint panel; pinning a
/// contact's key and blocking messages after an unexpected key change are always on.
fn parse_key_fingerprint(raw: Option<&str>) -> Result<bool, String> {
    match raw.map(|r| r.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") | Some("on") => Ok(true),
        Some("off") => Ok(false),
        Some(other) => Err(format!("KEY_FINGERPRINT must be 'on' or 'off', got '{other}'")),
    }
}

/// `PASSWORD_MIN_LENGTH`: unset = 8; anything that is not a number in 8..=128 stops the server at
/// start, so the rule can never silently end up weaker than intended.
fn parse_password_min_length(raw: Option<&str>) -> Result<usize, String> {
    let Some(raw) = raw.map(str::trim).filter(|r| !r.is_empty()) else { return Ok(PASSWORD_MIN_DEFAULT) };
    match raw.parse::<usize>() {
        Ok(n) if (PASSWORD_MIN_FLOOR..=PASSWORD_MIN_CEIL).contains(&n) => Ok(n),
        _ => Err(format!("PASSWORD_MIN_LENGTH must be a whole number from {PASSWORD_MIN_FLOOR} to {PASSWORD_MIN_CEIL}, got '{raw}'")),
    }
}

#[cfg(test)]
mod password_policy_tests {
    use super::parse_password_min_length as parse;

    #[test]
    fn default_and_bounds() {
        assert_eq!(parse(None), Ok(8));
        assert_eq!(parse(Some("")), Ok(8));
        assert_eq!(parse(Some(" 12 ")), Ok(12));
        assert_eq!(parse(Some("8")), Ok(8));
        assert_eq!(parse(Some("128")), Ok(128));
        for bad in ["7", "0", "129", "-1", "abc", "8.5"] {
            assert!(parse(Some(bad)).is_err(), "{bad} must be refused");
        }
    }
}

// ── Main ──────────────────────────────────────────────────────

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt::init();

    // ── Config ───────────────────────────────────────────
    let gateway_url = env::var("GATEWAY_URL").expect("GATEWAY_URL is required");
    let gateway_host =
        env::var("GATEWAY_ALLOWED_HOST").expect("GATEWAY_ALLOWED_HOST is required");
    let decoder = bbn_auth::TokenDecoder::from_env(bbn_auth::Role::SERVER)
        .unwrap_or_else(|e| { eprintln!("FATAL: {e}"); std::process::exit(1); });
    let port: u16 = env::var("PORT")
        .unwrap_or_else(|_| "8080".into())
        .parse()
        .expect("PORT must be a number");
    let static_dir    = env::var("STATIC_DIR").unwrap_or_else(|_| "./static".into());
    let templates_dir = env::var("TEMPLATES_DIR").unwrap_or_else(|_| "./templates".into());
    let csp_mode = security::CspMode::parse(env::var("CSP_MODE").ok().as_deref())
        .unwrap_or_else(|e| { eprintln!("FATAL: {e}"); std::process::exit(1); });
    let map = MapConfig::from_env();
    let security_cfg = security::SecurityConfig {
        mode: csp_mode,
        tile_origin: security::origin_of_tile_url(&map.tile_url),
        report_key: security::new_report_key(),
    };
    let password_min_length = parse_password_min_length(env::var("PASSWORD_MIN_LENGTH").ok().as_deref())
        .unwrap_or_else(|e| { eprintln!("FATAL: {e}"); std::process::exit(1); });
    // Optional: without it the check cannot start (the page refuses an unauthenticated key), the server still does.
    let verification_keys = bbn_auth::page_keys_from_env().unwrap_or_else(|e| { eprintln!("{e}"); std::process::exit(1); });
    let key_fingerprint = parse_key_fingerprint(env::var("KEY_FINGERPRINT").ok().as_deref())
        .unwrap_or_else(|e| { eprintln!("FATAL: {e}"); std::process::exit(1); });
    let asset_version = env::var("ASSET_VERSION")
        .or_else(|_| env::var("RAILWAY_GIT_COMMIT_SHA").map(|s| s[..s.len().min(7)].to_string()))
        .unwrap_or_else(|_| "dev".into());

    validate_gateway_url(&gateway_url, &gateway_host);

    // ── Translations + Tera (one engine per language) ───
    let i18n_dir = env::var("I18N_DIR").unwrap_or_else(|_| "./i18n".into());
    let i18n = i18n::I18n::load(FsPath::new(&i18n_dir))
        .unwrap_or_else(|e| panic!("failed to load translations from {i18n_dir}: {e}"));
    let base_tera = Tera::new(&format!("{templates_dir}/**/*.html"))
        .unwrap_or_else(|e| panic!("failed to load templates from {templates_dir}: {e}"));
    let mut tera: HashMap<String, Tera> = HashMap::new();
    for code in i18n.codes() {
        let mut t = base_tera.clone();
        t.register_function("t", i18n::tera_function(i18n.messages(code).expect("messages")));
        tera.insert(code.clone(), t);
    }
    tracing::info!("languages loaded: {:?}", i18n.available().iter().map(|l| l.code.as_str()).collect::<Vec<_>>());

    let state = Arc::new(AppState {
        gateway_url: gateway_url.trim_end_matches('/').to_string(),
        http_client: reqwest::Client::new(),
        tera,
        i18n,
        asset_version,
        decoder,
        map,
        password_min_length,
        key_fingerprint,
        verification_keys,
    });

    // ── Routes ───────────────────────────────────────────
    let app = Router::new()
        // Health
        .route("/health", get(health))
        .route("/i18n/{file}", get(i18n_json))
        // API proxy — all methods
        .route("/api/session", get(session::session))
        .route("/api/auth/logout", post(session::logout))
        .route("/api/{*rest}", any(proxy::proxy_api))
        // WebSocket proxy
        .route("/ws/{*rest}", get(proxy::proxy_ws))
        // Public page routes
        .route("/", get(page_index))
        .route("/donate/", get(page_donate))
        .route("/profile/view/", get(page_profile_view))
        // Protected page routes (user)
        .route("/messages/", get(page_messages))
        .route("/messages/thread/", get(page_messages_thread))
        .route("/profile/", get(page_profile))
        .route("/favourites/", get(page_favourites))
        .route("/settings/", get(page_settings))
        // Admin-only page route
        .route("/admin/", get(page_admin))
        // Static assets
        .nest_service("/assets", ServeDir::new(format!("{static_dir}/assets")))
        .nest_service("/scripts", ServeDir::new(format!("{static_dir}/scripts")))
        .nest_service("/styles", ServeDir::new(format!("{static_dir}/styles")))
        .nest_service("/vendor", ServeDir::new(format!("{static_dir}/vendor")))
        // CSP violation reports (size-limited and rate-limited, logs directive + origin only)
        .route("/csp-report", post(security::csp_report).with_state(security_cfg.report_key.clone()))
        // Root-level static files
        .route_service(
            "/service-worker.js",
            ServeFile::new(format!("{static_dir}/service-worker.js")),
        )
        .route_service(
            "/manifest.json",
            ServeFile::new(format!("{static_dir}/manifest.json")),
        )
        .with_state(state)
        .layer(axum::middleware::from_fn_with_state(security_cfg, security::headers));

    // ── Start ────────────────────────────────────────────
    tracing::info!("server listening on 0.0.0.0:{port}");
    tracing::info!("static dir: {static_dir}");
    tracing::info!("templates dir: {templates_dir}");
    tracing::info!("gateway: {gateway_url}");

    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port))
        .await
        .expect("failed to bind");

    axum::serve(listener, app).await.expect("server failed");
}

fn validate_gateway_url(raw: &str, expected_host: &str) {
    let parsed =
        url::Url::parse(raw).unwrap_or_else(|e| panic!("GATEWAY_URL is not a valid URL: {e}"));
    match parsed.scheme() {
        "http" | "https" => {}
        s => panic!("GATEWAY_URL scheme must be http or https, got '{s}'"),
    }
    let host = parsed.host_str().unwrap_or("");
    assert!(
        host == expected_host,
        "GATEWAY_URL host '{host}' does not match GATEWAY_ALLOWED_HOST '{expected_host}'"
    );
}

#[cfg(test)]
mod key_fingerprint_tests {
    use super::parse_key_fingerprint as parse;

    #[test]
    fn default_on_and_strict() {
        assert_eq!(parse(None), Ok(true));
        assert_eq!(parse(Some("")), Ok(true));
        assert_eq!(parse(Some(" ON ")), Ok(true));
        assert_eq!(parse(Some("off")), Ok(false));
        for bad in ["0", "false", "of", "yes", "1"] { assert!(parse(Some(bad)).is_err(), "{bad}"); }
    }
}

#[cfg(test)]
mod dockerfile_tests;

#[cfg(test)]
mod verification_meta_tests;
