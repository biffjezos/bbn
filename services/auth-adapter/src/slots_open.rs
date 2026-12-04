//! Opening a session under the limit: plan, claim, and end the old one (a new login replaces the account's session). Generic over
//! the store so the control flow (races, `endOldSessions`, errors) is tested against an in-memory store; the real one
//! is [`MongoStore`].
//!
//! The rules, each with a test that fails without it:
//! - a store error anywhere is a REFUSAL (`Refused::Store`), never an open session;
//! - at the limit the old session(s) are ended, once per login: EVERY session of the account (live, dead or above
//!   the limit, either channel) is revoked, and any error while doing so refuses the login before a slot is
//!   claimed. Only if a parallel login takes the freed place first is the answer `Refused::Limit`;
//! - a lost race plans again, a few times, then refuses as `Busy`.

use std::{collections::HashSet, future::Future};

use crate::{
    AuthError, SessionStates,
    roles::{self, Channel},
    session_slots::{Claim, SessionSlots},
    slots_plan::{Facts, Plan, Slot, plan},
};

/// How many times a lost race is replanned before the login is refused as busy.
pub const MAX_ATTEMPTS: usize = 4;

pub trait SlotStore {
    fn load(&self, account: &str) -> impl Future<Output = Result<Vec<Slot>, AuthError>> + Send;
    fn revoked_among(&self, jtis: &[String]) -> impl Future<Output = Result<HashSet<String>, AuthError>> + Send;
    #[allow(clippy::too_many_arguments)]
    fn claim_pending(
        &self,
        account: &str,
        ch: Channel,
        take: &Plan,
        jti: &str,
        tv: u32,
        iat: u64,
        now: u64,
    ) -> impl Future<Output = Result<Claim, AuthError>> + Send;
    /// Mark every one of these token ids revoked (all or an error).
    fn revoke_all(&self, jtis: &[String]) -> impl Future<Output = Result<(), AuthError>> + Send;
}

/// Why no session was opened.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    /// The account holds its limit of live sessions (one, on either channel).
    Limit,
    /// The store failed: nothing was opened.
    Store,
    /// Parallel logins kept winning the slots.
    Busy,
}

pub struct Request<'a> {
    pub account: &'a str,
    pub role: &'a str,
    pub ch: Channel,
    pub tv: u32,
    pub jti: &'a str,
    pub iat: u64,
    pub now: u64,
    /// When the account's API grant was made (`None` = no grant now): decides which script sessions are still alive.
    pub grant: Option<u64>,
}

/// Take a slot for the new session (pending). On `Ok` the caller signs the token with `req.jti`, then extends the
/// slot to the token's expiry; if signing fails it releases the slot.
pub async fn acquire<S: SlotStore>(store: &S, req: &Request<'_>) -> Result<(), Refused> {
    let max = roles::max_sessions(req.role);
    let mut ended = false;
    for _ in 0..MAX_ATTEMPTS {
        let slots = store.load(req.account).await.map_err(|_| Refused::Store)?;
        let jtis: Vec<String> = slots.iter().map(|s| s.jti.clone()).collect();
        let revoked = store.revoked_among(&jtis).await.map_err(|_| Refused::Store)?;
        let facts = Facts { now: req.now, current_tv: req.tv, revoked: &revoked, api_grant_at: req.grant };
        match plan(max, &slots, &facts) {
            Plan::AtLimit { .. } if !ended => {
                // Every session of the account goes, then the plan is made again (all of them are dead now).
                store.revoke_all(&jtis).await.map_err(|_| Refused::Store)?;
                ended = true;
            }
            Plan::AtLimit { .. } => return Err(Refused::Limit),
            take => match store
                .claim_pending(req.account, req.ch, &take, req.jti, req.tv, req.iat, req.now)
                .await
                .map_err(|_| Refused::Store)?
            {
                Claim::Won => return Ok(()),
                Claim::Lost => {}
            },
        }
    }
    Err(Refused::Busy)
}

/// The real store: the slots collection plus the revocation states.
pub struct MongoStore<'a> {
    pub slots: &'a SessionSlots,
    pub states: &'a SessionStates,
}

impl SlotStore for MongoStore<'_> {
    async fn load(&self, account: &str) -> Result<Vec<Slot>, AuthError> {
        self.slots.load(account).await
    }
    async fn revoked_among(&self, jtis: &[String]) -> Result<HashSet<String>, AuthError> {
        self.slots.revoked_among(jtis).await
    }
    async fn claim_pending(
        &self,
        account: &str,
        ch: Channel,
        take: &Plan,
        jti: &str,
        tv: u32,
        iat: u64,
        now: u64,
    ) -> Result<Claim, AuthError> {
        self.slots.claim_pending(account, ch, take, jti, tv, iat, now).await
    }
    async fn revoke_all(&self, jtis: &[String]) -> Result<(), AuthError> {
        for j in jtis {
            self.states.revoke(j).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::roles::{ADMIN, USER};

    /// An in-memory store with failure and race injection.
    #[derive(Default)]
    struct Fake {
        slots: Mutex<Vec<(String, Slot)>>, // account, slot
        revoked: Mutex<HashSet<String>>,
        fail_load: bool,
        fail_claim: bool,
        fail_revoke: bool,
        /// Someone else takes the planned slot just before our claim, this many times.
        races: Mutex<usize>,
        always_lose: bool,
        revoke_calls: Mutex<usize>,
        /// Slots that exist in the store but that `load` does not return (a document that fails to parse).
        hidden_k: Mutex<Vec<usize>>,
    }

    impl Fake {
        fn put(&self, acct: &str, ch: Channel, k: usize, jti: &str) {
            self.slots
                .lock()
                .unwrap()
                .push((acct.into(), Slot { k, ch, jti: jti.into(), tv: 1, iat: 100, expires_at: 10_000 }));
        }
        fn held(&self, acct: &str) -> Vec<String> {
            let mut v: Vec<String> =
                self.slots.lock().unwrap().iter().filter(|(a, _)| a == acct).map(|(_, s)| s.jti.clone()).collect();
            v.sort();
            v
        }
    }

    impl SlotStore for Fake {
        async fn load(&self, account: &str) -> Result<Vec<Slot>, AuthError> {
            if self.fail_load {
                return Err(AuthError::internal("load"));
            }
            Ok(self
                .slots
                .lock()
                .unwrap()
                .iter()
                .filter(|(a, s)| a == account && !self.hidden_k.lock().unwrap().contains(&s.k))
                .map(|(_, s)| s.clone())
                .collect())
        }
        async fn revoked_among(&self, jtis: &[String]) -> Result<HashSet<String>, AuthError> {
            let r = self.revoked.lock().unwrap();
            Ok(jtis.iter().filter(|j| r.contains(*j)).cloned().collect())
        }
        async fn claim_pending(
            &self,
            account: &str,
            ch: Channel,
            take: &Plan,
            jti: &str,
            tv: u32,
            iat: u64,
            now: u64,
        ) -> Result<Claim, AuthError> {
            if self.fail_claim {
                return Err(AuthError::internal("claim"));
            }
            let Plan::Take { k, occupant } = take else { panic!("claim without a free slot") };
            let mut slots = self.slots.lock().unwrap();
            if self.always_lose {
                return Ok(Claim::Lost);
            }
            {
                let mut races = self.races.lock().unwrap();
                if *races > 0 {
                    *races -= 1;
                    // a parallel login wins this very slot
                    slots.retain(|(a, s)| !(a == account && s.k == *k));
                    slots.push((
                        account.into(),
                        Slot { k: *k, ch, jti: format!("racer{k}"), tv, iat, expires_at: now + 10_000 },
                    ));
                }
            }
            let at = slots.iter().position(|(a, s)| a == account && s.k == *k);
            let new = Slot { k: *k, ch, jti: jti.into(), tv, iat, expires_at: now + 60 };
            match (occupant, at) {
                (None, None) => {
                    slots.push((account.into(), new));
                    Ok(Claim::Won)
                }
                (Some(old), Some(i)) if slots[i].1.jti == *old => {
                    slots[i].1 = new;
                    Ok(Claim::Won)
                }
                _ => Ok(Claim::Lost),
            }
        }
        async fn revoke_all(&self, jtis: &[String]) -> Result<(), AuthError> {
            *self.revoke_calls.lock().unwrap() += 1;
            if self.fail_revoke {
                return Err(AuthError::internal("revoke"));
            }
            self.revoked.lock().unwrap().extend(jtis.iter().cloned());
            Ok(())
        }
    }

    fn req<'a>(role: &'a str, ch: Channel, jti: &'a str) -> Request<'a> {
        Request { account: "acct", role, ch, tv: 1, jti, iat: 200, now: 300, grant: Some(50) }
    }

    #[tokio::test]
    async fn a_new_login_ends_the_previous_session_for_every_role() {
        for role in [USER, ADMIN, "venue_manager", "unknown"] {
            let f = Fake::default();
            assert_eq!(acquire(&f, &req(role, Channel::Web, "a")).await, Ok(()), "{role}");
            assert_eq!(acquire(&f, &req(role, Channel::Web, "b")).await, Ok(()), "{role}");
            assert!(f.revoked.lock().unwrap().contains("a"), "the first session is revoked: {role}");
            assert!(!f.revoked.lock().unwrap().contains("b"));
            assert_eq!(f.held("acct"), vec!["b".to_string()], "one session is left: {role}");
        }
    }

    #[tokio::test]
    async fn a_website_login_and_a_script_login_replace_each_other() {
        let f = Fake::default();
        assert_eq!(acquire(&f, &req(USER, Channel::Web, "w")).await, Ok(()));
        assert_eq!(acquire(&f, &req(USER, Channel::Api, "s")).await, Ok(()));
        assert!(f.revoked.lock().unwrap().contains("w"), "the script login ended the website session");
        assert_eq!(acquire(&f, &req(USER, Channel::Web, "w2")).await, Ok(()));
        assert!(f.revoked.lock().unwrap().contains("s"), "the website login ended the script session");
        assert_eq!(acquire(&f, &req(USER, Channel::Api, "s2")).await, Ok(()));
        let r = f.revoked.lock().unwrap().clone();
        assert!(r.contains("w2") && !r.contains("s2"));
    }

    #[tokio::test]
    async fn another_account_is_never_touched_and_a_free_place_revokes_nothing() {
        let f = Fake::default();
        f.put("other", Channel::Web, 0, "someone-else");
        assert_eq!(acquire(&f, &req(USER, Channel::Web, "n")).await, Ok(()));
        assert_eq!(*f.revoke_calls.lock().unwrap(), 0, "nothing to end, nothing revoked");
        assert_eq!(acquire(&f, &req(USER, Channel::Web, "m")).await, Ok(()));
        assert!(!f.revoked.lock().unwrap().contains("someone-else"));
        assert_eq!(f.held("other"), vec!["someone-else".to_string()]);
    }

    #[tokio::test]
    async fn ending_revokes_dead_ones_and_ones_above_the_limit_too() {
        let f = Fake::default();
        f.put("acct", Channel::Api, 0, "api-old");
        f.put("acct", Channel::Web, 1, "web-above-the-limit");
        assert_eq!(acquire(&f, &req(USER, Channel::Web, "new")).await, Ok(()));
        let r = f.revoked.lock().unwrap().clone();
        assert!(r.contains("api-old") && r.contains("web-above-the-limit"));
        assert_eq!(*f.revoke_calls.lock().unwrap(), 1, "one ending");
    }

    #[tokio::test]
    async fn a_script_session_from_before_the_current_grant_is_dead_and_not_revoked() {
        let f = Fake::default();
        f.put("acct", Channel::Api, 0, "api-old"); // iat 100
        let mut r = req(USER, Channel::Web, "w");
        r.grant = Some(150); // the grant was renewed after that session started
        assert_eq!(acquire(&f, &r).await, Ok(()));
        assert_eq!(*f.revoke_calls.lock().unwrap(), 0);
        assert_eq!(f.held("acct"), vec!["w".to_string()]);
    }

    #[tokio::test]
    async fn a_script_session_without_a_grant_is_dead_and_is_not_even_revoked() {
        let f = Fake::default();
        f.put("acct", Channel::Api, 0, "api-old");
        let mut r = req(USER, Channel::Web, "w");
        r.grant = None; // the grant was taken away: the old script session is dead, its place is simply taken
        assert_eq!(acquire(&f, &r).await, Ok(()));
        assert_eq!(*f.revoke_calls.lock().unwrap(), 0);
        assert_eq!(f.held("acct"), vec!["w".to_string()]);
    }

    #[tokio::test]
    async fn an_error_while_ending_the_old_session_refuses_before_any_claim() {
        let mut f = Fake::default();
        f.put("acct", Channel::Api, 0, "old");
        f.fail_revoke = true;
        assert_eq!(acquire(&f, &req(USER, Channel::Api, "new")).await, Err(Refused::Store));
        assert_eq!(f.held("acct"), vec!["old".to_string()], "nothing was claimed");
        assert!(f.revoked.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_store_error_is_a_refusal_at_every_step() {
        let mut f = Fake::default();
        f.fail_load = true;
        assert_eq!(acquire(&f, &req(USER, Channel::Web, "n")).await, Err(Refused::Store));
        let mut f = Fake::default();
        f.fail_claim = true;
        assert_eq!(acquire(&f, &req(USER, Channel::Web, "n")).await, Err(Refused::Store));
    }

    #[tokio::test]
    async fn a_logged_out_session_frees_its_place_without_a_revocation_by_the_login() {
        let f = Fake::default();
        f.put("acct", Channel::Api, 0, "old");
        f.revoked.lock().unwrap().insert("old".into()); // logout
        assert_eq!(acquire(&f, &req(USER, Channel::Api, "n")).await, Ok(()));
        assert_eq!(*f.revoke_calls.lock().unwrap(), 0, "already dead: nothing to end");
    }

    #[tokio::test]
    async fn a_parallel_login_that_takes_the_freed_place_wins_and_is_not_ended_too() {
        // We end the old session; a parallel login takes the freed place before our claim. We never get a second
        // session and never end the winner: the answer is the limit, and the ending happened once.
        let f = Fake::default();
        f.put("acct", Channel::Api, 0, "old");
        *f.races.lock().unwrap() = 1;
        assert_eq!(acquire(&f, &req(USER, Channel::Api, "new")).await, Err(Refused::Limit));
        let r = f.revoked.lock().unwrap().clone();
        assert!(r.contains("old") && !r.contains("racer0"), "the winner of the race keeps its session");
        assert_eq!(*f.revoke_calls.lock().unwrap(), 1, "one ending, not one per attempt");
        assert_eq!(f.held("acct"), vec!["racer0".to_string()]);
    }

    #[tokio::test]
    async fn a_damaged_slot_document_blocks_its_place_as_busy_until_it_is_gone() {
        // Slot 0's document exists but does not parse, so `load` leaves it out and the plan sees the place free; the
        // insert then hits the existing `_id`, so the account is refused as busy (fail closed) until the document
        // expires or is deleted. It never lets a login through, and it never ends anyone's session.
        let f = Fake::default();
        f.put("acct", Channel::Web, 0, "damaged");
        f.hidden_k.lock().unwrap().push(0);
        assert_eq!(acquire(&f, &req(USER, Channel::Web, "n")).await, Err(Refused::Busy));
        assert!(f.revoked.lock().unwrap().is_empty(), "nobody was ended");
        // Once the document is gone (TTL or deletion) the account can log in again.
        f.slots.lock().unwrap().clear();
        assert_eq!(acquire(&f, &req(USER, Channel::Web, "n")).await, Ok(()));
    }

    #[tokio::test]
    async fn parallel_logins_that_keep_winning_end_as_busy() {
        let mut f = Fake::default();
        f.always_lose = true;
        assert_eq!(acquire(&f, &req(USER, Channel::Web, "n")).await, Err(Refused::Busy));
    }
}
