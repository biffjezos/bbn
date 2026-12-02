//! The HTTP side: `POST /verify/session` and `POST /verify/frames`, both only through the gateway.
//!
//! Handlers are thin; the logic is in plain functions over [`AppState`] so it can be tested without keys.

use std::sync::Arc;

use axum::{
    extract::{DefaultBodyLimit, State},
    http::{header::RETRY_AFTER, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use bbn_auth::{CalleeContext, FromGateway};
use hmmly_keys_core::seal;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::Semaphore;

use crate::{
    attest::Attester,
    channel::{self, ChannelError, MAX_FRAMES, MAX_SEALED_FRAME, MIN_FRAMES},
    detect::{Challenge, Detector, Reason, Verdict},
    session::{self, OpenError, Sessions},
};

/// The whole request body of one attempt (base64 inflates by a third): a hard bound before anything is parsed.
pub const MAX_BODY: usize = 3 * 1024 * 1024;
/// Detections that may run at the same time; more are told to retry (nothing queues without bound).
pub const MAX_PARALLEL_CHECKS: usize = 2;

/// The part of the detector the handlers need (a fake in tests).
pub trait PoseCheck: Send + Sync + 'static {
    fn check(&self, frames: &[&[u8]], challenge: Challenge) -> Verdict;
}
impl PoseCheck for Detector {
    fn check(&self, frames: &[&[u8]], challenge: Challenge) -> Verdict {
        Detector::check(self, frames, challenge)
    }
}

/// Everything the logic needs; no keys, so tests can build one.
pub struct Core {
    pub sessions: Sessions,
    pub pose: Arc<dyn PoseCheck>,
    pub attester: Arc<dyn Attester>,
    pub busy: Arc<Semaphore>,
}

#[derive(Clone)]
pub struct AppState {
    pub auth: CalleeContext,
    pub core: Arc<Core>,
}

impl axum::extract::FromRef<AppState> for CalleeContext {
    fn from_ref(s: &AppState) -> Self {
        s.auth.clone()
    }
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(|| async { Json(json!({ "status": "ok", "service": "verification" })) }))
        .route("/verify/session", post(open_session))
        .route("/verify/frames", post(check_frames).layer(DefaultBodyLimit::max(MAX_BODY)))
        .fallback(|| async { (StatusCode::NOT_FOUND, Json(json!({ "error": "Not found." }))) })
        .with_state(state)
}

type Reply = (StatusCode, Value);

fn fail(status: StatusCode, code: &str, message: &str) -> Reply {
    (status, json!({ "error": message, "code": code }))
}

fn respond(reply: Reply) -> Response {
    let (status, body) = reply;
    let mut res = (status, Json(body.clone())).into_response();
    if let Some(wait) = body.get("retryAfter").and_then(Value::as_u64) {
        if let Ok(v) = HeaderValue::from_str(&wait.to_string()) {
            res.headers_mut().insert(RETRY_AFTER, v);
        }
    }
    res
}

// ── POST /verify/session ──────────────────────────────────────────────────────

async fn open_session(State(s): State<AppState>, FromGateway(identity): FromGateway) -> Response {
    respond(start_session(&s.core, &identity.sub))
}

pub fn start_session(s: &Core, owner: &str) -> Reply {
    let challenge = session::pick_challenge();
    let Ok((private_key, public_key)) = seal::generate_keypair() else {
        return fail(StatusCode::INTERNAL_SERVER_ERROR, "KEYGEN_FAILED", "Could not start the check.");
    };
    let session_id = match s.sessions.open(owner, challenge, private_key) {
        Ok(id) => id,
        Err(OpenError::Full) => {
            let mut r = fail(StatusCode::SERVICE_UNAVAILABLE, "BUSY", "The check is busy. Try again in a moment.");
            r.1["retryAfter"] = json!(10);
            return r;
        }
    };
    let name = session::wire_name(challenge);
    let Ok(proof) = s.attester.key_proof(&session_id, name, &public_key) else {
        return fail(StatusCode::INTERNAL_SERVER_ERROR, "SIGNING_FAILED", "Could not start the check.");
    };
    (
        StatusCode::OK,
        json!({
            "sessionId": session_id,
            "challenge": name,
            "publicKey": B64.encode(public_key),
            "keyProof": proof,
            "expiresIn": session::TTL.as_secs(),
        }),
    )
}

// ── POST /verify/frames ───────────────────────────────────────────────────────

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FramesBody {
    #[serde(rename = "sessionId")]
    pub session_id: String,
    /// Sealed frames, base64, in capture order.
    pub frames: Vec<String>,
}

async fn check_frames(State(s): State<AppState>, FromGateway(identity): FromGateway, Json(body): Json<FramesBody>) -> Response {
    respond(run_check(&s.core, &identity.sub, body).await)
}

fn reason_code(r: Reason) -> &'static str {
    match r {
        Reason::Passed => "passed",
        Reason::TooFewFrames => "too_few_frames",
        Reason::TooManyFrames => "too_many_frames",
        Reason::BadImage => "bad_image",
        Reason::ImageTooLarge => "image_too_large",
        Reason::Static => "static",
        Reason::NoHand => "no_hand",
        Reason::WrongPose => "wrong_pose",
        Reason::NoFace => "no_face",
        Reason::NoBlink => "no_blink",
    }
}

pub async fn run_check(s: &Core, owner: &str, body: FramesBody) -> Reply {
    // Shape first, before any decoding or decryption.
    let sid_ok = body.session_id.len() == 32 && body.session_id.bytes().all(|b| b.is_ascii_hexdigit());
    if !sid_ok || !(MIN_FRAMES..=MAX_FRAMES).contains(&body.frames.len()) {
        return fail(StatusCode::BAD_REQUEST, "BAD_REQUEST", "Invalid request.");
    }
    let mut sealed: Vec<Vec<u8>> = Vec::with_capacity(body.frames.len());
    for f in &body.frames {
        // base64 length bound before decoding
        if f.len() > MAX_SEALED_FRAME * 4 / 3 + 8 {
            return fail(StatusCode::BAD_REQUEST, "BAD_REQUEST", "Invalid request.");
        }
        match B64.decode(f) {
            Ok(b) => sealed.push(b),
            Err(_) => return fail(StatusCode::BAD_REQUEST, "BAD_REQUEST", "Invalid request."),
        }
    }

    // A free slot first: a busy answer must not use up the session.
    let Ok(permit) = s.busy.clone().try_acquire_owned() else {
        let mut r = fail(StatusCode::SERVICE_UNAVAILABLE, "BUSY", "The check is busy. Try again in a moment.");
        r.1["retryAfter"] = json!(3);
        return r;
    };
    let Some(session) = s.sessions.take(&body.session_id, owner) else {
        return fail(StatusCode::NOT_FOUND, "SESSION_GONE", "The check expired. Start again.");
    };
    let challenge = session.challenge;
    let session_id = body.session_id;
    let task_session_id = session_id.clone();

    let pose = s.pose.clone();
    // The key and the frames stay inside this blocking task; they are wiped when it ends.
    let outcome = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let frames = channel::open_frames(&session.private_key, &task_session_id, &sealed)?;
        let refs: Vec<&[u8]> = frames.iter().map(|f| f.as_slice()).collect();
        Ok::<Verdict, ChannelError>(pose.check(&refs, challenge))
    })
    .await;

    let verdict = match outcome {
        Ok(Ok(v)) => v,
        Ok(Err(ChannelError::Shape | ChannelError::Open)) => {
            return fail(StatusCode::BAD_REQUEST, "FRAMES_REJECTED", "The frames could not be read. Start again.");
        }
        Err(_) => return fail(StatusCode::INTERNAL_SERVER_ERROR, "CHECK_FAILED", "The check failed. Start again."),
    };
    tracing::info!(passed = verdict.passed, reason = reason_code(verdict.reason), "verification attempt");

    if !verdict.passed {
        return (StatusCode::OK, json!({ "passed": false, "reason": reason_code(verdict.reason) }));
    }
    let name = session::wire_name(challenge);
    match s.attester.pass(&session_id, name) {
        Ok(attestation) => (StatusCode::OK, json!({ "passed": true, "reason": "passed", "challenge": name, "attestation": attestation })),
        Err(_) => fail(StatusCode::INTERNAL_SERVER_ERROR, "SIGNING_FAILED", "The check failed. Start again."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct FakePose(Mutex<Vec<Verdict>>, Mutex<Vec<(usize, Challenge)>>);
    impl FakePose {
        fn new(v: Verdict) -> Arc<Self> {
            Arc::new(Self(Mutex::new(vec![v]), Mutex::new(vec![])))
        }
    }
    impl PoseCheck for FakePose {
        fn check(&self, frames: &[&[u8]], challenge: Challenge) -> Verdict {
            self.1.lock().unwrap().push((frames.len(), challenge));
            *self.0.lock().unwrap().last().unwrap()
        }
    }

    struct FakeAttester;
    impl Attester for FakeAttester {
        fn key_proof(&self, session_id: &str, challenge: &str, public_key: &[u8]) -> Result<String, String> {
            Ok(format!("proof:{session_id}:{challenge}:{}", public_key.len()))
        }
        fn pass(&self, session_id: &str, challenge: &str) -> Result<String, String> {
            Ok(format!("pass:{session_id}:{challenge}"))
        }
    }

    fn core(v: Verdict) -> (Core, Arc<FakePose>) {
        let pose = FakePose::new(v);
        (Core { sessions: Sessions::default(), pose: pose.clone(), attester: Arc::new(FakeAttester), busy: Arc::new(Semaphore::new(MAX_PARALLEL_CHECKS)) }, pose)
    }

    const PASS: Verdict = Verdict { passed: true, reason: Reason::Passed };
    const FAIL: Verdict = Verdict { passed: false, reason: Reason::NoHand };

    /// What the browser does: take the key from the answer, seal every frame to it.
    fn browser_frames(reply: &Value, n: usize) -> FramesBody {
        let sid = reply["sessionId"].as_str().unwrap().to_string();
        let public = B64.decode(reply["publicKey"].as_str().unwrap()).unwrap();
        let frames = (0..n)
            .map(|i| B64.encode(seal::seal(&public, format!("jpeg {i}").as_bytes(), &channel::frame_context(&sid, n, i)).unwrap()))
            .collect();
        FramesBody { session_id: sid, frames }
    }

    #[tokio::test]
    async fn a_guest_can_pass_and_gets_an_attestation_for_its_session() {
        let (c, pose) = core(PASS);
        let (st, reply) = start_session(&c, "guest-1");
        assert_eq!(st, StatusCode::OK);
        assert_eq!(reply["publicKey"].as_str().map(|k| B64.decode(k).unwrap().len()), Some(65));
        assert!(reply["keyProof"].as_str().unwrap().starts_with("proof:"));
        let body = browser_frames(&reply, 6);
        let (st, out) = run_check(&c, "guest-1", body).await;
        assert_eq!(st, StatusCode::OK, "{out}");
        assert_eq!(out["passed"], true);
        assert!(out["attestation"].as_str().unwrap().starts_with(&format!("pass:{}", reply["sessionId"].as_str().unwrap())));
        let seen = pose.1.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].0, 6, "the detector got all six frames, opened");
    }

    #[tokio::test]
    async fn a_failed_check_gets_no_attestation_and_the_session_is_used_up() {
        let (c, _) = core(FAIL);
        let (_, reply) = start_session(&c, "g");
        let (st, out) = run_check(&c, "g", browser_frames(&reply, 5)).await;
        assert_eq!((st, out["passed"].clone(), out["reason"].clone()), (StatusCode::OK, json!(false), json!("no_hand")));
        assert!(out.get("attestation").is_none());
        // one attempt only
        let (st, out) = run_check(&c, "g", browser_frames(&reply, 5)).await;
        assert_eq!((st, out["code"].clone()), (StatusCode::NOT_FOUND, json!("SESSION_GONE")));
    }

    #[tokio::test]
    async fn a_session_belongs_to_its_owner() {
        let (c, pose) = core(PASS);
        let (_, reply) = start_session(&c, "alice");
        let (st, out) = run_check(&c, "mallory", browser_frames(&reply, 5)).await;
        assert_eq!((st, out["code"].clone()), (StatusCode::NOT_FOUND, json!("SESSION_GONE")));
        assert!(pose.1.lock().unwrap().is_empty(), "nothing was decrypted or checked");
        // and the stranger did not use up alice's session
        let (st, out) = run_check(&c, "alice", browser_frames(&reply, 5)).await;
        assert_eq!((st, out["passed"].clone()), (StatusCode::OK, json!(true)));
    }

    #[tokio::test]
    async fn frames_sealed_for_another_session_or_altered_are_rejected_without_a_pass() {
        let (c, pose) = core(PASS);
        let (_, a) = start_session(&c, "a");
        let (_, b) = start_session(&c, "b");
        // a's frames sealed to b's key with b's context, sent as a's session
        let mut wrong = browser_frames(&b, 5);
        wrong.session_id = a["sessionId"].as_str().unwrap().to_string();
        let (st, out) = run_check(&c, "a", wrong).await;
        assert_eq!((st, out["code"].clone()), (StatusCode::BAD_REQUEST, json!("FRAMES_REJECTED")));
        assert!(pose.1.lock().unwrap().is_empty());
        // altered frame
        let mut altered = browser_frames(&b, 5);
        let mut raw = B64.decode(&altered.frames[2]).unwrap();
        let last = raw.len() - 1;
        raw[last] ^= 1;
        altered.frames[2] = B64.encode(raw);
        let (st, _) = run_check(&c, "b", altered).await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        assert!(pose.1.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn malformed_requests_are_refused_before_anything_is_opened() {
        let (c, _) = core(PASS);
        let (_, reply) = start_session(&c, "g");
        let good = browser_frames(&reply, 5);
        for (sid, frames) in [
            ("short".to_string(), good.frames.clone()),
            (good.session_id.clone(), good.frames[..4].to_vec()),
            (good.session_id.clone(), vec![good.frames[0].clone(); MAX_FRAMES + 1]),
            (good.session_id.clone(), vec!["!!!not base64!!!".to_string(); 5]),
            (good.session_id.clone(), vec!["A".repeat(MAX_SEALED_FRAME * 2); 5]),
        ] {
            let (st, out) = run_check(&c, "g", FramesBody { session_id: sid, frames }).await;
            assert_eq!((st, out["code"].clone()), (StatusCode::BAD_REQUEST, json!("BAD_REQUEST")));
        }
        // none of those used up the session
        let (st, out) = run_check(&c, "g", good).await;
        assert_eq!((st, out["passed"].clone()), (StatusCode::OK, json!(true)));
    }

    #[tokio::test]
    async fn when_all_check_slots_are_busy_the_session_is_not_used_up() {
        let (c, _) = core(PASS);
        let (_, reply) = start_session(&c, "g");
        let held: Vec<_> = (0..MAX_PARALLEL_CHECKS).map(|_| c.busy.clone().try_acquire_owned().unwrap()).collect();
        let (st, out) = run_check(&c, "g", browser_frames(&reply, 5)).await;
        assert_eq!((st, out["code"].clone(), out["retryAfter"].clone()), (StatusCode::SERVICE_UNAVAILABLE, json!("BUSY"), json!(3)));
        drop(held);
        let (st, out) = run_check(&c, "g", browser_frames(&reply, 5)).await;
        assert_eq!((st, out["passed"].clone()), (StatusCode::OK, json!(true)));
    }

    #[tokio::test]
    async fn the_busy_answer_carries_retry_after() {
        let r = respond((StatusCode::SERVICE_UNAVAILABLE, json!({ "code": "BUSY", "retryAfter": 3 })));
        assert_eq!(r.headers().get(RETRY_AFTER).unwrap(), "3");
    }

    #[test]
    fn the_request_body_rejects_unknown_fields() {
        assert!(serde_json::from_str::<FramesBody>(r#"{"sessionId":"x","frames":[],"extra":1}"#).is_err());
    }
}
