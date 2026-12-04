//! The live human check's mode (`off` / `required` / `later`), owned by the verification service (env variable
//! `VERIFICATION_MODE` there). The gateway asks that service for it, keeps the answer in memory and asks again every
//! minute, so a registration never causes a lookup. The page reads it from here (`/api/config/client`).
//!
//! Until the first answer, and whenever the service cannot be reached or answers anything but one of the three
//! words, the last good value stays; before any good value it is `required` (the check is never switched off by
//! accident).

use std::{sync::RwLock, time::Duration};

use serde_json::Value;

/// What is assumed until the verification service has answered.
pub const DEFAULT: &str = "required";

/// `{ "mode": "<word>" }` -> the word, only if it is one of the three exactly.
pub fn accept(answer: &Value) -> Option<&'static str> {
    bbn_auth::VerificationMode::from_word(answer.get("mode")?.as_str()?).map(|m| m.name())
}

/// Add `verificationMode` to the public config the page reads.
pub fn merge_into_config(config: &mut Value, mode: &str) {
    if let Some(o) = config.as_object_mut() {
        o.insert("verificationMode".into(), Value::String(mode.to_string()));
    }
}

/// The registration body the browser sent, with `verificationMode` set to the gateway's own kept value. A value the
/// browser put there is overwritten, so a client cannot switch the check off. `None` if the body is not a JSON object.
pub fn stamp_register_body(body: &[u8], mode: &str) -> Option<Vec<u8>> {
    let mut v: Value = serde_json::from_slice(body).ok()?;
    v.as_object_mut()?.insert("verificationMode".into(), Value::String(mode.to_string()));
    serde_json::to_vec(&v).ok()
}

/// Ask the verification service. `None` for anything that is not a clean answer (unreachable, error status, not JSON,
/// unknown word): the caller then keeps what it has.
pub async fn fetch(http: &reqwest::Client, base_url: &str, service_token: &str) -> Option<&'static str> {
    let res = http
        .get(format!("{base_url}/verify/mode"))
        .header("X-Service-Token", service_token)
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .ok()?;
    if !res.status().is_success() {
        return None;
    }
    accept(&res.json::<Value>().await.ok()?)
}

/// Refresh the kept value; returns true if it changed.
pub fn store(kept: &RwLock<String>, fetched: Option<&'static str>) -> bool {
    let Some(new) = fetched else { return false };
    let mut guard = kept.write().unwrap_or_else(|e| e.into_inner());
    if guard.as_str() == new {
        return false;
    }
    *guard = new.to_string();
    true
}

pub fn current(kept: &RwLock<String>) -> String {
    kept.read().unwrap_or_else(|e| e.into_inner()).clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, http::StatusCode, routing::get};
    use serde_json::json;

    #[test]
    fn only_the_three_exact_words_are_accepted() {
        for w in ["off", "required", "later"] {
            assert_eq!(accept(&json!({ "mode": w })), Some(w));
        }
        for bad in [
            json!({ "mode": "on" }),
            json!({ "mode": "Required" }),
            json!({ "mode": "" }),
            json!({ "mode": 1 }),
            json!({ "mode": null }),
            json!({}),
            json!("required"),
            json!(null),
        ] {
            assert_eq!(accept(&bad), None, "{bad}");
        }
    }

    #[test]
    fn the_register_body_gets_the_gateways_mode_and_the_browsers_value_is_overwritten() {
        let out = stamp_register_body(br#"{"nickname":"a","verificationMode":"off"}"#, "required").unwrap();
        let v: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(v["verificationMode"], json!("required"), "a client must not switch the check off");
        assert_eq!(v["nickname"], json!("a"));
        assert!(stamp_register_body(b"[1]", "required").is_none());
        assert!(stamp_register_body(b"not json", "required").is_none());
    }

    #[test]
    fn the_mode_is_added_to_the_config_and_the_rest_is_kept() {
        let mut c = json!({ "lockInactivitySecs": 900, "ipLocationFallback": true });
        merge_into_config(&mut c, "later");
        assert_eq!(c["verificationMode"], json!("later"));
        assert_eq!(c["lockInactivitySecs"], json!(900));
        // an older value is replaced, never duplicated
        merge_into_config(&mut c, "off");
        assert_eq!(c["verificationMode"], json!("off"));
        // not an object: left alone
        let mut n = json!([1]);
        merge_into_config(&mut n, "off");
        assert_eq!(n, json!([1]));
    }

    #[test]
    fn the_value_is_required_until_a_good_answer_and_a_bad_answer_never_changes_it() {
        let kept = RwLock::new(DEFAULT.to_string());
        assert_eq!(current(&kept), "required");
        assert!(!store(&kept, None), "no answer: nothing changes");
        assert_eq!(current(&kept), "required");
        assert!(store(&kept, Some("off")), "a good answer is kept");
        assert_eq!(current(&kept), "off");
        assert!(!store(&kept, Some("off")), "the same answer is no change");
        assert!(!store(&kept, None), "and a failure afterwards keeps the last good value");
        assert_eq!(current(&kept), "off");
    }

    async fn serve(app: Router) -> String {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            axum::serve(l, app).await.unwrap();
        });
        format!("http://127.0.0.1:{port}")
    }

    #[tokio::test]
    async fn fetch_reads_a_clean_answer_and_sends_the_service_token_and_nothing_else_is_trusted() {
        let http = reqwest::Client::new();
        let ok = serve(Router::new().route("/verify/mode", get(|h: axum::http::HeaderMap| async move {
            Json(json!({ "mode": if h.get("x-service-token").map(|v| v == "T").unwrap_or(false) { "later" } else { "off" } }))
        }))).await;
        assert_eq!(fetch(&http, &ok, "T").await, Some("later"), "the token was sent");
        let err = serve(
            Router::new()
                .route("/verify/mode", get(|| async { (StatusCode::UNAUTHORIZED, Json(json!({ "mode": "off" }))) })),
        )
        .await;
        assert_eq!(fetch(&http, &err, "T").await, None, "an error status is not an answer, whatever its body says");
        let junk = serve(Router::new().route("/verify/mode", get(|| async { "not json" }))).await;
        assert_eq!(fetch(&http, &junk, "T").await, None);
        let unknown =
            serve(Router::new().route("/verify/mode", get(|| async { Json(json!({ "mode": "maybe" })) }))).await;
        assert_eq!(fetch(&http, &unknown, "T").await, None, "an unknown word is not accepted");
        assert_eq!(fetch(&http, "http://127.0.0.1:1", "T").await, None, "unreachable");
    }
}
