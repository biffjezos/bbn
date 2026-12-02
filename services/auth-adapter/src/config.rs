//! Where the keys come from: environment variables, validated at start.
//!
//! USER TOKENS (the login token the browser holds)
//!   JWT_SECRET                 shared HS256 secret: the legacy entry. Tokens issued before the move to
//!                              Ed25519 verify with it until they expire.
//!   USER_TOKEN_PUBLIC_KEYS     `kid:base64,kid:base64`: Ed25519 public keys that are accepted (32 bytes each).
//!   USER_TOKEN_SIGNING_KEY     base64 PKCS#8 Ed25519 private key. Set ONLY on the service that issues tokens
//!                              (the authority). Without it, tokens are signed with JWT_SECRET (HS256) as before.
//!   USER_TOKEN_KEY_ID          key id of the signing key (default `k1`); its public key must be listed in
//!                              USER_TOKEN_PUBLIC_KEYS (checked at start with a probe token).
//!   USER_TOKEN_LEGACY_HS256    `off` stops accepting HS256 tokens (set it once every old token has expired).
//!
//! SERVICE TOKENS (service-to-service calls, header `X-Service-Token`)
//!   SERVICE_SECRET             shared HS256 secret: the legacy entry. While it is accepted, any service that
//!                              holds it can sign a token that names ANY service.
//!   SERVICE_PUBLIC_KEYS        `name:base64,name:base64`: the Ed25519 public key of each service that may call
//!                              this one (the key id IS the service name: `gateway`, `location`, `messages`,
//!                              `favourites`). A token signed with the key of `location` can only name `location`.
//!   SERVICE_TOKEN_SIGNING_KEY  base64 PKCS#8 Ed25519 private key of THIS service (each service its own). Without
//!                              it the service signs with SERVICE_SECRET (HS256) as before.
//!   SERVICE_TOKEN_LEGACY_HS256 `off` stops accepting SERVICE_SECRET tokens (once every service signs with its own key).
//!
//! GATEWAY IDENTITY (who the user is, as the gateway tells the services)
//!   GATEWAY_ASSERTION_SIGNING_KEY  base64 PKCS#8 Ed25519 private key. Set ONLY on the gateway. With it the gateway
//!                                  sends a short-lived signed assertion (header `x-hmmly-assertion`, valid for ONE
//!                                  service, 30 s) next to the old `X-Auth-*` headers.
//!   GATEWAY_ASSERTION_KEY_ID       key id of that key (default `gw1`).
//!   GATEWAY_ASSERTION_PUBLIC_KEYS  `kid:base64,...`: the gateway's public key(s), on every service that receives
//!                                  identities. A request WITH an assertion is judged by it alone.
//!   GATEWAY_IDENTITY_HEADERS       `off` stops believing the plain `X-Auth-*` headers (set it once every service
//!                                  verifies assertions); then only a signed assertion can name a user.
//!
//! Nothing set = exactly the behaviour from before these variables existed.

use std::sync::Arc;

use hmmly_auth_core::{Assertion, Claims, Forwarded, Service, ServiceClaims, Signer, User, Verifier};
use hmmly_auth_opaque::wire;

use crate::{AuthError, BbnExt, UserClaims};

const MAX_KEYS: usize = 8;

#[derive(Clone)]
pub struct AuthConfig {
    pub(crate) jwt_secret: String,
    pub(crate) service_secret: String,
    /// (PKCS#8 private key, key id)
    pub(crate) user_signing_key: Option<(Vec<u8>, String)>,
    pub(crate) user_public_keys: Vec<(String, Vec<u8>)>,
    pub(crate) legacy_hs256: bool,
    pub(crate) service_public_keys: Vec<(String, Vec<u8>)>,
    pub(crate) service_legacy_hs256: bool,
    /// PKCS#8 private key of this service for its service tokens.
    pub(crate) service_signing_key: Option<Vec<u8>>,
    /// (PKCS#8 private key, key id): only on the gateway.
    pub(crate) assertion_signing_key: Option<(Vec<u8>, String)>,
    pub(crate) assertion_public_keys: Vec<(String, Vec<u8>)>,
    pub(crate) identity_headers: bool,
}

impl std::fmt::Debug for AuthConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print secrets.
        f.debug_struct("AuthConfig")
            .field("signing", &self.user_signing_key.as_ref().map(|(_, kid)| kid))
            .field("public_keys", &self.user_public_keys.iter().map(|(k, _)| k).collect::<Vec<_>>())
            .field("legacy_hs256", &self.legacy_hs256)
            .field("service_public_keys", &self.service_public_keys.iter().map(|(k, _)| k).collect::<Vec<_>>())
            .field("service_legacy_hs256", &self.service_legacy_hs256)
            .field("service_signing_key", &self.service_signing_key.is_some())
            .field("assertion_signing", &self.assertion_signing_key.as_ref().map(|(_, kid)| kid))
            .field("assertion_public_keys", &self.assertion_public_keys.iter().map(|(k, _)| k).collect::<Vec<_>>())
            .field("identity_headers", &self.identity_headers)
            .finish_non_exhaustive()
    }
}

fn valid_kid(kid: &str) -> bool {
    !kid.is_empty() && kid.len() <= 32 && kid.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

/// `k1:BASE64,k2:BASE64` -> [(kid, 32 public key bytes)]
pub(crate) fn parse_public_keys(raw: &str, var: &str) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut out: Vec<(String, Vec<u8>)> = Vec::new();
    for item in raw.split(',').map(str::trim).filter(|i| !i.is_empty()) {
        let (kid, b64) = item.split_once(':').ok_or_else(|| format!("{var} entries look like kid:base64"))?;
        if !valid_kid(kid) {
            return Err(format!("{var}: bad key id '{kid}' (letters, digits, - and _, up to 32)"));
        }
        let key = wire::decode(b64.trim()).map_err(|_| format!("{var}: key '{kid}' is not valid base64"))?;
        if key.len() != 32 {
            return Err(format!("{var}: key '{kid}' must be 32 bytes, got {}", key.len()));
        }
        if out.iter().any(|(k, _)| k == kid) {
            return Err(format!("{var}: key id '{kid}' is listed twice"));
        }
        out.push((kid.to_string(), key));
    }
    if out.len() > MAX_KEYS {
        return Err(format!("{var}: at most {MAX_KEYS} keys"));
    }
    Ok(out)
}

impl AuthConfig {
    /// Secrets come from the service's own config; the optional key variables are read here.
    pub fn from_env(jwt_secret: &str, service_secret: &str) -> Result<Self, String> {
        let var = |name: &str| std::env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        Self::from_values(
            jwt_secret,
            service_secret,
            var("USER_TOKEN_SIGNING_KEY").as_deref(),
            var("USER_TOKEN_KEY_ID").as_deref(),
            var("USER_TOKEN_PUBLIC_KEYS").as_deref(),
            var("USER_TOKEN_LEGACY_HS256").as_deref(),
        )?
        .with_service_values(
            var("SERVICE_TOKEN_SIGNING_KEY").as_deref(),
            var("SERVICE_PUBLIC_KEYS").as_deref(),
            var("SERVICE_TOKEN_LEGACY_HS256").as_deref(),
        )?
        .with_gateway_values(
            var("GATEWAY_ASSERTION_SIGNING_KEY").as_deref(),
            var("GATEWAY_ASSERTION_KEY_ID").as_deref(),
            var("GATEWAY_ASSERTION_PUBLIC_KEYS").as_deref(),
            var("GATEWAY_IDENTITY_HEADERS").as_deref(),
        )
    }

    pub(crate) fn from_values(
        jwt_secret: &str,
        service_secret: &str,
        signing_key_b64: Option<&str>,
        kid: Option<&str>,
        public_keys: Option<&str>,
        legacy: Option<&str>,
    ) -> Result<Self, String> {
        let legacy_hs256 = match legacy.map(str::to_ascii_lowercase).as_deref() {
            None | Some("on") => true,
            Some("off") => false,
            Some(other) => return Err(format!("USER_TOKEN_LEGACY_HS256 must be on or off, got '{other}'")),
        };
        let user_public_keys = parse_public_keys(public_keys.unwrap_or(""), "USER_TOKEN_PUBLIC_KEYS")?;
        let user_signing_key = match signing_key_b64 {
            None => None,
            Some(b64) => {
                let kid = kid.unwrap_or("k1");
                if !valid_kid(kid) {
                    return Err(format!("USER_TOKEN_KEY_ID: bad key id '{kid}'"));
                }
                let key = wire::decode(b64).map_err(|_| "USER_TOKEN_SIGNING_KEY is not valid base64".to_string())?;
                Some((key, kid.to_string()))
            }
        };
        if legacy_hs256 && jwt_secret.is_empty() {
            return Err("JWT_SECRET is empty: an empty HS256 secret would let anyone forge tokens (set it, or set USER_TOKEN_LEGACY_HS256=off with USER_TOKEN_PUBLIC_KEYS)".into());
        }
        if !legacy_hs256 && user_public_keys.is_empty() {
            return Err("USER_TOKEN_LEGACY_HS256=off needs USER_TOKEN_PUBLIC_KEYS (otherwise no token could ever verify)".into());
        }
        Ok(Self {
            jwt_secret: jwt_secret.to_string(),
            service_secret: service_secret.to_string(),
            user_signing_key,
            user_public_keys,
            legacy_hs256,
            service_public_keys: Vec::new(),
            service_legacy_hs256: true,
            service_signing_key: None,
            assertion_signing_key: None,
            assertion_public_keys: Vec::new(),
            identity_headers: true,
        })
    }

    /// The gateway-identity variables (see the header). Nothing set keeps the plain-header behaviour.
    pub(crate) fn with_gateway_values(
        mut self,
        signing_key_b64: Option<&str>,
        kid: Option<&str>,
        public_keys: Option<&str>,
        headers: Option<&str>,
    ) -> Result<Self, String> {
        self.identity_headers = match headers.map(str::to_ascii_lowercase).as_deref() {
            None | Some("on") => true,
            Some("off") => false,
            Some(other) => return Err(format!("GATEWAY_IDENTITY_HEADERS must be on or off, got '{other}'")),
        };
        self.assertion_public_keys = parse_public_keys(public_keys.unwrap_or(""), "GATEWAY_ASSERTION_PUBLIC_KEYS")?;
        if !self.identity_headers && self.assertion_public_keys.is_empty() {
            return Err("GATEWAY_IDENTITY_HEADERS=off needs GATEWAY_ASSERTION_PUBLIC_KEYS (otherwise no user could ever be identified)".into());
        }
        self.assertion_signing_key = match signing_key_b64 {
            None => None,
            Some(b64) => {
                let kid = kid.unwrap_or("gw1");
                if !valid_kid(kid) {
                    return Err(format!("GATEWAY_ASSERTION_KEY_ID: bad key id '{kid}'"));
                }
                let key = wire::decode(b64).map_err(|_| "GATEWAY_ASSERTION_SIGNING_KEY is not valid base64".to_string())?;
                Some((key, kid.to_string()))
            }
        };
        Ok(self)
    }

    /// The verifier a service uses for assertions: the gateway's public keys, issuer `gateway`, and the service's own
    /// name as the only accepted audience. `None` while no public key is configured.
    pub(crate) fn assertion_verifier(&self, audience: &str) -> Result<Option<Verifier<Forwarded>>, String> {
        if self.assertion_public_keys.is_empty() {
            return Ok(None);
        }
        let mut v = Verifier::<Forwarded>::new();
        for (kid, key) in &self.assertion_public_keys {
            v = v.with_ed25519(kid, key).map_err(|e| format!("GATEWAY_ASSERTION_PUBLIC_KEYS: {e}"))?;
        }
        Ok(Some(v.expect_issuer("gateway").expect_audience(audience)))
    }

    /// The gateway's signer, with a start-up check that an assertion it makes verifies with the configured public keys.
    pub(crate) fn assertion_signer(&self) -> Result<Option<Signer<Forwarded>>, String> {
        let Some((key, kid)) = &self.assertion_signing_key else { return Ok(None) };
        let signer = Signer::<Forwarded>::ed25519(key, kid)
            .map_err(|e| format!("GATEWAY_ASSERTION_SIGNING_KEY is not a usable Ed25519 key: {e}"))?
            .issuer("gateway");
        let probe = Assertion::from_claims(
            Claims::new("probe", "guest", None, std::time::Duration::from_secs(30), crate::AssertionExt::probe()),
            "probe",
            std::time::Duration::from_secs(30),
        );
        let token = signer.issue(&probe).map_err(|e| format!("GATEWAY_ASSERTION_SIGNING_KEY cannot sign: {e}"))?;
        let verifier = self
            .assertion_verifier("probe")?
            .ok_or("GATEWAY_ASSERTION_SIGNING_KEY needs GATEWAY_ASSERTION_PUBLIC_KEYS with its public key")?;
        verifier
            .verify_assertion::<crate::AssertionExt>(&token)
            .map_err(|_| "GATEWAY_ASSERTION_PUBLIC_KEYS must contain the public key of GATEWAY_ASSERTION_SIGNING_KEY (under GATEWAY_ASSERTION_KEY_ID)".to_string())?;
        Ok(Some(signer))
    }

    /// The service-token variables (see the header). Nothing set keeps the shared-secret behaviour.
    pub(crate) fn with_service_values(
        mut self,
        signing_key_b64: Option<&str>,
        public_keys: Option<&str>,
        legacy: Option<&str>,
    ) -> Result<Self, String> {
        self.service_legacy_hs256 = match legacy.map(str::to_ascii_lowercase).as_deref() {
            None | Some("on") => true,
            Some("off") => false,
            Some(other) => return Err(format!("SERVICE_TOKEN_LEGACY_HS256 must be on or off, got '{other}'")),
        };
        self.service_public_keys = parse_public_keys(public_keys.unwrap_or(""), "SERVICE_PUBLIC_KEYS")?;
        if !self.service_legacy_hs256 && self.service_public_keys.is_empty() {
            return Err("SERVICE_TOKEN_LEGACY_HS256=off needs SERVICE_PUBLIC_KEYS (otherwise no service call could ever verify)".into());
        }
        self.service_signing_key = match signing_key_b64 {
            None => None,
            Some(b64) => Some(wire::decode(b64).map_err(|_| "SERVICE_TOKEN_SIGNING_KEY is not valid base64".to_string())?),
        };
        Ok(self)
    }

    /// Verifier of service tokens: the public keys of the allowed callers (key id = service name; the library
    /// refuses a token whose `sub` differs from its key id) and, while it is accepted, the legacy shared secret.
    pub(crate) fn service_verifier(&self) -> Result<Verifier<Service>, String> {
        let mut v = Verifier::<Service>::new();
        for (name, key) in &self.service_public_keys {
            v = v.with_ed25519(name, key).map_err(|e| format!("SERVICE_PUBLIC_KEYS: {e}"))?;
        }
        if self.service_legacy_hs256 {
            if self.service_secret.is_empty() {
                return Err("SERVICE_SECRET is empty: an empty HS256 secret would let anyone forge service tokens (set it, or set SERVICE_TOKEN_LEGACY_HS256=off with SERVICE_PUBLIC_KEYS)".into());
            }
            v = v.with_hs256(self.service_secret.as_bytes()).map_err(|e| format!("SERVICE_SECRET: {e}"))?;
        }
        Ok(v)
    }

    /// Start-up self-check of this service's own signing key: it must be a usable Ed25519 key, and a token it
    /// makes must verify with its own verify-only counterpart.
    pub(crate) fn check_service_signing_key(&self) -> Result<(), String> {
        let Some(key) = &self.service_signing_key else { return Ok(()) };
        let signer = Signer::<Service>::ed25519(key, "probe")
            .map_err(|e| format!("SERVICE_TOKEN_SIGNING_KEY is not a usable Ed25519 key: {e}"))?;
        let token = signer
            .issue(&ServiceClaims::new("probe", std::time::Duration::from_secs(60)))
            .map_err(|e| format!("SERVICE_TOKEN_SIGNING_KEY cannot sign: {e}"))?;
        signer
            .verifier()
            .and_then(|v| v.verify_service(&token))
            .map(|_| ())
            .map_err(|_| "SERVICE_TOKEN_SIGNING_KEY: its own token does not verify".to_string())
    }

    /// The verify-only side: public keys (and the legacy HS256 secret while it is accepted).
    pub(crate) fn user_verifier(&self) -> Result<Verifier<User>, AuthError> {
        let mut v = Verifier::<User>::new();
        for (kid, key) in &self.user_public_keys {
            v = v.with_ed25519(kid, key)?;
        }
        if self.legacy_hs256 {
            v = v.with_hs256(self.jwt_secret.as_bytes())?;
        }
        Ok(v)
    }

    /// The signer, if this service issues tokens with Ed25519.
    pub(crate) fn user_signer(&self) -> Result<Option<Signer<User>>, AuthError> {
        self.user_signing_key.as_ref().map(|(key, kid)| Signer::<User>::ed25519(key, kid)).transpose()
    }

    /// Start-up self-check: a token made by the signer must verify with the configured public keys.
    /// Catches a signing key whose public key is missing from the list, or a mismatched pair.
    pub(crate) fn self_check(&self, signer: &Signer<User>, verifier: &Verifier<User>) -> Result<(), String> {
        let ext = BbnExt { tier: None, account_type: "probe".into() };
        let claims = Claims::new("probe", "guest", None, std::time::Duration::from_secs(60), ext);
        let token = signer.issue(&claims).map_err(|e| format!("USER_TOKEN_SIGNING_KEY is not a usable Ed25519 key: {e}"))?;
        verifier
            .verify_user::<BbnExt>(&token)
            .map(|_| ())
            .map_err(|_| "USER_TOKEN_PUBLIC_KEYS must contain the public key of USER_TOKEN_SIGNING_KEY (under USER_TOKEN_KEY_ID)".to_string())
    }
}

/// Verify-only decoder of user tokens, for places that need the claims but no database
/// (the gateway's WebSocket handshake, the server's page guards).
#[derive(Clone)]
pub struct TokenDecoder {
    verifier: Arc<Verifier<User>>,
}

impl TokenDecoder {
    /// From the environment: `jwt_secret` is the legacy HS256 secret (may be empty once
    /// USER_TOKEN_LEGACY_HS256=off), the public keys come from USER_TOKEN_PUBLIC_KEYS.
    pub fn from_env(jwt_secret: &str) -> Result<Self, String> {
        let cfg = AuthConfig::from_env(jwt_secret, "")?;
        // The gateway signs its service tokens with SERVICE_TOKEN_SIGNING_KEY: a bad key stops it here, not at the first call.
        cfg.check_service_signing_key()?;
        Self::from_config(&cfg).map_err(|e| format!("user token keys: {e}"))
    }

    pub fn from_config(cfg: &AuthConfig) -> Result<Self, AuthError> {
        Ok(Self { verifier: Arc::new(cfg.user_verifier()?) })
    }

    /// Signature and expiry only (no token-version check): the caller decides what else to check.
    pub fn decode(&self, token: &str) -> Result<UserClaims, AuthError> {
        self.verifier.verify_user::<BbnExt>(token).map(UserClaims::from)
    }
}
