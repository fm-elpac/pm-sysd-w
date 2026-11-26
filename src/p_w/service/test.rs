//! p_w::service 测试.

use std::{sync::Arc, time::Duration};

use super::{StopEvent, is_service, to_wide};

#[test]
fn to_wide_null_terminated() {
    let w = to_wide("pm_sysd_w_user");
    assert_eq!(w.len(), "pm_sysd_w_user".len() + 1);
    assert_eq!(w.last(), Some(&0));
}

#[test]
fn stop_event_request_flag() {
    let e = StopEvent::new();
    assert!(!e.is_requested());
    e.request();
    assert!(e.is_requested());
}

#[tokio::test]
async fn stop_event_wait_wakes_on_request() {
    let e = Arc::new(StopEvent::new());
    let e2 = Arc::clone(&e);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(10)).await;
        e2.request();
    });
    e.wait().await;
    assert!(e.is_requested());
}

#[test]
fn is_service_false_by_default() {
    assert!(!is_service());
}
