// ============================================================
// server — reverse proxy for /api/* and /ws/*
//
// A pass-through with one exception, the session cookie (see session.rs): the browser's HttpOnly cookie becomes
// the gateway's `Authorization: Bearer`, the token of the authority's login/register/guest answers moves into the
// cookie, and changing requests must pass the CSRF check. Nothing else is transformed.
// ============================================================

use axum::{
    body::Body,
    extract::{OriginalUri, State, ws::WebSocketUpgrade},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use futures_util::{SinkExt, StreamExt};
use std::sync::Arc;

use crate::{AppState, guards, session};

/// Hop-by-hop headers that must not be forwarded.
const HOP_HEADERS: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailers",
    "transfer-encoding",
    "upgrade",
    "host",
];

/// Whether an upstream response header is passed on. A rewritten body (the login answer gets `userId` and, for the
/// website channel, loses `token`) has another length than upstream sent, so the old `Content-Length` must go
/// whatever the channel: with a script (api) session there is no cookie, and keeping it cut the answer short.
fn forward_response_header(name: &str, body_rewritten: bool) -> bool {
    !HOP_HEADERS.contains(&name) && !(body_rewritten && name == "content-length")
}

// ── HTTP proxy ───────────────────────────────────────────

/// `POST /api/auth/logout`: a request with a bearer token (a script) takes the proxy's path, which only lets an
/// api-channel token through and revokes it at the authority; everything else (the website's cookie) goes to
/// `session::logout` with its website and CSRF checks.
pub async fn logout(
    State(state): State<Arc<AppState>>,
    original_uri: OriginalUri,
    req: axum::extract::Request,
) -> Response {
    if req.headers().contains_key("authorization") {
        return proxy_api(State(state), original_uri, req).await;
    }
    let (method, headers) = (req.method().clone(), req.headers().clone());
    session::logout(State(state), method, headers).await
}

pub async fn proxy_api(
    State(state): State<Arc<AppState>>,
    original_uri: OriginalUri,
    req: axum::extract::Request,
) -> Response {
    let path_and_query = original_uri.path_and_query().map(|pq| pq.as_str()).unwrap_or(original_uri.path());

    let url = format!("{}{}", state.gateway_url, path_and_query);
    let method = req.method().clone();
    let headers = req.headers().clone();
    let path = original_uri.path().to_owned();

    // The API is closed: only /api/health is open. A request with a bearer token (a script) needs a token of the
    // `api` channel and may never reach the admin API (admin work is done on the admin pages, a website session);
    // every other request must come from the website's own pages (and, if it changes something, pass the CSRF
    // check, which protects the cookie).
    let bearer = headers.get("authorization").is_some();
    if path != "/api/health" {
        if bearer {
            let token = headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .and_then(|a| a.strip_prefix("Bearer "))
                .map(str::trim);
            match token.and_then(|t| state.decoder.decode(t).ok()) {
                Some(c) if session::bearer_allowed(c.channel) => {}
                _ => return session::api_access_required(),
            }
            // A path that is not plain text (escapes, `..`, `//`) is never judged "not admin" by a prefix test.
            if !bbn_auth::roles::path_is_canonical(&path) || bbn_auth::roles::path_is_admin(&path) {
                return session::admin_web_only();
            }
        } else if !session::from_website(&headers) {
            return session::website_only();
        }
    }
    if !bearer && !session::csrf_ok(&method, &headers) {
        return session::forbidden();
    }
    let cookie_token = match guards::cookie_token(&headers, &state.decoder) {
        guards::CookieToken::Absent => None,
        guards::CookieToken::Web(token, _) | guards::CookieToken::Unverified(token) => Some(token),
        guards::CookieToken::WrongChannel => return session::api_access_required(),
    };

    let body = match axum::body::to_bytes(req.into_body(), 10 * 1024 * 1024).await {
        Ok(b) => b,
        Err(_) => return StatusCode::BAD_REQUEST.into_response(),
    };

    let Ok(rq_method) = reqwest::Method::from_bytes(method.as_str().as_bytes()) else {
        return StatusCode::BAD_REQUEST.into_response();
    };

    let mut proxy_req = state.http_client.request(rq_method, &url);

    for (name, value) in headers.iter() {
        // The cookie stays here: the gateway gets the token as a bearer header.
        if HOP_HEADERS.contains(&name.as_str()) || name.as_str() == "cookie" {
            continue;
        }
        proxy_req = proxy_req.header(name.as_str(), value.as_bytes());
    }
    if !headers.contains_key("authorization") {
        if let Some(token) = &cookie_token {
            proxy_req = proxy_req.header("authorization", format!("Bearer {token}"));
        }
    }

    if !body.is_empty() {
        proxy_req = proxy_req.body(body);
    }

    match proxy_req.send().await {
        Ok(resp) => {
            let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            let resp_headers = resp.headers().clone();
            let mut body = resp.bytes().await.unwrap_or_default();

            // Login, register and guest: the token goes into the HttpOnly cookie and out of the JSON.
            let mut set_cookie = None;
            let mut body_rewritten = false;
            if status.is_success() && session::is_token_issuing_path(&path) {
                match session::strip_token(&body, &state) {
                    Some(issued) => {
                        set_cookie = issued.cookie.as_deref().map(session::set_cookie_value);
                        body = issued.body.into();
                        body_rewritten = true;
                    }
                    None => tracing::error!("token-issuing answer without a token: {path}"),
                }
            }

            let mut builder = Response::builder().status(status);
            for (name, value) in resp_headers.iter() {
                if !forward_response_header(name.as_str(), body_rewritten) {
                    continue;
                }
                builder = builder.header(name, value);
            }
            if let Some(c) = set_cookie {
                builder = builder.header("set-cookie", c).header("cache-control", "no-store");
            }
            builder.body(Body::from(body)).unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
        Err(e) => {
            tracing::error!("proxy error: {e}");
            StatusCode::BAD_GATEWAY.into_response()
        }
    }
}

/// The browser never holds the token, so its first message `{type:"auth"}` gets the cookie's token filled in here
/// (an `auth` message is always overwritten: whatever token the page put there is ignored). Any other first
/// message passes unchanged and the gateway refuses it.
pub fn with_cookie_token(first: &str, token: Option<&str>) -> String {
    let Ok(mut v) = serde_json::from_str::<serde_json::Value>(first) else { return first.to_owned() };
    let Some(obj) = v.as_object_mut() else { return first.to_owned() };
    if obj.get("type").and_then(|t| t.as_str()) != Some("auth") {
        return first.to_owned();
    }
    obj.insert("token".into(), serde_json::Value::String(token.unwrap_or_default().to_owned()));
    v.to_string()
}

// ── WebSocket proxy ──────────────────────────────────────

pub async fn proxy_ws(
    State(state): State<Arc<AppState>>,
    original_uri: OriginalUri,
    headers: axum::http::HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let path_and_query = original_uri.path_and_query().map(|pq| pq.as_str()).unwrap_or(original_uri.path());

    let upstream_url =
        format!("{}{}", state.gateway_url.replace("http://", "ws://").replace("https://", "wss://"), path_and_query,);

    // Two ways in, by the Origin header. A browser always sends one: it must be this site, and the website cookie's
    // token is put into its first frame. A script has none: it opens with a one-time ticket in its first frame,
    // this server never reads a cookie for it and never touches the frame (the gateway redeems the ticket).
    let (origin, first_frame) = if headers.contains_key("origin") {
        // A WebSocket handshake is not covered by the CSRF header: the Origin must be this site.
        if !session::websocket_from_website(&headers) {
            return session::forbidden();
        }
        let cookie_token = match guards::cookie_token(&headers, &state.decoder) {
            guards::CookieToken::Absent => None,
            guards::CookieToken::Web(token, _) | guards::CookieToken::Unverified(token) => Some(token),
            guards::CookieToken::WrongChannel => return session::api_access_required(),
        };
        // Forward the browser's Origin header so the gateway origin check passes
        (headers.get("origin").and_then(|v| v.to_str().ok()).map(|s| s.to_owned()), WsFirstFrame::Cookie(cookie_token))
    } else {
        (None, WsFirstFrame::Ticket)
    };

    ws.on_upgrade(move |socket| tunnel_ws(socket, upstream_url, origin, first_frame))
}

/// What this server does with the first client frame.
enum WsFirstFrame {
    /// A browser: the cookie's token (or none) overwrites the token of an `auth` frame.
    Cookie(Option<String>),
    /// A script: the frame goes through unchanged (it carries a ticket, no token is ever added).
    Ticket,
}

async fn tunnel_ws(
    client: axum::extract::ws::WebSocket,
    upstream_url: String,
    origin: Option<String>,
    first_frame: WsFirstFrame,
) {
    use axum::extract::ws::Message as AMsg;
    use tokio_tungstenite::tungstenite::Message as TMsg;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    let upstream_req = {
        let mut req = upstream_url.into_client_request().unwrap();
        if let Some(ref o) = origin {
            if let Ok(val) = o.parse() {
                req.headers_mut().insert("origin", val);
            }
        }
        req
    };

    let upstream = match tokio_tungstenite::connect_async(upstream_req).await {
        Ok((ws, _)) => ws,
        Err(e) => {
            tracing::error!("WS upstream connect failed: {e}");
            return;
        }
    };

    let (mut client_tx, mut client_rx) = client.split();
    let (mut up_tx, mut up_rx) = upstream.split();

    let client_to_upstream = async {
        let mut first = true;
        while let Some(Ok(msg)) = client_rx.next().await {
            let t = match msg {
                AMsg::Text(s) if first => {
                    first = false;
                    match &first_frame {
                        WsFirstFrame::Cookie(token) => {
                            TMsg::Text(with_cookie_token(s.as_str(), token.as_deref()).into())
                        }
                        WsFirstFrame::Ticket => TMsg::Text(s.to_string().into()),
                    }
                }
                AMsg::Text(s) => TMsg::Text(s.to_string().into()),
                AMsg::Binary(b) => TMsg::Binary(b.to_vec().into()),
                AMsg::Ping(p) => TMsg::Ping(p.to_vec().into()),
                AMsg::Pong(p) => TMsg::Pong(p.to_vec().into()),
                AMsg::Close(_) => return,
            };
            if up_tx.send(t).await.is_err() {
                return;
            }
        }
    };

    let upstream_to_client = async {
        while let Some(Ok(msg)) = up_rx.next().await {
            let a = match msg {
                TMsg::Text(s) => AMsg::Text(s.to_string().into()),
                TMsg::Binary(b) => AMsg::Binary(b.to_vec().into()),
                TMsg::Ping(p) => AMsg::Ping(p.to_vec().into()),
                TMsg::Pong(p) => AMsg::Pong(p.to_vec().into()),
                TMsg::Close(_) => return,
                _ => continue,
            };
            if client_tx.send(a).await.is_err() {
                return;
            }
        }
    };

    tokio::select! {
        _ = client_to_upstream => {}
        _ = upstream_to_client => {}
    }
}

#[cfg(test)]
mod tests_forwarded_headers {
    use super::forward_response_header;

    /// The script (api) login answer is rewritten without a cookie: it must not keep upstream's length.
    #[test]
    fn a_rewritten_body_never_keeps_the_upstream_content_length() {
        assert!(!forward_response_header("content-length", true));
        assert!(forward_response_header("content-length", false), "an untouched body keeps its length");
        assert!(forward_response_header("content-type", true));
        assert!(!forward_response_header("transfer-encoding", false), "hop headers never pass");
    }

    /// Source tripwire: the response loop decides through the helper, with the flag set where the body is replaced.
    #[test]
    fn the_response_loop_asks_the_helper_and_the_flag_is_set_where_the_body_is_replaced() {
        let squash = |t: &str| t.split_whitespace().collect::<String>();
        let p = squash(include_str!("proxy.rs").split("#[cfg(test)]").next().unwrap());
        assert!(p.contains(&squash("if !forward_response_header(name.as_str(), body_rewritten) { continue; }")));
        assert!(p.contains(&squash("body = issued.body.into(); body_rewritten = true;")));
        assert_eq!(p.matches("body=issued.body.into()").count(), 1, "the one place the body is replaced");
    }
}

#[cfg(test)]
mod tests_ws_auth {
    use super::with_cookie_token;

    /// Source tripwire: a handshake without an Origin (a script) never has a cookie read and its first frame is
    /// never rewritten; a handshake with one must be this site and keeps the cookie path.
    #[test]
    fn a_socket_without_an_origin_is_a_ticket_socket_and_never_reads_a_cookie() {
        let squash = |t: &str| t.split_whitespace().collect::<String>();
        let src = include_str!("proxy.rs");
        let p = squash(src.split("#[cfg(test)]").next().unwrap());
        let a = p.find("asyncfnproxy_ws(").expect("proxy_ws");
        let ws = &p[a..p[a..].find("asyncfntunnel_ws(").map(|i| a + i).unwrap()];
        let (with_origin, without) = ws.split_once("}else{(None,WsFirstFrame::Ticket)").expect("the two ways in");
        assert!(with_origin.contains("headers.contains_key(\"origin\")"));
        assert!(with_origin.contains("session::websocket_from_website(&headers)"));
        assert!(with_origin.contains("guards::cookie_token("));
        assert!(!without.contains("cookie_token"), "the ticket way reads no cookie");
        assert_eq!(ws.matches("guards::cookie_token(").count(), 1);
        assert!(p.contains(&squash("WsFirstFrame::Ticket => TMsg::Text(s.to_string().into())")), "frame untouched");
    }

    #[test]
    fn the_auth_message_gets_the_cookie_token_and_the_pages_own_is_ignored() {
        let out = with_cookie_token(r#"{"type":"auth","token":"from-page"}"#, Some("from-cookie"));
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!((v["type"].as_str(), v["token"].as_str()), (Some("auth"), Some("from-cookie")));
        let none: serde_json::Value = serde_json::from_str(&with_cookie_token(r#"{"type":"auth"}"#, None)).unwrap();
        assert_eq!(none["token"].as_str(), Some(""), "no cookie: an empty token, which the gateway refuses");
    }

    #[test]
    fn other_messages_pass_unchanged() {
        for m in [r#"{"type":"send","to":"x"}"#, "not json", "[1,2]"] {
            assert_eq!(with_cookie_token(m, Some("t")), m);
        }
    }

    /// Source tripwire: a bearer on logout must go through the proxy's api-channel check, never around it, and the
    /// cookie path must keep its website and CSRF checks.
    #[test]
    fn a_bearer_logout_takes_the_api_user_path_and_the_cookie_logout_keeps_its_checks() {
        let squash = |t: &str| t.split_whitespace().collect::<String>();
        let proxy = squash(include_str!("proxy.rs"));
        let main = squash(include_str!("main.rs"));
        let session = squash(include_str!("session.rs"));
        let piece = |a: &str, b: &str| squash(&format!("{a}{b}"));

        let start = proxy.find(&piece("pub async fn ", "logout(")).expect("logout handler");
        let body =
            &proxy[start..start + proxy[start..].find(&piece("pub async fn ", "proxy_api(")).unwrap_or(600).min(900)];
        let bearer = body.find(&piece("contains_key(\"autho", "rization\")")).expect("bearer test");
        let delegate = body.find(&piece("proxy_api(State(", "state)")).expect("delegates to the proxy");
        let cookie = body.find(&piece("session::log", "out(State(")).expect("cookie path");
        assert!(bearer < delegate && delegate < cookie, "bearer first, then the proxy, then the cookie path");

        assert!(main.contains(&piece("\"/api/auth/logout\",post(", "proxy::logout)")));
        assert!(!main.contains(&piece("post(session::", "logout)")), "the route must not skip the bearer check");

        let at = session.find(&piece("pub async fn ", "logout(")).expect("session::logout");
        let cookie_fn = &session[at..at + 400];
        let site = cookie_fn.find(&piece("!from_", "website(&headers)")).expect("website check");
        let csrf = cookie_fn.find(&piece("!csrf_", "ok(&method,&headers)")).expect("csrf check");
        assert!(site < csrf, "website check before the CSRF check");
    }

    /// A bearer request needs an api-channel token, may not name the admin API or an odd path, and all of that is
    /// settled before anything is forwarded; a cookie token of another channel is refused before the body is read.
    #[test]
    fn the_bearer_path_checks_channel_then_admin_before_forwarding() {
        let squash = |t: &str| t.split_whitespace().collect::<String>();
        let src = squash(include_str!("proxy.rs").split("#[cfg(test)]").next().unwrap());
        let piece = |a: &str, b: &str| squash(&[a, b].concat());
        let start = src.find(&piece("pub async fn ", "proxy_api(")).expect("proxy_api");
        let h = &src[start..];
        let channel = h.find(&piece("session::bearer_", "allowed(c.channel)")).expect("channel rule");
        let canon = h.find(&piece("roles::path_is_", "canonical(&path)")).expect("canonical rule");
        let admin = h.find(&piece("roles::path_is_", "admin(&path)")).expect("admin rule");
        let wrong = h.find(&piece("CookieToken::", "WrongChannel=>")).expect("cookie channel rule");
        let send = h.find(&piece("proxy_req.", "send()")).expect("the forward");
        assert!(channel < canon && canon < admin && admin < wrong && wrong < send);
        assert!(!h[..send].contains(&piece("bearer_allowed(&c.", "role)")), "no role-based bearer rule");
    }
}
