//! [`LogSrc`]: 实际写入日志的句柄 (生成 `seq`) 与日志级别常量.

use std::sync::atomic::{AtomicU32, Ordering};

use tokio::sync::oneshot;

use crate::jsonl::SdResLogI;

use super::super::{BatchIn, now_iso, warn_rate_limited};
use super::unit::{LogUnitSender, M};

/// 日志级别: debug
pub const LEVEL_DEBUG: &str = "debug";
/// 日志级别: info
pub const LEVEL_INFO: &str = "info";
/// 日志级别: warn
pub const LEVEL_WARN: &str = "warn";
/// 日志级别: error
pub const LEVEL_ERROR: &str = "error";
/// 日志级别: subprocess stdout
pub const LEVEL_STDOUT: &str = "stdout";
/// 日志级别: subprocess stderr
pub const LEVEL_STDERR: &str = "stderr";
/// 日志级别: 日志丢弃汇总 (内部使用, 由 [`LogUnit`](super::LogUnit) 限速写出)
pub const LEVEL_LOST: &str = "lost";

/// 实际写入日志的 API (不可 clone, 相同 unit 值下不可同时存在 2 个同名 src).
///
/// 负责生成 `seq`, 只向 [`LogUnit`](super::LogUnit) 发送消息 (等待投递完成,
/// 不等待处理完成).
pub struct LogSrc {
    /// 所属 unit 的写入入口
    sender: LogUnitSender,
    /// 日志来源 (src)
    src: String,
    /// 日志序列号 (32 bit, 从 0 递增, 允许回卷)
    seq: AtomicU32,
}

impl LogSrc {
    /// 创建 LogSrc (由 [`LogD::src`](super::LogD::src) 或
    /// [`LogUnitSender::src`] 调用).
    ///
    /// 创建后立即给自己写一条 `debug` 日志, 内容为 `new`, seq 为 `0`, 用于标记
    /// LogSrc 的开始.
    pub(super) async fn new(sender: LogUnitSender, name: String) -> Self {
        let s = Self::new_0(sender, name);
        s.debug("new").await;

        s
    }

    /// 创建 LogSrc, 但不写起始 `new` 日志 (内部使用, 例如 lost 汇总)
    pub(super) fn new_0(sender: LogUnitSender, name: String) -> Self {
        Self {
            sender,
            src: name,
            seq: AtomicU32::new(0),
        }
    }

    /// 日志来源 (src) 名称
    pub fn name(&self) -> &str {
        &self.src
    }

    /// 写入 debug 日志
    pub async fn debug(&self, msg: &str) {
        self.log(LEVEL_DEBUG, msg).await;
    }

    /// 写入 info 日志
    pub async fn info(&self, msg: &str) {
        self.log(LEVEL_INFO, msg).await;
    }

    /// 写入 warn 日志
    pub async fn warn(&self, msg: &str) {
        self.log(LEVEL_WARN, msg).await;
    }

    /// 写入 error 日志
    pub async fn error(&self, msg: &str) {
        self.log(LEVEL_ERROR, msg).await;
    }

    /// 等待本 LogSrc 之前写入的日志都 (尝试) 投递到日志批发线程 (允许丢弃).
    ///
    /// 只保证到 unit 汇集 task 的 `try_send`, 不涉及日志批发线程及之后的行为
    /// (那部分由 [`LogD::flush`](crate::logd::LogD::flush) 负责).
    pub async fn flush(&self) {
        let (tx, rx) = oneshot::channel();
        // 先等待投递到 unit 汇集 task, 再等待它处理完之前的日志
        let sent = match self.sender.tx.send(M::Batch(BatchIn::Flush(tx))).await {
            Ok(()) => rx.await.is_ok(),
            Err(_) => false,
        };

        if !sent {
            warn_rate_limited(
                "log-flush-failed",
                &t!("logd.flush_src_failed"),
                self.sender.warn_interval_min,
            );
        }
    }

    /// 写入指定 level 的日志 (用于 [`LogProc`](crate::logd::LogProc) 写入).
    ///
    /// 等待投递到 unit 汇集 task, 不等待处理完成. 通道关闭说明 task 已退出,
    /// 此时丢弃日志并限速警告.
    pub(crate) async fn log(&self, level: &str, msg: &str) {
        let i = self.log_0(level, msg);
        if self.sender.tx.send(M::Batch(i)).await.is_err() {
            warn_rate_limited(
                "log-write-failed",
                &t!("logd.drop_log"),
                self.sender.warn_interval_min,
            );
        }
    }

    /// 构造一条日志的 [`BatchIn`], 不发送 (供内部复用, 如 lost 汇总)
    pub(crate) fn log_0(&self, level: &str, msg: &str) -> BatchIn {
        BatchIn::Log(self.build_logs(level, msg))
    }

    /// 构造一条日志的所有分片 (超长拆分).
    fn build_logs(&self, level: &str, msg: &str) -> Vec<SdResLogI> {
        let ts = now_iso();

        let mut logs = Vec::new();
        for chunk in split_msg(msg, self.sender.line_byte) {
            let seq = self.seq.fetch_add(1, Ordering::Relaxed);
            logs.push(SdResLogI {
                ts: ts.clone(),
                level: level.to_string(),
                unit: self.sender.unit.clone(),
                src: self.src.clone(),
                seq,
                msg: chunk,
            });
        }
        logs
    }
}

/// 把超长日志按 UTF-8 字符边界拆分为若干段
fn split_msg(msg: &str, max: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = msg;
    while rest.len() > max {
        let mut end = max;
        while end > 0 && !rest.is_char_boundary(end) {
            end -= 1;
        }
        out.push(rest[..end].to_string());
        rest = &rest[end..];
    }
    out.push(rest.to_string());
    out
}

#[cfg(test)]
mod test;
