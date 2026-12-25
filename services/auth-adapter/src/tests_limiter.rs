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
        assert!(l.admit(a).await.is_ok(), "request {i} is within the limit");
    }
    assert!(l.admit(a).await.is_err(), "the fourth is over it");
    assert!(l.admit(a).await.is_err(), "and so is the fifth");
    // another client has its own count
    assert!(l.admit(ip("203.0.113.2")).await.is_ok());
    assert_eq!((l.max(), l.window()), (3, Duration::from_secs(60)));
}

#[tokio::test]
async fn the_window_ends_and_a_refused_request_does_not_extend_it() {
    let l = IpLimiter::new(2, Duration::from_millis(150));
    let a = ip("203.0.113.1");
    assert!(l.admit(a).await.is_ok() && l.admit(a).await.is_ok());
    for _ in 0..5 {
        assert!(l.admit(a).await.is_err());
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(l.admit(a).await.is_ok(), "admitted again once the window ended, however often it was refused before");
}

#[tokio::test]
async fn an_ipv6_client_cannot_rotate_addresses_inside_its_prefix() {
    let l = IpLimiter::new(2, Duration::from_secs(60));
    // two addresses of the same /64 share ONE count; a client owns the whole /64
    assert!(l.admit(ip("2001:db8:1:2::1")).await.is_ok());
    assert!(l.admit(ip("2001:db8:1:2:aaaa:bbbb:cccc:dddd")).await.is_ok());
    assert!(l.admit(ip("2001:db8:1:2::ffff")).await.is_err(), "a third address of the same /64 is over the limit");
    // another /64 and an IPv4 address are separate clients
    assert!(l.admit(ip("2001:db8:1:3::1")).await.is_ok());
    assert!(l.admit(ip("203.0.113.9")).await.is_ok());
}

#[tokio::test]
async fn memory_is_bounded_and_a_full_store_fails_closed() {
    let l = IpLimiter::with_capacity(5, Duration::from_secs(60), 3);
    for last in 1..=3 {
        assert!(l.admit(ip(&format!("203.0.113.{last}"))).await.is_ok());
    }
    // a fourth distinct client does not fit: refused (never silently let through)
    assert!(l.admit(ip("203.0.113.4")).await.is_err());
    // clients already counted keep working up to their limit
    assert!(l.admit(ip("203.0.113.1")).await.is_ok());
}

#[tokio::test]
async fn a_refusal_names_the_wait_in_whole_seconds_and_it_shrinks() {
    let l = IpLimiter::new(1, Duration::from_secs(10));
    let a = ip("203.0.113.1");
    assert!(l.admit(a).await.is_ok());
    let first = l.admit(a).await.unwrap_err();
    assert!((1..=10).contains(&first), "the wait is within the window: {first}");
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let later = l.admit(a).await.unwrap_err();
    assert!(later >= 1 && later < first, "the wait shrinks as time passes: {first} then {later}");
}

#[tokio::test]
async fn a_sub_second_wait_is_rounded_up_to_one_second() {
    let l = IpLimiter::new(1, Duration::from_millis(300));
    let a = ip("203.0.113.1");
    assert!(l.admit(a).await.is_ok());
    assert_eq!(l.admit(a).await, Err(1));
}

#[tokio::test]
async fn a_full_store_refuses_with_the_fixed_wait() {
    let l = IpLimiter::with_capacity(5, Duration::from_secs(60), 1);
    assert!(l.admit(ip("203.0.113.1")).await.is_ok());
    assert_eq!(l.admit(ip("203.0.113.2")).await, Err(super::STORE_FAILURE_WAIT_SECS));
}

#[tokio::test]
async fn a_sender_gets_the_limit_per_window_and_a_refused_send_is_not_counted() {
    let l = crate::SendLimiter::default();
    let w = std::time::Duration::from_secs(60);
    assert!(l.admit("a", 2, w).await && l.admit("a", 2, w).await);
    assert!(!l.admit("a", 2, w).await, "the third is refused");
    assert!(l.admit("b", 2, w).await, "another account has its own count");
    assert!(l.admit("a", 3, w).await, "a raised limit counts at once, and the refused send was not counted");
    assert!(!l.admit("c", 0, w).await, "a limit of 0 sends nothing");
}
