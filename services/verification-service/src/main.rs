// ============================================================
// bOOmbOOm.NOW! — verification-service (Rust)
// Live human check before registration. Footage is processed in memory only and never stored: sealed frames come
// in, are opened with a one-attempt ephemeral key, checked, and wiped. See docs/verification-service.md.
// ============================================================
#![forbid(unsafe_code)]

mod attest;
mod channel;
mod detect;
mod http;
mod session;

use std::{env, sync::Arc};

use bbn_auth::{CalleeContext, Role};
use tokio::sync::Semaphore;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).init();
    let die = |what: &str, e: String| -> ! {
        eprintln!("FATAL: {what}: {e}");
        std::process::exit(1)
    };

    let port: u16 = env::var("PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(8080);
    let auth = CalleeContext::configure(Role::VERIFICATION).unwrap_or_else(|e| die("keys", e));
    let detector = detect::Detector::load().unwrap_or_else(|e| die("pose models", e));
    let attester = attest::from_env().unwrap_or_else(|e| die("attestation", e));

    let state = http::AppState {
        auth,
        core: Arc::new(http::Core {
            sessions: session::Sessions::default(),
            pose: Arc::new(detector),
            attester: Arc::from(attester),
            busy: Arc::new(Semaphore::new(http::MAX_PARALLEL_CHECKS)),
        }),
    };

    let listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{port}")).await.unwrap_or_else(|e| die("bind", e.to_string()));
    println!("[verification] Running on :{port}");
    axum::serve(listener, http::router(state)).await.unwrap_or_else(|e| die("serve", e.to_string()));
}
