//! Where the keys come from: environment variables, validated at start. Every key is mandatory for the services
//! that need it; there is no shared secret and no fallback (see [`Role`] for who needs what).
//!
//! USER TOKENS (the login token, kept by the browser only in an HttpOnly cookie)
//!   USER_TOKEN_PUBLIC_KEYS     `kid:base64,kid:base64`: Ed25519 public keys that are accepted (32 bytes each).
//!                              Needed by every service.
//!   USER_TOKEN_SIGNING_KEY     base64 PKCS#8 Ed25519 private key. ONLY on the service that issues tokens (the
//!                              authority); a service that does not issue tokens refuses to start with it set.
//!   USER_TOKEN_KEY_ID          key id of the signing key (default `k1`); its public key must be listed in
//!                              USER_TOKEN_PUBLIC_KEYS (checked at start with a probe token).
//!
//! SERVICE TOKENS (service-to-service calls, header `X-Service-Token`)
//!   SERVICE_PUBLIC_KEYS        `name:base64,name:base64`: the Ed25519 public key of each service that may call
//!                              this one (the key id IS the service name: `gateway`, `location`, `messages`,
//!                              `favourites`). A token signed with the key of `location` can only name `location`.
//!   SERVICE_TOKEN_SIGNING_KEY  base64 PKCS#8 Ed25519 private key of THIS service (each service its own), only on
//!                              the services that call others.
//!
//! ATTESTATIONS (the live human check's signed statements, `hmmly-auth` `Attested` tokens)
//!   ATTESTATION_SIGNING_KEY    base64 PKCS#8 Ed25519 private key, ONLY on the verification service; its key id is
//!                              always `verification` (the issuer: the library refuses a token whose issuer differs
//!                              from the key id). One key for this purpose only.
//!   ATTESTATION_PUBLIC_KEYS    `verification:base64`: its public key. Required on the verification service (start-up
//!                              self-check); optional on the public server, which shows it to the page so the browser
//!                              can check that the key it seals the camera frames to really came from that service.
//!
//! GATEWAY IDENTITY (who the user is, as the gateway tells the services)
//!   GATEWAY_ASSERTION_SIGNING_KEY  base64 PKCS#8 Ed25519 private key, ONLY on the gateway: a short-lived signed
//!                                  assertion (header `x-hmmly-assertion`, valid for ONE service, 30 s).
//!   GATEWAY_ASSERTION_KEY_ID       key id of that key (default `gw1`).
//!   GATEWAY_ASSERTION_PUBLIC_KEYS  `kid:base64,...`: the gateway's public key(s), on every service that receives
//!                                  identities and on the gateway itself (start-up self-check).

use std::sync::Arc;

use hmmly_auth_core::{Assertion, Claims, Forwarded, Service, ServiceClaims, Signer, User, Verifier};
use hmmly_auth_opaque::wire;

use crate::{AuthError, BbnExt, UserClaims};

const MAX_KEYS: usize = 8;

/// What a service does with the keys. A key a service needs is mandatory; a signing key on a service that must not
/// sign is refused (a verify-only service must never be able to mint anything).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Role {
    /// Name under which the service receives assertions (see `audience`).
    pub audience: &'static str,
    pub issues_user_tokens: bool,
    pub signs_service_tokens: bool,
    pub signs_assertions: bool,
    pub verifies_service_tokens: bool,
    pub verifies_assertions: bool,
    /// Signs the live human check's attestations (the verification service).
    pub signs_attestations: bool,
    /// Shows the attestation public key to the page (the public server); optional there.
    pub serves_attestation_key: bool,
    /// Accepts a pass once and marks the account verified (the authority); the key is optional there.
    pub consumes_attestations: bool,
}

impl Role {
    const fn backend(audience: &'static str, signs_service_tokens: bool) -> Self {
        Self {
            audience,
            issues_user_tokens: false,
            signs_service_tokens,
            signs_assertions: false,
            verifies_service_tokens: true,
            verifies_assertions: true,
            signs_attestations: false,
            serves_attestation_key: false,
            consumes_attestations: false,
        }
    }
    pub const AUTHORITY: Self =
        Self { issues_user_tokens: true, consumes_attestations: true, ..Self::backend("authority", false) };
    pub const USERS: Self = Self::backend("users", false);
    pub const BLOCKS: Self = Self::backend("blocks", false);
    pub const LOCATION: Self = Self::backend("location", true);
    pub const MESSAGES: Self = Self::backend("messages", true);
    pub const FAVOURITES: Self = Self::backend("favourites", true);
    /// The live human check: only receives (gateway token + assertion), calls nobody, keeps nothing on disk.
    pub const VERIFICATION: Self = Self { signs_attestations: true, ..Self::backend("verification", false) };
    /// The gateway signs service tokens and assertions and only verifies user tokens (cookie token, WebSocket).
    pub const GATEWAY: Self = Self {
        audience: "gateway",
        issues_user_tokens: false,
        signs_service_tokens: true,
        signs_assertions: true,
        verifies_service_tokens: false,
        verifies_assertions: false,
        signs_attestations: false,
        serves_attestation_key: false,
        consumes_attestations: false,
    };
    /// The public server only verifies user tokens (page guards, `/api/session`).
    pub const SERVER: Self = Self {
        audience: "server",
        issues_user_tokens: false,
        signs_service_tokens: false,
        signs_assertions: false,
        verifies_service_tokens: false,
        verifies_assertions: false,
        signs_attestations: false,
        serves_attestation_key: true,
        consumes_attestations: false,
    };
}

/// The key variables as text, before validation (so tests need no process environment).
#[derive(Clone, Default)]
pub struct KeyVars {
    pub user_signing: Option<String>,
    pub user_kid: Option<String>,
    pub user_public: Option<String>,
    pub service_signing: Option<String>,
    pub service_public: Option<String>,
    pub assertion_signing: Option<String>,
    pub assertion_kid: Option<String>,
    pub assertion_public: Option<String>,
    pub attestation_signing: Option<String>,
    pub attestation_public: Option<String>,
}

impl KeyVars {
    pub fn from_env() -> Self {
        let var = |name: &str| std::env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        Self {
            user_signing: var("USER_TOKEN_SIGNING_KEY"),
            user_kid: var("USER_TOKEN_KEY_ID"),
            user_public: var("USER_TOKEN_PUBLIC_KEYS"),
            service_signing: var("SERVICE_TOKEN_SIGNING_KEY"),
            service_public: var("SERVICE_PUBLIC_KEYS"),
            assertion_signing: var("GATEWAY_ASSERTION_SIGNING_KEY"),
            assertion_kid: var("GATEWAY_ASSERTION_KEY_ID"),
            assertion_public: var("GATEWAY_ASSERTION_PUBLIC_KEYS"),
            attestation_signing: var("ATTESTATION_SIGNING_KEY"),
            attestation_public: var("ATTESTATION_PUBLIC_KEYS"),
        }
    }
}

#[derive(Clone)]
pub struct AuthConfig {
    pub(crate) role: Role,
    /// (PKCS#8 private key, key id)
    pub(crate) user_signing_key: Option<(Vec<u8>, String)>,
    pub(crate) user_public_keys: Vec<(String, Vec<u8>)>,
    pub(crate) service_public_keys: Vec<(String, Vec<u8>)>,
    /// PKCS#8 private key of this service for its service tokens.
    pub(crate) service_signing_key: Option<Vec<u8>>,
    /// (PKCS#8 private key, key id): only on the gateway.
    pub(crate) assertion_signing_key: Option<(Vec<u8>, String)>,
    pub(crate) assertion_public_keys: Vec<(String, Vec<u8>)>,
    /// PKCS#8 private key of the attestation issuer (key id `verification`): only on the verification service.
    pub(crate) attestation_signing_key: Option<Vec<u8>>,
    pub(crate) attestation_public_keys: Vec<(String, Vec<u8>)>,
}

impl std::fmt::Debug for AuthConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print secrets.
        f.debug_struct("AuthConfig")
            .field("audience", &self.role.audience)
            .field("signing", &self.user_signing_key.as_ref().map(|(_, kid)| kid))
            .field("public_keys", &self.user_public_keys.iter().map(|(k, _)| k).collect::<Vec<_>>())
            .field("service_public_keys", &self.service_public_keys.iter().map(|(k, _)| k).collect::<Vec<_>>())
            .field("service_signing_key", &self.service_signing_key.is_some())
            .field("assertion_signing", &self.assertion_signing_key.as_ref().map(|(_, kid)| kid))
            .field("assertion_public_keys", &self.assertion_public_keys.iter().map(|(k, _)| k).collect::<Vec<_>>())
            .field("attestation_signing_key", &self.attestation_signing_key.is_some())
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

fn required<'a>(v: &'a Option<String>, var: &str, why: &str) -> Result<&'a str, String> {
    v.as_deref().ok_or_else(|| format!("{var} is required ({why})"))
}

fn forbidden(v: &Option<String>, var: &str, why: &str) -> Result<(), String> {
    match v {
        Some(_) => Err(format!("{var} must not be set on this service ({why})")),
        None => Ok(()),
    }
}

impl AuthConfig {
    /// What a service calls at start: reads the key variables, checks them against what the service does.
    pub fn from_env(role: Role) -> Result<Self, String> {
        Self::from_vars(role, &KeyVars::from_env())
    }

    pub fn from_vars(role: Role, v: &KeyVars) -> Result<Self, String> {
        let user_public_keys = parse_public_keys(
            required(&v.user_public, "USER_TOKEN_PUBLIC_KEYS", "every service verifies login tokens")?,
            "USER_TOKEN_PUBLIC_KEYS",
        )?;
        if user_public_keys.is_empty() {
            return Err("USER_TOKEN_PUBLIC_KEYS is empty (no token could ever verify)".into());
        }
        let user_signing_key = if role.issues_user_tokens {
            let b64 = required(&v.user_signing, "USER_TOKEN_SIGNING_KEY", "this service issues login tokens")?;
            let kid = v.user_kid.as_deref().unwrap_or("k1");
            if !valid_kid(kid) {
                return Err(format!("USER_TOKEN_KEY_ID: bad key id '{kid}'"));
            }
            let key = wire::decode(b64).map_err(|_| "USER_TOKEN_SIGNING_KEY is not valid base64".to_string())?;
            Some((key, kid.to_string()))
        } else {
            forbidden(&v.user_signing, "USER_TOKEN_SIGNING_KEY", "only the authority issues tokens")?;
            None
        };

        let service_public_keys = if role.verifies_service_tokens {
            let keys = parse_public_keys(
                required(&v.service_public, "SERVICE_PUBLIC_KEYS", "this service receives service calls")?,
                "SERVICE_PUBLIC_KEYS",
            )?;
            if keys.is_empty() {
                return Err("SERVICE_PUBLIC_KEYS is empty (no service call could ever verify)".into());
            }
            keys
        } else {
            Vec::new()
        };
        let service_signing_key = if role.signs_service_tokens {
            let b64 = required(&v.service_signing, "SERVICE_TOKEN_SIGNING_KEY", "this service calls other services")?;
            Some(wire::decode(b64).map_err(|_| "SERVICE_TOKEN_SIGNING_KEY is not valid base64".to_string())?)
        } else {
            forbidden(&v.service_signing, "SERVICE_TOKEN_SIGNING_KEY", "this service calls no other service")?;
            None
        };

        let assertion_public_keys = if role.verifies_assertions || role.signs_assertions {
            let keys = parse_public_keys(
                required(&v.assertion_public, "GATEWAY_ASSERTION_PUBLIC_KEYS", "identities come as signed assertions")?,
                "GATEWAY_ASSERTION_PUBLIC_KEYS",
            )?;
            if keys.is_empty() {
                return Err("GATEWAY_ASSERTION_PUBLIC_KEYS is empty (no user could ever be identified)".into());
            }
            keys
        } else {
            Vec::new()
        };
        let assertion_signing_key = if role.signs_assertions {
            let b64 = required(&v.assertion_signing, "GATEWAY_ASSERTION_SIGNING_KEY", "the gateway vouches for users")?;
            let kid = v.assertion_kid.as_deref().unwrap_or("gw1");
            if !valid_kid(kid) {
                return Err(format!("GATEWAY_ASSERTION_KEY_ID: bad key id '{kid}'"));
            }
            let key = wire::decode(b64).map_err(|_| "GATEWAY_ASSERTION_SIGNING_KEY is not valid base64".to_string())?;
            Some((key, kid.to_string()))
        } else {
            forbidden(&v.assertion_signing, "GATEWAY_ASSERTION_SIGNING_KEY", "only the gateway signs assertions")?;
            None
        };

        let attestation_signing_key = if role.signs_attestations {
            let b64 = required(
                &v.attestation_signing,
                "ATTESTATION_SIGNING_KEY",
                "this service signs the live human check's attestations",
            )?;
            Some(wire::decode(b64).map_err(|_| "ATTESTATION_SIGNING_KEY is not valid base64".to_string())?)
        } else {
            forbidden(
                &v.attestation_signing,
                "ATTESTATION_SIGNING_KEY",
                "only the verification service signs attestations",
            )?;
            None
        };
        // Who uses the public key: the signer (required: start-up self-check), the public server (shows it to the page) and
        // the authority (accepts passes); the last two start without it and then simply cannot offer the feature.
        let uses_public = role.signs_attestations || role.serves_attestation_key || role.consumes_attestations;
        let attestation_public_keys = match (&v.attestation_public, uses_public, role.signs_attestations) {
            (Some(raw), true, _) => parse_public_keys(raw, "ATTESTATION_PUBLIC_KEYS")?,
            (None, true, true) => {
                return Err("ATTESTATION_PUBLIC_KEYS is required (the signer checks its own key at start)".into());
            }
            _ => Vec::new(),
        };

        Ok(Self {
            role,
            user_signing_key,
            user_public_keys,
            service_public_keys,
            service_signing_key,
            assertion_signing_key,
            assertion_public_keys,
            attestation_signing_key,
            attestation_public_keys,
        })
    }

    /// The verifier a service uses for assertions: the gateway's public keys, issuer `gateway`, and the service's own
    /// name as the only accepted audience.
    pub(crate) fn assertion_verifier(&self, audience: &str) -> Result<Verifier<Forwarded>, String> {
        let mut v = Verifier::<Forwarded>::new();
        for (kid, key) in &self.assertion_public_keys {
            v = v.with_ed25519(kid, key).map_err(|e| format!("GATEWAY_ASSERTION_PUBLIC_KEYS: {e}"))?;
        }
        Ok(v.expect_issuer("gateway").expect_audience(audience))
    }

    /// The gateway's signer, with a start-up check that an assertion it makes verifies with the configured public keys.
    pub(crate) fn assertion_signer(&self) -> Result<Signer<Forwarded>, String> {
        let (key, kid) = self.assertion_signing_key.as_ref().ok_or("this service has no assertion signing key")?;
        let signer = Signer::<Forwarded>::ed25519(key, kid)
            .map_err(|e| format!("GATEWAY_ASSERTION_SIGNING_KEY is not a usable Ed25519 key: {e}"))?
            .issuer("gateway");
        let probe = Assertion::from_claims(
            Claims::new("probe", "guest", None, std::time::Duration::from_secs(30), crate::AssertionExt::probe()),
            "probe",
            std::time::Duration::from_secs(30),
        );
        let token = signer.issue(&probe).map_err(|e| format!("GATEWAY_ASSERTION_SIGNING_KEY cannot sign: {e}"))?;
        self.assertion_verifier("probe")?
            .verify_assertion::<crate::AssertionExt>(&token)
            .map_err(|_| "GATEWAY_ASSERTION_PUBLIC_KEYS must contain the public key of GATEWAY_ASSERTION_SIGNING_KEY (under GATEWAY_ASSERTION_KEY_ID)".to_string())?;
        Ok(signer)
    }

    /// Verifier of service tokens: the public keys of the allowed callers (key id = service name; the library
    /// refuses a token whose `sub` differs from its key id).
    pub(crate) fn service_verifier(&self) -> Result<Verifier<Service>, String> {
        let mut v = Verifier::<Service>::new();
        for (name, key) in &self.service_public_keys {
            v = v.with_ed25519(name, key).map_err(|e| format!("SERVICE_PUBLIC_KEYS: {e}"))?;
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

    /// The verify-only side: the public keys.
    pub(crate) fn user_verifier(&self) -> Result<Verifier<User>, AuthError> {
        let mut v = Verifier::<User>::new();
        for (kid, key) in &self.user_public_keys {
            v = v.with_ed25519(kid, key)?;
        }
        Ok(v)
    }

    /// The signer, on the service that issues tokens.
    pub(crate) fn user_signer(&self) -> Result<Option<Signer<User>>, AuthError> {
        self.user_signing_key.as_ref().map(|(key, kid)| Signer::<User>::ed25519(key, kid)).transpose()
    }

    /// Start-up self-check: a token made by the signer must verify with the configured public keys.
    /// Catches a signing key whose public key is missing from the list, or a mismatched pair.
    pub(crate) fn self_check(&self, signer: &Signer<User>, verifier: &Verifier<User>) -> Result<(), String> {
        let ext = BbnExt { tier: None, account_type: "probe".into(), channel: crate::roles::Channel::Web };
        let claims = Claims::new("probe", "guest", None, std::time::Duration::from_secs(60), ext);
        let token =
            signer.issue(&claims).map_err(|e| format!("USER_TOKEN_SIGNING_KEY is not a usable Ed25519 key: {e}"))?;
        verifier.verify_user::<BbnExt>(&token).map(|_| ()).map_err(|_| {
            "USER_TOKEN_PUBLIC_KEYS must contain the public key of USER_TOKEN_SIGNING_KEY (under USER_TOKEN_KEY_ID)"
                .to_string()
        })
    }
}

/// Verify-only decoder of user tokens, for places that need the claims but no database
/// (the gateway's WebSocket handshake, the server's page guards).
#[derive(Clone)]
pub struct TokenDecoder {
    verifier: Arc<Verifier<User>>,
}

impl TokenDecoder {
    /// From the environment: `USER_TOKEN_PUBLIC_KEYS` (and, for the gateway, the checks of its signing keys).
    pub fn from_env(role: Role) -> Result<Self, String> {
        let cfg = AuthConfig::from_env(role)?;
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
