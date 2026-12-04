//! Opening a session under the limit: plan, claim, and (only when the person asked) end the old ones. Generic over
//! the store so the control flow (races, `endOldSessions`, errors) is tested against an in-memory store; the real one
//! is [`MongoStore`].
//!
//! The rules, each with a test that fails without it:
//! - a store error anywhere is a REFUSAL (`Refused::Store`), never an open session;
//! - at the limit the default is to refuse (`Refused::Limit`) and change nothing;
//! - `end_old` revokes EVERY session of the channel being logged into (live, dead or above the limit), and any error
//!   while doing so refuses the login before a slot is claimed; the other channel is never touched;
//! - a lost race plans again, a few times, then refuses as `Busy`.

use std::{collections::HashSet, future::Future};

use crate::{
    AuthError, SessionStates,
    roles::{self, Channel},
    session_slots::{Claim, SessionSlots},
    slots_plan::{Facts, GrantMoment, Plan, Slot, plan},
};

/// How many times a lost race is replanned before the login is refused as busy.
pub const MAX_ATTEMPTS: usize = 4;

pub trait SlotStore {
    fn load(&self, account: &str, ch: Channel) -> impl Future<Output = Result<Vec<Slot>, AuthError>> + Send;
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
    /// The account holds its limit of live sessions on this channel.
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
    /// The person asked to end this channel's old sessions (a strict bool read after the password proof).
    pub end_old: bool,
    pub grant: GrantMoment,
}

/// Take a slot for the new session (pending). On `Ok` the caller signs the token with `req.jti`, then extends the
/// slot to the token's expiry; if signing fails it releases the slot.
pub async fn acquire<S: SlotStore>(store: &S, req: &Request<'_>) -> Result<(), Refused> {
    let max = roles::max_sessions(req.role, req.ch);
    let mut ended = false;
    for _ in 0..MAX_ATTEMPTS {
        let slots = store.load(req.account, req.ch).await.map_err(|_| Refused::Store)?;
        let jtis: Vec<String> = slots.iter().map(|s| s.jti.clone()).collect();
        let revoked = store.revoked_among(&jtis).await.map_err(|_| Refused::Store)?;
        let facts = Facts { now: req.now, current_tv: req.tv, revoked: &revoked, api_grant_at: Some(req.grant) };
        match plan(max, &slots, &facts) {
            Plan::AtLimit { .. } if req.end_old && !ended => {
                // Every occupant of this channel goes, then the plan is made again (all of them are dead now).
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
    async fn load(&self, account: &str, ch: Channel) -> Result<Vec<Slot>, AuthError> {
        self.slots.load(account, ch).await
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
        slots: Mutex<Vec<(String, Channel, Slot)>>, // account, channel, slot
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
            self.slots.lock().unwrap().push((
                acct.into(),
                ch,
                Slot { k, jti: jti.into(), tv: 1, iat: 100, expires_at: 10_000 },
            ));
        }
    }

    impl SlotStore for Fake {
        async fn load(&self, account: &str, ch: Channel) -> Result<Vec<Slot>, AuthError> {
            if self.fail_load {
                return Err(AuthError::internal("load"));
            }
            Ok(self
                .slots
                .lock()
                .unwrap()
                .iter()
                .filter(|(a, c, s)| a == account && *c == ch && !self.hidden_k.lock().unwrap().contains(&s.k))
                .map(|(_, _, s)| s.clone())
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
                    slots.retain(|(a, c, s)| !(a == account && *c == ch && s.k == *k));
                    slots.push((
                        account.into(),
                        ch,
                        Slot { k: *k, jti: format!("racer{k}"), tv, iat, expires_at: now + 10_000 },
                    ));
                }
            }
            let at = slots.iter().position(|(a, c, s)| a == account && *c == ch && s.k == *k);
            let new = Slot { k: *k, jti: jti.into(), tv, iat, expires_at: now + 60 };
            match (occupant, at) {
                (None, None) => {
                    slots.push((account.into(), ch, new));
                    Ok(Claim::Won)
                }
                (Some(old), Some(i)) if slots[i].2.jti == *old => {
                    slots[i].2 = new;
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

    fn req<'a>(role: &'a str, ch: Channel, jti: &'a str, end_old: bool) -> Request<'a> {
        let grant = if ch == Channel::Api { GrantMoment::At(50) } else { GrantMoment::NotApplicable };
        Request { account: "acct", role, ch, tv: 1, jti, iat: 200, now: 300, end_old, grant }
    }

    #[tokio::test]
    async fn a_user_holds_two_web_sessions_and_the_third_is_refused() {
        let f = Fake::default();
        assert_eq!(acquire(&f, &req(USER, Channel::Web, "a", false)).await, Ok(()));
        assert_eq!(acquire(&f, &req(USER, Channel::Web, "b", false)).await, Ok(()));
        assert_eq!(acquire(&f, &req(USER, Channel::Web, "c", false)).await, Err(Refused::Limit));
        assert_eq!(*f.revoke_calls.lock().unwrap(), 0, "a refusal changes nothing");
    }

    #[tokio::test]
    async fn an_admin_holds_three_and_an_api_session_is_one() {
        let f = Fake::default();
        for j in ["a", "b", "c"] {
            assert_eq!(acquire(&f, &req(ADMIN, Channel::Web, j, false)).await, Ok(()));
        }
        assert_eq!(acquire(&f, &req(ADMIN, Channel::Web, "d", false)).await, Err(Refused::Limit));
        assert_eq!(acquire(&f, &req(ADMIN, Channel::Api, "x", false)).await, Ok(()));
        assert_eq!(acquire(&f, &req(ADMIN, Channel::Api, "y", false)).await, Err(Refused::Limit));
    }

    #[tokio::test]
    async fn ending_old_sessions_revokes_every_occupant_of_that_channel_only() {
        let f = Fake::default();
        f.put("acct", Channel::Api, 0, "api-old");
        f.put("acct", Channel::Web, 0, "web-1");
        f.put("acct", Channel::Web, 1, "web-2");
        assert_eq!(acquire(&f, &req(USER, Channel::Api, "new", true)).await, Ok(()));
        let r = f.revoked.lock().unwrap().clone();
        assert!(r.contains("api-old"), "the old api session is ended");
        assert!(!r.contains("web-1") && !r.contains("web-2"), "the website sessions stay");
        let held: Vec<String> = f.load("acct", Channel::Api).await.unwrap().into_iter().map(|s| s.jti).collect();
        assert_eq!(held, vec!["new".to_string()]);
    }

    #[tokio::test]
    async fn ending_old_sessions_revokes_dead_ones_and_ones_above_the_limit_too() {
        let f = Fake::default();
        f.put("acct", Channel::Web, 0, "w0");
        f.put("acct", Channel::Web, 1, "w1");
        f.put("acct", Channel::Web, 2, "w2-above-the-limit");
        assert_eq!(acquire(&f, &req(USER, Channel::Web, "n", true)).await, Ok(()));
        let r = f.revoked.lock().unwrap().clone();
        for j in ["w0", "w1", "w2-above-the-limit"] {
            assert!(r.contains(j), "{j}");
        }
    }

    #[tokio::test]
    async fn the_default_never_ends_anything_and_a_free_slot_never_revokes() {
        let f = Fake::default();
        f.put("acct", Channel::Web, 0, "w0");
        assert_eq!(acquire(&f, &req(USER, Channel::Web, "n", true)).await, Ok(()), "a free slot needs no ending");
        assert_eq!(*f.revoke_calls.lock().unwrap(), 0);
        assert!(f.revoked.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_error_while_ending_old_sessions_refuses_before_any_claim() {
        let mut f = Fake::default();
        f.put("acct", Channel::Api, 0, "old");
        f.fail_revoke = true;
        assert_eq!(acquire(&f, &req(USER, Channel::Api, "new", true)).await, Err(Refused::Store));
        let held: Vec<String> = f.load("acct", Channel::Api).await.unwrap().into_iter().map(|s| s.jti).collect();
        assert_eq!(held, vec!["old".to_string()], "nothing was claimed");
    }

    #[tokio::test]
    async fn a_store_error_is_a_refusal_at_every_step() {
        let mut f = Fake::default();
        f.fail_load = true;
        assert_eq!(acquire(&f, &req(USER, Channel::Web, "n", false)).await, Err(Refused::Store));
        let mut f = Fake::default();
        f.fail_claim = true;
        assert_eq!(acquire(&f, &req(USER, Channel::Web, "n", false)).await, Err(Refused::Store));
    }

    #[tokio::test]
    async fn a_logged_out_session_frees_its_place() {
        let f = Fake::default();
        f.put("acct", Channel::Api, 0, "old");
        assert_eq!(acquire(&f, &req(USER, Channel::Api, "n", false)).await, Err(Refused::Limit));
        f.revoked.lock().unwrap().insert("old".into());
        assert_eq!(acquire(&f, &req(USER, Channel::Api, "n", false)).await, Ok(()));
    }

    #[tokio::test]
    async fn a_lost_race_is_planned_again() {
        // Limit 2, one parallel login wins slot 0 just before us: we take slot 1.
        let f = Fake::default();
        *f.races.lock().unwrap() = 1;
        assert_eq!(acquire(&f, &req(USER, Channel::Web, "n", false)).await, Ok(()));
        let mut held: Vec<String> = f.load("acct", Channel::Web).await.unwrap().into_iter().map(|s| s.jti).collect();
        held.sort();
        assert_eq!(held, vec!["n".to_string(), "racer0".to_string()]);
        // Limit 1: the parallel login wins the only slot, so we are at the limit (not given a second session).
        let f = Fake::default();
        *f.races.lock().unwrap() = 1;
        assert_eq!(acquire(&f, &req(USER, Channel::Api, "n", false)).await, Err(Refused::Limit));
    }

    #[tokio::test]
    async fn sessions_are_ended_once_and_a_login_that_won_the_race_afterwards_is_not_ended_too() {
        let f = Fake::default();
        f.put("acct", Channel::Api, 0, "old");
        *f.races.lock().unwrap() = 1; // a parallel login takes the freed slot before ours
        assert_eq!(acquire(&f, &req(USER, Channel::Api, "new", true)).await, Err(Refused::Limit));
        let r = f.revoked.lock().unwrap().clone();
        assert!(r.contains("old") && !r.contains("racer0"), "the winner of the race keeps its session");
        assert_eq!(*f.revoke_calls.lock().unwrap(), 1, "one ending, not one per attempt");
    }

    #[tokio::test]
    async fn a_damaged_slot_document_blocks_its_place_as_busy_until_it_is_gone() {
        // Slot 0's document exists but does not parse, so `load` leaves it out and the plan sees the place free; the
        // insert then hits the existing `_id`. The planner keeps choosing the lowest place, so the account is refused
        // as busy (fail closed) even though slot 1 is free, until the document expires or is deleted. It never lets
        // a login through, and it never ends anyone's session.
        let f = Fake::default();
        f.put("acct", Channel::Web, 0, "damaged");
        f.hidden_k.lock().unwrap().push(0);
        assert_eq!(acquire(&f, &req(USER, Channel::Web, "n", false)).await, Err(Refused::Busy));
        assert_eq!(acquire(&f, &req(USER, Channel::Web, "n", true)).await, Err(Refused::Busy), "end_old does not help");
        assert!(f.revoked.lock().unwrap().is_empty(), "nobody was ended");
        // Once the document is gone (TTL or deletion) the account can log in again.
        f.slots.lock().unwrap().clear();
        assert_eq!(acquire(&f, &req(USER, Channel::Web, "n", false)).await, Ok(()));
    }

    #[tokio::test]
    async fn parallel_logins_that_keep_winning_end_as_busy() {
        let mut f = Fake::default();
        f.always_lose = true;
        assert_eq!(acquire(&f, &req(USER, Channel::Web, "n", false)).await, Err(Refused::Busy));
    }
}
