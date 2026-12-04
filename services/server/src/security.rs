// ============================================================
// security.rs — security headers and the Content-Security-Policy
//
// CSP_MODE (env): "off" | "report" (default) | "enforce"
//   report  = Content-Security-Policy-Report-Only: nothing is blocked, violations are logged by
//             POST /csp-report (directive and blocked origin only, no paths, no query strings)
//   enforce = Content-Security-Policy: the browser blocks violations
// Switch to "enforce" once the logs show no violations from the app's own pages.
//
// What the policy allows: our own origin for scripts, styles, fonts, images, workers and
// connections (+ the same host over wss for the WebSocket), the map tile host (from MAP_TILE_URL)
// and the IP-geolocation services geo.js calls. No inline scripts, no eval (only WebAssembly
// compilation for the OPAQUE client), no framing, no <object>, no foreign form targets.
// ============================================================

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use axum::{
    body::Bytes,
    extract::{Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    middleware::Next,
    response::Response,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CspMode {
    Off,
    Report,
    Enforce,
}

impl CspMode {
    /// Unset = report. Anything unknown stops the server at start (a typo must not silently turn the policy off).
    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
        match raw.map(|r| r.trim().to_ascii_lowercase()).as_deref() {
            None | Some("") | Some("report") => Ok(Self::Report),
            Some("enforce") => Ok(Self::Enforce),
            Some("off") => Ok(Self::Off),
            Some(other) => Err(format!("CSP_MODE must be off, report or enforce, got '{other}'")),
        }
    }
}

/// The IP-geolocation services `ui/scripts/lib/geo.js` calls from the browser. A test checks that
/// every service geo.js uses is listed here (otherwise enforcing the policy would break geolocation).
pub const IP_GEO_ORIGINS: [&str; 3] = ["https://ipwho.org", "https://iplocate.io", "https://api.ipapi.is"];

#[derive(Clone, Debug)]
pub struct SecurityConfig {
    pub mode: CspMode,
    /// Origin pattern of the map tiles, e.g. `https://tile.openstreetmap.org`.
    pub tile_origin: String,
    /// Secret part of the report address (`/csp-report?k=...`), new at every start. Reports without it are refused,
    /// so only a browser that was served this policy can file one (see [`csp_report`]).
    pub report_key: String,
}

/// 128 random bits as hex, for [`SecurityConfig::report_key`].
pub fn new_report_key() -> String {
    use rand::RngCore;
    let mut b = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// `https://{s}.tile.example.org/{z}/{x}/{y}.png` -> `https://*.tile.example.org`
pub fn origin_of_tile_url(tile_url: &str) -> String {
    let rest = tile_url.strip_prefix("https://").unwrap_or(tile_url);
    let host = rest.split('/').next().unwrap_or("");
    let host = host.replace("{s}", "*");
    if host.is_empty() || !host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '*')) {
        return String::new();
    }
    format!("https://{host}")
}

fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 255
        && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'))
}

/// The policy for a request to `host` (used for the WebSocket origin).
pub fn csp_policy(cfg: &SecurityConfig, host: &str) -> String {
    let mut connect = vec!["'self'".to_string()];
    if valid_host(host) {
        connect.push(format!("wss://{host}"));
        if host.starts_with("localhost") || host.starts_with("127.0.0.1") {
            connect.push(format!("ws://{host}")); // local development over http
        }
    }
    connect.extend(IP_GEO_ORIGINS.iter().map(|o| o.to_string()));

    let mut img = vec!["'self'".to_string(), "data:".to_string(), "blob:".to_string()];
    if !cfg.tile_origin.is_empty() {
        img.push(cfg.tile_origin.clone());
    }

    [
        "default-src 'self'".to_string(),
        "script-src 'self' 'wasm-unsafe-eval'".to_string(),
        // No inline styles: the pages use classes (ui/styles/utilities.css); a test fails if a style attribute or
        // a <style> element comes back. Scripts may still set styles through the CSSOM (el.style.x = ...).
        "style-src 'self'".to_string(),
        format!("img-src {}", img.join(" ")),
        "font-src 'self'".to_string(),
        format!("connect-src {}", connect.join(" ")),
        "worker-src 'self' blob:".to_string(),
        "manifest-src 'self'".to_string(),
        "frame-src 'none'".to_string(),
        "object-src 'none'".to_string(),
        "base-uri 'self'".to_string(),
        "form-action 'self'".to_string(),
        "frame-ancestors 'none'".to_string(),
        format!("report-uri /csp-report?k={}", cfg.report_key),
    ]
    .join("; ")
}

const FIXED_HEADERS: [(&str, &str); 6] = [
    ("x-content-type-options", "nosniff"),
    ("x-frame-options", "DENY"),
    ("referrer-policy", "strict-origin-when-cross-origin"), // OSM tile policy needs the origin as referer
    // The camera is for the live human check on our own origin only (it starts after a click on Start); the
    // microphone stays off for everybody.
    ("permissions-policy", "geolocation=(self), camera=(self), microphone=(), payment=(), usb=(), interest-cohort=()"),
    ("strict-transport-security", "max-age=31536000; includeSubDomains"),
    ("cross-origin-opener-policy", "same-origin"),
];

/// Adds the security headers to every response.
pub async fn headers(State(cfg): State<SecurityConfig>, req: Request, next: Next) -> Response {
    let host = req.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("").to_string();
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    for (name, value) in FIXED_HEADERS {
        h.insert(HeaderName::from_static(name), HeaderValue::from_static(value));
    }
    let csp_name = match cfg.mode {
        CspMode::Off => None,
        CspMode::Report => Some("content-security-policy-report-only"),
        CspMode::Enforce => Some("content-security-policy"),
    };
    if let Some(name) = csp_name {
        if let Ok(v) = HeaderValue::from_str(&csp_policy(&cfg, &host)) {
            h.insert(HeaderName::from_static(name), v);
        }
    }
    res
}

// ── POST /csp-report ──────────────────────────────────────────

static WINDOW_START: AtomicU64 = AtomicU64::new(0);
static WINDOW_COUNT: AtomicU32 = AtomicU32::new(0);
const MAX_LOGS_PER_MINUTE: u32 = 30;

fn allow_log() -> bool {
    let minute = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() / 60);
    if WINDOW_START.swap(minute, Ordering::Relaxed) != minute {
        WINDOW_COUNT.store(0, Ordering::Relaxed);
    }
    WINDOW_COUNT.fetch_add(1, Ordering::Relaxed) < MAX_LOGS_PER_MINUTE
}

/// Scheme and host only (or the keyword): no path, no query string, nothing that identifies a person.
fn origin_only(uri: &str) -> String {
    let short: String = match uri.split_once("://") {
        Some((scheme, rest)) => format!("{scheme}://{}", rest.split(['/', '?', '#']).next().unwrap_or("")),
        None => uri.split(['/', '?', '#']).next().unwrap_or("").to_string(),
    };
    short.chars().filter(|c| c.is_ascii_graphic()).take(100).collect()
}

fn clean(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')).take(40).collect()
}

/// Pulls (directive, blocked origin) out of a legacy `csp-report` or a Reporting-API body.
pub fn parse_report(body: &[u8]) -> Option<(String, String)> {
    let v: serde_json::Value = serde_json::from_slice(body).ok()?;
    let entry =
        if let Some(arr) = v.as_array() { arr.first()?.get("body")?.clone() } else { v.get("csp-report")?.clone() };
    let directive = entry
        .get("effectiveDirective")
        .or_else(|| entry.get("effective-directive"))
        .or_else(|| entry.get("violated-directive"))?
        .as_str()?;
    let blocked = entry.get("blockedURL").or_else(|| entry.get("blocked-uri")).and_then(|b| b.as_str()).unwrap_or("");
    Some((clean(directive), origin_only(blocked)))
}

/// Equal without leaking where they differ.
fn same_secret(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// A report counts only with the current key from the policy (the browser copies it from the policy it was served)
/// and a report content type; everything else gets 404 as if the address did not exist. The key is readable by
/// every visitor, so this keeps out blind posts, not someone who loads the page; size and log caps still apply.
pub async fn csp_report(
    State(key): State<String>,
    axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>,
    headers: HeaderMap,
    body: Bytes,
) -> StatusCode {
    if !q.get("k").is_some_and(|k| same_secret(k, &key)) {
        return StatusCode::NOT_FOUND;
    }
    let ct = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("");
    if !(ct.starts_with("application/csp-report")
        || ct.starts_with("application/reports+json")
        || ct.starts_with("application/json"))
    {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE;
    }
    if body.len() <= 8 * 1024 && allow_log() {
        if let Some((directive, blocked)) = parse_report(&body) {
            eprintln!("[csp] violated={directive} blocked={blocked}");
        }
    }
    StatusCode::NO_CONTENT
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(mode: CspMode) -> SecurityConfig {
        SecurityConfig { mode, tile_origin: "https://tile.openstreetmap.org".into(), report_key: "k1".into() }
    }

    #[test]
    fn mode_parsing() {
        assert_eq!(CspMode::parse(None), Ok(CspMode::Report));
        assert_eq!(CspMode::parse(Some(" Enforce ")), Ok(CspMode::Enforce));
        assert_eq!(CspMode::parse(Some("off")), Ok(CspMode::Off));
        assert!(CspMode::parse(Some("enfroce")).is_err(), "a typo must not turn the policy off");
    }

    #[test]
    fn policy_is_strict_where_it_matters() {
        let p = csp_policy(&cfg(CspMode::Enforce), "boom.up.railway.app");
        let directive = |name: &str| p.split("; ").find(|d| d.starts_with(name)).unwrap_or("").to_string();
        let script = directive("script-src");
        assert_eq!(script, "script-src 'self' 'wasm-unsafe-eval'", "no inline scripts, no eval, no foreign hosts");
        assert!(!p.contains("'unsafe-eval'"));
        assert!(!directive("default-src").contains('*'));
        assert!(directive("frame-ancestors").ends_with("'none'"));
        assert!(directive("object-src").ends_with("'none'"));
        assert!(directive("connect-src").contains("wss://boom.up.railway.app"));
        assert!(!directive("connect-src").contains("ws://"), "no plain ws outside local development");
        assert!(directive("img-src").contains("https://tile.openstreetmap.org"));
        assert!(p.contains("report-uri /csp-report?k=k1"));
    }

    #[test]
    fn local_development_gets_plain_ws_and_a_bad_host_is_dropped() {
        assert!(csp_policy(&cfg(CspMode::Report), "127.0.0.1:8099").contains("ws://127.0.0.1:8099"));
        let evil = csp_policy(&cfg(CspMode::Report), "x.com; script-src *");
        assert!(!evil.contains("x.com"), "a Host header must not be able to inject policy text");
    }

    #[test]
    fn tile_origin_from_url_template() {
        assert_eq!(
            origin_of_tile_url("https://tile.openstreetmap.org/{z}/{x}/{y}.png"),
            "https://tile.openstreetmap.org"
        );
        assert_eq!(origin_of_tile_url("https://{s}.tile.example.org/{z}/{x}/{y}.png"), "https://*.tile.example.org");
        assert_eq!(origin_of_tile_url("https://bad host/{z}"), "");
    }

    // ── The pages must satisfy the policy they are served with ──────────────────────────
    use std::path::{Path, PathBuf};

    fn repo(rel: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join(rel)
    }

    fn walk(dir: &Path, exts: &[&str], out: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, exts, out);
            } else if p.extension().and_then(|x| x.to_str()).is_some_and(|x| exts.contains(&x)) {
                out.push(p);
            }
        }
    }

    /// Positions where ` onclick=`-style attributes start (any ` on<letters>=` followed by a quote).
    fn inline_handlers(text: &str) -> Vec<String> {
        let b = text.as_bytes();
        let mut found = Vec::new();
        let mut i = 0;
        while i + 4 < b.len() {
            if b[i].is_ascii_whitespace() && b[i + 1] == b'o' && b[i + 2] == b'n' {
                let mut j = i + 3;
                while j < b.len() && b[j].is_ascii_lowercase() {
                    j += 1;
                }
                if j > i + 3 && j < b.len() && b[j] == b'=' && matches!(b.get(j + 1), Some(b'"') | Some(b'\'')) {
                    found.push(text[i + 1..=j].to_string());
                }
            }
            i += 1;
        }
        found
    }

    /// The policy has no 'unsafe-inline' for styles, so the browser drops every style attribute and <style> element.
    /// This keeps them out of the templates and out of the HTML the scripts build, and checks that every `u-*` class
    /// used there is defined (a typo would silently lose its styling).
    /// The page does not decide what a role means: it asks `Auth.isAdmin()`, `Auth.isRegistered()` and so on (answers
    /// from the server, `/api/session`). No list of role names and no comparison of the current user's role.
    #[test]
    fn scripts_do_not_decide_what_a_role_means() {
        let mut scripts = Vec::new();
        walk(&repo("../../ui/scripts"), &["js"], &mut scripts);
        scripts.retain(|f| {
            let n = f.display().to_string();
            !n.contains("/opaque-client/") && !n.contains("/keys-client/")
        });
        assert!(scripts.len() > 5, "found no scripts: this check would pass without checking anything");
        let mut problems = Vec::new();
        for f in &scripts {
            let text = std::fs::read_to_string(f).unwrap();
            let name = f.display().to_string();
            for (i, line) in text.lines().enumerate() {
                let l = line.trim_start();
                if l.starts_with("//") {
                    continue;
                }
                let list = ["['user'", "[\"user\"", "'admin', 'venue_manager'", "'user', 'admin'", "['admin'"]
                    .iter()
                    .any(|p| line.contains(p));
                let own_role =
                    ["getRole() ===", "getRole() !==", "getRole() ==", "getRole()).includes", "getRole() &&"]
                        .iter()
                        .any(|p| line.contains(p));
                if list || own_role {
                    problems.push(format!("{name}:{}: {}", i + 1, line.trim()));
                }
            }
        }
        assert!(
            problems.is_empty(),
            "ask the Auth helpers (isAdmin, isRegistered, ...) instead:\n  {}",
            problems.join("\n  ")
        );
    }

    /// The login token lives only in the HttpOnly cookie: no script may read, store or send it.
    #[test]
    fn scripts_never_touch_the_login_token() {
        let mut scripts = Vec::new();
        walk(&repo("../../ui/scripts"), &["js"], &mut scripts);
        scripts.retain(|f| {
            let n = f.display().to_string();
            !n.contains("/opaque-client/") && !n.contains("/keys-client/")
        });
        assert!(scripts.len() > 5, "found no scripts: this check would pass without checking anything");
        let mut problems = Vec::new();
        for f in &scripts {
            let text = std::fs::read_to_string(f).unwrap();
            let name = f.display().to_string();
            for bad in ["getToken", "refreshToken", "bbn_tok=", "Authorization", ".split('.')[1]", "token: window.Auth"]
            {
                if text.contains(bad) {
                    problems.push(format!("{name}: {bad}"));
                }
            }
        }
        assert!(problems.is_empty(), "scripts must not handle the token: {problems:#?}");
    }

    #[test]
    fn no_inline_styles_and_every_utility_class_exists() {
        let mut files = Vec::new();
        walk(&repo("templates"), &["html"], &mut files);
        let mut scripts = Vec::new();
        walk(&repo("../../ui/scripts"), &["js"], &mut scripts);
        scripts.retain(|f| {
            let n = f.display().to_string();
            !n.contains("/opaque-client/") && !n.contains("/keys-client/")
        });
        assert!(
            files.len() > 5 && scripts.len() > 5,
            "found no templates or scripts: this check would pass without checking anything"
        );
        files.extend(scripts);
        let css = std::fs::read_to_string(repo("../../ui/styles/utilities.css")).unwrap();
        let defined: std::collections::HashSet<String> = css
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.'))
            .filter_map(|w| w.strip_prefix('.'))
            .map(str::to_string)
            .collect();
        assert!(defined.len() > 40, "utilities.css defines only {} classes", defined.len());
        let mut problems = Vec::new();
        for f in &files {
            let text = std::fs::read_to_string(f).unwrap();
            let name = f.display().to_string();
            if text.contains(" style=\"") || text.contains(" style='") {
                problems.push(format!("{name}: style attribute"));
            }
            if text.contains("<style") {
                problems.push(format!("{name}: <style> element"));
            }
            if text.contains("setAttribute('style'") || text.contains("setAttribute(\"style\"") {
                problems.push(format!("{name}: setAttribute('style')"));
            }
            for (i, _) in text.match_indices("u-") {
                let before = text[..i].chars().next_back().unwrap_or(' ');
                if before.is_ascii_alphanumeric() || before == '-' || before == '_' {
                    continue;
                } // part of another word
                let word: String =
                    text[i..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect();
                if word.len() > 3
                    && word.chars().nth(2).is_some_and(|c| c.is_ascii_alphanumeric())
                    && !defined.contains(&word)
                    && (word.starts_with("u-fs-")
                        || word.starts_with("u-mw-")
                        || word.starts_with("u-x")
                        || word.starts_with("u-c-")
                        || word.starts_with("u-td-")
                        || word.starts_with("u-border")
                        || word.starts_with("u-minw")
                        || word.starts_with("u-minh")
                        || word.starts_with("u-lh-")
                        || word.starts_with("u-pl-")
                        || word.starts_with("u-cur-")
                        || word.starts_with("u-op-"))
                {
                    problems.push(format!("{name}: class {word} is not defined in utilities.css"));
                }
            }
        }
        let base = std::fs::read_to_string(repo("templates/base.html")).unwrap();
        let (a, b) = (base.find("/styles/boomboom.css"), base.find("/styles/utilities.css"));
        assert!(matches!((a, b), (Some(a), Some(b)) if a < b), "base.html must load utilities.css AFTER boomboom.css");
        assert!(problems.is_empty(), "inline styles are refused by the policy:\n  {}", problems.join("\n  "));
    }

    #[test]
    fn pages_use_no_inline_handlers_inline_scripts_or_foreign_assets() {
        let mut problems = Vec::new();
        let mut templates = Vec::new();
        walk(&repo("templates"), &["html"], &mut templates);
        assert!(templates.len() > 5, "no templates found: this check would pass without checking anything");
        for f in &templates {
            let text = std::fs::read_to_string(f).unwrap();
            for h in inline_handlers(&text) {
                problems.push(format!("{}: inline handler {h}", f.display()));
            }
            if text.contains("javascript:") {
                problems.push(format!("{}: javascript: URL", f.display()));
            }
            for (i, _) in text.match_indices("<script") {
                let tag_end = text[i..].find('>').map_or(text.len(), |j| i + j);
                if !text[i..tag_end].contains(" src=") {
                    problems.push(format!("{}: inline <script> (the policy blocks it)", f.display()));
                }
            }
            for attr in ["<script", "<link", "<img", "<iframe", "<audio", "<video", "<source"] {
                for (i, _) in text.match_indices(attr) {
                    let tag = &text[i..text[i..].find('>').map_or(text.len(), |j| i + j)];
                    if tag.contains("=\"http://") || tag.contains("=\"https://") || tag.contains("=\"//") {
                        problems.push(format!("{}: loads a foreign asset: {tag}", f.display()));
                    }
                }
            }
        }
        let mut scripts = Vec::new();
        walk(&repo("../../ui/scripts"), &["js"], &mut scripts);
        assert!(scripts.len() > 5, "no scripts found: this check would pass without checking anything");
        for f in &scripts {
            let name = f.display().to_string();
            if name.contains("/opaque-client/") {
                continue;
            } // generated browser client
            let text = std::fs::read_to_string(f).unwrap();
            for h in inline_handlers(&text) {
                problems.push(format!("{name}: inline handler {h} in built HTML"));
            }
            if text.contains("eval(") || text.contains("new Function(") {
                problems.push(format!("{name}: eval / new Function"));
            }
        }
        // Stylesheets (ours and the self-hosted ones) must not pull in anything from another host.
        let mut sheets = Vec::new();
        walk(&repo("../../ui/styles"), &["css"], &mut sheets);
        walk(&repo("../../ui/vendor"), &["css"], &mut sheets);
        assert!(sheets.len() >= 5, "no stylesheets found: this check would pass without checking anything");
        for f in &sheets {
            let text = std::fs::read_to_string(f).unwrap();
            for (i, _) in text.match_indices("url(").chain(text.match_indices("@import")) {
                let end = text[i..].find([')', ';']).map_or(text.len(), |j| i + j);
                let item = &text[i..end];
                if item.contains("data:") {
                    continue;
                } // inline data URIs (their XML namespace is not a request)
                if item.contains("http://") || item.contains("https://") || item.contains("//fonts") {
                    problems.push(format!("{}: loads from another host: {item}", f.display()));
                }
            }
        }
        assert!(
            problems.is_empty(),
            "the page would violate its own Content-Security-Policy:\n  {}",
            problems.join("\n  ")
        );
    }

    /// Every service image builds with the compiler pinned in `rust-toolchain.toml` (an exact version, tag and
    /// digest, never `latest` or a moving `stable`) and runs as an unprivileged user, not as root.
    #[test]
    fn service_images_are_pinned_and_do_not_run_as_root() {
        let toolchain = std::fs::read_to_string(repo("../rust-toolchain.toml")).unwrap();
        let version = toolchain
            .lines()
            .find_map(|l| l.trim().strip_prefix("channel"))
            .and_then(|l| l.split('"').nth(1))
            .expect("channel in rust-toolchain.toml")
            .to_string();
        assert!(
            version.split('.').count() == 3 && version.split('.').all(|p| p.parse::<u32>().is_ok()),
            "rust-toolchain.toml must name an exact version, got {version:?}"
        );
        let mut seen = 0;
        for entry in std::fs::read_dir(repo("..")).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            if !name.starts_with("Dockerfile.") {
                continue;
            }
            seen += 1;
            let text = std::fs::read_to_string(&path).unwrap();
            let from: Vec<&str> = text.lines().filter(|l| l.starts_with("FROM ")).collect();
            assert!(from.len() == 2, "{name}: expected a builder and a runtime stage, found {from:?}");
            assert!(
                from[0].contains(&format!("FROM rust:{version}-bookworm@sha256:")),
                "{name}: the builder must be rust:{version}-bookworm pinned by digest, got {:?}",
                from[0]
            );
            assert!(!text.contains("rust:latest") && !text.contains(":latest"), "{name} uses a moving tag");
            let user = text.lines().rev().find_map(|l| l.strip_prefix("USER "));
            let user = user.unwrap_or_else(|| panic!("{name}: no USER line, the container would run as root"));
            assert!(
                user.trim() != "root" && user.trim() != "0" && !user.trim().starts_with("0:"),
                "{name}: runs as {user}"
            );
            let user_line = text.find("\nUSER ").unwrap();
            assert!(text.find("\nCMD").unwrap() > user_line, "{name}: USER must come before CMD");
        }
        assert!(seen >= 8, "found only {seen} Dockerfiles: this check would pass without checking anything");
    }

    /// What the server image copies must be in the repository: an ignore rule (the old `ui/vendor/`
    /// rule from the Jekyll days) once kept the self-hosted assets out of git, so everything worked
    /// locally and the image build failed.
    #[test]
    fn everything_the_server_image_copies_is_tracked_not_ignored() {
        let root = repo("../..");
        let dockerfile = std::fs::read_to_string(repo("../Dockerfile.server")).unwrap();
        let sources: Vec<String> = dockerfile
            .lines()
            .filter_map(|l| l.trim().strip_prefix("COPY "))
            .filter(|l| !l.starts_with("--from"))
            .filter_map(|l| l.split_whitespace().next())
            .filter(|src| src.starts_with("ui/"))
            .map(str::to_string)
            .collect();
        assert!(sources.len() >= 5, "found no `COPY ui/...` lines in Dockerfile.server: {sources:?}");
        let gitignore = std::fs::read_to_string(root.join(".gitignore")).unwrap_or_default();
        for src in sources {
            let path = root.join(&src);
            assert!(path.exists(), "Dockerfile.server copies {src}, which does not exist in the repository");
            // Authoritative answer from git where it is available...
            let mut checked = false;
            let files: Vec<PathBuf> = if path.is_dir() {
                let mut v = Vec::new();
                walk(
                    &path,
                    &[
                        "js",
                        "css",
                        "html",
                        "json",
                        "woff2",
                        "woff",
                        "png",
                        "svg",
                        "wasm",
                        "txt",
                        "md",
                        "ico",
                        "jpg",
                        "webp",
                        "map",
                        "SHA256SUMS",
                    ],
                    &mut v,
                );
                v.into_iter().take(3).collect()
            } else {
                vec![path.clone()]
            };
            for f in &files {
                if let Ok(out) = std::process::Command::new("git")
                    .arg("-C")
                    .arg(&root)
                    .args(["check-ignore", "-q", "--no-index"])
                    .arg(f)
                    .status()
                {
                    checked = true;
                    assert!(
                        !out.success(),
                        "{src}: {} is git-ignored, so it is not in the repository and the image build fails",
                        f.display()
                    );
                }
            }
            // ...and a plain look at .gitignore when git cannot be run.
            if !checked {
                for line in gitignore.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
                    let rule = line.trim_start_matches('/').trim_end_matches('/');
                    assert!(
                        src.trim_end_matches('/') != rule && !src.starts_with(&format!("{rule}/")),
                        "{src} is matched by the .gitignore rule '{line}'"
                    );
                }
            }
        }
    }

    /// The service worker pre-caches a fixed list. An entry that does not exist is a 404 in every
    /// visitor's network log (`/styles/app.css` once was one), so the list must only name real things.
    #[test]
    fn service_worker_precache_names_only_files_and_routes_that_exist() {
        let sw = std::fs::read_to_string(repo("../../ui/service-worker.js")).unwrap();
        let start = sw.find("const ASSETS = [").expect("ASSETS list");
        let list = &sw[start..start + sw[start..].find("];").expect("end of ASSETS")];
        let main_rs = std::fs::read_to_string(repo("src/main.rs")).unwrap();
        let mut seen = 0;
        let mut problems = Vec::new();
        for line in list.lines().map(str::trim).filter(|l| l.starts_with('\'')) {
            let entry = line.trim_start_matches('\'').split('\'').next().unwrap_or("");
            seen += 1;
            if ["/assets/", "/scripts/", "/styles/", "/vendor/"].iter().any(|d| entry.starts_with(d)) {
                if !repo("../../ui").join(entry.trim_start_matches('/')).is_file() {
                    problems.push(format!("{entry}: no such file under ui/"));
                }
            } else if entry != "/" && !main_rs.contains(&format!(".route(\"{entry}\"")) {
                problems.push(format!("{entry}: not a route of the server (pages need their trailing slash)"));
            }
        }
        assert!(
            seen >= 10,
            "found only {seen} entries in the precache list: this check would pass without checking anything"
        );
        assert!(
            problems.is_empty(),
            "service worker precache lists things that do not exist:\n  {}",
            problems.join("\n  ")
        );
    }

    #[test]
    fn every_foreign_service_the_browser_calls_is_in_the_policy() {
        // geo.js lists the IP-geolocation services; each must be allowed by connect-src.
        let text = std::fs::read_to_string(repo("../../ui/scripts/lib/geo.js")).unwrap();
        let mut seen = 0;
        for (i, _) in text.match_indices("url: 'https://") {
            let rest = &text[i + "url: '".len()..];
            let origin: String = rest.split('/').take(3).collect::<Vec<_>>().join("/");
            seen += 1;
            assert!(
                IP_GEO_ORIGINS.contains(&origin.as_str()),
                "geo.js calls {origin}, which the CSP does not allow (add it to IP_GEO_ORIGINS)"
            );
        }
        assert_eq!(seen, IP_GEO_ORIGINS.len(), "geo.js and IP_GEO_ORIGINS must list the same services");
    }

    #[test]
    fn reports_are_reduced_to_directive_and_origin() {
        let legacy = br#"{"csp-report":{"violated-directive":"script-src-elem","blocked-uri":"https://evil.example/a.js?token=SECRET","document-uri":"https://boom.up.railway.app/profile/?x=1"}}"#;
        assert_eq!(parse_report(legacy), Some(("script-src-elem".into(), "https://evil.example".into())));
        let modern = br#"[{"type":"csp-violation","body":{"effectiveDirective":"img-src","blockedURL":"inline","documentURL":"https://boom.up.railway.app/"}}]"#;
        assert_eq!(parse_report(modern), Some(("img-src".into(), "inline".into())));
        assert_eq!(parse_report(b"not json"), None);
    }

    async fn report(key_in_url: Option<&str>, ct: &str) -> StatusCode {
        let mut q = std::collections::HashMap::new();
        if let Some(k) = key_in_url {
            q.insert("k".to_string(), k.to_string());
        }
        let mut h = HeaderMap::new();
        h.insert(header::CONTENT_TYPE, HeaderValue::from_str(ct).unwrap());
        csp_report(State("secret".into()), axum::extract::Query(q), h, Bytes::from_static(b"{}")).await
    }

    #[tokio::test]
    async fn a_report_needs_the_current_key_and_a_report_content_type() {
        assert_eq!(report(None, "application/csp-report").await, StatusCode::NOT_FOUND);
        assert_eq!(report(Some("wrong"), "application/csp-report").await, StatusCode::NOT_FOUND);
        assert_eq!(report(Some("secre"), "application/csp-report").await, StatusCode::NOT_FOUND);
        assert_eq!(report(Some("secret"), "text/plain").await, StatusCode::UNSUPPORTED_MEDIA_TYPE);
        assert_eq!(report(Some("secret"), "application/csp-report").await, StatusCode::NO_CONTENT);
        assert_eq!(report(Some("secret"), "application/reports+json").await, StatusCode::NO_CONTENT);
    }

    #[test]
    fn the_report_key_is_random_hex() {
        let (a, b) = (new_report_key(), new_report_key());
        assert_eq!(a.len(), 32);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()) && a != b);
    }
}

#[cfg(test)]
mod permissions_tests {
    use super::FIXED_HEADERS;

    fn policy() -> &'static str {
        FIXED_HEADERS.iter().find(|(n, _)| *n == "permissions-policy").expect("permissions-policy header").1
    }

    // The live human check needs the camera on our own origin; nothing else may get it, and the microphone is never used.
    #[test]
    fn the_camera_is_for_our_own_origin_only_and_the_microphone_for_nobody() {
        let p = policy();
        assert!(p.contains("camera=(self)"), "{p}");
        assert!(!p.contains("camera=*") && !p.contains("camera=()"), "{p}");
        assert!(p.contains("microphone=()"), "{p}");
        assert!(p.contains("geolocation=(self)"), "{p}");
    }
}
