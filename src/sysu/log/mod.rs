//! pm-sysd-log 使用的 journalctl 风格输出.
//!
//! 本模块只包含模仿 `journalctl` 的渲染函数. pm-sysd-w 专属的日志清理结果
//! 打印已移到 `cli::log::print`.
//!
//! 初版实现 journalctl 的 short 格式:
//! `MMM DD HH:MM:SS hostname unit: message`.
//!
//! 每条日志带有 `src` 与 `seq` (见 [`SdResLogI`]). `seq` 由同一个 `src`
//! 在日志源头连续分配, 因此相邻两条同源日志的 `seq` 不连续说明中间有日志被丢弃.
//! 本模块据此在输出中插入 journalctl 风格的提示行 (`-- ... --`), 显示丢失条数.

use std::collections::HashMap;

use chrono::{DateTime, Local};

use crate::{jsonl::SdResLogI, pa::hostname};

/// 打印日志 (模仿 journalctl 的 short 格式)
pub fn print_logs(logs: &[SdResLogI]) {
    let host = hostname();
    for line in format_logs(logs, &host) {
        println!("{}", line);
    }
}

/// 把日志渲染为若干输出行 (不含行尾换行).
///
/// 按 `(unit, src)` 跟踪上一条日志的 `seq`, 发现不连续时先插入一条丢失提示行.
fn format_logs(logs: &[SdResLogI], host: &str) -> Vec<String> {
    let mut out = Vec::with_capacity(logs.len());
    // `(unit, src)` -> 最近一条已输出日志的 seq
    let mut last_seq: HashMap<(Option<&str>, &str), u32> = HashMap::new();

    for e in logs {
        let key = (e.unit.as_deref(), e.src.as_str());
        if let Some(&prev) = last_seq.get(&key) {
            if let Some(lost) = lost_between(prev, e.seq) {
                out.push(lost_marker(lost, e));
            }
        }
        last_seq.insert(key, e.seq);

        let program = e.unit.as_deref().unwrap_or("pm-sysd-w");
        out.push(format!(
            "{} {} {}: {}",
            format_ts(&e.ts),
            host,
            program,
            e.msg
        ));
    }
    out
}

/// 根据相邻两条同源日志的 `seq` 计算丢失条数.
///
/// 返回 `None` 表示不报告, 有以下情况:
///
/// - `seq` 连续 (没有丢失), 或重复.
/// - `seq` 回退: 对应的 `src` 重新创建 (例如 unit 重启), `seq` 从 0 重新计数.
///
/// `seq` 为 `u32`, 允许回卷. 用回卷减法得到正向差值, 差值超过 `i32::MAX`
/// 时视为回退 (实际不可能连续丢失这么多条日志).
fn lost_between(prev: u32, cur: u32) -> Option<u32> {
    let diff = cur.wrapping_sub(prev);
    if (diff as i32) <= 1 {
        return None;
    }
    Some(diff - 1)
}

/// 构造日志丢失提示行 (journalctl 风格的 `-- ... --`).
///
/// 不涉及 i18n: 模仿 systemd 输出的部分只输出英文 (见 `doc/dev/i18n.md`).
fn lost_marker(lost: u32, e: &SdResLogI) -> String {
    match e.unit.as_deref() {
        Some(unit) => format!(
            "-- {} log entries lost (unit: {}, src: {}) --",
            lost, unit, e.src
        ),
        None => format!("-- {} log entries lost (src: {}) --", lost, e.src),
    }
}

/// 时间戳 (UTC ISO 8601) -> 本地时间 `MMM DD HH:MM:SS`
fn format_ts(ts: &str) -> String {
    match DateTime::parse_from_rfc3339(ts) {
        Ok(dt) => dt
            .with_timezone(&Local)
            .format("%b %d %H:%M:%S")
            .to_string(),
        Err(_) => ts.to_string(),
    }
}

#[cfg(test)]
mod test;
