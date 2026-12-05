//! bbn's OPAQUE integration: the MongoDB credential store and a small facade over the library's
//! server so the services never see library types.
//!
//! Contract that must never change (existing accounts depend on it):
//! * the credential identifier is the stored `users.emailHash`
//!   (`hex(HMAC-SHA256(EMAIL_PEPPER, client prehash))`),
//! * the OPAQUE record is `users.opaqueRecord` (binary),
//! * the server setup is the base64 `OPAQUE_SERVER_SETUP`.

use hmmly_auth_opaque::{
    Credential, CredentialStore, HmacPepper, Identifier, IdentifierDeriver, Lockouts, MemoryAttempts, MemorySessions,
    OpaqueServer,
};
use mongodb::{
    Database,
    bson::{Bson, Document, doc, oid::ObjectId},
};

use crate::AuthError;

pub use hmmly_auth_opaque::{LoginChallenge, PasswordChallenge};

/// Generate a fresh server setup, base64 encoded (what `OPAQUE_SERVER_SETUP` holds).
pub fn new_opaque_setup_b64() -> String {
    hmmly_auth_opaque::wire::encode(hmmly_auth_opaque::new_setup())
}

/// Credentials from the `users` collection.
pub struct MongoCredentials {
    db: Database,
}

impl MongoCredentials {
    async fn find(&self, filter: Document) -> Result<Option<Credential>, AuthError> {
        let found = self
            .db
            .collection::<Document>("users")
            .find_one(filter)
            .projection(doc! { "emailHash": 1, "opaqueRecord": 1 })
            .await
            .map_err(AuthError::internal)?;
        let Some(d) = found else { return Ok(None) };
        let (Ok(id), Ok(hash), Some(Bson::Binary(record))) =
            (d.get_object_id("_id"), d.get_str("emailHash"), d.get("opaqueRecord"))
        else {
            // An account without an OPAQUE record or identifier has no credential.
            return Ok(None);
        };
        Ok(Some(Credential {
            account: id.to_hex(),
            identifier: Identifier::from_stored(hash.as_bytes()),
            record: record.bytes.clone(),
        }))
    }
}

impl CredentialStore for MongoCredentials {
    async fn by_identifier(&self, identifier: &Identifier) -> Result<Option<Credential>, AuthError> {
        // The identifier is lowercase hex (ASCII); anything else cannot match a stored emailHash.
        let Ok(hash) = std::str::from_utf8(identifier.as_bytes()) else { return Ok(None) };
        self.find(doc! { "emailHash": hash }).await
    }

    async fn by_account(&self, account: &str) -> Result<Option<Credential>, AuthError> {
        let Ok(oid) = ObjectId::parse_str(account) else { return Ok(None) };
        self.find(doc! { "_id": oid }).await
    }
}

/// The OPAQUE server of a service. State (login and password-change sessions, failure counters)
/// lives in memory, so run ONE replica of a service that holds one of these.
pub struct BbnOpaque {
    server: OpaqueServer<MongoCredentials, MemorySessions, MemoryAttempts>,
    pepper: Option<HmacPepper>,
}

impl BbnOpaque {
    /// For services that register and log in accounts: needs the email pepper.
    pub fn with_pepper(setup_b64: &str, email_pepper: &str, db: Database) -> Result<Self, AuthError> {
        let pepper = HmacPepper::new(email_pepper.as_bytes())?;
        Self::build(setup_b64, Some(pepper), db)
    }

    /// For services that only handle accounts that already exist (password change): the stored
    /// identifier is used, so no pepper is needed.
    pub fn for_existing_accounts(setup_b64: &str, db: Database) -> Result<Self, AuthError> {
        Self::build(setup_b64, None, db)
    }

    fn build(setup_b64: &str, pepper: Option<HmacPepper>, db: Database) -> Result<Self, AuthError> {
        let setup = hmmly_auth_opaque::wire::decode(setup_b64)
            .map_err(|_| AuthError::internal("OPAQUE_SERVER_SETUP is not valid base64"))?;
        let server = OpaqueServer::new(
            &setup,
            MongoCredentials { db },
            MemorySessions::default(),
            MemoryAttempts::default(),
            Lockouts::default(),
        )?;
        Ok(Self { server, pepper })
    }

    fn identifier(&self, client_prehash: &str) -> Result<Identifier, AuthError> {
        let pepper = self.pepper.as_ref().ok_or_else(|| AuthError::internal("this OPAQUE server has no pepper"))?;
        Ok(pepper.derive(client_prehash))
    }

    /// The value stored as `users.emailHash` for this client prehash.
    pub fn stored_identifier(&self, client_prehash: &str) -> Result<String, AuthError> {
        let id = self.identifier(client_prehash)?;
        String::from_utf8(id.as_bytes().to_vec()).map_err(AuthError::internal)
    }

    pub fn register_start(&self, client_prehash: &str, request: &str) -> Result<String, AuthError> {
        self.server.register_start(&self.identifier(client_prehash)?, request)
    }

    /// The record to store as `users.opaqueRecord`.
    pub fn register_finish(&self, upload: &str) -> Result<Vec<u8>, AuthError> {
        self.server.register_finish(upload)
    }

    pub async fn login_start(&self, client_prehash: &str, request: &str) -> Result<LoginChallenge, AuthError> {
        self.server.login_start(&self.identifier(client_prehash)?, request).await
    }

    /// The account id (hex ObjectId) once the proof verifies.
    pub async fn login_finish(&self, state_token: &str, finalization: &str) -> Result<String, AuthError> {
        self.server.login_finish(state_token, finalization).await
    }

    /// Re-authentication of an existing session: the account comes from the verified session, never from the client.
    pub async fn reauth_start(&self, account: &str, request: &str) -> Result<LoginChallenge, AuthError> {
        self.server.reauth_start(account, request).await
    }

    /// The library's proof of re-authentication, only if the password of that account was proven again.
    pub async fn reauth_finish(
        &self,
        account: &str,
        state_token: &str,
        finalization: &str,
    ) -> Result<hmmly_auth_core::Reauthenticated, AuthError> {
        self.server.reauth_finish(account, state_token, finalization).await
    }

    pub async fn change_password_start(
        &self,
        account: &str,
        credential_request: &str,
        registration_request: &str,
    ) -> Result<PasswordChallenge, AuthError> {
        self.server.change_password_start(account, credential_request, registration_request).await
    }

    /// The new record to store as `users.opaqueRecord`, only if the current password was proven.
    pub async fn change_password_finish(
        &self,
        account: &str,
        state_token: &str,
        finalization: &str,
        upload: &str,
    ) -> Result<Vec<u8>, AuthError> {
        self.server.change_password_finish(account, state_token, finalization, upload).await
    }
}
