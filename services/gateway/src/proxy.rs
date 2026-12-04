// ── Proxy + common response helpers ──────────────────────────────────────────

use std::net::IpAddr;

use axum::{
    body::Bytes,
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Json},
};
use serde_json::{Value, json};

use crate::{AppState, guards::VerifyResponse};

// ── Common responses ──────────────────────────────────────────────────────────

/// 429 with the wait in whole seconds, in the `Retry-After` header and in the body (`retryAfter`).
pub fn rate_limited(wait_secs: u64) -> axum::response::Response {
    let wait = wait_secs.max(1);
    let body = json!({ "error": "Too many requests.", "code": "RATE_LIMITED", "retryAfter": wait });
    let mut response = (StatusCode::TOO_MANY_REQUESTS, Json(body)).into_response();
    response.headers_mut().insert(axum::http::header::RETRY_AFTER, axum::http::HeaderValue::from(wait));
    response
}

pub fn bad_gw() -> axum::response::Response {
    (StatusCode::BAD_GATEWAY, Json(json!({ "error": "Service unavailable." }))).into_response()
}

// ── Header helpers ────────────────────────────────────────────────────────────

/// Which `X-Forwarded-For` entry, counted from the right, is the client (env `TRUSTED_PROXY_HOPS`, default 2).
/// MEASURED on Railway (2026-12-01, salted fingerprints matched against the edge's own HTTP log): the edge
/// delivers exactly two entries, `[client, edge node]`, and drops whatever entries the client sent. So the
/// client is the second entry from the right. Counting only 1 would pick the edge node: a handful of values
/// shared by ALL users (one user could then exhaust the login limit for everybody). Set once at start.
const DEFAULT_HOPS: usize = 2;
static TRUSTED_HOPS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();

/// `TRUSTED_PROXY_HOPS`: unset = 2 (see above), otherwise a whole number 1..=5; anything else stops the gateway
/// at start, because a wrong value either lets anyone dodge the per-IP limits or puts every user in one bucket.
pub fn parse_trusted_hops(raw: Option<&str>) -> Result<usize, String> {
    let Some(raw) = raw.map(str::trim).filter(|r| !r.is_empty()) else { return Ok(DEFAULT_HOPS) };
    match raw.parse::<usize>() {
        Ok(n) if (1..=5).contains(&n) => Ok(n),
        _ => Err(format!("TRUSTED_PROXY_HOPS must be a whole number from 1 to 5, got '{raw}'")),
    }
}

pub fn set_trusted_hops(hops: usize) {
    let _ = TRUSTED_HOPS.set(hops);
}

/// The client address used for per-IP rate limits.
///
/// Only what OUR proxies wrote can be trusted. Each trusted proxy appends the address it saw to the RIGHT of
/// `X-Forwarded-For`; everything to the left was sent by the client and may be forged. So with `hops`
/// proxies the client is the entry `hops` places from the right. `CF-Connecting-IP` and `X-Real-IP` are
/// plain request headers that any client can set when nothing strips them, so they are ignored.
/// (Before this, the first entry of `X-Forwarded-For` and `CF-Connecting-IP` were believed, which let anyone
/// pick a fresh "IP" per request and walk around every limit, including the login limit.)
pub fn client_ip(headers: &HeaderMap, hops: usize) -> IpAddr {
    let entries: Vec<&str> = headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .collect();
    entries
        .len()
        .checked_sub(hops)
        .and_then(|i| entries.get(i))
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| IpAddr::from([127, 0, 0, 1]))
}

/// `LOG_XFF_SHAPE=1`: log how many `X-Forwarded-For` entries arrive (a number only, never an address), at most
/// 20 lines per minute. Used once to check `TRUSTED_PROXY_HOPS` against the real proxy chain; leave it off otherwise.
static LOG_SHAPE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
static SHAPE_SALT: std::sync::OnceLock<std::collections::hash_map::RandomState> = std::sync::OnceLock::new();
static SHAPE_WINDOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static SHAPE_COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// 0 = off, 1 = entry counts, 2 = counts plus a 4-hex fingerprint per entry (see below).
pub fn set_log_shape(mode: u8) {
    let _ = LOG_SHAPE.set(mode);
}

fn log_shape(headers: &HeaderMap) {
    use std::sync::atomic::Ordering::Relaxed;
    let mode = LOG_SHAPE.get().copied().unwrap_or(0);
    if mode == 0 {
        return;
    }
    let minute = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() / 60);
    if SHAPE_WINDOW.swap(minute, Relaxed) != minute {
        SHAPE_COUNT.store(0, Relaxed);
    }
    if SHAPE_COUNT.fetch_add(1, Relaxed) >= 20 {
        return;
    }
    let entries =
        headers.get_all("x-forwarded-for").iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(',')).count();
    let lines = headers.get_all("x-forwarded-for").iter().count();
    // Mode 2: a 4-hex fingerprint of every entry, made with a random key that exists only in this process
    // (std's RandomState) and is never logged. It cannot be reversed to an address and changes at every start;
    // it only shows WHICH entries are equal across requests (e.g. "entry 2 is the same for every client").
    let fingerprints = if mode >= 2 {
        use std::hash::BuildHasher;
        let state = SHAPE_SALT.get_or_init(std::collections::hash_map::RandomState::new);
        let fp: Vec<String> = headers
            .get_all("x-forwarded-for")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
            .map(|e| format!("{:04x}", state.hash_one(e.trim()) & 0xffff))
            .collect();
        let real = headers
            .get("x-real-ip")
            .and_then(|v| v.to_str().ok())
            .map(|v| format!("{:04x}", state.hash_one(v.trim()) & 0xffff));
        format!(", fp [{}], x-real-ip fp {}", fp.join(" "), real.unwrap_or_else(|| "-".into()))
    } else {
        String::new()
    };
    eprintln!(
        "[gateway] xff shape: {entries} entries in {lines} header line(s), cf-connecting-ip {}, x-real-ip {}{fingerprints}",
        if headers.contains_key("cf-connecting-ip") { "present" } else { "absent" },
        if headers.contains_key("x-real-ip") { "present" } else { "absent" }
    );
}

pub fn real_ip(headers: &HeaderMap) -> IpAddr {
    log_shape(headers);
    client_ip(headers, *TRUSTED_HOPS.get().unwrap_or(&DEFAULT_HOPS))
}

#[cfg(test)]
mod ip_tests {
    use super::*;

    fn h(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut m = HeaderMap::new();
        for (k, v) in pairs {
            m.append(axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(), v.parse().unwrap());
        }
        m
    }
    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn the_entry_our_proxy_wrote_wins_over_anything_the_client_sent() {
        // the edge appended the real address (203.0.113.9) after the client's forged ones
        let headers = h(&[("x-forwarded-for", "10.0.0.1, 198.51.100.77, 203.0.113.9")]);
        assert_eq!(client_ip(&headers, 1), ip("203.0.113.9"));
        // two trusted proxies: the second entry from the right
        assert_eq!(client_ip(&headers, 2), ip("198.51.100.77"));
    }

    #[test]
    fn railway_edge_shape_client_first_edge_node_second() {
        // Measured: the edge writes exactly `[client, edge node]`; the second entry takes a few values for
        // all users. The default (2) must pick the client, never the shared edge node.
        let a = h(&[("x-forwarded-for", "203.0.113.9, 10.9.0.1")]);
        let b = h(&[("x-forwarded-for", "203.0.113.9, 10.9.0.2")]);
        let other = h(&[("x-forwarded-for", "198.51.100.4, 10.9.0.1")]);
        assert_eq!(client_ip(&a, DEFAULT_HOPS), ip("203.0.113.9"));
        assert_eq!(
            client_ip(&a, DEFAULT_HOPS),
            client_ip(&b, DEFAULT_HOPS),
            "the same client behind different edge nodes is one bucket"
        );
        assert_ne!(
            client_ip(&a, DEFAULT_HOPS),
            client_ip(&other, DEFAULT_HOPS),
            "two clients behind the same edge node are two buckets"
        );
    }

    #[test]
    fn rotating_forged_values_still_map_to_the_same_client() {
        let a = h(&[("x-forwarded-for", "192.0.2.1, 203.0.113.9")]);
        let b = h(&[("x-forwarded-for", "192.0.2.2, 203.0.113.9")]);
        assert_eq!(client_ip(&a, 1), client_ip(&b, 1), "a forged left part must not change the bucket");
    }

    #[test]
    fn cf_connecting_ip_and_x_real_ip_are_ignored() {
        let headers =
            h(&[("cf-connecting-ip", "192.0.2.55"), ("x-real-ip", "192.0.2.56"), ("x-forwarded-for", "203.0.113.9")]);
        assert_eq!(client_ip(&headers, 1), ip("203.0.113.9"));
        assert_eq!(
            client_ip(&h(&[("cf-connecting-ip", "192.0.2.55")]), 1),
            ip("127.0.0.1"),
            "without an XFF entry there is no client address to trust"
        );
    }

    #[test]
    fn missing_short_or_garbage_headers_fall_back_to_one_shared_bucket() {
        assert_eq!(client_ip(&HeaderMap::new(), 1), ip("127.0.0.1"));
        assert_eq!(
            client_ip(&h(&[("x-forwarded-for", "203.0.113.9")]), 2),
            ip("127.0.0.1"),
            "fewer entries than trusted hops"
        );
        assert_eq!(client_ip(&h(&[("x-forwarded-for", "not-an-ip")]), 1), ip("127.0.0.1"));
        assert_eq!(
            client_ip(&h(&[("x-forwarded-for", "203.0.113.9,")]), 1),
            ip("127.0.0.1"),
            "an empty last entry is not an address"
        );
    }

    #[test]
    fn several_header_lines_and_ipv6_are_handled() {
        let headers = h(&[("x-forwarded-for", "192.0.2.1"), ("x-forwarded-for", "2001:db8::1")]);
        assert_eq!(client_ip(&headers, 1), ip("2001:db8::1"));
    }

    #[test]
    fn hops_setting_is_validated() {
        assert_eq!(parse_trusted_hops(None), Ok(2), "the default matches Railway's [client, edge node]");
        assert_eq!(parse_trusted_hops(Some(" 2 ")), Ok(2));
        for bad in ["0", "6", "-1", "x", "1.5"] {
            assert!(parse_trusted_hops(Some(bad)).is_err(), "{bad}");
        }
    }
}

pub fn auth_hdr(headers: &HeaderMap) -> String {
    headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).unwrap_or("").to_string()
}

// ── Service token ─────────────────────────────────────────────────────────────

pub async fn get_svc_token(state: &AppState) -> Option<String> {
    state.svc_token_cache.get("gateway").await.ok()
}

// ── Core proxy ────────────────────────────────────────────────────────────────
//
// When `identity` is Some, a signed assertion naming the user is added for the one service the request goes to,
// so that service need not decode the JWT or hit the DB itself (AuthedByGateway extractor in bbn-auth).

pub async fn proxy(
    state: &AppState,
    method: Method,
    url: String,
    auth: String,
    body: Option<Bytes>,
    identity: Option<VerifyResponse>,
) -> axum::response::Response {
    // SSRF guard — reject any URL not rooted at a known internal service.
    let allowed = [
        &state.authority_url,
        &state.user_url,
        &state.loc_url,
        &state.msg_url,
        &state.fav_url,
        &state.blocks_url,
        &state.verify_url,
    ];
    if !allowed.iter().any(|base| url.starts_with(base.as_str())) {
        eprintln!("[gateway] proxy: rejected non-internal URL: {url}");
        return bad_gw();
    }

    let token = match get_svc_token(state).await {
        Some(t) => t,
        None => return bad_gw(),
    };

    let mut req = state
        .http
        .request(method, &url)
        .header("X-Service-Token", &token)
        .header("Authorization", &auth)
        .header("Content-Type", "application/json");

    if let Some(ref id) = identity {
        // A signed assertion for exactly the service this request goes to (valid 30 s): the only way a service
        // learns who the user is. No plain identity headers are sent (and none would be believed).
        let audience = audience_for_url(
            &url,
            [&state.authority_url, &state.user_url, &state.loc_url, &state.msg_url, &state.fav_url, &state.verify_url],
        );
        let gi = bbn_auth::GatewayIdentity {
            sub: id.sub.clone(),
            role: id.role.clone(),
            account_type: id.account_type.clone(),
            tier: id.tier.clone(),
            tv: id.tv,
            features: id.features.clone(),
            radii: bbn_auth::GatewayRadii { nearby_m: id.radii.nearby_m, message_m: id.radii.message_m },
        };
        match state.assertions.issue(&gi, audience) {
            Ok(token) => req = req.header("x-hmmly-assertion", token),
            Err(e) => {
                eprintln!("[gateway] assertion: {e}");
                return bad_gw();
            }
        }
    }

    if let Some(b) = body {
        req = req.body(b);
    }

    match req.send().await {
        Ok(resp) => {
            let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            match resp.json::<Value>().await {
                Ok(data) => (status, Json(data)).into_response(),
                Err(_) => (status, Json(json!({}))).into_response(),
            }
        }
        Err(e) => {
            eprintln!("[gateway] proxy: {e}");
            bad_gw()
        }
    }
}

/// The service an internal URL goes to, by the base URL it starts with: the audience of the assertion made for it.
/// `bases` = [authority, users, location, messages, favourites, verification]; anything else is the blocks service (the
/// SSRF guard in `proxy` has already refused every URL that is not one of the seven).
pub fn audience_for_url(url: &str, bases: [&String; 6]) -> &'static str {
    const NAMES: [&str; 6] = [
        bbn_auth::audience::AUTHORITY,
        bbn_auth::audience::USERS,
        bbn_auth::audience::LOCATION,
        bbn_auth::audience::MESSAGES,
        bbn_auth::audience::FAVOURITES,
        bbn_auth::audience::VERIFICATION,
    ];
    bases.iter().position(|b| url.starts_with(b.as_str())).map_or(bbn_auth::audience::BLOCKS, |i| NAMES[i])
}

#[cfg(test)]
mod audience_tests {
    use super::audience_for_url;

    #[test]
    fn every_internal_url_gets_the_audience_of_its_service() {
        let [a, u, l, m, f, v] = [
            "http://authority:8081",
            "http://users:8082",
            "http://location:8083",
            "http://messages:8084",
            "http://favourites:8085",
            "http://verification:8087",
        ]
        .map(String::from);
        let bases = [&a, &u, &l, &m, &f, &v];
        assert_eq!(audience_for_url("http://authority:8081/tiers/info", bases), "authority");
        assert_eq!(audience_for_url("http://users:8082/users/me", bases), "users");
        assert_eq!(audience_for_url("http://location:8083/location", bases), "location");
        assert_eq!(audience_for_url("http://messages:8084/messages/65f", bases), "messages");
        assert_eq!(audience_for_url("http://favourites:8085/favourites", bases), "favourites");
        assert_eq!(audience_for_url("http://verification:8087/verify/session", bases), "verification");
        assert_eq!(audience_for_url("http://blocks:8086/blocks", bases), "blocks");
    }
}

/// Convenience: verify identity via authority-service, then proxy with
/// X-Auth-* headers injected. Used by all authenticated routes.
pub async fn verified_proxy(
    state: &AppState,
    headers: &HeaderMap,
    method: Method,
    url: String,
    body: Option<Bytes>,
    feature: Option<&str>,
) -> axum::response::Response {
    use crate::guards::authority_guard;
    let identity = match authority_guard(state, headers, feature).await {
        Ok(id) => id,
        Err(e) => return e,
    };
    proxy(state, method, url, auth_hdr(headers), body, Some(identity)).await
}

#[cfg(test)]
mod tests_rate_limited {
    use super::*;

    #[tokio::test]
    async fn a_429_carries_retry_after_in_header_and_body() {
        let r = rate_limited(7);
        assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(r.headers().get("retry-after").unwrap(), "7");
        let body = axum::body::to_bytes(r.into_body(), 4096).await.unwrap();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!((v["code"].as_str(), v["retryAfter"].as_u64()), (Some("RATE_LIMITED"), Some(7)));
        assert_eq!(v["error"], "Too many requests.");
    }

    #[tokio::test]
    async fn the_wait_is_never_below_one_second() {
        assert_eq!(rate_limited(0).headers().get("retry-after").unwrap(), "1");
    }
}
