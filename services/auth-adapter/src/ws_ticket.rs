//! The one-time ticket that lets a script (api channel) open a WebSocket.
//!
//! A script that holds a bearer token asks for a ticket (`create`), then opens the socket and sends the ticket as the
//! FIRST FRAME (never in the URL, so it stays out of access logs). The gateway redeems it with the authority, which
//! deletes it in one atomic step and answers with a token for that very session (`AuthContext::issue_ws_session_token`).
//!
//! The ticket is 32 random bytes (hex). Only its SHA-256 is stored (`_id`), so a database read does not give out a
//! usable ticket. It lives [`TICKET_TTL_SECS`] seconds (TTL index on `expiresAt`) and works once: the redeem is a single
//! `find_one_and_delete` on the hash with `expiresAt > now` IN THE QUERY, so a wrong, expired or reused ticket is the
//! same "not found". It has no slot of its own: the account's one session covers the socket.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hmmly_auth_core::{TicketStore, Tickets};
use mongodb::{
    Database, IndexModel,
    bson::{DateTime, Document, doc},
    options::IndexOptions,
};

pub use hmmly_auth_core::is_ticket;

use crate::{AuthError, UserClaims, roles::Channel, session_slots::channel_word};

const COLLECTION: &str = "ws_tickets";
/// How long a ticket may be used after it was made.
pub const TICKET_TTL_SECS: u64 = 30;
/// How many unredeemed tickets one account may hold at the same time. The check and the insert are not one step, so a
/// few parallel requests can pass it; the extras live 30 seconds and die with the TTL.
pub const MAX_LIVE_PER_ACCOUNT: u64 = 3;

/// How long the socket's token may live: never longer than the ticket's own session token, and never longer than the
/// live session (its slot, which a reauth moves forward).
pub fn token_exp(ticket_session_exp: u64, live_session_exp: u64) -> u64 {
    ticket_session_exp.min(live_session_exp)
}

fn at(secs: u64) -> DateTime {
    DateTime::from_millis(i64::try_from(secs).unwrap_or(i64::MAX / 1000).saturating_mul(1000))
}

fn now() -> DateTime {
    at(SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()))
}

/// What a ticket stands for: the claims of the session that asked for it.
pub fn claims_doc(c: &UserClaims) -> Result<Document, AuthError> {
    let jti = c.jti.as_deref().ok_or_else(|| AuthError::internal("a ticket needs a token id"))?;
    Ok(doc! {
        "sub": &c.sub,
        "role": &c.role,
        "tier": c.tier.as_deref().unwrap_or(""),
        "tv": i64::from(c.tv.unwrap_or(0)),
        "accountType": &c.account_type,
        "ch": channel_word(c.channel),
        "jti": jti,
        "iat": i64::try_from(c.iat).unwrap_or(i64::MAX),
        "exp": i64::try_from(c.exp).unwrap_or(i64::MAX),
    })
}

/// Read a stored ticket back as the claims of the session it was made for. A document that does not parse is no
/// ticket (it was already deleted by the redeem, so it cannot be used).
pub fn parse_ticket(d: &Document) -> Option<UserClaims> {
    Some(UserClaims {
        sub: d.get_str("sub").ok()?.to_string(),
        role: d.get_str("role").ok()?.to_string(),
        tier: Some(d.get_str("tier").ok()?.to_string()),
        tv: Some(u32::try_from(d.get_i64("tv").ok()?).ok()?),
        account_type: d.get_str("accountType").ok()?.to_string(),
        channel: crate::session_slots::channel_from_word(d.get_str("ch").ok()?)?,
        jti: Some(d.get_str("jti").ok()?.to_string()),
        exp: u64::try_from(d.get_i64("exp").ok()?).ok()?,
        iat: u64::try_from(d.get_i64("iat").ok()?).ok()?,
    })
}

/// Only a script session has a socket ticket.
pub fn may_have_ticket(ch: Channel) -> bool {
    ch == Channel::Api
}

/// The tickets collection: `_id` is the ticket's hash, the other fields are the session's claims and `expiresAt`.
struct MongoTickets {
    db: Database,
}

impl MongoTickets {
    fn col(&self) -> mongodb::Collection<Document> {
        self.db.collection::<Document>(COLLECTION)
    }
}

impl TicketStore for MongoTickets {
    async fn put(&self, hash: &str, _owner: &str, value: Vec<u8>, ttl: Duration) -> Result<(), AuthError> {
        let mut d = Document::from_reader(value.as_slice()).map_err(AuthError::internal)?;
        d.insert("_id", hash);
        let expires = now().timestamp_millis().saturating_add(i64::try_from(ttl.as_millis()).unwrap_or(i64::MAX));
        d.insert("expiresAt", DateTime::from_millis(expires));
        self.col().insert_one(d).await.map(|_| ()).map_err(AuthError::internal)
    }

    async fn take(&self, hash: &str) -> Result<Option<Vec<u8>>, AuthError> {
        let found = self
            .col()
            .find_one_and_delete(doc! { "_id": hash, "expiresAt": { "$gt": now() } })
            .await
            .map_err(AuthError::internal)?;
        found.map(|d| mongodb::bson::to_vec(&d).map_err(AuthError::internal)).transpose()
    }

    async fn live(&self, owner: &str) -> Result<u64, AuthError> {
        self.col()
            .count_documents(doc! { "sub": owner, "expiresAt": { "$gt": now() } })
            .await
            .map_err(AuthError::internal)
    }
}

pub struct WsTickets {
    tickets: Tickets<MongoTickets>,
    db: Database,
}

impl WsTickets {
    pub fn new(db: Database) -> Self {
        let store = MongoTickets { db: db.clone() };
        Self { tickets: Tickets::new(store, Duration::from_secs(TICKET_TTL_SECS), MAX_LIVE_PER_ACCOUNT), db }
    }

    /// TTL on `expiresAt` and a lookup by account. Call once at start.
    pub async fn ensure_indexes(&self) -> Result<(), String> {
        let ttl = IndexOptions::builder().expire_after(Duration::from_secs(0)).build();
        for (keys, opts) in [(doc! { "expiresAt": 1 }, Some(ttl)), (doc! { "sub": 1 }, None)] {
            let m = IndexModel::builder().keys(keys).options(opts).build();
            self.db
                .collection::<Document>(COLLECTION)
                .create_index(m)
                .await
                .map_err(|e| format!("ws_tickets index: {e}"))?;
        }
        Ok(())
    }

    /// A new ticket for this session. [`AuthError::RateLimited`] if the account holds the maximum.
    pub async fn issue(&self, c: &UserClaims) -> Result<String, AuthError> {
        let value = mongodb::bson::to_vec(&claims_doc(c)?).map_err(AuthError::internal)?;
        self.tickets.issue(&c.sub, value).await
    }

    /// Redeem: delete the ticket and give back the session it was made for, in ONE atomic step. `None` for a ticket
    /// that is wrong, expired or already used (the three cannot be told apart).
    pub async fn redeem(&self, ticket: &str) -> Result<Option<UserClaims>, AuthError> {
        let found = self.tickets.redeem(ticket).await?;
        Ok(found.and_then(|v| Document::from_reader(v.as_slice()).ok()).as_ref().and_then(parse_ticket))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claims() -> UserClaims {
        UserClaims {
            sub: "acct".into(),
            role: "venue_manager".into(),
            tier: Some("regular".into()),
            tv: Some(3),
            account_type: "user".into(),
            channel: Channel::Api,
            jti: Some("jti-1".into()),
            exp: 9000,
            iat: 1000,
        }
    }

    #[test]
    fn a_ticket_remembers_its_session_and_lives_thirty_seconds() {
        let c = parse_ticket(&claims_doc(&claims()).unwrap()).unwrap();
        assert_eq!(
            (c.sub.as_str(), c.role.as_str(), c.tv, c.channel),
            ("acct", "venue_manager", Some(3), Channel::Api)
        );
        assert_eq!((c.jti.as_deref(), c.iat, c.exp, c.tier.as_deref()), (Some("jti-1"), 1000, 9000, Some("regular")));
        assert_eq!(TICKET_TTL_SECS, 30);
    }

    #[test]
    fn a_session_without_a_token_id_gets_no_ticket_and_a_damaged_document_is_no_ticket() {
        let mut c = claims();
        c.jti = None;
        assert!(claims_doc(&c).is_err());
        let mut d = claims_doc(&claims()).unwrap();
        d.insert("ch", "script");
        assert!(parse_ticket(&d).is_none());
        let mut d = claims_doc(&claims()).unwrap();
        d.remove("jti");
        assert!(parse_ticket(&d).is_none());
        let mut d = claims_doc(&claims()).unwrap();
        d.insert("tv", -1_i64);
        assert!(parse_ticket(&d).is_none());
    }

    #[test]
    fn the_socket_token_never_outlives_the_ticket_session_nor_the_live_session() {
        assert_eq!(token_exp(9000, 8000), 8000, "a shorter live session wins");
        assert_eq!(token_exp(8000, 9000), 8000, "the ticket's own session wins");
        assert_eq!(token_exp(5, 5), 5);
        assert!(token_exp(u64::MAX, 100) <= 100 && token_exp(100, u64::MAX) <= 100);
    }

    #[test]
    fn only_a_script_session_may_have_a_ticket() {
        assert!(may_have_ticket(Channel::Api));
        assert!(!may_have_ticket(Channel::Web));
    }

    #[test]
    fn the_redeem_is_one_atomic_delete_that_asks_for_the_expiry_in_the_query() {
        // The database part runs only against MongoDB, so its text is pinned: ONE find_one_and_delete, keyed by the
        // hash the library hands in, with `expiresAt` in the same filter (no read followed by a delete, which two
        // parallel redeems could both win).
        let src: String = include_str!("ws_ticket.rs").split_whitespace().collect();
        let prod = &src[..src.find(&["#[cfg(", "test)]"].concat()).unwrap()];
        let q = [".find_one_and_delete(doc!{\"_id\":hash,", "\"expiresAt\":{\"$gt\":now()}})"].concat();
        assert!(prod.contains(&q), "the redeem is one atomic delete with the expiry in the filter");
        assert_eq!(prod.matches("find_one_and_delete(").count(), 1);
        assert!(!prod.contains(".find_one("), "no read before the delete");
        assert!(!prod.contains(".delete_one("), "no separate delete");
    }
}
