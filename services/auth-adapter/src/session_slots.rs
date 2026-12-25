//! The store behind the session limit: collection `session_slots`, written ONLY by the authority.
//!
//! One document per held session: `_id` = `<account>:<k>` (ONE pool per account, shared by both channels), plus
//! `acct`, `ch` (the channel the session lives on: web or api), `k`, the token id `jti`, the
//! token version `tv`, the issue time `iat` (seconds) and `expiresAt` (a date; a TTL index with 0 s removes the
//! document when it passes). A unique index on `jti` means one token id sits in at most one slot.
//!
//! A login claims a slot in two phases so a crash can never leave a session without a slot or a slot without a
//! session for long: (1) the slot is written PENDING (`expiresAt` = now + [`PENDING_SECS`]), (2) the token is signed,
//! (3) the slot is extended to the token's expiry. If signing fails the slot is released; if extending fails the
//! caller deletes the slot and refuses the login. A pending slot that is never finished simply expires.
//!
//! Races are decided by the database, not by a read: a free slot is claimed by an INSERT (the unique `_id` lets one
//! of two parallel logins win), a dead slot by a conditional replace on `{_id, jti: <the dead occupant>}`.

use std::collections::HashSet;

use mongodb::{
    Database, IndexModel,
    bson::{DateTime, Document, doc},
    error::{ErrorKind, WriteFailure},
    options::IndexOptions,
};

use crate::{
    AuthError,
    roles::Channel,
    slots_plan::{Plan, Slot},
};

const COLLECTION: &str = "account_sessions";
/// How long a claim may stay unfinished (between claiming and the signed token being known).
pub const PENDING_SECS: u64 = 60;

pub fn channel_word(ch: Channel) -> &'static str {
    match ch {
        Channel::Web => "web",
        Channel::Api => "api",
    }
}

pub fn channel_from_word(w: &str) -> Option<Channel> {
    match w {
        "web" => Some(Channel::Web),
        "api" => Some(Channel::Api),
        _ => None,
    }
}

pub fn slot_id(account: &str, k: usize) -> String {
    format!("{account}:{k}")
}

fn at(secs: u64) -> DateTime {
    DateTime::from_millis(i64::try_from(secs).unwrap_or(i64::MAX / 1000).saturating_mul(1000))
}

/// The document of one slot.
pub fn slot_doc(account: &str, ch: Channel, k: usize, jti: &str, tv: u32, iat: u64, expires_at: u64) -> Document {
    doc! {
        "_id": slot_id(account, k),
        "acct": account,
        "ch": channel_word(ch),
        "k": i64::try_from(k).unwrap_or(i64::MAX),
        "jti": jti,
        "tv": i64::from(tv),
        "iat": i64::try_from(iat).unwrap_or(i64::MAX),
        "expiresAt": at(expires_at),
    }
}

/// Read a stored slot back. A document that does not parse is not a slot: `load` leaves it out, so the planner sees
/// its place as free, the INSERT then hits the still-existing `_id` (duplicate key = lost race), and after the retries
/// the login is refused as BUSY, until the damaged document expires (its TTL) or is deleted. It can never grant a
/// place; it can only block its own (fail closed). Only the authority writes these documents.
pub fn parse_slot(d: &Document) -> Option<Slot> {
    Some(Slot {
        k: usize::try_from(d.get_i64("k").ok()?).ok()?,
        ch: channel_from_word(d.get_str("ch").ok()?)?,
        jti: d.get_str("jti").ok()?.to_string(),
        tv: u32::try_from(d.get_i64("tv").ok()?).ok()?,
        iat: u64::try_from(d.get_i64("iat").ok()?).ok()?,
        expires_at: u64::try_from(d.get_datetime("expiresAt").ok()?.timestamp_millis() / 1000).ok()?,
    })
}

/// Admin setting (`meta_settings`, key [`API_TTL_KEY`]): how long a script (api) token lives.
pub const API_TTL_KEY: &str = "jwt_api_ttl_secs";
/// One hour: a script that is used keeps asking for new tokens, one that is forgotten ends by itself.
pub const API_TTL_DEFAULT_SECS: u64 = 3600;
/// Shortest accepted lifetime.
pub const API_TTL_MIN_SECS: u64 = 60;

/// The api token lifetime from the stored setting. A missing value or one below the minimum (zero, negative, odd)
/// falls back to the default; one above the library's maximum is cut to it. The ONE rule: the authority applies it
/// when it issues, the admin route applies the same bounds when it saves.
pub fn api_ttl_secs(stored: Option<i64>) -> u64 {
    match stored.map(u64::try_from) {
        Some(Ok(v)) if v >= API_TTL_MIN_SECS => v.min(crate::MAX_USER_TOKEN_TTL_SECS),
        _ => API_TTL_DEFAULT_SECS,
    }
}

/// The value of a stored setting document as a whole number (the driver gives i32 or i64 depending on how it was
/// written).
pub fn setting_value(d: &Document) -> Option<i64> {
    d.get_i64("value").ok().or_else(|| d.get_i32("value").ok().map(i64::from))
}

/// The website token lifetime setting (`meta_settings`, key [`USER_TTL_KEY`]) and its default: 24 hours.
pub const USER_TTL_KEY: &str = "jwt_user_ttl_secs";
pub const USER_TTL_DEFAULT_SECS: u64 = 86_400;

/// The website token lifetime from the stored setting: any positive whole number (cut to the library maximum); a
/// missing, zero, negative or unusable value is the default. (Before, a negative value wrapped to a huge number.)
pub fn user_ttl_secs(stored: Option<i64>) -> u64 {
    match stored.map(u64::try_from) {
        Some(Ok(v)) if v >= 1 => v.min(crate::MAX_USER_TOKEN_TTL_SECS),
        _ => USER_TTL_DEFAULT_SECS,
    }
}

/// One refresh of a cached lifetime setting. `read` is the answer of the database lookup:
/// - the document is there: its value under `rule` (an unusable value is that rule's default);
/// - the document is truly absent: the rule's default (`rule(None)`);
/// - the READ FAILED: the value that was in force before (`default` only when there was none, i.e. at start).
///
/// So a database hiccup never silently changes a lifetime an admin set (in particular never to a longer one). The
/// website and the script lifetime both use this ONE function.
fn ttl_after_read<E>(
    previous: Option<u64>,
    default: u64,
    rule: fn(Option<i64>) -> u64,
    read: Result<Option<Document>, E>,
) -> u64 {
    match read {
        Ok(found) => rule(found.as_ref().and_then(setting_value)),
        Err(_) => previous.unwrap_or(default),
    }
}

/// The script (api) token lifetime after one refresh (see `ttl_after_read`).
pub fn api_ttl_after_read<E>(previous: Option<u64>, read: Result<Option<Document>, E>) -> u64 {
    ttl_after_read(previous, API_TTL_DEFAULT_SECS, api_ttl_secs, read)
}

/// The website token lifetime after one refresh (see `ttl_after_read`).
pub fn user_ttl_after_read<E>(previous: Option<u64>, read: Result<Option<Document>, E>) -> u64 {
    ttl_after_read(previous, USER_TTL_DEFAULT_SECS, user_ttl_secs, read)
}

/// What came of one attempt to take a slot.
#[derive(Debug, PartialEq, Eq)]
pub enum Claim {
    /// The slot is ours (pending).
    Won,
    /// Someone else took the slot first: plan again.
    Lost,
}

fn is_duplicate_key(e: &mongodb::error::Error) -> bool {
    matches!(&*e.kind, ErrorKind::Write(WriteFailure::WriteError(w)) if w.code == 11000)
}

pub struct SessionSlots {
    db: Database,
}

impl SessionSlots {
    pub fn new(db: Database) -> Self {
        Self { db }
    }

    fn col(&self) -> mongodb::Collection<Document> {
        self.db.collection::<Document>(COLLECTION)
    }

    /// TTL on `expiresAt`, unique `jti`, and a lookup by account. Call once at start.
    pub async fn ensure_indexes(&self) -> Result<(), String> {
        let ttl = IndexOptions::builder().expire_after(std::time::Duration::from_secs(0)).build();
        let uniq = IndexOptions::builder().unique(true).build();
        for (keys, opts) in
            [(doc! { "expiresAt": 1 }, Some(ttl)), (doc! { "jti": 1 }, Some(uniq)), (doc! { "acct": 1 }, None)]
        {
            let m = IndexModel::builder().keys(keys).options(opts).build();
            self.col().create_index(m).await.map_err(|e| format!("session_slots index: {e}"))?;
        }
        Ok(())
    }

    /// The slots an account holds, on either channel (unparsable documents are left out).
    pub async fn load(&self, account: &str) -> Result<Vec<Slot>, AuthError> {
        use futures_util::TryStreamExt;
        let docs: Vec<Document> = self
            .col()
            .find(doc! { "acct": account })
            .await
            .map_err(AuthError::internal)?
            .try_collect()
            .await
            .map_err(AuthError::internal)?;
        Ok(docs.iter().filter_map(parse_slot).collect())
    }

    /// When the session with this token id stops counting (its slot's expiry, moved forward by reauth), or `None`
    /// when no live slot holds it (never opened, released, expired).
    pub async fn expiry_of(&self, jti: &str, now: u64) -> Result<Option<u64>, AuthError> {
        let found = self
            .col()
            .find_one(doc! { "jti": jti, "expiresAt": { "$gt": at(now) } })
            .projection(doc! { "expiresAt": 1 })
            .await
            .map_err(AuthError::internal)?;
        Ok(found
            .and_then(|d| d.get_datetime("expiresAt").ok().copied())
            .and_then(|d| u64::try_from(d.timestamp_millis() / 1000).ok()))
    }

    /// Which of these token ids are marked revoked (anything but `locked` counts as revoked, as everywhere else).
    pub async fn revoked_among(&self, jtis: &[String]) -> Result<HashSet<String>, AuthError> {
        use futures_util::TryStreamExt;
        if jtis.is_empty() {
            return Ok(HashSet::new());
        }
        let docs: Vec<Document> = self
            .db
            .collection::<Document>("session_states")
            .find(doc! { "_id": { "$in": jtis }, "state": { "$ne": "locked" } })
            .projection(doc! { "_id": 1 })
            .await
            .map_err(AuthError::internal)?
            .try_collect()
            .await
            .map_err(AuthError::internal)?;
        Ok(docs.iter().filter_map(|d| d.get_str("_id").ok().map(str::to_string)).collect())
    }

    /// Phase 1: take the slot the plan chose, pending. `Lost` = the database says someone else got there first.
    #[expect(clippy::too_many_arguments, reason = "the fields of one slot document; this code moves to hmmly-security")]
    pub async fn claim_pending(
        &self,
        account: &str,
        ch: Channel,
        take: &Plan,
        jti: &str,
        tv: u32,
        iat: u64,
        now: u64,
    ) -> Result<Claim, AuthError> {
        let Plan::Take { k, occupant } = take else {
            return Err(AuthError::internal("claim without a free slot"));
        };
        let new = slot_doc(account, ch, *k, jti, tv, iat, now.saturating_add(PENDING_SECS));
        match occupant {
            None => match self.col().insert_one(new).await {
                Ok(_) => Ok(Claim::Won),
                Err(e) if is_duplicate_key(&e) => Ok(Claim::Lost),
                Err(e) => Err(AuthError::internal(e)),
            },
            Some(old) => {
                let filter = doc! { "_id": slot_id(account, *k), "jti": old };
                match self.col().replace_one(filter, new).await {
                    Ok(r) if r.matched_count == 1 => Ok(Claim::Won),
                    Ok(_) => Ok(Claim::Lost),
                    Err(e) if is_duplicate_key(&e) => Ok(Claim::Lost),
                    Err(e) => Err(AuthError::internal(e)),
                }
            }
        }
    }

    /// Phase 3: the token is signed, so the slot holds until the token's expiry. `Err` when the slot is no longer
    /// ours (the caller then releases it and refuses the login). Found by token id (unique).
    pub async fn extend(&self, jti: &str, expires_at: u64) -> Result<(), AuthError> {
        let r = self
            .col()
            .update_one(doc! { "jti": jti }, doc! { "$set": { "expiresAt": at(expires_at) } })
            .await
            .map_err(AuthError::internal)?;
        if r.matched_count == 1 { Ok(()) } else { Err(AuthError::internal("the session slot was lost")) }
    }

    /// Reauth: the same session lives on, so its slot may only move FORWARD (never shorten a live session).
    pub async fn extend_forward(&self, jti: &str, expires_at: u64) -> Result<(), AuthError> {
        self.col()
            .update_one(
                doc! { "jti": jti, "expiresAt": { "$lt": at(expires_at) } },
                doc! { "$set": { "expiresAt": at(expires_at) } },
            )
            .await
            .map(|_| ())
            .map_err(AuthError::internal)
    }

    /// Give a slot back (signing failed, logout): only if the token id still matches.
    pub async fn release(&self, jti: &str) -> Result<(), AuthError> {
        self.col().delete_one(doc! { "jti": jti }).await.map(|_| ()).map_err(AuthError::internal)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_slot_id_names_account_and_place_but_not_the_channel() {
        assert_eq!(slot_id("abc", 0), "abc:0");
        assert_eq!(slot_id("abc", 2), "abc:2");
    }

    #[test]
    fn a_slot_document_round_trips() {
        let d = slot_doc("acct", Channel::Api, 1, "jti-1", 7, 1000, 5000);
        assert_eq!(d.get_str("_id").unwrap(), "acct:1");
        assert_eq!(d.get_str("ch").unwrap(), "api");
        let s = parse_slot(&d).unwrap();
        assert_eq!(s, Slot { k: 1, ch: Channel::Api, jti: "jti-1".into(), tv: 7, iat: 1000, expires_at: 5000 });
        let w = parse_slot(&slot_doc("acct", Channel::Web, 0, "j", 1, 1, 2)).unwrap();
        assert_eq!(w.ch, Channel::Web);
    }

    #[test]
    fn a_damaged_document_is_not_a_slot() {
        let mut d = slot_doc("a", Channel::Web, 0, "j", 1, 1, 100);
        d.remove("jti");
        assert!(parse_slot(&d).is_none());
        let mut d = slot_doc("a", Channel::Web, 0, "j", 1, 1, 100);
        d.insert("tv", -1_i64);
        assert!(parse_slot(&d).is_none(), "a negative token version is not a version");
        let mut d = slot_doc("a", Channel::Web, 0, "j", 1, 1, 100);
        d.insert("expiresAt", "tomorrow");
        assert!(parse_slot(&d).is_none());
        for bad in ["", "API", "script", "web "] {
            let mut d = slot_doc("a", Channel::Web, 0, "j", 1, 1, 100);
            d.insert("ch", bad);
            assert!(parse_slot(&d).is_none(), "a slot of channel {bad:?} is not a slot (fail closed)");
        }
    }

    #[test]
    fn the_api_lifetime_is_the_setting_within_bounds_and_the_default_otherwise() {
        assert_eq!(api_ttl_secs(None), 3600);
        assert_eq!(api_ttl_secs(Some(7200)), 7200);
        assert_eq!(api_ttl_secs(Some(60)), 60);
        for bad in [59, 0, -1, i64::MIN] {
            assert_eq!(api_ttl_secs(Some(bad)), 3600, "{bad} is not accepted");
        }
        assert_eq!(api_ttl_secs(Some(i64::MAX)), crate::MAX_USER_TOKEN_TTL_SECS, "too long is cut to the maximum");
    }

    #[test]
    fn a_failed_read_keeps_the_lifetime_in_force_and_never_falls_to_the_default() {
        let doc300 = || Ok::<_, ()>(Some(doc! { "key": API_TTL_KEY, "value": 300_i64 }));
        assert_eq!(api_ttl_after_read(None, doc300()), 300, "a stored value is used");
        // The error path keeps what was in force (an admin set 300; a hiccup must not give 3600).
        assert_eq!(api_ttl_after_read(Some(300), Err::<Option<Document>, _>("db down")), 300);
        assert_eq!(api_ttl_after_read(Some(60), Err::<Option<Document>, _>("db down")), 60);
        // A successful read always wins over the value in force: an admin who lowers the lifetime gets the lower one.
        assert_eq!(api_ttl_after_read(Some(3600), Ok::<_, ()>(Some(doc! { "value": 120_i64 }))), 120);
        // At start there is nothing before: the default.
        assert_eq!(api_ttl_after_read(None, Err::<Option<Document>, _>("db down")), API_TTL_DEFAULT_SECS);
        // A truly absent document is the default, whatever was in force (the admin removed the setting).
        assert_eq!(api_ttl_after_read(Some(300), Ok::<_, ()>(None)), API_TTL_DEFAULT_SECS);
        // An unusable stored value is the default (the bounds rule).
        assert_eq!(api_ttl_after_read(Some(300), Ok::<_, ()>(Some(doc! { "value": 5_i64 }))), API_TTL_DEFAULT_SECS);
    }

    #[test]
    fn the_website_lifetime_is_any_positive_value_and_the_default_otherwise() {
        assert_eq!(user_ttl_secs(None), 86_400);
        assert_eq!(user_ttl_secs(Some(1)), 1);
        assert_eq!(user_ttl_secs(Some(600)), 600);
        for bad in [0, -1, i64::MIN] {
            assert_eq!(user_ttl_secs(Some(bad)), 86_400, "{bad} is not accepted (a negative one must not wrap)");
        }
        assert_eq!(user_ttl_secs(Some(i64::MAX)), crate::MAX_USER_TOKEN_TTL_SECS);
    }

    #[test]
    fn a_failed_read_of_the_website_lifetime_keeps_the_value_in_force() {
        let doc = |v: i64| Ok::<_, ()>(Some(doc! { "key": USER_TTL_KEY, "value": v }));
        assert_eq!(user_ttl_after_read(None, doc(600)), 600, "a stored value is used");
        assert_eq!(user_ttl_after_read(Some(3600), doc(600)), 600, "a lowered setting wins");
        assert_eq!(user_ttl_after_read(Some(600), Err::<Option<Document>, _>("db down")), 600);
        assert_eq!(user_ttl_after_read(None, Err::<Option<Document>, _>("db down")), USER_TTL_DEFAULT_SECS);
        assert_eq!(user_ttl_after_read(Some(600), Ok::<_, ()>(None)), USER_TTL_DEFAULT_SECS, "truly absent");
        assert_eq!(user_ttl_after_read(Some(600), doc(-5)), USER_TTL_DEFAULT_SECS, "unusable value");
        // an i32-typed value (how some drivers and the shell write numbers) is read, not silently defaulted
        assert_eq!(user_ttl_after_read(Some(600), Ok::<_, ()>(Some(doc! { "value": 900_i32 }))), 900);
    }

    #[test]
    fn a_setting_value_may_be_stored_as_either_integer_width() {
        assert_eq!(setting_value(&doc! { "value": 5_i64 }), Some(5));
        assert_eq!(setting_value(&doc! { "value": 5_i32 }), Some(5));
        assert_eq!(setting_value(&doc! { "value": "5" }), None);
        assert_eq!(setting_value(&doc! {}), None);
    }

    #[test]
    fn the_pool_is_read_per_account_across_both_channels() {
        // The query itself runs only against MongoDB, so its text is pinned: `load` asks by account alone (a filter
        // by channel would let a website session and a script session each hold a place), and the slot id has no
        // channel in it.
        let src: String = include_str!("session_slots.rs").split_whitespace().collect();
        let prod = &src[..src.find(&["#[cfg(", "test)]"].concat()).unwrap()];
        assert!(prod.contains(&[".find(doc!{\"acct\":account", "})"].concat()), "load asks by account alone");
        assert!(!prod.contains(&[".find(doc!{\"acct\":account", ","].concat()), "no further filter in load");
        assert!(prod.contains(&["format!(\"{account}:{", "k}\")"].concat()), "the slot id has no channel");
    }

    #[test]
    fn the_pending_claim_is_short() {
        const { assert!(PENDING_SECS <= 60) };
    }
}
