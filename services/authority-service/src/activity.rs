//! The authority is the ONLY writer of the `activity` collection (see `common::activity`): every verified request of a
//! registered account marks it active. Writes are throttled to one per account per minute (in memory), and a passive
//! check (the gateway's background re-check of an open socket) never counts: only a real request does.

use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use mongodb::{
    Database,
    bson::{DateTime, Document, doc},
    options::UpdateOptions,
};

/// At most one write per account in this time.
pub const TOUCH_EVERY: Duration = Duration::from_secs(60);
/// The throttle map is cleaned when it grows past this many accounts.
const PRUNE_ABOVE: usize = 10_000;

#[derive(Default)]
pub struct ActivityWriter {
    last: Mutex<HashMap<String, Instant>>,
}

impl ActivityWriter {
    /// `true` when this account is due a write now (and records it).
    fn due(&self, user_id: &str, now: Instant) -> bool {
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if last.len() > PRUNE_ABOVE {
            last.retain(|_, t| now.duration_since(*t) < TOUCH_EVERY);
        }
        match last.get(user_id) {
            Some(t) if now.duration_since(*t) < TOUCH_EVERY => false,
            _ => {
                last.insert(user_id.to_string(), now);
                true
            }
        }
    }

    /// Mark a registered account active, off the request's path. Guests are never recorded.
    pub fn touch(&self, db: &Database, claims: &bbn_auth::UserClaims, passive: bool) {
        if passive || bbn_auth::roles::is_guest(&claims.role) || !self.due(&claims.sub, Instant::now()) {
            return;
        }
        let col = db.collection::<Document>(common::activity::COLLECTION);
        let user_id = claims.sub.clone();
        tokio::spawn(async move {
            let r = col
                .update_one(doc! { "userId": &user_id }, doc! { "$set": { "at": DateTime::now() } })
                .with_options(UpdateOptions::builder().upsert(true).build())
                .await;
            if let Err(e) = r {
                eprintln!("[authority/activity] {e}");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_account_is_written_once_a_minute() {
        let w = ActivityWriter::default();
        let t0 = Instant::now();
        assert!(w.due("a", t0));
        assert!(!w.due("a", t0 + Duration::from_secs(59)));
        assert!(w.due("a", t0 + Duration::from_secs(61)));
        assert!(w.due("b", t0), "another account has its own clock");
    }

    /// Only a real request counts: the watcher's passive check and guests never write.
    #[test]
    fn passive_checks_and_guests_never_write() {
        let src = include_str!("activity.rs").split("#[cfg(test)]").next().unwrap();
        let squash: String = src.split_whitespace().collect();
        assert!(squash.contains("ifpassive||bbn_auth::roles::is_guest(&claims.role)||!self.due("));
    }
}
