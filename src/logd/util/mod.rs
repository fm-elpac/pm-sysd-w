//! logd 模块公共工具函数.

use std::time::Instant;

use chrono::{SecondsFormat, Utc};

/// 当前时间 (UTC, ISO 8601, 毫秒精度)
pub fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// 当前时间 (UTC, Unix 毫秒时间戳).
///
/// 用于记录 unit 运行状态的变化时间 (`status` 的 `since` 部分).
pub fn now_millis() -> i64 {
    Utc::now().timestamp_millis()
}

/// 把单调时钟 [`Instant`] 近似转换为 ISO 8601 时间戳 (UTC, 毫秒精度).
///
/// `Instant` 无法直接对应墙上时间, 这里用当前墙上时间减去此 `Instant` 已流逝的
/// 时长来反推一个近似值, 仅用于调试 / 日志序列化.
pub fn instant_iso(instant: &Instant) -> String {
    let elapsed = chrono::Duration::from_std(instant.elapsed())
        .expect("instant elapsed is within chrono duration range");
    (Utc::now() - elapsed).to_rfc3339_opts(SecondsFormat::Millis, true)
}

#[cfg(test)]
mod test;
