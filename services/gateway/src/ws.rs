// ── WebSocket handlers ────────────────────────────────────────────────────────

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use axum::{
    extract::{
        State,
        ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use common::geo::haversine_distance;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::{sync::mpsc, task::AbortHandle};

use crate::{
    AppState,
    proxy::get_svc_token,
    rate::{SendBuckets, ws_check_send},
};

const WS_MAX_BYTES: usize = 4096;
const WS_AUTH_TIMEOUT: Duration = Duration::from_millis(3_000);
const LOC_MIN_SEND_M: f64 = 5.0;
/// How often an open socket asks the authority whether its token is still good (logout, lock, revocation).
const WS_RECHECK: Duration = Duration::from_secs(10);

// ── Helpers ───────────────────────────────────────────────────────────────────

fn ws_close(code: u16, reason: &'static str) -> Message {
    Message::Close(Some(CloseFrame { code, reason: reason.into() }))
}

fn ws_text(v: Value) -> Message {
    Message::Text(serde_json::to_string(&v).unwrap_or_default().into())
}

fn origin_ok(headers: &HeaderMap, allowed: &[String]) -> bool {
    headers.get("origin").and_then(|v| v.to_str().ok()).map(|o| allowed.iter().any(|a| a == o)).unwrap_or(false)
}

/// How a socket was opened. A browser always sends an Origin: its token comes in the first frame (the public server
/// puts the website session's token there) and a ticket is never accepted. A script has no Origin: it must send a
/// one-time ticket in the first frame and a token is never accepted. The gateway reads no header but Origin to decide.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Via {
    Website,
    Ticket,
}

/// `Err` = the upgrade is refused: an Origin that is not ours.
fn via_of(headers: &HeaderMap, allowed: &[String]) -> Result<Via, ()> {
    if headers.contains_key("origin") {
        if origin_ok(headers, allowed) { Ok(Via::Website) } else { Err(()) }
    } else {
        Ok(Via::Ticket)
    }
}

/// Redeems a ticket at the authority (the gateway's service token is the only credential): the answer is the socket
/// token of the same session. It stays in the socket task, is never sent to the client and never logged.
async fn redeem_ticket(state: &AppState, ticket: &str) -> Option<bbn_auth::SecretToken> {
    let svc = get_svc_token(state).await?;
    let r = state
        .http
        .post(format!("{}/authority/ws-ticket/redeem", state.authority_url))
        .header("X-Service-Token", &svc)
        .json(&json!({ "ticket": ticket }))
        .timeout(Duration::from_secs(3))
        .send()
        .await
        .ok()?;
    if !r.status().is_success() {
        return None;
    }
    #[derive(serde::Deserialize)]
    struct Answer {
        token: bbn_auth::SecretToken,
    }
    r.json::<Answer>().await.ok().map(|a| a.token)
}

/// The one first-frame authentication of both sockets: the frame, the rule of the way the socket was opened, the
/// token decode and the live-session check. `Ok` = the verified token (a plain string inside this task only).
async fn first_frame_auth(
    state: &AppState,
    via: Via,
    raw: &str,
) -> Result<(String, bbn_auth::UserClaims), Message> {
    let Ok(msg) = serde_json::from_str::<Value>(raw) else { return Err(ws_close(4001, "Bad auth")) };
    if msg["type"].as_str() != Some("auth") {
        return Err(ws_close(4001, "Auth required"));
    }
    let token = match via {
        Via::Website => {
            if msg.get("ticket").is_some() {
                return Err(ws_close(4001, "Auth required"));
            }
            match msg["token"].as_str() {
                Some(t) if !t.is_empty() => t.to_string(),
                _ => return Err(ws_close(4001, "Auth required")),
            }
        }
        Via::Ticket => {
            if msg.get("token").is_some() {
                return Err(ws_close(4001, "Auth required"));
            }
            let Some(ticket) = msg["ticket"].as_str().filter(|t| bbn_auth::ws_ticket::is_well_formed(t)) else {
                return Err(ws_close(4001, "Auth required"));
            };
            match redeem_ticket(state, ticket).await {
                Some(t) => t.expose().to_string(),
                None => return Err(ws_close(4001, "Invalid ticket")),
            }
        }
    };
    let Ok(claims) = state.decoder.decode(&token) else { return Err(ws_close(4001, "Invalid token")) };
    if !crate::guards::token_is_valid(state, &token).await {
        return Err(ws_close(4001, "Invalid token"));
    }
    Ok((token, claims))
}

/// A socket checks its token only when it connects, but a session can end while it is open (logout, revocation) or be
/// locked (the page asks for the password). This watcher asks again every WS_RECHECK; when the session is gone or
/// locked it sends a close frame, stops the polling tasks and sets `ended`, which makes the reader loop refuse
/// everything from then on. A transient failure to reach the authority cuts nobody off.
fn spawn_session_watch(
    state: AppState,
    token: String,
    tx: mpsc::UnboundedSender<Message>,
    stop: Vec<AbortHandle>,
    ended: Arc<AtomicBool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(WS_RECHECK);
        interval.tick().await; // the first tick is immediate: the socket was just checked
        loop {
            interval.tick().await;
            let close = match crate::guards::token_check(&state, &token).await {
                crate::guards::TokenCheck::Valid | crate::guards::TokenCheck::Unavailable => continue,
                crate::guards::TokenCheck::Locked => ws_close(4003, "Session locked"),
                crate::guards::TokenCheck::Invalid => ws_close(4001, "Session ended"),
            };
            ended.store(true, Ordering::SeqCst);
            for h in &stop {
                h.abort();
            }
            tx.send(close).ok();
            return;
        }
    })
}

// ── WebSocket — Location ──────────────────────────────────────────────────────

pub async fn ws_location(ws: WebSocketUpgrade, State(state): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    let Ok(via) = via_of(&headers, &state.cors_origins) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    ws.on_upgrade(move |socket| handle_loc_socket(socket, state, via))
}

async fn handle_loc_socket(socket: WebSocket, state: AppState, via: Via) {
    let (ws_tx, mut ws_rx) = socket.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<Message>();

    let sender_task = tokio::spawn(async move {
        let mut ws_tx = ws_tx;
        while let Some(msg) = rx.recv().await {
            if ws_tx.send(msg).await.is_err() {
                break;
            }
        }
    });

    // Auth phase
    let raw = match tokio::time::timeout(WS_AUTH_TIMEOUT, ws_rx.next()).await {
        Ok(Some(Ok(Message::Text(s)))) => s,
        _ => {
            tx.send(ws_close(4001, "Auth timeout")).ok();
            sender_task.abort();
            return;
        }
    };
    let (token, _claims) = match first_frame_auth(&state, via, &raw).await {
        Ok(v) => v,
        Err(close) => {
            tx.send(close).ok();
            sender_task.abort();
            return;
        }
    };

    println!("[WS:loc] + connected");

    let last_pos: Arc<Mutex<Option<(f64, f64, String)>>> = Arc::new(Mutex::new(None));
    let last_sent: Arc<Mutex<Option<(f64, f64)>>> = Arc::new(Mutex::new(None));

    let lp = last_pos.clone();
    let ls = last_sent.clone();
    let st = state.clone();
    let tok = token.clone();
    let ttx = tx.clone();

    let nearby_task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(5));
        let mut last_nearby_hash = String::new();
        loop {
            interval.tick().await;
            let pos = lp.lock().unwrap().clone();
            let Some((lat, lon, ref acc)) = pos else { continue };
            let sent = ls.lock().unwrap().clone();
            let needs_push =
                sent.map(|(slat, slon)| haversine_distance(slat, slon, lat, lon) >= LOC_MIN_SEND_M).unwrap_or(true);
            if needs_push {
                if let Some(svc) = get_svc_token(&st).await {
                    if let Ok(r) = st
                        .http
                        .put(format!("{}/location", st.loc_url))
                        .header("X-Service-Token", &svc)
                        .header("Authorization", format!("Bearer {tok}"))
                        .json(&json!({ "lat": lat, "lon": lon, "accuracy": acc }))
                        .send()
                        .await
                    {
                        if r.status().is_success() {
                            *ls.lock().unwrap() = Some((lat, lon));
                        }
                    }
                }
            }
            if let Some(svc) = get_svc_token(&st).await {
                if let Ok(r) = st
                    .http
                    .get(format!("{}/location/nearby?lat={}&lon={}", st.loc_url, lat, lon))
                    .header("X-Service-Token", &svc)
                    .header("Authorization", format!("Bearer {tok}"))
                    .send()
                    .await
                {
                    if let Ok(data) = r.json::<Value>().await {
                        if let Some(users) = data["users"].as_array() {
                            let hash = serde_json::to_string(users).unwrap_or_default();
                            if hash != last_nearby_hash {
                                last_nearby_hash = hash;
                                ttx.send(ws_text(json!({ "type": "nearby", "users": users }))).ok();
                            }
                        }
                    }
                }
            }
        }
    });

    let ended = Arc::new(AtomicBool::new(false));
    let watch_task =
        spawn_session_watch(state.clone(), token.clone(), tx.clone(), vec![nearby_task.abort_handle()], ended.clone());

    while let Some(Ok(msg)) = ws_rx.next().await {
        if ended.load(Ordering::SeqCst) {
            break;
        }
        let raw = match &msg {
            Message::Text(s) if s.len() <= WS_MAX_BYTES => s.clone(),
            Message::Close(_) => break,
            _ => continue,
        };
        let Ok(m) = serde_json::from_str::<Value>(&raw) else { continue };
        if m["type"].as_str() == Some("position") {
            if let (Some(lat), Some(lon)) = (m["lat"].as_f64(), m["lon"].as_f64()) {
                let acc = m["accuracy"].as_str().unwrap_or("gps").to_string();
                *last_pos.lock().unwrap() = Some((lat, lon, acc.clone()));
                let sent = last_sent.lock().unwrap().clone();
                let moved =
                    sent.map(|(slat, slon)| haversine_distance(slat, slon, lat, lon) >= LOC_MIN_SEND_M).unwrap_or(true);
                if moved {
                    let st2 = state.clone();
                    let tok2 = token.clone();
                    let ls2 = last_sent.clone();
                    tokio::spawn(async move {
                        if let Some(svc) = get_svc_token(&st2).await {
                            if let Ok(r) = st2
                                .http
                                .put(format!("{}/location", st2.loc_url))
                                .header("X-Service-Token", &svc)
                                .header("Authorization", format!("Bearer {tok2}"))
                                .json(&json!({ "lat": lat, "lon": lon, "accuracy": acc }))
                                .send()
                                .await
                            {
                                if r.status().is_success() {
                                    *ls2.lock().unwrap() = Some((lat, lon));
                                }
                            }
                        }
                    });
                }
            }
        }
    }

    nearby_task.abort();
    watch_task.abort();
    // a close frame the watcher just queued must still go out
    if ended.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    sender_task.abort();
    println!("[WS:loc] - disconnected");
    if let Some(svc) = get_svc_token(&state).await {
        let _ = state
            .http
            .delete(format!("{}/location", state.loc_url))
            .header("X-Service-Token", &svc)
            .header("Authorization", format!("Bearer {token}"))
            .send()
            .await;
    }
}

// ── WebSocket — Messages ──────────────────────────────────────────────────────

pub async fn ws_messages(ws: WebSocketUpgrade, State(state): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    let Ok(via) = via_of(&headers, &state.cors_origins) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    ws.on_upgrade(move |socket| handle_msg_socket(socket, state, via))
}

async fn handle_msg_socket(socket: WebSocket, state: AppState, via: Via) {
    let (ws_tx, mut ws_rx) = socket.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<Message>();

    let sender_task = tokio::spawn(async move {
        let mut ws_tx = ws_tx;
        while let Some(msg) = rx.recv().await {
            if ws_tx.send(msg).await.is_err() {
                break;
            }
        }
    });

    // Auth phase
    let raw = match tokio::time::timeout(WS_AUTH_TIMEOUT, ws_rx.next()).await {
        Ok(Some(Ok(Message::Text(s)))) => s,
        _ => {
            tx.send(ws_close(4001, "Auth timeout")).ok();
            sender_task.abort();
            return;
        }
    };
    let (token, claims) = match first_frame_auth(&state, via, &raw).await {
        Ok(v) => v,
        Err(close) => {
            tx.send(close).ok();
            sender_task.abort();
            return;
        }
    };
    if !bbn_auth::roles::is_individual(&claims.role) {
        tx.send(ws_close(4003, "Registered account required")).ok();
        sender_task.abort();
        return;
    }

    let user_id = claims.sub.clone();
    println!("[WS:msg] + {user_id}");

    let viewing: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

    // List timer (3 s)
    let st = state.clone();
    let tok = token.clone();
    let ttx = tx.clone();
    let list_task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(3));
        let mut last_list_hash = String::new();
        push_list(&st, &tok, &ttx, &mut last_list_hash).await;
        loop {
            interval.tick().await;
            push_list(&st, &tok, &ttx, &mut last_list_hash).await;
        }
    });

    // Thread timer (2 s)
    let st2 = state.clone();
    let tok2 = token.clone();
    let ttx2 = tx.clone();
    let viewing2 = viewing.clone();
    let thread_task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(2));
        let mut last_thread_hash = String::new();
        let mut last_viewing_uid = None::<String>;
        loop {
            interval.tick().await;
            let cur = viewing2.lock().unwrap().clone();
            if cur != last_viewing_uid {
                last_thread_hash = String::new();
                last_viewing_uid = cur.clone();
            }
            let Some(ref uid) = cur else { continue };
            push_thread(&st2, &tok2, uid, &ttx2, &mut last_thread_hash).await;
        }
    });

    let ended = Arc::new(AtomicBool::new(false));
    let watch_task = spawn_session_watch(
        state.clone(),
        token.clone(),
        tx.clone(),
        vec![list_task.abort_handle(), thread_task.abort_handle()],
        ended.clone(),
    );

    while let Some(Ok(msg)) = ws_rx.next().await {
        if ended.load(Ordering::SeqCst) {
            break;
        }
        let raw = match &msg {
            Message::Text(s) if s.len() <= WS_MAX_BYTES => s.clone(),
            Message::Close(_) => break,
            _ => continue,
        };
        let Ok(m) = serde_json::from_str::<Value>(&raw) else { continue };
        match m["type"].as_str() {
            Some("view") => {
                // Only a plain user id may be used in an internal URL (see segments.rs).
                let new_uid = m["userId"].as_str().filter(|s| crate::segments::is_oid(s)).map(String::from);
                *viewing.lock().unwrap() = new_uid.clone();
                if let Some(ref uid) = new_uid {
                    let st3 = state.clone();
                    let tok3 = token.clone();
                    let ttx3 = tx.clone();
                    let uid3 = uid.clone();
                    tokio::spawn(async move {
                        let mut h = String::new();
                        push_thread(&st3, &tok3, &uid3, &ttx3, &mut h).await;
                    });
                }
            }
            Some("send") => {
                if let (Some(to), Some(text)) = (m["toUserId"].as_str(), m["text"].as_str()) {
                    if !crate::segments::is_oid(to) {
                        tx.send(ws_text(json!({ "type": "send:error", "error": "Invalid recipient." }))).ok();
                        continue;
                    }
                    if !ws_check_send(&state.send_buckets, &user_id) {
                        tx.send(ws_text(
                            json!({ "type": "send:error", "error": "Rate limit exceeded. Please wait a moment." }),
                        ))
                        .ok();
                        continue;
                    }
                    let st3 = state.clone();
                    let tok3 = token.clone();
                    let ttx3 = tx.clone();
                    let to3 = to.to_string();
                    let txt3 = text.to_string();
                    let uid3 = user_id.clone();
                    let cur_view = viewing.lock().unwrap().clone();
                    tokio::spawn(async move {
                        println!("[WS:send] {uid3} -> {to3}");
                        if let Some(svc) = get_svc_token(&st3).await {
                            match st3
                                .http
                                .post(format!("{}/messages/{}", st3.msg_url, to3))
                                .header("X-Service-Token", &svc)
                                .header("Authorization", format!("Bearer {tok3}"))
                                .json(&json!({ "text": txt3 }))
                                .send()
                                .await
                            {
                                Ok(r) if r.status().is_success() => {
                                    if cur_view.as_deref() == Some(&to3) {
                                        let mut h = String::new();
                                        push_thread(&st3, &tok3, &to3, &ttx3, &mut h).await;
                                    }
                                }
                                Ok(r) => {
                                    let err = r.json::<Value>().await.unwrap_or(json!({}));
                                    ttx3.send(ws_text(json!({ "type": "send:error", "error": err["error"].as_str().unwrap_or("Failed to send message.") }))).ok();
                                }
                                Err(e) => {
                                    eprintln!("[WS:send] fetch failed: {e}");
                                    ttx3.send(ws_text(
                                        json!({ "type": "send:error", "error": "Could not reach messaging service." }),
                                    ))
                                    .ok();
                                }
                            }
                        }
                    });
                }
            }
            _ => {}
        }
    }

    list_task.abort();
    thread_task.abort();
    watch_task.abort();
    if ended.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    sender_task.abort();
    println!("[WS:msg] - {user_id}");
}

async fn push_list(state: &AppState, token: &str, tx: &mpsc::UnboundedSender<Message>, last_hash: &mut String) {
    let Some(svc) = get_svc_token(state).await else { return };
    let Ok(resp) = state
        .http
        .get(format!("{}/messages", state.msg_url))
        .header("X-Service-Token", &svc)
        .header("Authorization", format!("Bearer {token}"))
        .send()
        .await
    else {
        return;
    };
    let Ok(data) = resp.json::<Value>().await else { return };
    let hash = serde_json::to_string(&data["messages"]).unwrap_or_default();
    if hash == *last_hash {
        return;
    }
    *last_hash = hash;
    tx.send(ws_text(json!({ "type": "conversations", "messages": data["messages"] }))).ok();
}

async fn push_thread(
    state: &AppState,
    token: &str,
    uid: &str,
    tx: &mpsc::UnboundedSender<Message>,
    last_hash: &mut String,
) {
    let Some(svc) = get_svc_token(state).await else { return };
    let Ok(resp) = state
        .http
        .get(format!("{}/messages/{}", state.msg_url, uid))
        .header("X-Service-Token", &svc)
        .header("Authorization", format!("Bearer {token}"))
        .send()
        .await
    else {
        return;
    };
    let Ok(data) = resp.json::<Value>().await else { return };
    let hash = serde_json::to_string(&data["messages"]).unwrap_or_default();
    if hash == *last_hash {
        return;
    }
    *last_hash = hash;
    tx.send(ws_text(json!({ "type": "thread", "userId": uid, "messages": data["messages"] }))).ok();
}

#[cfg(test)]
mod open_socket_tests {
    use super::*;
    /// An open socket must notice a logout, a revocation and a lock: both sockets start the watcher, hand it the
    /// polling tasks to stop, and the reader loop refuses everything once it has ended.
    #[test]
    fn both_sockets_watch_their_session_while_open() {
        let src = include_str!("ws.rs");
        let body = src.split("#[cfg(test)]").next().unwrap();
        // layout-independent: the formatter may break lines anywhere, so compare without whitespace
        let squash = |t: &str| t.split_whitespace().collect::<String>();
        assert_eq!(
            squash(body).matches(&squash("spawn_session_watch(state.clone()")).count(),
            2,
            "location and messages socket"
        );
        assert_eq!(
            squash(body).matches(&squash("if ended.load(Ordering::SeqCst) { break; }")).count(),
            2,
            "reader loops stop once ended"
        );
        let w = body.find("fn spawn_session_watch(").expect("watcher");
        let watcher = squash(&body[w..w + body[w..].find("\n}\n").unwrap()]);
        assert!(watcher.contains(&squash("crate::guards::token_check(")));
        assert!(watcher.contains(&squash(&["ws_close(4003, \"Session ", "locked\")"].concat())));
        assert!(watcher.contains(&squash(&["ws_close(4001, \"Session ", "ended\")"].concat())));
        assert!(watcher.contains(&squash("h.abort()")), "the polling tasks are stopped");
        assert!(
            watcher.contains(&squash(
                &["TokenCheck::Valid | crate::guards::TokenCheck::", "Unavailable => continue"].concat()
            )),
            "a transient failure cuts nobody off"
        );
    }
    fn prod() -> String {
        include_str!("ws.rs").split("#[cfg(test)]").next().unwrap().to_owned()
    }
    fn squash(t: &str) -> String {
        t.split_whitespace().collect()
    }

    fn h(origin: Option<&str>) -> HeaderMap {
        let mut m = HeaderMap::new();
        if let Some(o) = origin {
            m.insert("origin", o.parse().unwrap());
        }
        m
    }

    #[test]
    fn the_way_a_socket_was_opened_is_decided_by_its_origin() {
        let ours = vec!["https://boom.example".to_string()];
        assert_eq!(via_of(&h(Some("https://boom.example")), &ours), Ok(Via::Website));
        assert_eq!(via_of(&h(None), &ours), Ok(Via::Ticket));
        assert_eq!(via_of(&h(Some("https://evil.example")), &ours), Err(()), "a foreign Origin is refused");
        assert_eq!(via_of(&h(Some("")), &ours), Err(()), "an empty Origin is still an Origin");
    }

    /// Source tripwire: both sockets use the one first-frame check and the one Origin rule; the rules of the two
    /// ways in are both there; the gateway never reads a cookie; the socket token is never sent or printed.
    #[test]
    fn both_sockets_share_one_first_frame_check_and_never_leak_the_socket_token() {
        let p = squash(&prod());
        assert_eq!(p.matches(&squash("first_frame_auth(&state, via, &raw)")).count(), 2, "both sockets");
        assert_eq!(p.matches(&squash("via_of(&headers, &state.cors_origins)")).count(), 2, "both upgrades");
        assert!(!p.contains("origin_ok(&headers,&state.cors_origins)"), "no upgrade checks the Origin on its own");
        assert!(!p.to_lowercase().contains("cookie"), "the gateway never reads a cookie");
        // Website way: no ticket. Ticket way: no token, a well-formed ticket, redeemed at the authority.
        let f = p.find("asyncfnfirst_frame_auth(").expect("the check");
        let f = &p[f..];
        assert!(f.contains(&squash("Via::Website=>{ifmsg.get(\"ticket\").is_some(){")));
        assert!(f.contains(&squash("Via::Ticket=>{ifmsg.get(\"token\").is_some(){")));
        assert!(f.contains("is_well_formed(t)"));
        assert!(f.contains("redeem_ticket(state,ticket)"));
        // The redeemed token: exposed once (into the task), never in a frame, a print or a log.
        assert_eq!(p.matches(".expose()").count(), 1);
        for bad in ["println!(\"{token", "println!(\"{t}", "ws_text(json!({\"token", "eprintln!(\"{token"] {
            assert!(!p.contains(&squash(bad)));
        }
        let r = p.find("asyncfnredeem_ticket(").expect("redeem");
        let r = &p[r..r + p[r..].find("asyncfnfirst_frame_auth(").unwrap()];
        assert!(r.contains("X-Service-Token") && r.contains("/authority/ws-ticket/redeem"));
        assert!(!r.contains("println!") && !r.contains("eprintln!"), "the redeem path prints nothing");
    }
}
