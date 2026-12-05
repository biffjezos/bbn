//! Who is online: ONE source of truth for every service.
//!
//! An account is online when it was active (any request, on any channel) within [`ACTIVE_WINDOW_SECS`]. Where the
//! account is (its location) is another thing and plays no part here. The authority-service is the only writer of
//! the `activity` collection (one document per account); every other service only reads it through this module.
//! Venues are always online (they have a fixed place and no session).

use std::collections::HashSet;

use mongodb::{
    Database, IndexModel,
    bson::{DateTime, Document, doc},
    options::IndexOptions,
};

/// The collection holding one `{ userId, at }` document per active account.
pub const COLLECTION: &str = "activity";
/// An account counts as online for this long after its last activity.
pub const ACTIVE_WINDOW_SECS: i64 = 300;
/// Documents older than this are removed by the database (the window is much shorter; this only keeps it small).
pub const KEEP_SECS: u64 = 3600;

/// The oldest activity time that still counts as online, in milliseconds since the epoch.
pub fn cutoff_millis(now_millis: i64) -> i64 {
    now_millis - ACTIVE_WINDOW_SECS * 1000
}

fn now_millis() -> i64 {
    DateTime::now().timestamp_millis()
}

/// Which of `ids` (account ids as hex strings) were active within the window. A database error reads as "nobody":
/// the lists then show people offline, never the other way round.
pub async fn active_ids(db: &Database, ids: &[String]) -> HashSet<String> {
    use futures_util::TryStreamExt;
    if ids.is_empty() {
        return HashSet::new();
    }
    let filter = doc! { "userId": { "$in": ids }, "at": { "$gt": DateTime::from_millis(cutoff_millis(now_millis())) } };
    let Ok(cursor) = db.collection::<Document>(COLLECTION).find(filter).projection(doc! { "userId": 1 }).await else {
        return HashSet::new();
    };
    let docs: Vec<Document> = cursor.try_collect().await.unwrap_or_default();
    docs.iter().filter_map(|d| d.get_str("userId").ok().map(String::from)).collect()
}

/// The one rule: a venue is always online, the caller is online (the request proves it), anyone else must be active.
pub fn is_online(account_type: &str, uid: &str, caller: &str, active: &HashSet<String>) -> bool {
    account_type == "venue" || uid == caller || active.contains(uid)
}

/// Unique id per account (the writer upserts on it) and a TTL on the time. Idempotent; the authority runs it at start.
pub async fn ensure_indexes(db: &Database) -> Result<(), mongodb::error::Error> {
    let col = db.collection::<Document>(COLLECTION);
    let unique =
        IndexModel::builder().keys(doc! { "userId": 1 }).options(IndexOptions::builder().unique(true).build()).build();
    col.create_index(unique).await?;
    let ttl = IndexModel::builder()
        .keys(doc! { "at": 1 })
        .options(IndexOptions::builder().expire_after(std::time::Duration::from_secs(KEEP_SECS)).build())
        .build();
    col.create_index(ttl).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_is_five_minutes_and_the_cutoff_follows_it() {
        assert_eq!(ACTIVE_WINDOW_SECS, 300);
        assert_eq!(cutoff_millis(1_000_000), 700_000);
        assert!(KEEP_SECS as i64 > ACTIVE_WINDOW_SECS);
    }

    #[test]
    fn venues_and_the_caller_are_online_everyone_else_needs_activity() {
        let active: HashSet<String> = ["a".to_string()].into();
        assert!(is_online("venue", "v", "me", &active));
        assert!(is_online("user", "me", "me", &active));
        assert!(is_online("user", "a", "me", &active));
        assert!(!is_online("user", "b", "me", &active));
    }
}
