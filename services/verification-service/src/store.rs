//! Where the sealed headshot lives: ONE ciphertext per account, nothing else.
//!
//! The service never sees a headshot in the clear after the check: the browser seals it to a key derived from the
//! owner's own account key (hmmly-keys, label `headshot/v1`), so what is stored here can only be opened by the
//! owner. The collection is in its OWN database (`VERIFICATION_MONGO_URI`), apart from the account data, so it can
//! be moved to a better protected database by changing one variable. When an account is deleted its wrapped key
//! goes with it, which makes any ciphertext left behind permanently unreadable.
//!
//! The library defines the contract (`HeadshotStore`, `SealedHeadshot`); this is its MongoDB implementation.

use hmmly_verification_core::store::{Headshot, HeadshotStore, SealedHeadshot, StoreError};
use mongodb::{
    Collection,
    bson::{Binary, DateTime, Document, doc, spec::BinarySubtype},
};

const COLLECTION: &str = "headshots";

pub struct MongoStore {
    coll: Collection<Document>,
}

impl MongoStore {
    pub async fn connect(uri: &str, db_name: &str) -> Result<Self, String> {
        let client = mongodb::Client::with_uri_str(uri).await.map_err(|e| format!("VERIFICATION_MONGO_URI: {e}"))?;
        // `_id` is the account id: one headshot per account, enforced by the database itself.
        Ok(Self { coll: client.database(db_name).collection::<Document>(COLLECTION) })
    }
}

/// The stored document (pure, so its shape is tested without a database).
pub fn to_document(account: &str, sealed: SealedHeadshot, now_ms: i64) -> Document {
    doc! {
        "_id": account,
        "sealed": Binary { subtype: BinarySubtype::Generic, bytes: sealed.into_bytes() },
        "createdAt": DateTime::from_millis(now_ms),
        "v": 1,
    }
}

/// Back from a stored document; a damaged record is an error, never a headshot.
pub fn from_document(d: &Document) -> Result<Headshot, StoreError> {
    let bytes = d.get_binary_generic("sealed").map_err(|_| StoreError)?.clone();
    let sealed = SealedHeadshot::from_bytes(bytes).map_err(|_| StoreError)?;
    let created_ms = d.get_datetime("createdAt").map(|t| t.timestamp_millis()).unwrap_or(0);
    Ok(Headshot { sealed, created_ms })
}

impl HeadshotStore for MongoStore {
    async fn put(&self, account: &str, sealed: SealedHeadshot, now_ms: i64) -> Result<(), StoreError> {
        self.coll
            .replace_one(doc! { "_id": account }, to_document(account, sealed, now_ms))
            .upsert(true)
            .await
            .map(|_| ())
            .map_err(|_| StoreError)
    }

    async fn get(&self, account: &str) -> Result<Option<Headshot>, StoreError> {
        match self.coll.find_one(doc! { "_id": account }).await.map_err(|_| StoreError)? {
            Some(d) => from_document(&d).map(Some),
            None => Ok(None),
        }
    }

    async fn delete(&self, account: &str) -> Result<bool, StoreError> {
        self.coll.delete_one(doc! { "_id": account }).await.map(|r| r.deleted_count > 0).map_err(|_| StoreError)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sealed(len: usize) -> SealedHeadshot {
        let mut b = vec![7u8; len];
        b[0] = 0x01;
        SealedHeadshot::from_bytes(b).unwrap()
    }

    #[test]
    fn a_document_round_trips_and_is_keyed_by_the_account() {
        let d = to_document("acct-1", sealed(500), 1_700_000_000_123);
        assert_eq!(d.get_str("_id").unwrap(), "acct-1");
        let h = from_document(&d).unwrap();
        assert_eq!((h.sealed.as_bytes().len(), h.created_ms), (500, 1_700_000_000_123));
        assert_eq!(h.sealed, sealed(500));
    }

    #[test]
    fn a_damaged_record_is_an_error_and_never_a_headshot() {
        // plain bytes (not a sealed box), a missing field, a wrong type
        let plain = doc! { "_id": "a", "sealed": Binary { subtype: BinarySubtype::Generic, bytes: vec![0xff; 300] }, "createdAt": DateTime::now() };
        assert_eq!(from_document(&plain), Err(StoreError));
        assert_eq!(from_document(&doc! { "_id": "a" }), Err(StoreError));
        assert_eq!(from_document(&doc! { "_id": "a", "sealed": "text" }), Err(StoreError));
    }
}
