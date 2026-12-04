//! Shared test fixtures: fresh Ed25519 keys for every test and contexts built the way the services build theirs.

use hmmly_auth_core::{Service, ServiceClaims, Signer, generate_ed25519};
use hmmly_auth_opaque::wire;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use serde_json::Value;

use super::*;

pub(crate) fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
}

/// Sign arbitrary claims with HS256 (what the removed legacy path accepted): used to prove it is refused.
pub(crate) fn hs256_sign(secret: &str, claims: &Value) -> String {
    encode(&Header::new(Algorithm::HS256), claims, &EncodingKey::from_secret(secret.as_bytes())).unwrap()
}

pub(crate) async fn db() -> Database {
    mongodb::Client::with_uri_str("mongodb://127.0.0.1:1/?serverSelectionTimeoutMS=200")
        .await
        .unwrap()
        .database("unused")
}

pub(crate) struct Pair {
    pub private: Vec<u8>,
    pub public: String,
}

pub(crate) fn pair() -> Pair {
    let (private, public) = generate_ed25519().unwrap();
    Pair { private: private.to_vec(), public: wire::encode(public) }
}

/// One key pair per purpose, like a Railway project: user tokens (authority), the gateway's assertions, and one
/// service-token key per calling service.
pub(crate) struct Keys {
    pub user: Pair,
    pub gateway_assertion: Pair,
    pub gateway: Pair,
    pub location: Pair,
    pub messages: Pair,
    pub favourites: Pair,
    /// The verification service's attestation key (key id `verification`).
    pub attestation: Pair,
}

impl Keys {
    pub fn new() -> Self {
        Self {
            user: pair(),
            gateway_assertion: pair(),
            gateway: pair(),
            location: pair(),
            messages: pair(),
            favourites: pair(),
            attestation: pair(),
        }
    }

    pub fn service_public_list(&self) -> String {
        format!(
            "gateway:{},location:{},messages:{},favourites:{}",
            self.gateway.public, self.location.public, self.messages.public, self.favourites.public
        )
    }

    /// The variables a service with this role gets: everything it needs and nothing it must not have.
    pub fn vars(&self, role: Role) -> KeyVars {
        let own_service_key = match role.audience {
            "gateway" => Some(&self.gateway),
            "location" => Some(&self.location),
            "messages" => Some(&self.messages),
            "favourites" => Some(&self.favourites),
            _ => None,
        };
        KeyVars {
            user_public: Some(format!("k1:{}", self.user.public)),
            user_signing: role.issues_user_tokens.then(|| wire::encode(&self.user.private)),
            service_public: role.verifies_service_tokens.then(|| self.service_public_list()),
            service_signing: if role.signs_service_tokens {
                own_service_key.map(|k| wire::encode(&k.private))
            } else {
                None
            },
            assertion_public: (role.verifies_assertions || role.signs_assertions)
                .then(|| format!("gw1:{}", self.gateway_assertion.public)),
            assertion_signing: role.signs_assertions.then(|| wire::encode(&self.gateway_assertion.private)),
            attestation_signing: role.signs_attestations.then(|| wire::encode(&self.attestation.private)),
            attestation_public: (role.signs_attestations || role.serves_attestation_key || role.consumes_attestations)
                .then(|| format!("verification:{}", self.attestation.public)),
            ..KeyVars::default()
        }
    }

    pub fn config(&self, role: Role) -> AuthConfig {
        AuthConfig::from_vars(role, &self.vars(role)).expect("valid config")
    }

    pub async fn ctx(&self, role: Role) -> AuthContext {
        AuthContext::with_config(&self.config(role), db().await).expect("valid context")
    }

    /// The authority's context: the only one that can sign user tokens.
    pub async fn issuer(&self) -> AuthContext {
        self.ctx(Role::AUTHORITY).await
    }

    pub fn service_token(&self, name: &str) -> String {
        let key = match name {
            "gateway" => &self.gateway,
            "location" => &self.location,
            "messages" => &self.messages,
            "favourites" => &self.favourites,
            other => panic!("no key for {other}"),
        };
        Signer::<Service>::ed25519(&key.private, name)
            .unwrap()
            .issue(&ServiceClaims::new(name, Duration::from_secs(60)))
            .unwrap()
    }

    pub async fn guest_token(&self, id: &str) -> String {
        self.issuer().await.issue_guest_token(id).unwrap()
    }

    pub async fn user_token(&self, role: &str) -> String {
        self.issuer()
            .await
            .issue_user_token(UserTokenParams {
                sub: "65f000000000000000000001",
                role,
                tier: "regular",
                tv: 3,
                account_type: "user",
                channel: crate::roles::Channel::Web,
                jti: &crate::new_jti().unwrap(),
                ttl_secs: 600,
            })
            .unwrap()
    }
}

pub(crate) fn b64url_decode(s: &str) -> Vec<u8> {
    // tiny base64url decoder (tests only, avoids another dependency)
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let (mut out, mut buf, mut bits) = (Vec::new(), 0u32, 0u32);
    for c in s.bytes() {
        let v = alphabet.iter().position(|&a| a == c).expect("base64url") as u32;
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    out
}
