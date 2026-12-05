//! The pure part of the session limit: given the slots an account holds on one channel and the facts that make a slot
//! dead, decide which slot a new login takes, or that the account is at its limit. No database, no clock: the caller
//! hands in everything, so every branch is a plain unit test.
//!
//! An account has ONE pool of slots shared by both channels: a slot is `<account>:<k>` with `k < max_sessions(role)`,
//! and each slot says which channel its session lives on. A slot is DEAD (reusable) when its token has expired, the
//! account's token version moved on, its token id was revoked (logout, lock-out), or (script sessions only) the
//! account has no API grant now or the session was issued before the current grant. Anything else is LIVE and holds
//! its place.

use std::collections::HashSet;

use crate::roles::Channel;

/// What the store holds for one slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slot {
    pub k: usize,
    /// The channel the slot's session lives on.
    pub ch: Channel,
    pub jti: String,
    pub tv: u32,
    /// Issue time of the slot's token (whole seconds).
    pub iat: u64,
    /// When the slot stops counting (the token's expiry; a pending claim has a short one).
    pub expires_at: u64,
}

/// The facts that decide whether a slot is dead.
pub struct Facts<'a> {
    pub now: u64,
    pub current_tv: u32,
    /// Token ids marked revoked in `session_states` (only the ones of this account's slots need be given).
    pub revoked: &'a HashSet<String>,
    /// When the account's current API grant was made (whole seconds); `None` = the account has no grant now. Only
    /// script (api) slots look at it: without a grant they are dead, and so are those issued before it.
    pub api_grant_at: Option<u64>,
}

pub fn is_dead(slot: &Slot, f: &Facts<'_>) -> bool {
    if slot.expires_at <= f.now || slot.tv != f.current_tv || f.revoked.contains(&slot.jti) {
        return true;
    }
    match (slot.ch, f.api_grant_at) {
        (Channel::Web, _) => false,
        (Channel::Api, None) => true,
        (Channel::Api, Some(at)) => slot.iat < at,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Plan {
    /// Take slot `k`. `occupant` is the token id of a dead slot to replace (a conditional replace on exactly that
    /// id), or `None` for a slot that does not exist yet (an insert; the unique `_id` decides a race).
    Take { k: usize, occupant: Option<String> },
    /// Every slot holds a live session; these are their token ids (the login ends them, never shown).
    AtLimit { live: Vec<String> },
}

/// Pick the lowest usable slot. Slots with `k >= max` (the limit was lowered) are ignored here: they never block a
/// login and never count.
pub fn plan(max: usize, slots: &[Slot], f: &Facts<'_>) -> Plan {
    let mut live = Vec::new();
    for k in 0..max {
        match slots.iter().find(|s| s.k == k) {
            None => return Plan::Take { k, occupant: None },
            Some(s) if is_dead(s, f) => return Plan::Take { k, occupant: Some(s.jti.clone()) },
            Some(s) => live.push(s.jti.clone()),
        }
    }
    Plan::AtLimit { live }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(k: usize, jti: &str) -> Slot {
        Slot { k, ch: Channel::Web, jti: jti.into(), tv: 1, iat: 100, expires_at: 1000 }
    }
    fn api_slot(k: usize, jti: &str) -> Slot {
        Slot { ch: Channel::Api, ..slot(k, jti) }
    }
    fn facts(revoked: &HashSet<String>, grant: Option<u64>) -> Facts<'_> {
        Facts { now: 500, current_tv: 1, revoked, api_grant_at: grant }
    }

    #[test]
    fn an_empty_account_takes_slot_zero_by_insert() {
        let r = HashSet::new();
        assert_eq!(plan(1, &[], &facts(&r, None)), Plan::Take { k: 0, occupant: None });
    }

    #[test]
    fn the_lowest_free_slot_is_taken_and_live_ones_are_kept() {
        let r = HashSet::new();
        let f = facts(&r, None);
        assert_eq!(plan(3, &[slot(0, "a")], &f), Plan::Take { k: 1, occupant: None });
        assert_eq!(plan(3, &[slot(0, "a"), slot(2, "c")], &f), Plan::Take { k: 1, occupant: None });
    }

    #[test]
    fn at_the_limit_the_plan_says_so_and_lists_the_live_sessions() {
        let r = HashSet::new();
        let f = facts(&r, None);
        assert_eq!(plan(2, &[slot(0, "a"), slot(1, "b")], &f), Plan::AtLimit { live: vec!["a".into(), "b".into()] });
        assert_eq!(plan(1, &[slot(0, "a")], &f), Plan::AtLimit { live: vec!["a".into()] });
    }

    #[test]
    fn each_kind_of_dead_slot_is_taken_over_by_its_token_id() {
        let revoked: HashSet<String> = ["gone".to_string()].into();
        let none = HashSet::new();
        let take = |s: Slot| Plan::Take { k: 0, occupant: Some(s.jti.clone()) };
        // expired
        let mut s = slot(0, "old");
        s.expires_at = 500;
        assert_eq!(plan(1, &[s.clone()], &facts(&none, None)), take(s));
        // token version moved on
        let mut s = slot(0, "old");
        s.tv = 0;
        assert_eq!(plan(1, &[s.clone()], &facts(&none, None)), take(s));
        // revoked (logout)
        assert_eq!(plan(1, &[slot(0, "gone")], &facts(&revoked, None)), take(slot(0, "gone")));
        // api: issued before the current grant
        assert_eq!(plan(1, &[api_slot(0, "old")], &facts(&none, Some(101))), take(api_slot(0, "old")));
        // api: issued at or after the grant is live
        assert_eq!(
            plan(1, &[api_slot(0, "old")], &facts(&none, Some(100))),
            Plan::AtLimit { live: vec!["old".into()] }
        );
        // api without a grant (never given or taken away): dead
        assert_eq!(plan(1, &[api_slot(0, "old")], &facts(&none, None)), take(api_slot(0, "old")));
    }

    #[test]
    fn a_website_slot_never_looks_at_the_grant() {
        let none = HashSet::new();
        for grant in [None, Some(1), Some(10_000)] {
            assert_eq!(
                plan(1, &[slot(0, "a")], &facts(&none, grant)),
                Plan::AtLimit { live: vec!["a".into()] },
                "{grant:?}"
            );
        }
    }

    #[test]
    fn a_website_session_and_a_script_session_share_the_one_place() {
        let none = HashSet::new();
        let f = facts(&none, Some(50));
        assert_eq!(plan(1, &[slot(0, "w")], &f), Plan::AtLimit { live: vec!["w".into()] }, "web blocks api");
        assert_eq!(plan(1, &[api_slot(0, "s")], &f), Plan::AtLimit { live: vec!["s".into()] }, "api blocks web");
    }

    #[test]
    fn slots_beyond_the_limit_are_ignored() {
        let none = HashSet::new();
        let f = facts(&none, None);
        // a larger limit was lowered to 1: slot 1 and 2 neither block nor count
        assert_eq!(plan(1, &[slot(0, "a"), slot(1, "b"), slot(2, "c")], &f), Plan::AtLimit { live: vec!["a".into()] });
        assert_eq!(plan(1, &[slot(1, "b")], &f), Plan::Take { k: 0, occupant: None });
    }

    #[test]
    fn a_dead_slot_below_a_live_one_is_taken_first() {
        let none = HashSet::new();
        let mut dead = slot(0, "d");
        dead.expires_at = 1;
        assert_eq!(
            plan(2, &[dead, slot(1, "b")], &facts(&none, None)),
            Plan::Take { k: 0, occupant: Some("d".into()) }
        );
    }
}
