//! sysu::log 模块测试.

use super::{format_logs, format_ts, lost_between, lost_marker};
use crate::jsonl::SdResLogI;

/// 构造一条测试日志
fn log(unit: Option<&str>, src: &str, seq: u32, msg: &str) -> SdResLogI {
    SdResLogI {
        ts: "2026-01-01T00:00:00Z".to_string(),
        level: "info".to_string(),
        unit: unit.map(str::to_string),
        src: src.to_string(),
        seq,
        msg: msg.to_string(),
    }
}

#[test]
fn format_ts_fallback() {
    assert_eq!(format_ts("not-a-time"), "not-a-time");
}

#[test]
fn format_ts_valid() {
    let input = "2026-01-01T00:00:00Z";
    let out = format_ts(input);
    assert!(!out.is_empty());
    assert_ne!(out, input);
}

#[test]
fn lost_between_continuous() {
    assert_eq!(lost_between(0, 1), None);
    assert_eq!(lost_between(41, 42), None);
}

#[test]
fn lost_between_duplicate() {
    assert_eq!(lost_between(7, 7), None);
}

#[test]
fn lost_between_gap() {
    assert_eq!(lost_between(0, 3), Some(2));
    assert_eq!(lost_between(10, 15), Some(4));
}

#[test]
fn lost_between_wrap() {
    // 32 bit 回卷, 中间丢失 2 条
    assert_eq!(lost_between(u32::MAX - 1, 1), Some(2));
    assert_eq!(lost_between(u32::MAX, 0), None);
}

#[test]
fn lost_between_backward_is_reset() {
    // seq 回退说明 src 重新创建, 不报告丢失
    assert_eq!(lost_between(5, 2), None);
    assert_eq!(lost_between(100, 0), None);
}

#[test]
fn lost_marker_with_unit() {
    let e = log(Some("foo.service"), "ServiceS", 3, "x");
    assert_eq!(
        lost_marker(5, &e),
        "-- 5 log entries lost (unit: foo.service, src: ServiceS) --"
    );
}

#[test]
fn lost_marker_without_unit() {
    let e = log(None, "init", 3, "x");
    assert_eq!(lost_marker(5, &e), "-- 5 log entries lost (src: init) --");
}

#[test]
fn format_logs_inserts_marker_on_gap() {
    let logs = vec![
        log(Some("foo.service"), "ServiceS", 0, "a"),
        log(None, "init", 0, "b"),
        log(Some("foo.service"), "ServiceS", 4, "c"),
    ];
    let out = format_logs(&logs, "host");
    assert_eq!(out.len(), 4);
    assert!(out[0].ends_with(" host foo.service: a"));
    assert!(out[1].ends_with(" host pm-sysd-w: b"));
    // 丢失提示行插在缺口之后的日志之前
    assert_eq!(
        out[2],
        "-- 3 log entries lost (unit: foo.service, src: ServiceS) --"
    );
    assert!(out[3].ends_with(" host foo.service: c"));
}

#[test]
fn format_logs_ignores_first_entry_and_seq_reset() {
    // 本页第一条只作基线; 后续 seq 回退 (src 重新创建) 不报告丢失
    let logs = vec![
        log(Some("foo.service"), "ServiceS", 100, "a"),
        log(Some("foo.service"), "ServiceS", 5, "b"),
    ];
    let out = format_logs(&logs, "host");
    assert_eq!(out.len(), 2);
}

#[test]
fn format_logs_tracks_src_separately() {
    // 同一 unit 下不同 src 独立编号, 不应互相误报
    let logs = vec![
        log(Some("foo.service"), "ServiceS", 0, "a"),
        log(Some("foo.service"), "pid-1", 0, "b"),
        log(Some("foo.service"), "ServiceS", 1, "c"),
        log(Some("foo.service"), "pid-1", 1, "d"),
    ];
    let out = format_logs(&logs, "host");
    assert_eq!(out.len(), 4);
}
