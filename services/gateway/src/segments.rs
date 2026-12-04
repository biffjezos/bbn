// ── Validated path segments ───────────────────────────────────────────────────
//
// The gateway builds internal URLs such as `{user_url}/users/{uid}/profile` from path parameters. The framework
// percent-decodes them, so `..%2Fadmin%2Fusers` arrives as `../admin/users`, and the URL parser then resolves it to
// another path on the SAME internal service, with the gateway's service token attached (`%3F` turns the rest of the
// path into a query string). Every path parameter therefore has to be a plain id or name before it is used:
//
//   OidPath   a 24-character hex ObjectId          (users, messages, notifications, venues)
//   NamePath  1-64 characters of [A-Za-z0-9_-]     (tier, feature and setting names)
//
// Anything else is answered with 400 and never leaves the gateway.

use axum::{
    extract::{FromRequestParts, Path},
    http::{StatusCode, request::Parts},
    response::{IntoResponse, Json, Response},
};
use serde_json::json;

pub fn is_oid(s: &str) -> bool {
    s.len() == 24 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn is_name(s: &str) -> bool {
    (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn bad_segment() -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid id.", "code": "INVALID_ID" }))).into_response()
}

pub struct OidPath(pub String);
pub struct NamePath(pub String);

macro_rules! validated_path {
    ($ty:ident, $check:ident) => {
        impl<S: Send + Sync> FromRequestParts<S> for $ty {
            type Rejection = Response;
            async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Response> {
                let Path(raw) =
                    Path::<String>::from_request_parts(parts, state).await.map_err(|e| e.into_response())?;
                if $check(&raw) { Ok(Self(raw)) } else { Err(bad_segment()) }
            }
        }
    };
}
validated_path!(OidPath, is_oid);
validated_path!(NamePath, is_name);

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, routing::get};

    #[test]
    fn ids_and_names() {
        assert!(is_oid("65f000000000000000000001"));
        assert!(is_oid("65F0000000000000000000AB"));
        for bad in [
            "",
            "65f00000000000000000000",
            "65f0000000000000000000011",
            "../admin/users",
            "65f00000000000000000000g",
            "65f000000000000000000001?x",
            "65f0000000000000000000 1",
        ] {
            assert!(!is_oid(bad), "{bad:?}");
        }
        assert!(is_name("regular") && is_name("message_online") && is_name("a-b_9"));
        for bad in ["", "../x", "a/b", "a?b", "a b", "ä", &"x".repeat(65)] {
            assert!(!is_name(bad), "{bad:?}");
        }
    }

    // Guard: a handler that takes a raw `Path<String>` would bring the traversal back.
    #[test]
    fn handlers_never_take_a_raw_path_parameter() {
        for (name, src) in [
            ("handlers.rs", include_str!("handlers.rs")),
            ("ws.rs", include_str!("ws.rs")),
            ("main.rs", include_str!("main.rs")),
        ] {
            assert!(
                !src.contains("Path<String>"),
                "{name} uses a raw Path<String>: use OidPath or NamePath (segments.rs)"
            );
        }
    }

    // The real attack: percent-encoded dots and slashes in a path parameter must be refused before any handler runs.
    #[tokio::test]
    async fn traversal_inputs_are_refused_over_http() {
        let app = Router::new()
            .route("/api/users/{userId}/profile", get(|OidPath(id): OidPath| async move { id }))
            .route("/api/tiers/{tier}/info", get(|NamePath(t): NamePath| async move { t }));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            axum::serve(l, app).await.unwrap();
        });
        let c = reqwest::Client::new();
        let get = |p: &str| {
            let c = c.clone();
            let u = format!("http://127.0.0.1:{port}{p}");
            async move {
                let r = c.get(u).send().await.unwrap();
                (r.status().as_u16(), r.text().await.unwrap())
            }
        };

        assert_eq!(get("/api/users/65f000000000000000000001/profile").await, (200, "65f000000000000000000001".into()));
        for evil in [
            "..%2Fadmin%2Fusers",
            "..%2F..%2Finternal%2Fsettings%3F",
            "65f000000000000000000001%3Fx%3D1",
            "%2e%2e%2fadmin",
            "internal%2Frange-sync",
        ] {
            let (st, body) = get(&format!("/api/users/{evil}/profile")).await;
            assert_eq!(st, 400, "{evil}: {body}");
            assert!(body.contains("INVALID_ID"));
        }
        assert_eq!(get("/api/tiers/regular/info").await, (200, "regular".into()));
        for evil in ["..%2Fadmin%2Ftiers", "x%3Fy", "a%2Fb"] {
            assert_eq!(get(&format!("/api/tiers/{evil}/info")).await.0, 400, "{evil}");
        }
    }
}
