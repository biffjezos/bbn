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

/// Why a login on the `api` channel is refused.
#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    /// No grant (or not a registered role): `API_ACCESS_REQUIRED`.
    NoGrant,
    /// The grant is held but the account is not verified: `ACCOUNT_NOT_VERIFIED`.
    NotVerified,
}

/// May this account start a session on this channel? The website channel is open to every account (what the account
/// may do is decided elsewhere); the `api` channel needs a registered role, the grant AND the verified date. The ONE
/// rule for login; the per-request rule is [`usable_filter`] (the same two conditions, read from the account).
pub fn channel_login(
    channel: crate::roles::Channel,
    role: &str,
    has_grant: bool,
    verified: bool,
) -> Result<(), Refusal> {
    match channel {
        crate::roles::Channel::Web => Ok(()),
        crate::roles::Channel::Api if !may_be_granted(role) || !has_grant => Err(Refusal::NoGrant),
        crate::roles::Channel::Api if !verified => Err(Refusal::NotVerified),
        crate::roles::Channel::Api => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roles::Channel::{Api, Web};

    #[test]
    fn the_api_channel_needs_a_registered_role_the_grant_and_verification() {
        // (channel, role, grant, verified) -> result
        let cases = [
            (Web, "user", false, false, Ok(())),
            (Web, "admin", false, false, Ok(())),
            (Api, "user", true, true, Ok(())),
            (Api, "admin", true, true, Ok(())),
            (Api, "venue_manager", true, true, Ok(())),
            (Api, "user", false, true, Err(Refusal::NoGrant)),
            (Api, "user", false, false, Err(Refusal::NoGrant)),
            (Api, "user", true, false, Err(Refusal::NotVerified)),
            (Api, "guest", true, true, Err(Refusal::NoGrant)),
            (Api, "", true, true, Err(Refusal::NoGrant)),
            (Api, "root", true, true, Err(Refusal::NoGrant)),
        ];
        for (ch, role, grant, verified, want) in cases {
            assert_eq!(channel_login(ch, role, grant, verified), want, "{ch:?} {role:?} {grant} {verified}");
        }
    }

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
