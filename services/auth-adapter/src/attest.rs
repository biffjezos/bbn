//! The two signed statements of the live human check, made by the verification service with its own Ed25519 key
//! (`hmmly-auth` attestation tokens: own header type, `iss` = the key id `verification`, `aud` and `jti` required,
//! never valid as any other kind of token).
//!
//! * [`AttestationIssuer::key_proof`] — for the BROWSER: "this public key is the key of this session". The page
//!   checks it against the pinned public key before it seals a single camera frame to that key.
//! * [`AttestationIssuer::pass`] — for the AUTHORITY: "this session passed its challenge" (with the SHA-256 of the
//!   headshot frame, so a later age check can compare). Single use is the consumer's job (a later step).

use std::time::Duration;

use hmmly_auth_core::{Attestation, AttestationSigner, AttestationVerifier};
use serde::{Deserialize, Serialize};

use crate::{
    config::{AuthConfig, Role},
    AuthError,
};

/// The issuer AND the key id: the library refuses a token whose `iss` differs from the key id it was signed with.
pub const ISSUER: &str = "verification";
pub const AUDIENCE_BROWSER: &str = "browser";
pub const AUDIENCE_AUTHORITY: &str = "authority";

/// Longer than a session lives (two minutes), short enough to be useless afterwards.
const KEY_PROOF_TTL: Duration = Duration::from_secs(150);
/// How long a passed check may be used to register. The page drops the pass after 15 minutes as well.
const PASS_TTL: Duration = Duration::from_secs(15 * 60);

/// What the browser is told about the session key. `pk` is the same base64 text the service answered with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyProofExt {
    pub challenge: String,
    pub pk: String,
}

/// What the authority is told about a passed check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PassExt {
    pub challenge: String,
    /// SHA-256 (hex) of the headshot frame the check saw.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hs: Option<String>,
}

pub struct AttestationIssuer {
    signer: AttestationSigner,
}

impl AttestationIssuer {
    /// At start: `ATTESTATION_SIGNING_KEY` and `ATTESTATION_PUBLIC_KEYS` checked against the role (see `config.rs`).
    pub fn from_env(role: Role) -> Result<Self, String> {
        Self::from_config(&AuthConfig::from_env(role)?)
    }

    pub(crate) fn from_config(cfg: &AuthConfig) -> Result<Self, String> {
        let key = cfg.attestation_signing_key.as_ref().ok_or("this service has no attestation signing key")?;
        let signer = AttestationSigner::ed25519(key, ISSUER).map_err(|e| format!("ATTESTATION_SIGNING_KEY is not a usable Ed25519 key: {e}"))?;
        // Start-up self-check: what this key signs must verify with the configured public key (catches a pair that
        // does not match, or a public key listed under another key id).
        let probe = Attestation::new(ISSUER, "probe", "probe", Duration::from_secs(60), PassExt { challenge: "probe".into(), hs: None })
            .map_err(|e| format!("attestation probe: {e}"))?;
        let token = signer.issue(&probe).map_err(|e| format!("ATTESTATION_SIGNING_KEY cannot sign: {e}"))?;
        let mut verifier = AttestationVerifier::new();
        for (kid, key) in &cfg.attestation_public_keys {
            verifier = verifier.with_ed25519(kid, key).map_err(|e| format!("ATTESTATION_PUBLIC_KEYS: {e}"))?;
        }
        verifier
            .expect_audience("probe")
            .verify_attestation::<PassExt>(&token)
            .map_err(|_| "ATTESTATION_PUBLIC_KEYS must contain the public key of ATTESTATION_SIGNING_KEY (under the key id `verification`)".to_string())?;
        Ok(Self { signer })
    }

    /// "This public key (base64, as sent to the browser) belongs to this session and this challenge."
    pub fn key_proof(&self, session_id: &str, challenge: &str, public_key_b64: &str) -> Result<String, AuthError> {
        let a = Attestation::new(
            ISSUER,
            session_id,
            AUDIENCE_BROWSER,
            KEY_PROOF_TTL,
            KeyProofExt { challenge: challenge.to_string(), pk: public_key_b64.to_string() },
        )?;
        self.signer.issue(&a)
    }

    /// "This session passed this challenge", for the authority; `headshot_sha256` is the hex digest of the headshot frame.
    pub fn pass(&self, session_id: &str, challenge: &str, headshot_sha256: Option<&str>) -> Result<String, AuthError> {
        let a = Attestation::new(
            ISSUER,
            session_id,
            AUDIENCE_AUTHORITY,
            PASS_TTL,
            PassExt { challenge: challenge.to_string(), hs: headshot_sha256.map(str::to_string) },
        )?;
        self.signer.issue(&a)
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
    Some(cfg.attestation_public_keys.iter().map(|(kid, key)| format!("{kid}:{}", wire::encode(key))).collect::<Vec<_>>().join(","))
}

/// For the public server: the validated public keys as text, or `None` if they are not configured.
pub fn page_keys_from_env() -> Result<Option<String>, String> {
    Ok(public_keys_for_page(&AuthConfig::from_env(Role::SERVER)?))
}
