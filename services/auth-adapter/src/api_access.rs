//! One definition of "this account holds the API grant" (`users.apiAccess`, set only by an admin through
//! `PATCH /api/admin/users/{id}/api-access`). The grant is independent of the role and of the tier: an account may use
//! the API from scripts (the `api` channel) only while it holds the grant AND is verified. The setting rule, the login
//! rule and the per-request rule all use THIS, so they cannot drift.

use mongodb::{
    Database,
    bson::{Document, doc, oid::ObjectId},
};

/// The field on the account document.
pub const FIELD: &str = "apiAccess";

/// The error code for a script login or request from an account without the grant.
pub const API_ACCESS_REQUIRED: &str = "API_ACCESS_REQUIRED";

/// The filter that matches the account only while it holds the grant AND is verified (the verified date is
/// `verified::verified_filter`'s rule, merged here so the two conditions are always asked together).
pub fn usable_filter(id: ObjectId) -> Document {
    let mut f = crate::verified::verified_filter(id);
    f.insert(FIELD, true);
    f
}

/// Does this account hold the grant and is it verified? One lookup (`_id` only comes back).
pub async fn is_usable(db: &Database, id: ObjectId) -> Result<bool, mongodb::error::Error> {
    Ok(db.collection::<Document>("users").find_one(usable_filter(id)).projection(doc! { "_id": 1 }).await?.is_some())
}

/// May an admin SET the grant on an account with this role? Only registered accounts (a guest has none).
pub fn may_be_granted(role: &str) -> bool {
    crate::roles::is_registered(role)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_filter_needs_the_grant_and_the_verified_date_together() {
        let id = ObjectId::new();
        let f = usable_filter(id);
        assert_eq!(f.get_object_id("_id").unwrap(), id);
        assert!(f.get_document("verifiedAt").unwrap().get_bool("$exists").unwrap());
        assert_eq!(f.get_bool(FIELD).unwrap(), true);
        assert_eq!(f.len(), 3);
    }

    #[test]
    fn only_registered_roles_can_be_granted() {
        for r in [crate::roles::USER, crate::roles::ADMIN, crate::roles::VENUE_MANAGER] {
            assert!(may_be_granted(r), "{r}");
        }
        for r in ["guest", "", "root"] {
            assert!(!may_be_granted(r), "{r:?}");
        }
    }
}
