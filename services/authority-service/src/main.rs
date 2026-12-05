// ============================================================
// bOOmbOOm.NOW! — authority-service (Rust)
//
// Merges auth-service (OPAQUE) + tiers-service into a single binary.
// Adds POST /authority/verify — the gateway's single identity-resolution call.
//
// Required env vars (same as auth-service + tiers-service):
//   USER_TOKEN_SIGNING_KEY / USER_TOKEN_PUBLIC_KEYS / SERVICE_PUBLIC_KEYS / GATEWAY_ASSERTION_PUBLIC_KEYS
//                        — Ed25519 keys, see auth-adapter/src/config.rs
//   MONGO_URI            — MongoDB connection string
//   EMAIL_PEPPER         — hex string ≥32 bytes (HMAC key for email hashing)
//   OPAQUE_SERVER_SETUP  — base64-encoded ServerSetup
//
// Optional:
//   PORT                       — listen port (default 8080)
//   DB_NAME                    — MongoDB database (default "boomboom")
//   ADMIN_SETUP_CODE           — (>= 16 characters) opens first-admin registration while no admin exists; with an
//                                admin it CLOSES the app for everybody but the admin until it is removed (gate.rs)
// ============================================================

mod activity;
mod auth;
mod gate;
mod session_open;
mod tiers;
mod verification;
mod verify;
mod ws_ticket;

use std::{
    env,
    sync::{Arc, RwLock},
    time::Duration,
};

use axum::{
    Router,
    extract::{FromRef, State},
    http::StatusCode,
    response::{IntoResponse, Json},
    routing::get,
};
use bbn_auth::{AuthContext, BbnOpaque};
use mongodb::{Client, Database, IndexModel, bson::doc, options::IndexOptions};
use serde_json::json;
use tokio::sync::RwLock as TokioRwLock;

use tiers::{FeaturesCache, TiersCache};

// ── Config ────────────────────────────────────────────────────────────────────

struct Config {
    port: u16,
    mongo_uri: String,
    db_name: String,
    email_pepper: String,
    opaque_setup_b64: String,
    setup_code: Option<gate::SetupCode>,
}

impl Config {
    fn from_env() -> Result<Self, String> {
        let required = ["MONGO_URI", "EMAIL_PEPPER"];
        let missing: Vec<&str> = required.iter().filter(|k| env::var(k).is_err()).copied().collect();
        if !missing.is_empty() {
            return Err(format!("FATAL: missing env vars: {}", missing.join(", ")));
        }
        let opaque_setup_b64 = match env::var("OPAQUE_SERVER_SETUP") {
            Ok(v) => v,
            Err(_) => {
                let encoded = bbn_auth::new_opaque_setup_b64();
                eprintln!("[authority] FATAL: OPAQUE_SERVER_SETUP is not set.");
                eprintln!("[authority] A new server setup has been generated.");
                eprintln!("[authority] Set this env var in Railway and restart:");
                eprintln!("[authority] OPAQUE_SERVER_SETUP={encoded}");
                std::process::exit(1);
            }
        };
        Ok(Self {
            port: env::var("PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(8080),
            mongo_uri: env::var("MONGO_URI").unwrap(),
            db_name: env::var("DB_NAME").unwrap_or_else(|_| "boomboom".to_string()),
            email_pepper: env::var("EMAIL_PEPPER").unwrap(),
            opaque_setup_b64,
            setup_code: gate::SetupCode::parse(env::var("ADMIN_SETUP_CODE").ok().as_deref())?,
        })
    }
}

// ── App state ─────────────────────────────────────────────────────────────────

/// A token lifetime setting from `meta_settings`, given the value in force (`None` at start). A failed read keeps the
/// value in force; the decision is `bbn_auth::session_slots::{api,user}_ttl_after_read` (one shared rule).
async fn read_ttl(
    db: &Database,
    key: &str,
    previous: Option<u64>,
    decide: fn(Option<u64>, mongodb::error::Result<Option<mongodb::bson::Document>>) -> u64,
) -> u64 {
    let read = db.collection::<mongodb::bson::Document>("meta_settings").find_one(doc! { "key": key }).await;
    if let Err(e) = &read {
        eprintln!("[authority] setting {key} not read, keeping the value in force: {e}");
    }
    decide(previous, read)
}

async fn read_api_ttl(db: &Database, previous: Option<u64>) -> u64 {
    read_ttl(db, bbn_auth::session_slots::API_TTL_KEY, previous, bbn_auth::session_slots::api_ttl_after_read).await
}

async fn read_user_ttl(db: &Database, previous: Option<u64>) -> u64 {
    read_ttl(db, bbn_auth::session_slots::USER_TTL_KEY, previous, bbn_auth::session_slots::user_ttl_after_read).await
}

#[derive(Clone)]
pub struct AppState {
    pub db: Database,
    pub auth: AuthContext,
    pub opaque: Arc<BbnOpaque>,
    /// Cached user JWT TTL from admin_settings. Refreshed every 60 s.
    pub user_jwt_ttl_secs: Arc<RwLock<u64>>,
    /// Cached lifetime of script (api) tokens (setting `jwt_api_ttl_secs`), same refresh.
    pub api_jwt_ttl_secs: Arc<RwLock<u64>>,
    pub tiers_cache: Arc<TokioRwLock<Option<TiersCache>>>,
    pub features_cache: Arc<TokioRwLock<Option<FeaturesCache>>>,
    /// Who may use the app (admin exists? setup code set?), see gate.rs.
    pub gate: Arc<gate::Gate>,
    /// Accepts the live human check's pass once (see verification.rs); `None` without ATTESTATION_PUBLIC_KEYS.
    pub attestations: Option<Arc<bbn_auth::AttestationConsumer>>,
    /// Marks accounts active (the only writer of the `activity` collection).
    pub activity: Arc<activity::ActivityWriter>,
}

impl FromRef<AppState> for AuthContext {
    fn from_ref(s: &AppState) -> Self {
        s.auth.clone()
    }
}
impl FromRef<AppState> for Database {
    fn from_ref(s: &AppState) -> Self {
        s.db.clone()
    }
}

// ── Health ────────────────────────────────────────────────────────────────────

async fn health(State(state): State<AppState>) -> impl IntoResponse {
    match state.db.run_command(doc! { "ping": 1 }).await {
        Ok(_) => Json(json!({ "ok": true })).into_response(),
        Err(_) => {
            (StatusCode::SERVICE_UNAVAILABLE, Json(json!({ "ok": false, "error": "DB unreachable" }))).into_response()
        }
    }
}

async fn not_found() -> impl IntoResponse {
    (StatusCode::NOT_FOUND, Json(json!({ "error": "Not found." })))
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

    let opaque = BbnOpaque::with_pepper(&cfg.opaque_setup_b64, &cfg.email_pepper, db.clone()).unwrap_or_else(|e| {
        eprintln!("FATAL: OPAQUE_SERVER_SETUP / EMAIL_PEPPER rejected: {e}");
        std::process::exit(1);
    });
    println!("[authority] DB connected.");

    if let Err(e) = common::activity::ensure_indexes(&db).await {
        eprintln!("[authority] activity indexes: {e}");
    }

    // TTL index on login sessions
    {
        let idx = IndexModel::builder()
            .keys(doc! { "createdAt": 1 })
            .options(IndexOptions::builder().expire_after(Duration::from_secs(20 * 60)).build())
            .build();
        if let Err(e) = db.collection::<mongodb::bson::Document>("sessions").create_index(idx).await {
            eprintln!("[authority] sessions TTL index: {e}");
        }
    }

    // Indexes this service's handlers rely on (previously created by the
    // removed migration-service). Idempotent; failures are logged, not fatal.
    {
        use mongodb::bson::Document;
        let uniq = |keys: Document, name: Option<&str>, sparse: bool| {
            let mut o = IndexOptions::builder().unique(true).sparse(sparse).build();
            o.name = name.map(String::from);
            IndexModel::builder().keys(keys).options(o).build()
        };
        let wanted: [(&str, IndexModel); 4] = [
            ("users", uniq(doc! { "emailHash": 1 }, Some("emailHash_1"), true)),
            ("sessions", uniq(doc! { "guestId": 1 }, None, false)),
            ("meta_tiers", uniq(doc! { "name": 1 }, None, false)),
            ("meta_features", uniq(doc! { "name": 1 }, None, false)),
        ];
        for (coll, idx) in wanted {
            if let Err(e) = db.collection::<Document>(coll).create_index(idx).await {
                eprintln!("[authority] {coll} index: {e}");
            }
        }
    }

    tiers::seed_tiers(&db).await;

    // Load initial JWT TTL (nothing in force yet: a failed read means the default)
    let initial_ttl = read_user_ttl(&db, None).await;
    let user_jwt_ttl_secs = Arc::new(RwLock::new(initial_ttl));
    let api_jwt_ttl_secs = Arc::new(RwLock::new(read_api_ttl(&db, None).await));

    // The live human check's pass is accepted once; without ATTESTATION_PUBLIC_KEYS the feature is off, the authority starts.
    let attestations = bbn_auth::AttestationConsumer::from_env(bbn_auth::Role::AUTHORITY, db.clone())
        .unwrap_or_else(|e| {
            eprintln!("FATAL: {e}");
            std::process::exit(1);
        })
        .map(Arc::new);
    if let Some(a) = &attestations {
        if let Err(e) = a.ensure_index().await {
            eprintln!("FATAL: {e}");
            std::process::exit(1);
        }
    }

    let state = AppState {
        auth: AuthContext::configure(bbn_auth::Role::AUTHORITY, db.clone()).unwrap_or_else(|e| {
            eprintln!("FATAL: {e}");
            std::process::exit(1);
        }),
        db,
        opaque: Arc::new(opaque),
        user_jwt_ttl_secs,
        api_jwt_ttl_secs,
        tiers_cache: Arc::new(TokioRwLock::new(None)),
        features_cache: Arc::new(TokioRwLock::new(None)),
        gate: Arc::new(gate::Gate::new(cfg.setup_code)),
        attestations,
        activity: Arc::new(activity::ActivityWriter::default()),
    };

    // The deny list of logged-out tokens expires by itself (TTL index).
    if let Err(e) = state.auth.sessions().ensure_index().await {
        eprintln!("FATAL: {e}");
        std::process::exit(1);
    }

    // The session slots (the limit per role and channel) expire by themselves; a unique token id per slot.
    if let Err(e) = bbn_auth::session_slots::SessionSlots::new(state.db.clone()).ensure_indexes().await {
        eprintln!("FATAL: {e}");
        std::process::exit(1);
    }

    // The one-time WebSocket tickets expire by themselves (TTL index).
    if let Err(e) = bbn_auth::ws_ticket::WsTickets::new(state.db.clone()).ensure_indexes().await {
        eprintln!("FATAL: {e}");
        std::process::exit(1);
    }

    // Background: refresh JWT TTL every 60 s
    {
        let s = state.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(60));
            interval.tick().await;
            loop {
                interval.tick().await;
                let web_in_force = *s.user_jwt_ttl_secs.read().unwrap();
                let v = read_user_ttl(&s.db, Some(web_in_force)).await;
                *s.user_jwt_ttl_secs.write().unwrap() = v;
                let in_force = *s.api_jwt_ttl_secs.read().unwrap();
                let api_ttl = read_api_ttl(&s.db, Some(in_force)).await;
                *s.api_jwt_ttl_secs.write().unwrap() = api_ttl;
            }
        });
    }

    let app = Router::new()
        .route("/health", get(health))
        .merge(auth::router())
        .merge(tiers::router())
        .merge(verify::router())
        .merge(verification::router())
        .merge(ws_ticket::router())
        .fallback(not_found)
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{}", cfg.port)).await.unwrap();
    println!("[authority] Running on :{}", cfg.port);
    axum::serve(listener, app).await.unwrap();
}

#[cfg(test)]
mod ttl_refresh_tests {
    /// Both token lifetimes are refreshed with the value in force, so a failed read keeps it: the start passes
    /// `None`, the 60 s refresh passes `Some(in_force)`, one reader (`read_ttl`) decides through the shared rule, and
    /// nothing in this file turns a failed read into "absent" with `.ok().flatten()`.
    #[test]
    fn the_refresh_keeps_the_value_in_force_when_the_read_fails() {
        let src = include_str!("main.rs");
        let prod = &src[..src.find("#[cfg(test)]").expect("test module")];
        let squash = |t: &str| t.split_whitespace().collect::<String>();
        let b = squash(prod);
        let piece = |a: &str, c: &str| squash(&[a, c].concat());
        assert!(
            b.contains(&piece("read_api_ttl(&s.db,", "Some(in_force))")),
            "the api refresh passes the value in force"
        );
        assert!(b.contains(&piece("read_user_ttl(&s.db,", "Some(web_in_force))")), "the web refresh too");
        assert!(b.contains(&piece("read_api_ttl(&db,", "None)")), "only the start passes None (api)");
        assert!(b.contains(&piece("read_user_ttl(&db,", "None)")), "only the start passes None (web)");
        assert!(!b.contains(".ok().flatten()"), "a failed read must not turn into 'absent'");
        assert!(b.contains(&piece("decide(previous,", "read)")), "the shared rule decides");
        assert!(!b.contains(&piece("unwrap_or(86_", "400)")), "no second copy of the web default");
        assert!(b.contains(&piece("USER_TTL_", "KEY")) && b.contains(&piece("API_TTL_", "KEY")));
    }
}
