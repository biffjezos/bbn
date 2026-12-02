//! A per-client-address request limit for the gateway, on the library's `Throttle` and `MemoryAttempts`.
//!
//! What the library adds over the plain per-address counter the gateway had: IPv6 addresses are grouped by their
//! /64 (one subscriber controls a whole /64, so counting single addresses lets a client rotate its way past the
//! limit), memory is bounded (a flood of distinct addresses cannot grow it without limit), and a refused request is
//! not counted (being refused does not extend the wait). The client address itself is found by the gateway
//! (`proxy::client_ip`, measured against Railway's proxy), not by the library.

use std::{net::IpAddr, time::Duration};

use hmmly_auth_core::{Decision, Limit, Limits, MemoryAttempts, Throttle, TrustedProxies};

/// Live keys the counter store holds at most; at the cap new clients are refused (see [`IpLimiter::admit`]).
const DEFAULT_CAPACITY: usize = 100_000;

pub struct IpLimiter {
    throttle: Throttle<MemoryAttempts>,
    max: u32,
    window: Duration,
}

impl IpLimiter {
    /// At most `max` requests per `window` for each client address.
    pub fn new(max: u32, window: Duration) -> Self {
        Self::with_capacity(max, window, DEFAULT_CAPACITY)
    }

    pub fn with_capacity(max: u32, window: Duration, capacity: usize) -> Self {
        let limits = Limits { per_ip: Some(Limit { max, window }), global: None, per_account: None };
        Self { throttle: Throttle::new(MemoryAttempts::new(capacity), limits, TrustedProxies::none()), max, window }
    }

    pub fn max(&self) -> u32 {
        self.max
    }

    pub fn window(&self) -> Duration {
        self.window
    }

    /// Count one request from `ip`: `true` = go ahead, `false` = over the limit. It also answers `false` when the
    /// counter store is full or fails: the limiter fails closed, because letting everything through would switch
    /// the limit off exactly when somebody is flooding it.
    pub async fn admit(&self, ip: IpAddr) -> bool {
        match self.throttle.admit(ip).await {
            Ok(Decision::Allowed) => true,
            Ok(Decision::Limited { .. }) => false,
            Err(e) => {
                eprintln!("[limiter] counter store: {e}");
                false
            }
        }
    }
}
