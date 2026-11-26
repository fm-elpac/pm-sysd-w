//! warn 模块测试.

use std::time::{Duration, Instant};

use super::RateLimitState;

#[test]
fn warn_rate_limit_per_key() {
    let mut st = RateLimitState::default();
    let t0 = Instant::now();

    // 不同 key 独立限速, 不会互相饿死
    assert!(st.process("a", "a", t0, Duration::from_secs(1)));
    assert!(st.process("b", "b", t0, Duration::from_secs(1)));
    // 同一 key 在限速窗口内被抑制
    assert!(!st.process(
        "a",
        "a",
        t0 + Duration::from_millis(100),
        Duration::from_secs(1)
    ));
    assert!(!st.process(
        "b",
        "b",
        t0 + Duration::from_millis(100),
        Duration::from_secs(1)
    ));
    // 超过限速间隔后可再次输出
    assert!(st.process(
        "a",
        "a",
        t0 + Duration::from_secs(1),
        Duration::from_secs(1)
    ));
    assert!(st.process(
        "b",
        "b",
        t0 + Duration::from_secs(1),
        Duration::from_secs(1)
    ));
}

#[test]
fn warn_rate_limit_cleanup() {
    let mut st = RateLimitState::default();
    let t0 = Instant::now();

    // 首次调用: 插入 a, 并触发第一次清理 (记录 last_cleanup = t0)
    assert!(st.process("a", "a", t0, Duration::from_secs(1)));
    assert_eq!(st.keys.len(), 1);

    // 1 秒后插入 b: 距上次清理 1 秒, 清理动作本身被限速, 不触发清理
    assert!(st.process(
        "b",
        "b",
        t0 + Duration::from_secs(1),
        Duration::from_secs(1)
    ));
    assert_eq!(st.keys.len(), 2);

    // 3 秒后调用 a: 距上次清理 3 秒, 超过 2 倍限速间隔, 触发清理.
    // a 本次输出更新了自己的时间, 被保留; b 超过 1 倍间隔未输出, 被丢弃
    assert!(st.process(
        "a",
        "a",
        t0 + Duration::from_secs(3),
        Duration::from_secs(1)
    ));
    assert_eq!(st.keys.len(), 1);
    assert!(st.keys.contains_key("a"));
    assert!(!st.keys.contains_key("b"));
}
