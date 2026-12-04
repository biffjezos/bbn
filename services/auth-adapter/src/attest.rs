//! The authority's side of the live human check: it accepts the PASS once ([`AttestationConsumer`]) and tells the
//! public server which public keys the page may pin. The statements themselves (key proof for the browser, pass for
//! the authority) are signed by the verification library (`hmmly-verification-core`, `Attester`); this crate only
//! hands the service its keys ([`AttestationKeys`]) and never signs anything.

use std::time::Duration;

use hmmly_auth_core::{AttestationVerifier, UsedTokens, consume_attestation};
use mongodb::{
    Database,
    bson::{DateTime, Document, doc},
    error::{ErrorKind, WriteFailure},
};
use serde::{Deserialize, Serialize};

use crate::{
    AuthError,
    config::{AuthConfig, Role},
};

/// The issuer AND the key id: the library refuses a token whose `iss` differs from the key id it was signed with.
pub const ISSUER: &str = "verification";
pub const AUDIENCE_AUTHORITY: &str = "authority";

/// How long a passed check may be used to register. The page drops the pass after 15 minutes as well.
const PASS_TTL: Duration = Duration::from_secs(15 * 60);

/// What the authority is told about a passed check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PassExt {
    pub challenge: String,
    /// SHA-256 (hex) of the headshot frame the check saw.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hs: Option<String>,
}

/// The verification service's own Ed25519 key pair as raw bytes, for `hmmly_verification_core::attest::Attester`
/// (the library signs the key proof and the pass; whether the two keys belong together is checked there, at start).
/// The signing key is a SECRET: never print it.
pub struct AttestationKeys {
    pub signing_key_pkcs8: Vec<u8>,
    pub public_key: Vec<u8>,
}

impl AttestationKeys {
    /// At start: `ATTESTATION_SIGNING_KEY` and `ATTESTATION_PUBLIC_KEYS` checked against the role (see `config.rs`).
    pub fn from_env(role: Role) -> Result<Self, String> {
        Self::from_config(&AuthConfig::from_env(role)?)
    }

    pub(crate) fn from_config(cfg: &AuthConfig) -> Result<Self, String> {
        let signing_key_pkcs8 =
            cfg.attestation_signing_key.clone().ok_or("this service has no attestation signing key")?;
        // The key id is the issuer: the public key of this service is the one listed under it.
        let public_key = cfg
            .attestation_public_keys
            .iter()
            .find(|(kid, _)| kid == ISSUER)
            .map(|(_, key)| key.clone())
            .ok_or("ATTESTATION_PUBLIC_KEYS must list the public key under the key id `verification`")?;
        Ok(Self { signing_key_pkcs8, public_key })
    }
}

/// The attestation public keys as `kid:base64` text, for the public server to show to the page (the browser pins
/// them). `None` when the variable is not set: the page then cannot open a verification channel (it refuses), the
/// server itself still starts.
pub fn public_keys_for_page(cfg: &AuthConfig) -> Option<String> {
    use hmmly_auth_opaque::wire;
    if cfg.attestation_public_keys.is_empty() {
        return None;
    }
    Some(
        cfg.attestation_public_keys
            .iter()
            .map(|(kid, key)| format!("{kid}:{}", wire::encode(key)))
            .collect::<Vec<_>>()
            .join(","),
    )
}

/// For the public server: the validated public keys as text, or `None` if they are not configured.
pub fn page_keys_from_env() -> Result<Option<String>, String> {
    Ok(public_keys_for_page(&AuthConfig::from_env(Role::SERVER)?))
}

// ── The authority accepts a pass once ─────────────────────────────────────────

/// What a consumed pass tells the authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PassClaims {
    pub session_id: String,
    pub challenge: String,
    /// SHA-256 (hex) of the headshot frame the check saw.
    pub headshot_sha256: Option<String>,
}

const USED_COLLECTION: &str = "used_attestations";

/// Which passes were already used: ONE document per token id, so the unique `_id` makes "first use" a single atomic
/// insert (two parallel requests cannot both succeed). A document is kept until its pass has expired plus a minute
/// (TTL index), which is as long as the pass could be presented at all.
pub struct MongoUsed {
    db: Database,
}

fn is_duplicate_key(e: &mongodb::error::Error) -> bool {
    matches!(&*e.kind, ErrorKind::Write(WriteFailure::WriteError(w)) if w.code == 11000)
}

impl UsedTokens for MongoUsed {
    async fn first_use(&self, jti: &str, expires_at: u64) -> Result<bool, AuthError> {
        let keep_until = i64::try_from(expires_at.saturating_add(60)).unwrap_or(i64::MAX / 1000).saturating_mul(1000);
        let used = doc! { "_id": jti, "expiresAt": DateTime::from_millis(keep_until) };
        match self.db.collection::<Document>(USED_COLLECTION).insert_one(used).await {
            Ok(_) => Ok(true),
            Err(e) if is_duplicate_key(&e) => Ok(false),
            // Any other failure is an error, never an acceptance.
            Err(e) => Err(AuthError::internal(e)),
        }
    }
}

/// The authority's side: public keys only, its own audience, a lifetime ceiling, and the one-use store.
pub struct AttestationConsumer<U = MongoUsed> {
    verifier: AttestationVerifier,
    used: U,
}

impl AttestationConsumer<MongoUsed> {
    /// `None` when `ATTESTATION_PUBLIC_KEYS` is not configured: the authority still starts and the feature answers
    /// "not configured" instead of accepting anything.
    pub fn from_env(role: Role, db: Database) -> Result<Option<Self>, String> {
        Self::from_config(&AuthConfig::from_env(role)?, db)
    }

    pub(crate) fn from_config(cfg: &AuthConfig, db: Database) -> Result<Option<Self>, String> {
        if !cfg.role.consumes_attestations {
            return Err(format!("the {} service does not accept attestations", cfg.role.audience));
        }
        Ok(Self::verifier_from(cfg)?.map(|verifier| Self { verifier, used: MongoUsed { db } }))
    }

    /// Creates the TTL index that removes used ids after their pass has expired (call once at start).
    pub async fn ensure_index(&self) -> Result<(), String> {
        use mongodb::{IndexModel, options::IndexOptions};
        let opts = IndexOptions::builder().expire_after(Duration::from_secs(0)).build();
        self.used
            .db
            .collection::<Document>(USED_COLLECTION)
            .create_index(IndexModel::builder().keys(doc! { "expiresAt": 1 }).options(opts).build())
            .await
            .map(|_| ())
            .map_err(|e| format!("{USED_COLLECTION} index: {e}"))
    }
}

impl<U: UsedTokens> AttestationConsumer<U> {
    fn verifier_from(cfg: &AuthConfig) -> Result<Option<AttestationVerifier>, String> {
        if cfg.attestation_public_keys.is_empty() {
            return Ok(None);
        }
        let mut v = AttestationVerifier::new();
        for (kid, key) in &cfg.attestation_public_keys {
            v = v.with_ed25519(kid, key).map_err(|e| format!("ATTESTATION_PUBLIC_KEYS: {e}"))?;
        }
        Ok(Some(v.expect_audience(AUDIENCE_AUTHORITY).max_ttl(PASS_TTL)))
    }

    #[cfg(test)]
    pub(crate) fn with_store(cfg: &AuthConfig, used: U) -> Result<Option<Self>, String> {
        Ok(Self::verifier_from(cfg)?.map(|verifier| Self { verifier, used }))
    }

    /// Verify a pass and accept it ONCE. A token that does not verify is not recorded (a refused attempt does not burn
    /// a good pass); a good one is burned even if the caller's later steps fail; a store failure is an error.
    pub async fn consume_pass(&self, token: &str) -> Result<PassClaims, AuthError> {
        let a = consume_attestation::<PassExt>(&self.verifier, &self.used, token).await?;
        Ok(PassClaims { session_id: a.sub, challenge: a.ext.challenge, headshot_sha256: a.ext.hs })
    }
}
