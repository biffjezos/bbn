//! `POST /auth/verification`: a registered account presents the pass it got from the live human check; the authority
//! accepts the pass ONCE and marks the account verified (`users.verifiedAt`). Only through the gateway.
//!
//! A pass says "a live person passed the check", not "this account's owner did": it is a proof of presence, single use
//! and short-lived, and one cannot be made without a live capture. That is the property this feature offers.

use axum::{
    Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Json, Response},
    routing::post,
};
use bbn_auth::{AuthError, RequireRegistered, ServiceToken};
use mongodb::bson::{DateTime, doc, oid::ObjectId};
use serde::Deserialize;
use serde_json::json;

use crate::AppState;

/// A pass is a short token; anything much longer is not one.
const MAX_PASS_LEN: usize = 4096;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Body {
    attestation: String,
}

fn fail(status: StatusCode, code: &str, message: &str) -> Response {
    (status, Json(json!({ "error": message, "code": code }))).into_response()
}

async fn verify_account(
    svc: ServiceToken,
    RequireRegistered(claims): RequireRegistered,
    State(state): State<AppState>,
    Json(body): Json<Body>,
) -> Response {
    if let Err(r) = svc.require_caller(&["gateway"]) {
        return r.into_response();
    }
    // Without the verification key the feature is simply not available: nothing is ever accepted.
    let Some(consumer) = state.attestations.clone() else {
        return fail(StatusCode::SERVICE_UNAVAILABLE, "NOT_CONFIGURED", "Verification is not available right now.");
    };
    if body.attestation.is_empty() || body.attestation.len() > MAX_PASS_LEN {
        return fail(StatusCode::BAD_REQUEST, "BAD_REQUEST", "Invalid request.");
    }
    let pass = match consumer.consume_pass(&body.attestation).await {
        Ok(p) => p,
        Err(AuthError::AttestationInvalid) => {
            return fail(StatusCode::UNAUTHORIZED, "ATTESTATION_INVALID", "The check is not valid. Start again.");
        }
        Err(AuthError::AttestationUsed) => {
            return fail(StatusCode::UNAUTHORIZED, "ATTESTATION_USED", "The check was already used. Start again.");
        }
        Err(e) => {
            eprintln!("[authority/verification] {e}");
            return fail(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL", "Internal error.");
        }
    };
    let Ok(oid) = ObjectId::parse_str(&claims.sub) else {
        return fail(StatusCode::NOT_FOUND, "NOT_FOUND", "No such account.");
    };
    let set = doc! { "$set": { "verifiedAt": DateTime::now(), "verifiedChallenge": pass.challenge } };
    match state.db.collection::<mongodb::bson::Document>("users").update_one(doc! { "_id": oid }, set).await {
        Ok(r) if r.matched_count == 1 => Json(json!({ "verified": true })).into_response(),
        Ok(_) => fail(StatusCode::NOT_FOUND, "NOT_FOUND", "No such account."),
        Err(e) => {
            eprintln!("[authority/verification] update: {e}");
            fail(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL", "Internal error.")
        }
    }
}

pub fn router() -> Router<AppState> {
    Router::new().route("/auth/verification", post(verify_account))
}
