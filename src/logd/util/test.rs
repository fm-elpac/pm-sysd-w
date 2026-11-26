//! logd::util 模块测试.

use std::time::Instant;

use super::{instant_iso, now_iso, now_millis};

#[test]
fn now_iso_is_rfc3339_millis() {
    let s = now_iso();
    let parsed = chrono::DateTime::parse_from_rfc3339(&s).unwrap();
    assert!(s.ends_with('Z'));
    let delta = (chrono::Utc::now() - parsed.with_timezone(&chrono::Utc)).num_seconds();
    assert!(delta.abs() <= 2, "delta = {}", delta);
}

#[test]
fn now_millis_is_close_to_wall_clock() {
    let now = chrono::Utc::now().timestamp_millis();
    let got = now_millis();
    assert!((got - now).abs() <= 2000);
}

#[test]
fn instant_iso_is_close_to_now() {
    let i = Instant::now();
    let s = instant_iso(&i);
    let parsed = chrono::DateTime::parse_from_rfc3339(&s).unwrap();
    let delta = (chrono::Utc::now() - parsed.with_timezone(&chrono::Utc)).num_seconds();
    assert!(delta.abs() <= 2, "delta = {}", delta);
}
