//! The gateway's per-address limit: the count, IPv6 grouping, window, bounded memory.

use std::{net::IpAddr, time::Duration};

use super::IpLimiter;

fn ip(s: &str) -> IpAddr {
    s.parse().unwrap()
}

#[tokio::test]
async fn at_most_max_requests_per_address_and_window() {
    let l = IpLimiter::new(3, Duration::from_secs(60));
    let a = ip("203.0.113.1");
    for i in 0..3 {
        assert!(l.admit(a).await, "request {i} is within the limit");
    }
    assert!(!l.admit(a).await, "the fourth is over it");
    assert!(!l.admit(a).await, "and so is the fifth");
    // another client has its own count
    assert!(l.admit(ip("203.0.113.2")).await);
    assert_eq!((l.max(), l.window()), (3, Duration::from_secs(60)));
}

#[tokio::test]
async fn the_window_ends_and_a_refused_request_does_not_extend_it() {
    let l = IpLimiter::new(2, Duration::from_millis(150));
    let a = ip("203.0.113.1");
    assert!(l.admit(a).await && l.admit(a).await);
    for _ in 0..5 {
        assert!(!l.admit(a).await);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(l.admit(a).await, "admitted again once the window ended, however often it was refused before");
}

#[tokio::test]
async fn an_ipv6_client_cannot_rotate_addresses_inside_its_prefix() {
    let l = IpLimiter::new(2, Duration::from_secs(60));
    // two addresses of the same /64 share ONE count; a client owns the whole /64
    assert!(l.admit(ip("2001:db8:1:2::1")).await);
    assert!(l.admit(ip("2001:db8:1:2:aaaa:bbbb:cccc:dddd")).await);
    assert!(!l.admit(ip("2001:db8:1:2::ffff")).await, "a third address of the same /64 is over the limit");
    // another /64 and an IPv4 address are separate clients
    assert!(l.admit(ip("2001:db8:1:3::1")).await);
    assert!(l.admit(ip("203.0.113.9")).await);
}

#[tokio::test]
async fn memory_is_bounded_and_a_full_store_fails_closed() {
    let l = IpLimiter::with_capacity(5, Duration::from_secs(60), 3);
    for last in 1..=3 {
        assert!(l.admit(ip(&format!("203.0.113.{last}"))).await);
    }
    // a fourth distinct client does not fit: refused (never silently let through)
    assert!(!l.admit(ip("203.0.113.4")).await);
    // clients already counted keep working up to their limit
    assert!(l.admit(ip("203.0.113.1")).await);
}
