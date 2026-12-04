//! One definition of "this account has passed the live human check" (`users.verifiedAt`, set only from a consumed
//! pass). The login rule, the per-request rule and the role assignment rule all use THIS, so they cannot drift.

use mongodb::{
    Database,
    bson::{Document, doc, oid::ObjectId},
};

/// The error code for an account that is not verified (a script login/use, giving the API grant). The camera
/// message at registration is a different case and has its own code.
pub const ACCOUNT_NOT_VERIFIED: &str = "ACCOUNT_NOT_VERIFIED";

/// The filter that matches the account only when it is verified.
///
/// The stored value must be a real DATE (`$type`): a field that merely exists (null, a string, any other type) does
/// not make an account verified. [`is_set`] and [`is_set_in`] are the same rule for a value already in hand.
pub fn verified_filter(id: ObjectId) -> Document {
    doc! { "_id": id, "verifiedAt": { "$type": "date" } }
}

/// Is this stored `verifiedAt` a date? (The one reading of the field for code that already holds the value.)
pub fn is_set(verified_at: &Option<mongodb::bson::DateTime>) -> bool {
    verified_at.is_some()
}

/// The same rule for a raw stored value (for a struct that reads the field as `Bson`): present AND a date.
pub fn is_set_value(value: Option<&mongodb::bson::Bson>) -> bool {
    matches!(value, Some(mongodb::bson::Bson::DateTime(_)))
}

/// The same rule for a whole user document: `verifiedAt` is present AND a date.
pub fn is_set_in(user: &Document) -> bool {
    is_set_value(user.get("verifiedAt"))
}

/// Is this account verified? One lookup (`_id` only comes back).
pub async fn is_verified(db: &Database, id: ObjectId) -> Result<bool, mongodb::error::Error> {
    Ok(db.collection::<Document>("users").find_one(verified_filter(id)).projection(doc! { "_id": 1 }).await?.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_filter_needs_the_stored_verified_date() {
        let id = ObjectId::new();
        let f = verified_filter(id);
        assert_eq!(f.get_object_id("_id").unwrap(), id);
        assert_eq!(f.get_document("verifiedAt").unwrap().get_str("$type").unwrap(), "date");
        assert!(f.get_document("verifiedAt").unwrap().get("$exists").is_none(), "existing is not enough");
        assert_eq!(f.len(), 2);
    }

    #[test]
    fn only_a_date_counts_as_verified() {
        let now = mongodb::bson::DateTime::now();
        assert!(is_set(&Some(now)) && !is_set(&None));
        assert!(is_set_in(&doc! { "verifiedAt": now }));
        for not_a_date in [
            mongodb::bson::Bson::Null,
            mongodb::bson::Bson::String("2026-12-04".into()),
            mongodb::bson::Bson::Boolean(true),
            mongodb::bson::Bson::Int64(1),
        ] {
            assert!(!is_set_in(&doc! { "verifiedAt": not_a_date.clone() }), "{not_a_date:?}");
        }
        assert!(!is_set_in(&doc! {}));
        assert!(is_set_value(Some(&mongodb::bson::Bson::DateTime(now))) && !is_set_value(None));
        assert!(!is_set_value(Some(&mongodb::bson::Bson::String("x".into()))));
    }
}
