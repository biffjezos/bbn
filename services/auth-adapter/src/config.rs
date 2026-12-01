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
//! Nothing set = exactly the behaviour from before these variables existed.

use std::sync::Arc;

use hmmly_auth_core::{Claims, Signer, User, Verifier};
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
}

impl std::fmt::Debug for AuthConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print secrets.
        f.debug_struct("AuthConfig")
            .field("signing", &self.user_signing_key.as_ref().map(|(_, kid)| kid))
            .field("public_keys", &self.user_public_keys.iter().map(|(k, _)| k).collect::<Vec<_>>())
            .field("legacy_hs256", &self.legacy_hs256)
            .finish_non_exhaustive()
    }
}

fn valid_kid(kid: &str) -> bool {
    !kid.is_empty() && kid.len() <= 32 && kid.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

/// `k1:BASE64,k2:BASE64` -> [(kid, 32 public key bytes)]
pub(crate) fn parse_public_keys(raw: &str) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut out: Vec<(String, Vec<u8>)> = Vec::new();
    for item in raw.split(',').map(str::trim).filter(|i| !i.is_empty()) {
        let (kid, b64) = item.split_once(':').ok_or_else(|| "USER_TOKEN_PUBLIC_KEYS entries look like kid:base64".to_string())?;
        if !valid_kid(kid) {
            return Err(format!("USER_TOKEN_PUBLIC_KEYS: bad key id '{kid}' (letters, digits, - and _, up to 32)"));
        }
        let key = wire::decode(b64.trim()).map_err(|_| format!("USER_TOKEN_PUBLIC_KEYS: key '{kid}' is not valid base64"))?;
        if key.len() != 32 {
            return Err(format!("USER_TOKEN_PUBLIC_KEYS: key '{kid}' must be 32 bytes, got {}", key.len()));
        }
        if out.iter().any(|(k, _)| k == kid) {
            return Err(format!("USER_TOKEN_PUBLIC_KEYS: key id '{kid}' is listed twice"));
        }
        out.push((kid.to_string(), key));
    }
    if out.len() > MAX_KEYS {
        return Err(format!("USER_TOKEN_PUBLIC_KEYS: at most {MAX_KEYS} keys"));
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
        let user_public_keys = parse_public_keys(public_keys.unwrap_or(""))?;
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
        Ok(Self { jwt_secret: jwt_secret.to_string(), service_secret: service_secret.to_string(), user_signing_key, user_public_keys, legacy_hs256 })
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
