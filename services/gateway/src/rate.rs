// ── Rate limiting + health cache ──────────────────────────────────────────────

use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use serde_json::Value;

// ── Per-client-address limiters ──────────────────────────────────────────────
//
// The counting is `bbn_auth::IpLimiter` (the library's throttle: IPv6 by /64, bounded memory, fails closed).

use bbn_auth::IpLimiter;

/// A limiter whose max/window can be changed at runtime (admin settings). Handlers clone the inner `Arc` under a
/// short read lock; the refresh task swaps it, but ONLY when a setting really changed (`retune`): swapping a fresh
/// limiter in every minute would reset every count every minute, and a 15-minute login window would then allow its
/// attempts again each minute.
pub type LiveLimiter = Arc<std::sync::RwLock<Arc<IpLimiter>>>;

pub fn live_lim(max: u32, window: Duration) -> LiveLimiter {
    Arc::new(std::sync::RwLock::new(Arc::new(IpLimiter::new(max, window))))
}

/// `Ok(())` = go ahead, `Err(seconds)` = over the limit, wait that long.
pub async fn check_lim(lim: &LiveLimiter, ip: IpAddr) -> Result<(), u64> {
    let current = lim.read().unwrap().clone();
    current.admit(ip).await
}

/// Apply new settings: the limiter (and its counts) is replaced only if `max` or `window` differ. Returns whether it was.
pub fn retune(lim: &LiveLimiter, max: u32, window: Duration) -> bool {
    let mut guard = lim.write().unwrap();
    if guard.max() == max && guard.window() == window {
        return false;
    }
    *guard = Arc::new(IpLimiter::new(max, window));
    true
}

// ── Per-userId WS send buckets ────────────────────────────────────────────────

pub type SendBuckets = Arc<Mutex<HashMap<String, (u32, Instant)>>>;

pub const WS_SEND_LIMIT: u32 = 10;
pub const WS_SEND_WINDOW: Duration = Duration::from_millis(10_000);

pub fn ws_check_send(buckets: &SendBuckets, user_id: &str) -> bool {
    let mut b = buckets.lock().unwrap();
    let now = Instant::now();
    if b.len() >= 10_000 {
        b.retain(|_, (_, started)| now.duration_since(*started) < WS_SEND_WINDOW); // expired windows only: bounded memory
    }
    let entry = b.entry(user_id.to_string()).or_insert((0, now));
    if now.duration_since(entry.1) >= WS_SEND_WINDOW {
        *entry = (0, now);
    }
    entry.0 += 1;
    entry.0 <= WS_SEND_LIMIT
}

// ── Health cache (30 s TTL) ───────────────────────────────────────────────────

pub struct HealthCache {
    pub body: Value,
    pub status: u16,
    pub expires_at: Instant,
}

pub const HEALTH_CACHE_TTL: Duration = Duration::from_secs(30);

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[tokio::test]
    async fn a_refresh_with_unchanged_settings_keeps_the_counts() {
        let lim = live_lim(2, Duration::from_secs(900));
        let a = ip("203.0.113.1");
        assert!(check_lim(&lim, a).await.is_ok() && check_lim(&lim, a).await.is_ok());
        assert!(check_lim(&lim, a).await.is_err());
        // the refresh task runs every minute with the same values: nothing may reset
        for _ in 0..3 {
            assert!(!retune(&lim, 2, Duration::from_secs(900)), "unchanged settings must not replace the limiter");
            assert!(check_lim(&lim, a).await.is_err(), "the count survived the refresh");
        }
        // an admin changes the setting: the new limiter starts counting again
        assert!(retune(&lim, 5, Duration::from_secs(900)));
        assert!(check_lim(&lim, a).await.is_ok());
        assert!(retune(&lim, 5, Duration::from_secs(60)), "a changed window counts as a change too");
    }

    #[test]
    fn ws_send_buckets_stay_bounded() {
        let buckets: SendBuckets = Arc::new(Mutex::new(HashMap::new()));
        for i in 0..10_000 {
            buckets
                .lock()
                .unwrap()
                .insert(format!("u{i}"), (1, Instant::now() - WS_SEND_WINDOW - Duration::from_secs(1)));
        }
        assert!(ws_check_send(&buckets, "new-user"));
        assert!(buckets.lock().unwrap().len() < 10, "expired entries were dropped");
        for _ in 0..WS_SEND_LIMIT - 1 {
            assert!(ws_check_send(&buckets, "new-user"));
        }
        assert!(!ws_check_send(&buckets, "new-user"), "the per-user limit still holds");
    }
}
