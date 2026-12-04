//! Test harness (not part of any service): the hmmly-auth OPAQUE server over HTTP with an
//! in-memory credential store, so browser WASM clients can be tested against it.
//!
//!   cargo run -p bbn-auth --example opaque_harness -- 8765
//!
//! POST /register/start  {id, request}            -> {response}
//! POST /register/finish {id, upload}             -> {ok}      (stores the record)
//! POST /login/start     {id, request}            -> {response, stateToken}
//! POST /login/finish    {stateToken, finalization} -> {account} | 401
//! GET  /health

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    routing::{get, post},
};
use bbn_auth::AuthError;
use hmmly_auth_opaque::{
    Credential, CredentialStore, Identifier, Lockouts, MemoryAttempts, MemorySessions, OpaqueServer, new_setup,
};
use serde_json::{Value, json};

#[derive(Default)]
struct Store(Mutex<HashMap<Vec<u8>, Credential>>);

#[derive(Clone)]
struct Shared(Arc<Store>);

impl CredentialStore for Shared {
    async fn by_identifier(&self, id: &Identifier) -> Result<Option<Credential>, AuthError> {
        Ok(self.0.0.lock().unwrap().get(id.as_bytes()).cloned())
    }
    async fn by_account(&self, account: &str) -> Result<Option<Credential>, AuthError> {
        Ok(self.0.0.lock().unwrap().values().find(|c| c.account == account).cloned())
    }
}

struct App {
    server: OpaqueServer<Shared, MemorySessions, MemoryAttempts>,
    store: Arc<Store>,
}

fn field<'a>(body: &'a Value, name: &str) -> &'a str {
    body.get(name).and_then(Value::as_str).unwrap_or("")
}

fn fail(e: &AuthError) -> (StatusCode, Json<Value>) {
    (StatusCode::from_u16(e.status()).unwrap(), Json(json!({ "code": e.code() })))
}

#[tokio::main]
async fn main() {
    let port: u16 = std::env::args().nth(1).and_then(|p| p.parse().ok()).unwrap_or(8765);
    let store = Arc::new(Store::default());
    let server = OpaqueServer::new(
        &new_setup(),
        Shared(store.clone()),
        MemorySessions::default(),
        MemoryAttempts::default(),
        Lockouts::default(),
    )
    .expect("server");
    let app = Arc::new(App { server, store });

    let router = Router::new()
        .route("/health", get(|| async { "OK" }))
        .route(
            "/register/start",
            post(|State(a): State<Arc<App>>, Json(b): Json<Value>| async move {
                let id = Identifier::from_stored(field(&b, "id").as_bytes());
                match a.server.register_start(&id, field(&b, "request")) {
                    Ok(r) => Ok(Json(json!({ "response": r }))),
                    Err(e) => Err(fail(&e)),
                }
            }),
        )
        .route(
            "/register/finish",
            post(|State(a): State<Arc<App>>, Json(b): Json<Value>| async move {
                let id = Identifier::from_stored(field(&b, "id").as_bytes());
                match a.server.register_finish(field(&b, "upload")) {
                    Ok(record) => {
                        let account = format!("acct-{}", field(&b, "id"));
                        a.store
                            .0
                            .lock()
                            .unwrap()
                            .insert(id.as_bytes().to_vec(), Credential { account, identifier: id, record });
                        Ok(Json(json!({ "ok": true })))
                    }
                    Err(e) => Err(fail(&e)),
                }
            }),
        )
        .route(
            "/login/start",
            post(|State(a): State<Arc<App>>, Json(b): Json<Value>| async move {
                let id = Identifier::from_stored(field(&b, "id").as_bytes());
                match a.server.login_start(&id, field(&b, "request")).await {
                    Ok(c) => Ok(Json(json!({ "response": c.response, "stateToken": c.state_token }))),
                    Err(e) => Err(fail(&e)),
                }
            }),
        )
        .route(
            "/login/finish",
            post(|State(a): State<Arc<App>>, Json(b): Json<Value>| async move {
                match a.server.login_finish(field(&b, "stateToken"), field(&b, "finalization")).await {
                    Ok(account) => Ok(Json(json!({ "account": account }))),
                    Err(e) => Err(fail(&e)),
                }
            }),
        )
        .with_state(app);

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await.expect("bind");
    println!("opaque harness on http://127.0.0.1:{port}");
    axum::serve(listener, router).await.expect("serve");
}
