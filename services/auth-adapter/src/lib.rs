//! bbn-auth — bbn's adapter around the `hmmly-auth` library.
//!
//! This is the ONLY crate in the workspace that depends on `hmmly-auth-*`. Every service uses the
//! names exported here (`AuthToken`, `AdminUser`, `ServiceToken`, ...), so a library upgrade or a
//! change request to the library touches this crate and nothing else.
//!
//! What lives here (bbn-specific, deliberately not in the library):
//! * [`BbnExt`]: the bbn claims next to the registered ones (tier, nickname, age, sex, accountType),
//! * the MongoDB token-version store ([`MongoVersions`]) used for revocation,
//! * the policies (any user, registered user, admin) and their old JSON error bodies,
//! * the gateway-injected identity (`X-Auth-*` headers, radii, features), unchanged in behaviour,
//! * `email_db_hash` (the peppered credential identifier) and the cached service token.

use std::{sync::Arc, time::Duration};

use axum::{
    extract::{FromRef, FromRequestParts},
    http::{StatusCode, header::AUTHORIZATION, request::Parts},
    response::{IntoResponse, Response},
    Json,
};
use hmmly_auth_axum::{Auth, Rejection, ServiceAuth};
use hmmly_auth_core::{
    App, Claims, Denied, Policy, ServiceKeys, TokenVersionStore, UserKeys, bearer,
};
use mongodb::{Database, bson::doc};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

pub use hmmly_auth_core::{Error as AuthError, ServiceClaims};

mod opaque;
pub use opaque::{BbnOpaque, LoginChallenge, PasswordChallenge, new_opaque_setup_b64};

// ── Claims ────────────────────────────────────────────────────────────────────

/// Roles that belong to a registered account (and are therefore revocable via `tokenVersion`).
pub const REGISTERED_ROLES: [&str; 3] = ["user", "admin", "venue_manager"];

fn is_registered_role(role: &str) -> bool {
    REGISTERED_ROLES.contains(&role)
}

/// bbn's claims next to the library's registered ones (`sub`, `role`, `tv`, `iat`, `exp`).
/// The JSON names are the ones bbn has always used, so tokens issued before the migration verify.
/// Guest tokens only carry `tier` and `accountType`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BbnExt {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nickname: Option<String>,
    #[serde(default)]
    pub age: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sex: Option<String>,
    pub account_type: String,
}

/// The claims as the services have always seen them (flat).
#[derive(Debug, Clone)]
pub struct UserClaims {
    pub sub: String,
    /// `"user" | "admin" | "venue_manager" | "guest"`
    pub role: String,
    pub tier: Option<String>,
    /// Token version.
    pub tv: Option<u32>,
    pub nickname: Option<String>,
    pub age: Option<u32>,
    pub sex: Option<String>,
    pub account_type: String,
}

impl From<Claims<BbnExt>> for UserClaims {
    fn from(c: Claims<BbnExt>) -> Self {
        Self {
            sub: c.sub,
            role: c.role,
            tier: c.ext.tier,
            tv: c.tv,
            nickname: c.ext.nickname,
            age: c.ext.age,
            sex: c.ext.sex,
            account_type: c.ext.account_type,
        }
    }
}

// ── The application: token versions in MongoDB, policies ──────────────────────

/// Token versions (`users.tokenVersion`): a token is valid only while its `tv` equals the stored one.
pub struct MongoVersions {
    db: Database,
}

/// A missing or negative stored version counts as 0 (as it always has).
fn stored_version(raw: Option<i64>) -> u32 {
    u32::try_from(raw.unwrap_or(0).max(0)).unwrap_or(u32::MAX)
}

/// `tokenVersion` is written as an int32 but tolerate int64 (and whole doubles) as the old
/// deserializer did.
fn version_from(d: &mongodb::bson::Document) -> Option<i64> {
    match d.get("tokenVersion") {
        Some(mongodb::bson::Bson::Int32(v)) => Some(i64::from(*v)),
        Some(mongodb::bson::Bson::Int64(v)) => Some(*v),
        Some(mongodb::bson::Bson::Double(v)) if v.fract() == 0.0 => Some(*v as i64),
        _ => None,
    }
}

impl TokenVersionStore for MongoVersions {
    async fn token_version(&self, account: &str) -> Result<Option<u32>, AuthError> {
        // An account id that is not an ObjectId cannot exist: the token is revoked.
        let Ok(oid) = mongodb::bson::oid::ObjectId::parse_str(account) else { return Ok(None) };
        let found = self
            .db
            .collection::<mongodb::bson::Document>("users")
            .find_one(doc! { "_id": oid })
            .projection(doc! { "tokenVersion": 1 })
            .await
            .map_err(AuthError::internal)?;
        Ok(found.map(|d| stored_version(version_from(&d))))
    }
}

/// bbn as an `hmmly-auth` application.
pub struct Bbn;

impl App for Bbn {
    type Ext = BbnExt;
    type Versions = MongoVersions;
}

/// Any valid token. Only registered roles are checked against the stored token version.
pub struct AnyUser;

impl Policy<Bbn> for AnyUser {
    fn check(_: &Claims<BbnExt>) -> Result<(), Denied> {
        Ok(())
    }
    fn revocable(claims: &Claims<BbnExt>) -> bool {
        is_registered_role(&claims.role)
    }
}

/// A registered account (not a guest).
pub struct Registered;

impl Policy<Bbn> for Registered {
    fn check(claims: &Claims<BbnExt>) -> Result<(), Denied> {
        if is_registered_role(&claims.role) { Ok(()) } else { Err(Denied("REGISTERED_REQUIRED")) }
    }
}

/// An administrator. (Unlike before, the token version is checked too.)
pub struct Admin;

impl Policy<Bbn> for Admin {
    fn check(claims: &Claims<BbnExt>) -> Result<(), Denied> {
        if claims.role == "admin" { Ok(()) } else { Err(Denied("ADMIN_REQUIRED")) }
    }
}

// ── Context every service keeps in its state ──────────────────────────────────

/// Keys and stores for authentication. Each service holds one in its `AppState` and implements
/// `FromRef<AppState> for AuthContext`; the extractors below read it from there.
#[derive(Clone)]
pub struct AuthContext {
    user_keys: Arc<UserKeys>,
    service_keys: Arc<ServiceKeys>,
    versions: Arc<MongoVersions>,
}

impl AuthContext {
    pub fn new(jwt_secret: &str, service_secret: &str, db: Database) -> Self {
        Self {
            user_keys: Arc::new(UserKeys::hs256(jwt_secret.as_bytes())),
            service_keys: Arc::new(ServiceKeys::hs256(service_secret.as_bytes())),
            versions: Arc::new(MongoVersions { db }),
        }
    }

    /// Verify signature and expiry only (no token-version check): for callers that check it themselves.
    pub fn decode_user_token(&self, token: &str) -> Result<UserClaims, AuthError> {
        self.user_keys.verify_user::<BbnExt>(token).map(UserClaims::from)
    }

    /// Sign a user token. The lifetime is the admin-configured one.
    pub fn issue_user_token(&self, p: UserTokenParams<'_>) -> Result<String, AuthError> {
        let ext = BbnExt {
            tier: Some(p.tier.to_string()),
            nickname: Some(p.nickname.to_string()),
            age: p.age,
            sex: Some(p.sex.to_string()),
            account_type: p.account_type.to_string(),
        };
        let claims = Claims::new(p.sub, p.role, Some(p.tv), Duration::from_secs(p.ttl_secs), ext);
        self.user_keys.issue(&claims)
    }

    /// Sign a guest token (15 minutes, no token version).
    pub fn issue_guest_token(&self, guest_id: &str) -> Result<String, AuthError> {
        let ext = BbnExt {
            tier: Some("guest".into()),
            nickname: None,
            age: None,
            sex: None,
            account_type: "guest".into(),
        };
        let claims = Claims::new(guest_id, "guest", None, GUEST_TOKEN_TTL, ext);
        self.user_keys.issue(&claims)
    }
}

const GUEST_TOKEN_TTL: Duration = Duration::from_secs(15 * 60);

impl FromRef<AuthContext> for Arc<UserKeys> {
    fn from_ref(c: &AuthContext) -> Self {
        c.user_keys.clone()
    }
}
impl FromRef<AuthContext> for Arc<ServiceKeys> {
    fn from_ref(c: &AuthContext) -> Self {
        c.service_keys.clone()
    }
}
impl FromRef<AuthContext> for Arc<MongoVersions> {
    fn from_ref(c: &AuthContext) -> Self {
        c.versions.clone()
    }
}

/// Parameters for [`AuthContext::issue_user_token`].
pub struct UserTokenParams<'a> {
    pub sub: &'a str,
    pub nickname: &'a str,
    pub sex: &'a str,
    pub age: Option<u32>,
    pub role: &'a str,
    pub tier: &'a str,
    pub tv: u32,
    pub account_type: &'a str,
    pub ttl_secs: u64,
}

/// Verify signature and expiry only, from a bare secret (for services that hold no [`AuthContext`]).
pub fn decode_user_token(token: &str, jwt_secret: &str) -> Result<UserClaims, AuthError> {
    UserKeys::hs256(jwt_secret.as_bytes()).verify_user::<BbnExt>(token).map(UserClaims::from)
}

// ── Error bodies (unchanged shape: { error, code }) ───────────────────────────

/// An authentication failure answered the way bbn's API has always answered it.
pub struct ApiRejection(pub AuthError);

fn message(e: &AuthError) -> std::borrow::Cow<'static, str> {
    use std::borrow::Cow::{Borrowed, Owned};
    match e {
        AuthError::Malformed(field) => Owned(format!("Malformed {field}.")),
        other => Borrowed(static_message(other)),
    }
}

fn static_message(e: &AuthError) -> &'static str {
    match e {
        AuthError::NoToken => "No token provided.",
        AuthError::TokenInvalid => "Token invalid or expired.",
        AuthError::TokenRevoked => "Token revoked.",
        AuthError::NoServiceToken => "No service token.",
        AuthError::ServiceTokenInvalid => "Service token invalid or expired.",
        AuthError::NotServiceToken => "Not a service token.",
        AuthError::Denied("ADMIN_REQUIRED") => "Admin access required.",
        AuthError::Denied("REGISTERED_REQUIRED") => "Registered account required.",
        AuthError::Denied(_) => "Forbidden.",
        AuthError::Malformed(_) => "Malformed request.",
        AuthError::LoginSessionExpired => "Login session expired or not found.",
        AuthError::InvalidCredentials => "Invalid credentials.",
        AuthError::InvalidCurrentPassword => "Current password is incorrect.",
        AuthError::NoCredential => "Not found.",
        AuthError::LockedOut => "Too many attempts. Try again later.",
        AuthError::Internal(_) => "Internal error.",
    }
}

impl IntoResponse for ApiRejection {
    fn into_response(self) -> Response {
        if let AuthError::Internal(cause) = &self.0 {
            eprintln!("[auth] internal error: {cause}");
        }
        let status = StatusCode::from_u16(self.0.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        (status, Json(serde_json::json!({ "error": message(&self.0).as_ref(), "code": self.0.code() }))).into_response()
    }
}

impl From<Rejection> for ApiRejection {
    fn from(r: Rejection) -> Self {
        Self(r.0)
    }
}

// ── Extractors (same names as before) ─────────────────────────────────────────

async fn authenticate<P: Policy<Bbn>, S>(parts: &mut Parts, state: &S) -> Result<UserClaims, ApiRejection>
where
    AuthContext: FromRef<S>,
    S: Send + Sync,
{
    let ctx = AuthContext::from_ref(state);
    let Auth { claims, .. } = Auth::<Bbn, P>::from_request_parts(parts, &ctx).await?;
    Ok(claims.into())
}

/// Any valid user or guest token; registered roles are also checked against the token version.
pub struct AuthToken(pub UserClaims);

impl<S> FromRequestParts<S> for AuthToken
where
    AuthContext: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = ApiRejection;
    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiRejection> {
        authenticate::<AnyUser, S>(parts, state).await.map(Self)
    }
}

/// A registered account (rejects guests).
pub struct RequireRegistered(pub UserClaims);

impl<S> FromRequestParts<S> for RequireRegistered
where
    AuthContext: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = ApiRejection;
    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiRejection> {
        authenticate::<Registered, S>(parts, state).await.map(Self)
    }
}

/// An administrator.
pub struct AdminUser(pub UserClaims);

impl<S> FromRequestParts<S> for AdminUser
where
    AuthContext: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = ApiRejection;
    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiRejection> {
        authenticate::<Admin, S>(parts, state).await.map(Self)
    }
}

/// A valid `X-Service-Token` (service-to-service calls).
pub struct ServiceToken(pub ServiceClaims);

impl<S> FromRequestParts<S> for ServiceToken
where
    AuthContext: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = ApiRejection;
    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiRejection> {
        let ctx = AuthContext::from_ref(state);
        let ServiceAuth(claims) = ServiceAuth::from_request_parts(parts, &ctx).await?;
        Ok(Self(claims))
    }
}

// ── Gateway identity (X-Auth-* headers) ───────────────────────────────────────
//
// The gateway verifies the token (via the authority) and injects the identity as headers.
// Behaviour is unchanged by the migration; replacing the headers with a signed, short-lived
// assertion is the first planned hardening step.

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GatewayRadii {
    pub nearby_m: u32,
    pub message_m: Option<u32>,
}

/// Pre-verified identity injected by the gateway via X-Auth-* headers.
#[derive(Debug, Clone)]
pub struct GatewayIdentity {
    pub sub: String,
    pub role: String,
    pub account_type: String,
    pub tier: String,
    pub tv: u32,
    pub features: Vec<String>,
    pub radii: GatewayRadii,
}

impl GatewayIdentity {
    pub fn is_guest(&self) -> bool {
        self.role == "guest"
    }
    pub fn is_registered(&self) -> bool {
        is_registered_role(&self.role)
    }
    pub fn has_feature(&self, f: &str) -> bool {
        self.features.iter().any(|x| x == f)
    }
}

fn header<'a>(parts: &'a Parts, name: &str) -> Option<&'a str> {
    parts.headers.get(name).and_then(|v| v.to_str().ok())
}

/// Reads the X-Auth-* headers when `X-Auth-Sub` is present; otherwise falls back to [`AuthToken`].
pub struct AuthedByGateway(pub GatewayIdentity);

impl<S> FromRequestParts<S> for AuthedByGateway
where
    AuthContext: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = ApiRejection;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiRejection> {
        if let Some(sub) = header(parts, "x-auth-sub").map(String::from) {
            // Gateway has already verified this identity — trust the headers.
            let identity = GatewayIdentity {
                sub,
                role: header(parts, "x-auth-role").unwrap_or("user").to_string(),
                account_type: header(parts, "x-auth-account-type").unwrap_or("user").to_string(),
                tier: header(parts, "x-auth-tier").unwrap_or("regular").to_string(),
                tv: header(parts, "x-auth-tv").and_then(|s| s.parse().ok()).unwrap_or(0),
                features: header(parts, "x-auth-features")
                    .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
                    .unwrap_or_default(),
                // 0 signals "not resolved yet" — location-service falls back to tier lookup.
                radii: header(parts, "x-auth-radii")
                    .and_then(|s| serde_json::from_str::<GatewayRadii>(s).ok())
                    .unwrap_or(GatewayRadii { nearby_m: 0, message_m: None }),
            };
            return Ok(Self(identity));
        }
        // Fallback: gateway did not inject headers — verify the token and the token version.
        let AuthToken(claims) = AuthToken::from_request_parts(parts, state).await?;
        Ok(Self(GatewayIdentity {
            sub: claims.sub,
            role: claims.role,
            account_type: claims.account_type,
            tier: claims.tier.unwrap_or_else(|| "regular".to_string()),
            tv: claims.tv.unwrap_or(0),
            features: vec![],
            radii: GatewayRadii { nearby_m: 0, message_m: None },
        }))
    }
}

/// Like [`AuthedByGateway`] but additionally rejects guests.
pub struct RegisteredByGateway(pub GatewayIdentity);

impl<S> FromRequestParts<S> for RegisteredByGateway
where
    AuthContext: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = ApiRejection;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiRejection> {
        let AuthedByGateway(identity) = AuthedByGateway::from_request_parts(parts, state).await?;
        if !identity.is_registered() {
            return Err(ApiRejection(AuthError::Denied("REGISTERED_REQUIRED")));
        }
        Ok(Self(identity))
    }
}

/// Display profile decoded from the user token. Display-only: no token-version check, and it
/// never fails (fields are `None` on any error).
#[derive(Debug, Clone, Default)]
pub struct TokenProfile {
    pub sex: Option<String>,
    pub nickname: Option<String>,
    pub age: Option<u32>,
}

pub struct ProfileFromToken(pub TokenProfile);

impl<S> FromRequestParts<S> for ProfileFromToken
where
    AuthContext: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let ctx = AuthContext::from_ref(state);
        let raw = header(parts, AUTHORIZATION.as_str()).unwrap_or("");
        let profile = ctx
            .decode_user_token(bearer(raw))
            .map(|c| TokenProfile { sex: c.sex, nickname: c.nickname, age: c.age })
            .unwrap_or_default();
        Ok(Self(profile))
    }
}

// ── Cached service-to-service token ───────────────────────────────────────────

/// Thread-safe cached service JWT. Reuses the token until 5 seconds before expiry.
pub struct ServiceTokenCache {
    inner: Mutex<Option<(String, u64)>>, // (token, expiry_unix_secs)
}

impl ServiceTokenCache {
    pub fn new() -> Self {
        Self { inner: Mutex::new(None) }
    }

    /// A valid service token for `service_name`, signed with `secret`; a new 60-second token is
    /// made only when the cached one is nearly stale.
    pub async fn get(&self, service_name: &str, secret: &str) -> Result<String, AuthError> {
        let mut guard = self.inner.lock().await;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        if let Some((token, expiry)) = guard.as_ref() {
            if *expiry > now + 5 {
                return Ok(token.clone());
            }
        }
        let claims = ServiceClaims::new(service_name, Duration::from_secs(60));
        let token = ServiceKeys::hs256(secret.as_bytes()).issue(&claims)?;
        *guard = Some((token.clone(), claims.exp));
        Ok(token)
    }
}

impl Default for ServiceTokenCache {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_opaque;
