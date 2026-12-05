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
    Json,
    extract::{FromRef, FromRequestParts},
    http::{StatusCode, request::Parts},
    response::{IntoResponse, Response},
};
use hmmly_auth_axum::{Auth, Rejection, ServiceAuth};
use hmmly_auth_core::{
    App, Assertion, Claims, Denied, Forwarded, Policy, Service, Signer, TokenStatus, TokenVersionStore, User, Verifier,
};
use mongodb::{Database, bson::doc};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

pub use hmmly_auth_core::TokenStatus as SessionStatus;
pub use hmmly_auth_core::{Error as AuthError, ServiceClaims};

pub mod api_access;
mod attest;
mod callee;
mod config;
mod limiter;
pub mod roles;
pub mod session_slots;
pub mod slots_open;
pub mod slots_plan;
mod verification_mode;
pub mod verified;
pub mod ws_ticket;
pub use verification_mode::VerificationMode;
mod opaque;
pub use config::{AuthConfig, KeyVars, Role, TokenDecoder};
pub use limiter::{IpLimiter, STORE_FAILURE_WAIT_SECS};
pub use opaque::{BbnOpaque, LoginChallenge, PasswordChallenge, new_opaque_setup_b64};

// ── Claims ────────────────────────────────────────────────────────────────────

// The roles and what each may do: roles.rs (the only place that spells role names).

/// bbn's claims next to the library's registered ones (`sub`, `role`, `tv`, `iat`, `exp`).
/// The JSON names are the ones bbn has always used, so tokens issued before the migration verify.
/// No personal data (nickname, age, sex) is put in tokens: tokens travel in every request and in a
/// cookie. Tokens issued before that change still carry those fields; they are ignored.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BbnExt {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    pub account_type: String,
    /// Where the session lives (website cookie or script bearer): REQUIRED. A token without it, or with any other
    /// word, does not decode (see [`roles::Channel`]).
    #[serde(rename = "ch")]
    pub channel: roles::Channel,
    // The token id (`jti`, for revoking one token at logout) is a REGISTERED claim of the library now (`Claims::jti`,
    // same JSON name as before): a field called `jti` here would be refused when issuing.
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
    /// Where this session lives (cookie or bearer).
    pub channel: roles::Channel,
    /// Id of this token (`None` for tokens made before ids existed).
    pub jti: Option<String>,
    /// Expiry, seconds since the epoch.
    pub exp: u64,
    /// Issued at, seconds since the epoch.
    pub iat: u64,
}

impl From<Claims<BbnExt>> for UserClaims {
    fn from(c: Claims<BbnExt>) -> Self {
        Self {
            sub: c.sub,
            role: c.role,
            tier: c.ext.tier,
            tv: c.tv,
            account_type: c.ext.account_type,
            channel: c.ext.channel,
            jti: c.jti,
            exp: c.exp,
            iat: c.iat,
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

/// The state of one session (token id): ONE lookup in `session_states` answers "revoked?" and "locked?". No document
/// means active. A database error is an error, never "active": the check fails closed. A document with any other
/// state word counts as revoked (fail closed).
async fn jti_status(db: &Database, jti: &str) -> Result<TokenStatus, AuthError> {
    let found = db
        .collection::<mongodb::bson::Document>(SessionStates::COLLECTION)
        .find_one(doc! { "_id": jti })
        .projection(doc! { "state": 1 })
        .await
        .map_err(AuthError::internal)?;
    Ok(match found {
        None => TokenStatus::Active,
        Some(d) => match d.get_str("state") {
            Ok("locked") => TokenStatus::Locked,
            _ => TokenStatus::Revoked,
        },
    })
}

impl TokenVersionStore for MongoVersions {
    /// The library calls this for every token that carries an id (registered accounts' tokens; guests have none).
    /// Without this method the library refuses such tokens (fail closed), so it must exist.
    async fn token_status(&self, jti: &str) -> Result<TokenStatus, AuthError> {
        jti_status(&self.db, jti).await
    }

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

/// The state of sessions that are not simply active (`session_states`, one document per token id, removed by a TTL index
/// when the token would have expired anyway): `revoked` (logout) or `locked` (the password must be proven again). Only
/// registered accounts are checked, like the token version. A database error is an error, never "active": the check
/// fails closed. This is the only place that writes session states.
pub struct SessionStates {
    db: Database,
}

/// The longest a user token may live, whatever the admin setting says (the lifetime is clamped to it when a token is
/// issued). It bounds how long a session's state must be remembered.
pub const MAX_USER_TOKEN_TTL_SECS: u64 = 30 * 24 * 3600;

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// When a state written at `now` may be forgotten: after the LONGEST token that can exist for that session id has
/// expired. A re-authentication keeps the id but gives a fresh lifetime, so the presenting token's own expiry is NOT
/// a bound: tokens of one session issued before `now` all expire by `now + MAX_USER_TOKEN_TTL_SECS`, and none can be
/// issued after (a revoked or locked session cannot re-authenticate into a longer life; unlocking deletes the state).
pub(crate) fn state_expiry(now: u64) -> u64 {
    now.saturating_add(MAX_USER_TOKEN_TTL_SECS)
}

/// The document stored for a session: `_id` = token id, `state` = `revoked` | `locked`, `expiresAt` = when the state
/// may be forgotten (see [`state_expiry`]).
pub(crate) fn state_doc(jti: &str, state: &str, expires_at: u64) -> mongodb::bson::Document {
    let at =
        mongodb::bson::DateTime::from_millis(i64::try_from(expires_at).unwrap_or(i64::MAX / 1000).saturating_mul(1000));
    doc! { "_id": jti, "state": state, "expiresAt": at }
}

impl SessionStates {
    const COLLECTION: &'static str = "session_states";

    /// Creates the TTL index (call once at start of the authority).
    pub async fn ensure_index(&self) -> Result<(), String> {
        use mongodb::{IndexModel, options::IndexOptions};
        let opts = IndexOptions::builder().expire_after(Duration::from_secs(0)).build();
        self.db
            .collection::<mongodb::bson::Document>(Self::COLLECTION)
            .create_index(IndexModel::builder().keys(doc! { "expiresAt": 1 }).options(opts).build())
            .await
            .map(|_| ())
            .map_err(|e| format!("session_states index: {e}"))
    }

    /// Revoke one session for good (logout). Wins over a lock.
    pub async fn revoke(&self, jti: &str) -> Result<(), AuthError> {
        use mongodb::options::ReplaceOptions;
        self.db
            .collection::<mongodb::bson::Document>(Self::COLLECTION)
            .replace_one(doc! { "_id": jti }, state_doc(jti, "revoked", state_expiry(now_secs())))
            .with_options(ReplaceOptions::builder().upsert(true).build())
            .await
            .map(|_| ())
            .map_err(AuthError::internal)
    }

    /// Lock one session: from now on it is refused until the password is proven again. A revoked session stays revoked
    /// (the duplicate-key answer of the upsert means exactly that, and is not an error).
    pub async fn lock(&self, jti: &str) -> Result<(), AuthError> {
        use mongodb::options::UpdateOptions;
        let mut set = state_doc(jti, "locked", state_expiry(now_secs()));
        set.remove("_id");
        let result = self
            .db
            .collection::<mongodb::bson::Document>(Self::COLLECTION)
            .update_one(doc! { "_id": jti, "state": { "$ne": "revoked" } }, doc! { "$set": set })
            .with_options(UpdateOptions::builder().upsert(true).build())
            .await;
        match result {
            Ok(_) => Ok(()),
            Err(e) if e.to_string().contains("11000") => Ok(()),
            Err(e) => Err(AuthError::internal(e)),
        }
    }

    /// Unlock one session (only after a successful re-authentication). Never touches a revoked session.
    pub async fn unlock(&self, jti: &str) -> Result<(), AuthError> {
        self.db
            .collection::<mongodb::bson::Document>(Self::COLLECTION)
            .delete_one(doc! { "_id": jti, "state": "locked" })
            .await
            .map(|_| ())
            .map_err(AuthError::internal)
    }

    pub async fn status(&self, jti: &str) -> Result<TokenStatus, AuthError> {
        jti_status(&self.db, jti).await
    }

    pub async fn is_revoked(&self, jti: &str) -> Result<bool, AuthError> {
        Ok(self.status(jti).await? == TokenStatus::Revoked)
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
        roles::is_registered(&claims.role)
    }
}

/// Any valid token, locked or not: ONLY for logout (a locked session must always be able to end itself).
pub struct AnyUserAllowLocked;

impl Policy<Bbn> for AnyUserAllowLocked {
    fn check(_: &Claims<BbnExt>) -> Result<(), Denied> {
        Ok(())
    }
    fn revocable(claims: &Claims<BbnExt>) -> bool {
        roles::is_registered(&claims.role)
    }
    fn allow_locked(_: &Claims<BbnExt>) -> bool {
        true
    }
}

/// A registered account (not a guest).
pub struct Registered;

impl Policy<Bbn> for Registered {
    fn check(claims: &Claims<BbnExt>) -> Result<(), Denied> {
        if roles::is_registered(&claims.role) { Ok(()) } else { Err(Denied("REGISTERED_REQUIRED")) }
    }
}

/// A registered account, locked or not: ONLY for what a locked session needs (re-authenticate, lock, log out, status).
/// Every other route uses [`Registered`], which refuses a locked session with `SESSION_LOCKED`.
pub struct RegisteredAllowLocked;

impl Policy<Bbn> for RegisteredAllowLocked {
    fn check(claims: &Claims<BbnExt>) -> Result<(), Denied> {
        if roles::is_registered(&claims.role) { Ok(()) } else { Err(Denied("REGISTERED_REQUIRED")) }
    }
    fn allow_locked(_: &Claims<BbnExt>) -> bool {
        true
    }
}

/// An administrator. (Unlike before, the token version is checked too.)
pub struct Admin;

impl Policy<Bbn> for Admin {
    fn check(claims: &Claims<BbnExt>) -> Result<(), Denied> {
        if roles::admin_may_act(&claims.role, claims.ext.channel) { Ok(()) } else { Err(Denied("ADMIN_REQUIRED")) }
    }
}

// ── Context every service keeps in its state ──────────────────────────────────

/// Keys and stores for authentication. Each service holds one in its `AppState` and implements
/// `FromRef<AppState> for AuthContext`; the extractors below read it from there.
#[derive(Clone)]
pub struct AuthContext {
    /// Ed25519 signer: present only on the service that issues tokens (the authority).
    user_signer: Option<Arc<Signer<User>>>,
    /// Verify-only views: the extractors never see a key that can sign.
    user_verifier: Arc<Verifier<User>>,
    service_verifier: Arc<Verifier<Service>>,
    /// The gateway's public keys; this service's own name is the only accepted audience.
    assertion_verifier: Arc<Verifier<Forwarded>>,
    versions: Arc<MongoVersions>,
    sessions: Arc<SessionStates>,
}

impl AuthContext {
    /// What a backend service calls at start: the key variables (see `config.rs`) checked against its [`Role`].
    /// A missing or bad key stops the service with a clear message.
    pub fn configure(role: Role, db: Database) -> Result<Self, String> {
        let cfg = AuthConfig::from_env(role)?;
        Self::with_config(&cfg, db)
    }

    pub fn with_config(cfg: &AuthConfig, db: Database) -> Result<Self, String> {
        if !(cfg.role.verifies_service_tokens && cfg.role.verifies_assertions) {
            return Err(format!("the {} service does not use an AuthContext", cfg.role.audience));
        }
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
            assertion_verifier: Arc::new(cfg.assertion_verifier(cfg.role.audience)?),
            user_signer: signer.map(Arc::new),
            versions: Arc::new(MongoVersions { db: db.clone() }),
            sessions: Arc::new(SessionStates { db }),
        })
    }

    /// The stored token version of an account (`None` = no such account): the one implementation every check uses.
    pub async fn stored_token_version(&self, account: &str) -> Result<Option<u32>, AuthError> {
        self.versions.token_version(account).await
    }

    /// Is a registered account's token still current: its account exists and its version equals the stored one?
    pub async fn check_token_version(&self, claims: &UserClaims) -> Result<(), AuthError> {
        if !roles::is_registered(&claims.role) {
            return Ok(());
        }
        match self.stored_token_version(&claims.sub).await? {
            Some(stored) if stored == claims.tv.unwrap_or(0) => Ok(()),
            _ => Err(AuthError::TokenRevoked),
        }
    }

    /// The state of sessions (revoked, locked): the authority creates its index and is the only one that writes to it.
    pub fn sessions(&self) -> &SessionStates {
        &self.sessions
    }

    /// Has this registered account's token been revoked (logout)? Guests and tokens without an id are not revocable
    /// this way; a database error is an error.
    pub async fn check_not_revoked(&self, claims: &UserClaims) -> Result<(), AuthError> {
        match &claims.jti {
            Some(jti) if roles::is_registered(&claims.role) => {
                if self.sessions.is_revoked(jti).await? {
                    return Err(AuthError::TokenRevoked);
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// The state of this token's session (`Active` for guests and tokens without an id). One lookup; a database error
    /// is an error, never `Active`. The gateway's verification goes through this, so a locked session stops there.
    pub async fn session_status(&self, claims: &UserClaims) -> Result<TokenStatus, AuthError> {
        match &claims.jti {
            Some(jti) if roles::is_registered(&claims.role) => self.sessions.status(jti).await,
            _ => Ok(TokenStatus::Active),
        }
    }

    /// Verify signature and expiry only (no token-version check): for callers that check it themselves.
    pub fn decode_user_token(&self, token: &str) -> Result<UserClaims, AuthError> {
        self.user_verifier.verify_user::<BbnExt>(token).map(UserClaims::from)
    }

    fn sign(&self, claims: &Claims<BbnExt>) -> Result<String, AuthError> {
        // A verify-only service must never be able to mint a token.
        match &self.user_signer {
            Some(signer) => signer.issue(claims),
            None => Err(AuthError::internal("this service has no token signing key")),
        }
    }

    /// Sign a user token. The lifetime is the admin-configured one.
    pub fn issue_user_token(&self, p: UserTokenParams<'_>) -> Result<String, AuthError> {
        let ext =
            BbnExt { tier: Some(p.tier.to_string()), account_type: p.account_type.to_string(), channel: p.channel };
        let mut claims =
            Claims::new(p.sub, p.role, Some(p.tv), Duration::from_secs(p.ttl_secs.min(MAX_USER_TOKEN_TTL_SECS)), ext);
        // A registered account's token has an id, so one token can be revoked (logout) without signing out everywhere.
        claims.jti = Some(p.jti.to_string());
        // Issued right after a password proof (login or registration): record when.
        self.sign(&claims.authenticated())
    }

    /// The same session (same token id) with a fresh lifetime and `auth_time` set to now. Call it ONLY after a
    /// successful re-authentication (`OpaqueServer::reauth_finish` returned `Ok`).
    pub fn issue_reauthenticated_token(&self, session: &UserClaims, ttl_secs: u64) -> Result<String, AuthError> {
        let ext =
            BbnExt { tier: session.tier.clone(), account_type: session.account_type.clone(), channel: session.channel };
        let claims = Claims {
            sub: session.sub.clone(),
            role: session.role.clone(),
            tv: session.tv,
            iat: session.iat,
            exp: session.exp,
            jti: session.jti.clone(),
            auth_time: None,
            ext,
        };
        self.sign(&claims.reauthenticated(Duration::from_secs(ttl_secs.min(MAX_USER_TOKEN_TTL_SECS))))
    }

    /// The ONE place that signs a token without a login: the token the gateway holds for a script's WebSocket after
    /// its one-time ticket was redeemed (`ws_ticket`). It is the session's own claims (same token id, subject, role,
    /// tier, version, channel, issue time), so it can reach nothing the session's bearer could not, and it is revoked
    /// with the session. `exp` is the one the caller computed (never longer than the session). It is returned as a
    /// [`SecretToken`] that cannot be printed, and only the authority's redeem route may call this (tripwire).
    pub fn issue_ws_session_token(&self, session: &UserClaims, exp: u64) -> Result<SecretToken, AuthError> {
        let ext =
            BbnExt { tier: session.tier.clone(), account_type: session.account_type.clone(), channel: session.channel };
        let claims = Claims {
            sub: session.sub.clone(),
            role: session.role.clone(),
            tv: session.tv,
            iat: session.iat,
            exp,
            jti: session.jti.clone(),
            auth_time: None,
            ext,
        };
        self.sign(&claims).map(SecretToken)
    }

    /// Sign a guest token (15 minutes, no token version, NO token id: a guest has nothing to revoke, and a token with
    /// an id costs a revocation lookup on every request that verifies it).
    pub fn issue_guest_token(&self, guest_id: &str) -> Result<String, AuthError> {
        let ext = BbnExt { tier: Some("guest".into()), account_type: "guest".into(), channel: roles::Channel::Web };
        let claims = Claims::new(guest_id, "guest", None, GUEST_TOKEN_TTL, ext);
        self.sign(&claims)
    }
}

/// A bearer token that cannot be printed: `Debug` and `Display` show a placeholder, so it can never end up in a log by
/// accident. The text is reached only through [`SecretToken::expose`].
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct SecretToken(String);

impl SecretToken {
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for SecretToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretToken(<redacted>)")
    }
}

impl std::fmt::Display for SecretToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

/// A fresh random token id.
pub fn new_jti() -> Result<String, AuthError> {
    hmmly_auth_core::new_jti()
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
    pub channel: roles::Channel,
    /// The token id, made BEFORE the session slot is claimed (see [`new_jti`]) so the slot names the token it holds.
    pub jti: &'a str,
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
        AuthError::SessionLocked => "Session locked. Enter your password to continue.",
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
    let claims: UserClaims = claims.into();
    ctx.check_not_revoked(&claims).await.map_err(ApiRejection)?;
    Ok(claims)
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

/// Any valid user or guest token, also of a locked session (see [`AnyUserAllowLocked`]).
pub struct AuthTokenAllowLocked(pub UserClaims);

impl<S> FromRequestParts<S> for AuthTokenAllowLocked
where
    AuthContext: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = ApiRejection;
    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiRejection> {
        authenticate::<AnyUserAllowLocked, S>(parts, state).await.map(Self)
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

/// A registered account whose session may be locked (see [`RegisteredAllowLocked`]); `.1` tells whether it is.
pub struct RequireRegisteredAllowLocked(pub UserClaims, pub bool);

impl<S> FromRequestParts<S> for RequireRegisteredAllowLocked
where
    AuthContext: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = ApiRejection;
    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiRejection> {
        let ctx = AuthContext::from_ref(state);
        let auth = Auth::<Bbn, RegisteredAllowLocked>::from_request_parts(parts, &ctx).await?;
        let locked = auth.is_locked();
        let claims: UserClaims = auth.claims.into();
        ctx.check_not_revoked(&claims).await.map_err(ApiRejection)?;
        Ok(Self(claims, locked))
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
    /// The identity a verified assertion names (one place, so the two extractors cannot drift apart).
    pub(crate) fn from_claims(claims: Assertion<AssertionExt>) -> Self {
        Self {
            tv: claims.tv.unwrap_or(0),
            sub: claims.sub,
            role: claims.role,
            account_type: claims.ext.account_type,
            tier: claims.ext.tier,
            features: claims.ext.features,
            radii: claims.ext.radii,
        }
    }

    pub fn is_guest(&self) -> bool {
        roles::is_guest(&self.role)
    }
    pub fn is_registered(&self) -> bool {
        roles::is_registered(&self.role)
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
    pub const VERIFICATION: &str = "verification";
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
        Self {
            account_type: "guest".into(),
            tier: "guest".into(),
            features: Vec::new(),
            radii: GatewayRadii { nearby_m: 0, message_m: None },
        }
    }
}

/// The gateway's way to vouch for a user towards ONE service: a signed assertion valid for 30 seconds.
#[derive(Clone)]
pub struct GatewayAssertions {
    signer: Arc<Signer<Forwarded>>,
}

impl GatewayAssertions {
    /// From the environment (`GATEWAY_ASSERTION_*`); the gateway cannot start without them.
    pub fn from_env() -> Result<Self, String> {
        Self::from_config(&AuthConfig::from_env(Role::GATEWAY)?)
    }

    pub fn from_config(cfg: &AuthConfig) -> Result<Self, String> {
        Ok(Self { signer: Arc::new(cfg.assertion_signer()?) })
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
/// 2. Without one, the user's own token is verified here (as WebSocket-originated calls always do). Plain `X-Auth-*`
///    headers are never believed: they name nobody.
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
            let ServiceAuth(caller) = ServiceAuth::from_request_parts(parts, &ctx).await?;
            if caller.sub != "gateway" {
                return Err(ApiRejection(AuthError::Denied("CALLER_NOT_ALLOWED")));
            }
            let claims = ctx.assertion_verifier.verify_assertion::<AssertionExt>(&token).map_err(ApiRejection)?;
            return Ok(Self(GatewayIdentity::from_claims(claims)));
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

/// Thread-safe cache of service-to-service tokens. `get(name)` must be called with THIS service's own name (the
/// token's `sub` has to equal the key id). Reuses a token until 5 seconds before expiry. Tokens are signed with this service's own Ed25519 key (`SERVICE_TOKEN_SIGNING_KEY`, key id = service name).
pub struct ServiceTokenCache {
    inner: Mutex<std::collections::HashMap<String, (String, u64)>>, // name -> (token, expiry_unix_secs)
    signing_key: Vec<u8>,
}

impl ServiceTokenCache {
    /// Reads `SERVICE_TOKEN_SIGNING_KEY`; the service stops here if it is missing or unusable.
    pub fn from_env(role: Role) -> Result<Self, String> {
        let cfg = AuthConfig::from_env(role)?;
        cfg.check_service_signing_key()?;
        let key = cfg.service_signing_key.ok_or("this service has no service token signing key")?;
        Ok(Self::with_signing_key(key))
    }

    pub fn with_signing_key(signing_key: Vec<u8>) -> Self {
        Self { inner: Mutex::new(std::collections::HashMap::new()), signing_key }
    }

    /// A valid service token for `service_name`; a new 60-second token is made only when the cached one is
    /// nearly stale.
    pub async fn get(&self, service_name: &str) -> Result<String, AuthError> {
        let mut guard = self.inner.lock().await;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
        if let Some((token, expiry)) = guard.get(service_name) {
            if *expiry > now + 5 {
                return Ok(token.clone());
            }
        }
        let claims = ServiceClaims::new(service_name, Duration::from_secs(60));
        let token = Signer::<Service>::ed25519(&self.signing_key, service_name)?.issue(&claims)?;
        guard.insert(service_name.to_string(), (token.clone(), claims.exp));
        Ok(token)
    }
}

pub use attest::{
    AUDIENCE_AUTHORITY, AttestationConsumer, AttestationKeys, ISSUER as ATTESTATION_ISSUER, PassClaims, PassExt,
    page_keys_from_env,
};
pub use callee::{CalleeContext, FromGateway, GatewayService};

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_attest;
#[cfg(test)]
mod tests_callee;
#[cfg(test)]
mod tests_gateway;
#[cfg(test)]
mod tests_issuers;
#[cfg(test)]
mod tests_keys;
#[cfg(test)]
mod tests_limiter;
#[cfg(test)]
mod tests_opaque;
#[cfg(test)]
mod tests_service;
#[cfg(test)]
mod tests_support;
