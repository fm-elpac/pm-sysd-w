//! debug 空日志写入线程 (类似 `/dev/null`).
//!
//! 通过环境变量 [`ENV_SYSD_DEBUG_LOG_NULL`] (`SYSD_DEBUG_LOG_NULL=1`) 启用,
//! 启用后禁用其余日志写入线程 (数据库模式与日志文件模式).
//!
//! 本写入线程不做任何实际写入, 只统计接收到的日志条数与日志内容 (`msg`) 字节数,
//! 在退出前用 [`log::debug!`] 输出单行 JSON, 供日志写入压力测试脚本解析.
//!
//! 字节口径与压力测试脚本的 "入库字节" 一致: 只统计日志内容 (`msg`) 字段,
//! 不含 `ts` / `level` / `unit` 等元数据.

use std::{collections::HashMap, env, sync::mpsc, thread};

use log::{debug, error};

use crate::{
    jsonl::{SdResLogClean, SdResLogI},
    logd::{BatchIn, BatchOut, LogBatch, LogdError},
};

/// 启用 debug 空日志写入线程的环境变量
pub const ENV_SYSD_DEBUG_LOG_NULL: &str = "SYSD_DEBUG_LOG_NULL";

/// 判断环境变量 `SYSD_DEBUG_LOG_NULL` 是否等于 `"1"`
pub fn log_null_enabled() -> bool {
    env::var(ENV_SYSD_DEBUG_LOG_NULL)
        .map(|v| enabled_value(&v))
        .unwrap_or(false)
}

/// 判断环境变量值是否表示启用 (`"1"`)
fn enabled_value(v: &str) -> bool {
    v == "1"
}

/// debug 空日志写入线程的统计结果
#[derive(Debug, Clone, Default)]
pub struct LogDebugNullResult {
    /// 接收日志总条数
    pub count: u64,
    /// 各 level 日志条数
    pub count_by_level: HashMap<String, u64>,
    /// 日志内容 (`msg`) 总大小 (字节)
    pub byte: u64,
    /// 各 level 日志内容 (`msg`) 总大小 (字节)
    pub byte_by_level: HashMap<String, u64>,
}

impl LogDebugNullResult {
    /// 累计一条日志的统计
    fn add(&mut self, m: &SdResLogI) {
        let size = m.msg.len() as u64;
        self.count = self.count.saturating_add(1);
        self.byte = self.byte.saturating_add(size);
        *self.count_by_level.entry(m.level.clone()).or_insert(0) += 1;
        *self.byte_by_level.entry(m.level.clone()).or_insert(0) += size;
    }

    /// 生成单行 JSON 文本 (含识别标记 `tag`)
    fn to_json_line(&self) -> String {
        serde_json::json!({
            "tag": "log-debug-null",
            "count": self.count,
            "count_by_level": self.count_by_level,
            "byte": self.byte,
            "byte_by_level": self.byte_by_level,
        })
        .to_string()
    }

    /// 用 `debug!` 输出统计 (单行 JSON)
    fn debug_log(&self) {
        debug!("{}", self.to_json_line());
    }
}

/// debug 空日志写入线程句柄
#[derive(Clone)]
pub struct LogDebugNullW {
    /// 日志写入线程消息通道 (发送 `BatchOut::Exit` 命令)
    tx: mpsc::Sender<Vec<BatchOut>>,
}

impl LogDebugNullW {
    /// 启动 debug 空日志写入线程.
    ///
    /// `batch` 为日志批发线程句柄, 告诉本线程去哪里取货.
    pub fn spawn(batch: LogBatch) -> Result<Self, LogdError> {
        let (tx, rx) = mpsc::channel::<Vec<BatchOut>>();

        let tx_w = tx.clone();
        thread::Builder::new()
            .name("pm-sysd-w-log-null".to_string())
            .spawn(move || null_writer(batch, tx_w, rx))
            .map_err(|e| LogdError::Msg(t!("logd.err_spawn_writer", err = e).to_string()))?;

        Ok(Self { tx })
    }

    /// 请求 debug 空日志写入线程退出 (非阻塞, 不等待处理完成)
    pub fn exit(&self) -> Result<(), LogdError> {
        self.tx
            .send(vec![BatchOut::Exit])
            .map_err(|_| LogdError::Msg(t!("logd.err_writer_stopped").to_string()))
    }
}

/// debug 空日志写入线程主循环.
///
/// 与其他日志写入线程一致: 从日志批发线程取货, 处理日志 / flush / clean 命令,
/// 处理完再请求下一批货. 日志只计数不写入, flush / clean 立即返回成功.
fn null_writer(
    batch: LogBatch,
    tx: mpsc::Sender<Vec<BatchOut>>,
    rx: mpsc::Receiver<Vec<BatchOut>>,
) {
    let mut stats = LogDebugNullResult::default();

    // 启动后先请求第一批货
    if let Err(e) = batch.send(BatchIn::Get(tx.clone())) {
        error!("{}", t!("logd.err_writer_send_first_get", err = e));
        stats.debug_log();
        return;
    }

    while let Ok(cmds) = rx.recv() {
        let mut exit = false;
        for cmd in cmds {
            match cmd {
                BatchOut::Log(logs) => {
                    for m in logs {
                        stats.add(&m);
                    }
                }
                BatchOut::Clean(cmd) => {
                    // 无实际存储, clean 立即返回成功 (无可清理数据).
                    // 请求方可能已取消等待, 此时 receiver 已丢弃, 忽略发送失败.
                    let _ = cmd.reply.send(Ok(SdResLogClean {
                        cleaned_count: Some(0),
                        retained_count: Some(0),
                        cleaned_byte: 0,
                        retained_byte: 0,
                    }));
                }
                BatchOut::Flush(ack) => {
                    // 无实际存储, flush 立即返回成功.
                    // 请求方可能已取消等待, 此时 receiver 已丢弃, 忽略发送失败.
                    let _ = ack.send(());
                }
                BatchOut::Exit => {
                    exit = true;
                }
            }
        }
        if exit {
            stats.debug_log();
            return;
        }

        // 处理完成, 请求下一批货
        if let Err(e) = batch.send(BatchIn::Get(tx.clone())) {
            error!("{}", t!("logd.err_writer_send_get", err = e));
            stats.debug_log();
            return;
        }
    }

    // 批发线程停止 (通道关闭)
    stats.debug_log();
}

#[cfg(test)]
mod test;
