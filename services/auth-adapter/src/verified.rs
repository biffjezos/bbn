//! One definition of "this account has passed the live human check" (`users.verifiedAt`, set only from a consumed
//! pass). The login rule, the per-request rule and the role assignment rule all use THIS, so they cannot drift.

use mongodb::{
    bson::{doc, oid::ObjectId, Document},
    Database,
};

/// The error code for an account that is not verified (api-user login/use, giving it the api-user role). The camera
/// message at registration is a different case and has its own code.
pub const ACCOUNT_NOT_VERIFIED: &str = "ACCOUNT_NOT_VERIFIED";

/// The filter that matches the account only when it is verified.
pub fn verified_filter(id: ObjectId) -> Document {
    doc! { "_id": id, "verifiedAt": { "$exists": true } }
}

/// Is this account verified? One lookup (`_id` only comes back).
pub async fn is_verified(db: &Database, id: ObjectId) -> Result<bool, mongodb::error::Error> {
    Ok(db.collection::<Document>("users")
        .find_one(verified_filter(id))
        .projection(doc! { "_id": 1 })
        .await?
        .is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_filter_needs_the_stored_verified_date() {
        let id = ObjectId::new();
        let f = verified_filter(id);
        assert_eq!(f.get_object_id("_id").unwrap(), id);
        assert!(f.get_document("verifiedAt").unwrap().get_bool("$exists").unwrap());
        assert_eq!(f.len(), 2);
    }
}
