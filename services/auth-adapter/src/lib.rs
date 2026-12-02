//! bbn-auth — bbn's adapter around the `hmmly-auth` library.
//!
//! This is the ONLY crate in the workspace that depends on `hmmly-auth-*`. Every service uses the
//! names exported here (`AuthToken`, `AdminUser`, `ServiceToken`, ...), so a library upgrade or a
//! change request to the library touches this crate and nothing else.
//!
//! What lives here (bbn-specific, deliberately not in the library):
//! * [`BbnExt`]: the bbn claims next to the registered ones (tier, accountType),
//! * the MongoDB token-version store ([`MongoVersions`]) used for revocation,
//! * the policies (any user, registered user, admin) and their old JSON error bodies,
//! * the gateway-injected identity (`X-Auth-*` headers, radii, features), unchanged in behaviour,
//! * `email_db_hash` (the peppered credential identifier) and the cached service token.

use std::{sync::Arc, time::Duration};

use axum::{
    extract::{FromRef, FromRequestParts},
    http::{StatusCode, request::Parts},
    response::{IntoResponse, Response},
    Json,
};
use hmmly_auth_axum::{Auth, Rejection, ServiceAuth};
use hmmly_auth_core::{
    App, Assertion, Claims, Denied, Forwarded, Policy, ServiceKeys, Signer, TokenVersionStore, User, UserKeys, Verifier, Service,
};
use mongodb::{Database, bson::doc};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

pub use hmmly_auth_core::{Error as AuthError, ServiceClaims};

mod config;
mod limiter;
mod opaque;
pub use config::{AuthConfig, TokenDecoder};
pub use limiter::{IpLimiter, STORE_FAILURE_WAIT_SECS};
pub use opaque::{BbnOpaque, LoginChallenge, PasswordChallenge, new_opaque_setup_b64};

// ── Claims ────────────────────────────────────────────────────────────────────

/// Roles that belong to a registered account (and are therefore revocable via `tokenVersion`).
pub const REGISTERED_ROLES: [&str; 3] = ["user", "admin", "venue_manager"];

fn is_registered_role(role: &str) -> bool {
    REGISTERED_ROLES.contains(&role)
}

/// bbn's claims next to the library's registered ones (`sub`, `role`, `tv`, `iat`, `exp`).
/// The JSON names are the ones bbn has always used, so tokens issued before the migration verify.
/// No personal data (nickname, age, sex) is put in tokens: tokens travel in every request and in a
/// cookie. Tokens issued before that change still carry those fields; they are ignored.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BbnExt {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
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
    pub account_type: String,
}

impl From<Claims<BbnExt>> for UserClaims {
    fn from(c: Claims<BbnExt>) -> Self {
        Self {
            sub: c.sub,
            role: c.role,
            tier: c.ext.tier,
            tv: c.tv,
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
    /// Legacy HS256 keys: used to sign only while no Ed25519 signing key is configured.
    user_keys: Arc<UserKeys>,
    /// Ed25519 signer: present only on the service that issues tokens.
    user_signer: Option<Arc<Signer<User>>>,
    /// May this service still sign with the legacy HS256 secret (only while that secret is accepted)?
    legacy_signing: bool,
    /// Verify-only views: the extractors never see a key that can sign.
    user_verifier: Arc<Verifier<User>>,
    service_verifier: Arc<Verifier<Service>>,
    /// The gateway's public keys; `None` until `GATEWAY_ASSERTION_PUBLIC_KEYS` is set.
    assertion_verifier: Option<Arc<Verifier<Forwarded>>>,
    /// Believe the plain `X-Auth-*` headers (GATEWAY_IDENTITY_HEADERS, default on).
    identity_headers: bool,
    versions: Arc<MongoVersions>,
}

impl AuthContext {
    /// HS256 only (what every service did before the Ed25519 variables existed).
    pub fn new(jwt_secret: &str, service_secret: &str, db: Database) -> Self {
        let cfg = AuthConfig::from_values(jwt_secret, service_secret, None, None, None, None).expect("defaults are valid");
        Self::with_config(&cfg, db).expect("HS256 defaults are valid")
    }

    /// What a service calls at start: the two secrets from its own config plus the optional
    /// `USER_TOKEN_*` variables (see `config.rs`). A bad value stops the service with a clear message.
    /// `audience` is the service's own name (see [`audience`]): gateway assertions are only accepted for it.
    pub fn configure(audience: &str, jwt_secret: &str, service_secret: &str, db: Database) -> Result<Self, String> {
        let cfg = AuthConfig::from_env(jwt_secret, service_secret)?;
        Self::with_config_for(&cfg, audience, db)
    }

    pub fn with_config(cfg: &AuthConfig, db: Database) -> Result<Self, String> {
        Self::with_config_for(cfg, "", db)
    }

    pub fn with_config_for(cfg: &AuthConfig, audience: &str, db: Database) -> Result<Self, String> {
        let user_keys = UserKeys::hs256(cfg.jwt_secret.as_bytes());
        let service_verifier = cfg.service_verifier()?;
        cfg.check_service_signing_key()?;
        let verifier = cfg.user_verifier().map_err(|e| format!("user token keys: {e}"))?;
        let signer = cfg.user_signer().map_err(|e| format!("USER_TOKEN_SIGNING_KEY: {e}"))?;
        if let Some(s) = &signer {
            cfg.self_check(s, &verifier)?;
        }
        Ok(Self {
            user_verifier: Arc::new(verifier),
            service_verifier: Arc::new(service_verifier),
            assertion_verifier: cfg.assertion_verifier(audience)?.map(Arc::new),
            identity_headers: cfg.identity_headers,
            user_signer: signer.map(Arc::new),
            legacy_signing: cfg.legacy_hs256,
            user_keys: Arc::new(user_keys),
            versions: Arc::new(MongoVersions { db }),
        })
    }

    /// Verify signature and expiry only (no token-version check): for callers that check it themselves.
    pub fn decode_user_token(&self, token: &str) -> Result<UserClaims, AuthError> {
        self.user_verifier.verify_user::<BbnExt>(token).map(UserClaims::from)
    }

    fn sign(&self, claims: &Claims<BbnExt>) -> Result<String, AuthError> {
        match (&self.user_signer, self.legacy_signing) {
            (Some(signer), _) => signer.issue(claims),
            (None, true) => self.user_keys.issue(claims),
            // A verify-only service must never be able to mint a token.
            (None, false) => Err(AuthError::internal("this service has no token signing key")),
        }
    }

    /// Sign a user token. The lifetime is the admin-configured one.
    pub fn issue_user_token(&self, p: UserTokenParams<'_>) -> Result<String, AuthError> {
        let ext = BbnExt { tier: Some(p.tier.to_string()), account_type: p.account_type.to_string() };
        let claims = Claims::new(p.sub, p.role, Some(p.tv), Duration::from_secs(p.ttl_secs), ext);
        self.sign(&claims)
    }

    /// Sign a guest token (15 minutes, no token version).
    pub fn issue_guest_token(&self, guest_id: &str) -> Result<String, AuthError> {
        let ext = BbnExt { tier: Some("guest".into()), account_type: "guest".into() };
        let claims = Claims::new(guest_id, "guest", None, GUEST_TOKEN_TTL, ext);
        self.sign(&claims)
    }
}

const GUEST_TOKEN_TTL: Duration = Duration::from_secs(15 * 60);

impl FromRef<AuthContext> for Arc<Verifier<User>> {
    fn from_ref(c: &AuthContext) -> Self {
        c.user_verifier.clone()
    }
}
impl FromRef<AuthContext> for Arc<Verifier<Service>> {
    fn from_ref(c: &AuthContext) -> Self {
        c.service_verifier.clone()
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
    pub role: &'a str,
    pub tier: &'a str,
    pub tv: u32,
    pub account_type: &'a str,
    pub ttl_secs: u64,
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
        AuthError::NoAssertion => "No identity assertion.",
        AuthError::AssertionInvalid => "Identity assertion invalid or expired.",
        // `Error` is non-exhaustive: anything new is reported as an internal error until mapped.
        _ => "Internal error.",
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

impl ServiceToken {
    /// Internal endpoints name the services that may call them (the token's `sub` is the issuing service:
    /// "gateway", "location", "messages", "favourites"). A valid token from any other service is refused, so the
    /// gateway cannot be made to call an endpoint that is meant for another service, the way an admin route
    /// refuses a caller whose verified role is not admin.
    pub fn require_caller(&self, allowed: &[&str]) -> Result<(), ApiRejection> {
        if allowed.iter().any(|a| *a == self.0.sub) {
            Ok(())
        } else {
            Err(ApiRejection(AuthError::Denied("CALLER_NOT_ALLOWED")))
        }
    }
}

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

/// The names under which services receive assertions (each service passes its own to `AuthContext::configure`).
pub mod audience {
    pub const AUTHORITY: &str = "authority";
    pub const USERS: &str = "users";
    pub const LOCATION: &str = "location";
    pub const MESSAGES: &str = "messages";
    pub const FAVOURITES: &str = "favourites";
    pub const BLOCKS: &str = "blocks";
}

const ASSERTION_HEADER: &str = "x-hmmly-assertion";

/// What the gateway adds to the registered claims (`sub`, `role`, `tv`, `aud`, `iat`, `exp`) of an assertion.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssertionExt {
    pub account_type: String,
    pub tier: String,
    pub features: Vec<String>,
    pub radii: GatewayRadii,
}

impl AssertionExt {
    pub(crate) fn probe() -> Self {
        Self { account_type: "guest".into(), tier: "guest".into(), features: Vec::new(), radii: GatewayRadii { nearby_m: 0, message_m: None } }
    }
}

/// The gateway's way to vouch for a user towards ONE service: a signed assertion valid for 30 seconds.
#[derive(Clone)]
pub struct GatewayAssertions {
    signer: Arc<Signer<Forwarded>>,
}

impl GatewayAssertions {
    /// From the environment (`GATEWAY_ASSERTION_*`); `None` while no signing key is set (plain headers only).
    pub fn from_env(jwt_secret: &str) -> Result<Option<Self>, String> {
        let cfg = AuthConfig::from_env(jwt_secret, "")?;
        Self::from_config(&cfg)
    }

    pub fn from_config(cfg: &AuthConfig) -> Result<Option<Self>, String> {
        Ok(cfg.assertion_signer()?.map(|s| Self { signer: Arc::new(s) }))
    }

    /// The assertion for `audience` (the service the request goes to) naming `identity`.
    pub fn issue(&self, identity: &GatewayIdentity, audience: &str) -> Result<String, AuthError> {
        let claims = Claims::new(
            identity.sub.clone(),
            identity.role.clone(),
            Some(identity.tv),
            Duration::from_secs(30),
            AssertionExt {
                account_type: identity.account_type.clone(),
                tier: identity.tier.clone(),
                features: identity.features.clone(),
                radii: identity.radii.clone(),
            },
        );
        self.signer.issue(&Assertion::from_claims(claims, audience, Duration::from_secs(30)))
    }
}

/// The identity of the request's user, as the gateway vouches for it.
///
/// 1. With an assertion header (`x-hmmly-assertion`): the signed assertion decides, for this service only, and
///    the plain headers are not even read. A bad, expired or misaddressed assertion is refused, never replaced by
///    the headers (no downgrade).
/// 2. Without one, `X-Auth-*` headers are believed from a caller with a valid service token, unless
///    `GATEWAY_IDENTITY_HEADERS=off`.
/// 3. With neither, the user's own token is verified here (as WebSocket-originated calls always do).
pub struct AuthedByGateway(pub GatewayIdentity);

impl<S> FromRequestParts<S> for AuthedByGateway
where
    AuthContext: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = ApiRejection;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiRejection> {
        let ctx = AuthContext::from_ref(state);
        if let Some(token) = header(parts, ASSERTION_HEADER).map(String::from) {
            // Only a bbn service may bring one; the assertion itself proves the gateway vouched for the user.
            let ServiceAuth(_) = ServiceAuth::from_request_parts(parts, &ctx).await?;
            let verifier = ctx.assertion_verifier.as_ref().ok_or(ApiRejection(AuthError::AssertionInvalid))?;
            let claims = verifier.verify_assertion::<AssertionExt>(&token).map_err(ApiRejection)?;
            return Ok(Self(GatewayIdentity {
                tv: claims.tv.unwrap_or(0),
                sub: claims.sub,
                role: claims.role,
                account_type: claims.ext.account_type,
                tier: claims.ext.tier,
                features: claims.ext.features,
                radii: claims.ext.radii,
            }));
        }
        if let Some(sub) = header(parts, "x-auth-sub").map(String::from) {
            // With the headers switched off a plain header names nobody.
            if !ctx.identity_headers {
                return Err(ApiRejection(AuthError::NoAssertion));
            }
            // The headers are only believed from a caller that proves it is a bbn service: without
            // this, anyone who can reach a service port could claim any identity (admin included).
            // Handlers also take `ServiceToken`, but the check lives here so a new handler cannot forget it.
            let ServiceAuth(_) = ServiceAuth::from_request_parts(parts, &ctx).await?;
            // The gateway has already verified this identity — trust the headers.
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
        // Fallback: gateway did not inject an identity — verify the token and the token version.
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

// ── Cached service-to-service token ───────────────────────────────────────────

/// Thread-safe cache of service-to-service tokens, one per service name. Reuses a token until 5 seconds before
/// expiry. With `SERVICE_TOKEN_SIGNING_KEY` set (this service's own Ed25519 key, key id = service name) tokens are
/// signed with it; otherwise with the shared secret passed to `get`, as before.
pub struct ServiceTokenCache {
    inner: Mutex<std::collections::HashMap<String, (String, u64)>>, // name -> (token, expiry_unix_secs)
    signing_key: Option<Vec<u8>>,
}

impl ServiceTokenCache {
    /// Reads `SERVICE_TOKEN_SIGNING_KEY` (validated at start by `AuthContext::configure`).
    pub fn new() -> Self {
        let key = std::env::var("SERVICE_TOKEN_SIGNING_KEY")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .and_then(|v| hmmly_auth_opaque::wire::decode(&v).ok());
        Self::with_signing_key(key)
    }

    pub fn with_signing_key(signing_key: Option<Vec<u8>>) -> Self {
        Self { inner: Mutex::new(std::collections::HashMap::new()), signing_key }
    }

    /// A valid service token for `service_name`; a new 60-second token is made only when the cached one is
    /// nearly stale. `secret` is the legacy shared secret, used only when no signing key is configured.
    pub async fn get(&self, service_name: &str, secret: &str) -> Result<String, AuthError> {
        let mut guard = self.inner.lock().await;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        if let Some((token, expiry)) = guard.get(service_name) {
            if *expiry > now + 5 {
                return Ok(token.clone());
            }
        }
        let claims = ServiceClaims::new(service_name, Duration::from_secs(60));
        let token = match &self.signing_key {
            Some(key) => Signer::<Service>::ed25519(key, service_name)?.issue(&claims)?,
            None => ServiceKeys::hs256(secret.as_bytes()).issue(&claims)?,
        };
        guard.insert(service_name.to_string(), (token.clone(), claims.exp));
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
mod tests_keys;
#[cfg(test)]
mod tests_opaque;
#[cfg(test)]
mod tests_service;
#[cfg(test)]
mod tests_gateway;
#[cfg(test)]
mod tests_issuers;
#[cfg(test)]
mod tests_limiter;
