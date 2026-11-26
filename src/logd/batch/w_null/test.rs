//! batch::w_null 模块测试.

use super::{LogDebugNullResult, enabled_value};
use crate::jsonl::SdResLogI;

/// 构造一条测试日志
fn log(level: &str, msg: &str) -> SdResLogI {
    SdResLogI {
        ts: "ts".to_string(),
        level: level.to_string(),
        unit: None,
        src: "test".to_string(),
        seq: 0,
        msg: msg.to_string(),
    }
}

#[test]
fn add_counts_and_sizes_by_level() {
    let mut r = LogDebugNullResult::default();
    r.add(&log("info", "hello"));
    r.add(&log("warn", "ok"));
    r.add(&log("info", "world"));

    assert_eq!(r.count, 3);
    assert_eq!(r.byte, 12); // hello(5) + ok(2) + world(5)
    assert_eq!(r.count_by_level.get("info"), Some(&2));
    assert_eq!(r.count_by_level.get("warn"), Some(&1));
    assert_eq!(r.byte_by_level.get("info"), Some(&10));
    assert_eq!(r.byte_by_level.get("warn"), Some(&2));
}

#[test]
fn to_json_line_contains_tag_and_stats() {
    let mut r = LogDebugNullResult::default();
    r.add(&log("info", "abc"));

    let line = r.to_json_line();
    assert!(line.contains(r#""tag":"log-debug-null""#));
    assert!(line.contains(r#""count":1"#));
    assert!(line.contains(r#""byte":3"#));
}

#[test]
fn enabled_value_requires_exactly_one() {
    assert!(enabled_value("1"));
    assert!(!enabled_value("0"));
    assert!(!enabled_value(""));
    assert!(!enabled_value("true"));
}
