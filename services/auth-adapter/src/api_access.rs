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

/// When the grant was last SET (false to true; a repeated `true` never moves it). An api token issued before this
/// moment is not valid, so clearing the grant and setting it again does not revive tokens from the earlier grant.
pub const GRANTED_AT_FIELD: &str = "apiGrantedAt";

/// The error code for a script login or request from an account without the grant.
pub const API_ACCESS_REQUIRED: &str = "API_ACCESS_REQUIRED";

/// The filter that matches the account only while it holds the grant AND is verified (the verified date is
/// `verified::verified_filter`'s rule, merged here so the two conditions are always asked together).
pub fn usable_filter(id: ObjectId) -> Document {
    let mut f = crate::verified::verified_filter(id);
    f.insert(FIELD, true);
    f
}

/// Was a token issued (`iat`, whole seconds) at or after the moment the grant was last set (`apiGrantedAt`,
/// milliseconds)? The grant moment is cut to whole seconds, so a token issued in the same second as the grant counts.
/// A missing moment counts as "no" (fail closed). Residual (accepted): the grant moment comes from the database clock
/// (`$$NOW`) and `iat` from the authority's clock, so a skew of a few seconds can refuse a fresh token (a new login
/// fixes it) or accept a token issued within that skew just BEFORE a re-grant.
pub fn issued_since_grant(iat_secs: u64, granted_at_ms: Option<i64>) -> bool {
    match granted_at_ms {
        Some(ms) => i64::try_from(iat_secs).is_ok_and(|iat| iat >= ms.div_euclid(1000)),
        None => false,
    }
}

/// Does this account hold the grant, is it verified, and was this token issued under the CURRENT grant? One lookup.
pub async fn is_usable(db: &Database, id: ObjectId, iat_secs: u64) -> Result<bool, mongodb::error::Error> {
    let found =
        db.collection::<Document>("users").find_one(usable_filter(id)).projection(doc! { GRANTED_AT_FIELD: 1 }).await?;
    Ok(found.is_some_and(|d| {
        issued_since_grant(iat_secs, d.get_datetime(GRANTED_AT_FIELD).ok().map(|t| t.timestamp_millis()))
    }))
}

/// The update that SETS the grant: `apiGrantedAt` is stamped on the false-to-true transition and kept on a repeated
/// `true` (an aggregation-pipeline update, so the old value is read and written in one atomic step).
pub fn set_grant_pipeline() -> Vec<Document> {
    vec![doc! { "$set": {
        FIELD: true,
        GRANTED_AT_FIELD: { "$cond": [
            { "$eq": [format!("${FIELD}"), true] },
            { "$ifNull": [format!("${GRANTED_AT_FIELD}"), "$$NOW"] },
            "$$NOW",
        ] },
    } }]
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
        assert_eq!(f.get_document("verifiedAt").unwrap().get_str("$type").unwrap(), "date");
        assert_eq!(f.get_bool(FIELD).unwrap(), true);
        assert_eq!(f.len(), 3);
    }

    #[test]
    fn a_token_from_before_the_current_grant_is_refused() {
        // grant set at 1000.900 s: a token issued in second 1000 counts, 999 does not, missing moment never
        assert!(issued_since_grant(1000, Some(1_000_900)));
        assert!(issued_since_grant(1001, Some(1_000_900)));
        assert!(!issued_since_grant(999, Some(1_000_900)));
        assert!(!issued_since_grant(u64::MAX, None));
        // set, clear, set again: the second grant moment is later, so the token of the first grant is refused
        let (first_grant, second_grant, old_token_iat) = (10_000_i64, 50_000_i64, 20);
        assert!(issued_since_grant(old_token_iat, Some(first_grant)));
        assert!(!issued_since_grant(old_token_iat, Some(second_grant)));
    }

    #[test]
    fn setting_stamps_the_moment_only_on_a_real_transition() {
        let p = set_grant_pipeline();
        assert_eq!(p.len(), 1);
        let set = p[0].get_document("$set").unwrap();
        assert!(set.get_bool(FIELD).unwrap());
        let cond = set.get_document(GRANTED_AT_FIELD).unwrap().get_array("$cond").unwrap();
        assert_eq!(cond.len(), 3);
        // when apiAccess is already true the old moment is kept ($ifNull only fills a missing one); else now
        assert_eq!(cond[0].as_document().unwrap().get_array("$eq").unwrap()[0].as_str(), Some("$apiAccess"));
        assert!(cond[1].as_document().unwrap().contains_key("$ifNull"));
        assert_eq!(cond[2].as_str(), Some("$$NOW"));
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
