//! The two signed statements this service makes. Both are made with the service's own long-lived Ed25519 key:
//!
//! * `key_proof`: "this public key belongs to this session" (audience: the browser). It lets the browser notice an
//!   attacker on an internal hop who swapped the key to read the frames.
//! * `pass`: "this session passed its challenge" (audience: the authority, which registers the account and
//!   accepts it once).
//!
//! The signing itself uses the `Attestation` token kind of `hmmly-auth`, which does not exist yet (requested from
//! the library's agent); until it is released and pinned in `bbn-auth` the service cannot start (see `from_env`).

pub trait Attester: Send + Sync + 'static {
    /// A signed proof that `public_key` (raw P-256 point) is the key of `session_id`, for the browser.
    fn key_proof(&self, session_id: &str, challenge: &str, public_key: &[u8]) -> Result<String, String>;
    /// A signed proof that `session_id` passed `challenge`, for the authority.
    fn pass(&self, session_id: &str, challenge: &str) -> Result<String, String>;
}

/// The real attester, built from the key variables at start. Not available until the library release is pinned.
pub fn from_env() -> Result<Box<dyn Attester>, String> {
    Err("no attestation signer yet: waiting for the hmmly-auth `Attestation` token kind".into())
}
