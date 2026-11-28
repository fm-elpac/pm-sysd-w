//! 日志写入线程: [`DbLogW`] 与日志写入底层操作.
//!
//! 本模块只负责执行: 通过日志批发句柄取走日志或清理命令, 按参数执行.
//! 日志自动清理的调度 (间隔 / 保留时长) 由 `crate::logd` 负责.

use std::{sync::mpsc, thread, time::Duration};

use log::{error, info};

use crate::{
    conf::limit::SysdLimit,
    jsonl::{SdResLogClean, SdResLogI},
    logd::{BatchIn, BatchOut, LogBatch, warn_rate_limited},
};

use super::{DbError, init::Db};

/// 日志写入线程句柄 (类似 [`super::rw::DbClient`])
#[derive(Clone)]
pub struct DbLogW {
    /// 日志写入线程消息通道 (发送 `BatchOut::Exit` 命令)
    tx: mpsc::Sender<Vec<BatchOut>>,
}

impl DbLogW {
    /// 打开 (或创建) 日志数据库, 并启动日志写入线程.
    ///
    /// `batch` 为日志批发线程句柄, 告诉日志写入线程去哪里 "批发" 日志与清理命令.
    pub fn spawn(
        path: &str,
        log_no_index: bool,
        batch: LogBatch,
        limit: &SysdLimit,
    ) -> Result<Self, DbError> {
        let db = Db::open_log(path, log_no_index)?;

        let (tx, rx) = mpsc::channel::<Vec<BatchOut>>();
        let log_line_byte = limit.log_line_byte;
        let warn_interval_min = limit.warn_interval_min;

        let tx_w = tx.clone();
        thread::Builder::new()
            .name("pm-sysd-w-log".to_string())
            .spawn(move || log_writer(db, batch, tx_w, rx, log_line_byte, warn_interval_min))
            .map_err(|e| DbError::Msg(t!("logd.err_spawn_log_writer", err = e).to_string()))?;

        Ok(Self { tx })
    }

    /// 请求日志写入线程退出 (非阻塞, 不等待处理完成)
    pub fn exit(&self) -> Result<(), DbError> {
        self.tx
            .send(vec![BatchOut::Exit])
            .map_err(|_| DbError::Msg(t!("logd.err_log_writer_stopped").to_string()))
    }
}

/// 日志写入线程主循环.
///
/// 只从一个 MPSC 通道接收消息: 日志批发线程回复的货, 或外部发来的 `BatchOut::Exit`
/// 命令. 处理完就给日志批发线程发送 `BatchIn::Get` 消息请求下一批货.
fn log_writer(
    db: Db,
    batch: LogBatch,
    tx: mpsc::Sender<Vec<BatchOut>>,
    rx: mpsc::Receiver<Vec<BatchOut>>,
    log_line_byte: usize,
    warn_interval_min: Duration,
) {
    let mut log = LogW { db };

    // 启动后先请求第一批货
    if let Err(e) = batch.send(BatchIn::Get(tx.clone())) {
        error!("{}", t!("logd.err_log_writer_send_first_get", err = e));
        return;
    }

    while let Ok(cmds) = rx.recv() {
        let mut exit = false;
        for cmd in cmds {
            match cmd {
                BatchOut::Log(logs) => {
                    // 防御性检查: 正常情况下发送方已拆分, 不应出现超长日志
                    let mut valid = Vec::with_capacity(logs.len());
                    for m in logs {
                        if m.msg.len() > log_line_byte {
                            warn_rate_limited(
                                "log-over-long",
                                &t!("logd.log_writer_drop_overlong"),
                                warn_interval_min,
                            );
                            continue;
                        }
                        valid.push(m);
                    }

                    if !valid.is_empty() {
                        if let Err(e) = log.append_batch(&valid) {
                            error!("{}", t!("logd.err_log_write", err = e));
                        }
                    }
                }
                BatchOut::Clean(cmd) => {
                    let result = log
                        .clean(&cmd.before, cmd.total_byte)
                        .map_err(|e| e.to_string());
                    match &result {
                        Ok(r) => {
                            if let Some(n) = r.cleaned_count {
                                if n > 0 {
                                    info!("{}", t!("logd.log_cleanup_deleted", count = n));
                                }
                            }
                        }
                        Err(e) => error!("{}", t!("logd.err_cleanup_error", err = e)),
                    }
                    // 请求方可能已取消等待, 此时 receiver 已丢弃, 忽略发送失败
                    let _ = cmd.reply.send(result);
                }
                BatchOut::Flush(ack) => {
                    // 本批之前的日志已写入完成, 回执 flush.
                    // 请求方可能已取消等待, 此时 receiver 已丢弃, 忽略发送失败.
                    let _ = ack.send(());
                }
                BatchOut::Exit => {
                    exit = true;
                }
            }
        }
        if exit {
            return;
        }

        // 处理完成, 请求下一批货
        if let Err(e) = batch.send(BatchIn::Get(tx.clone())) {
            error!("{}", t!("logd.err_log_writer_send_get", err = e));
            return;
        }
    }
}

/// 日志数据库的写入操作 (只操作日志数据库)
struct LogW {
    db: Db,
}

impl LogW {
    /// 批量追加多条日志 (单个事务)
    fn append_batch(&mut self, logs: &[SdResLogI]) -> Result<(), DbError> {
        self.db.with_tx(|tx| {
            let mut stmt = tx
                .prepare(
                    "INSERT INTO log (ts, level, unit, src, seq, msg) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                )
                .map_err(|e| DbError::Sqlite(t!("logd.err_db_op", op = "log_append_batch", err = e).to_string()))?;
            for m in logs {
                stmt.execute(rusqlite::params![m.ts, m.level, m.unit, m.src, m.seq, m.msg])
                    .map_err(|e| DbError::Sqlite(t!("logd.err_db_op", op = "log_append_batch", err = e).to_string()))?;
            }
            Ok(())
        })
    }

    /// 删除时间戳早于 `ts` 的日志, 再按总大小清理旧日志, 返回清理统计.
    ///
    /// 全部删除在单个事务内执行. 事务完成后对日志数据库执行一次 vacuum.
    fn clean(&mut self, ts: &str, total_byte: u64) -> Result<SdResLogClean, DbError> {
        let r = self.db.with_tx(|tx| {
            let before_count = log_count(tx)?;
            let before_byte = log_total_size(tx)?;

            tx.execute("DELETE FROM log WHERE ts < ?1", rusqlite::params![ts])
                .map_err(|e| {
                    DbError::Sqlite(
                        t!("logd.err_db_op", op = "log_delete_before", err = e).to_string(),
                    )
                })?;
            delete_for_total(tx, total_byte)?;

            let after_count = log_count(tx)?;
            let after_byte = log_total_size(tx)?;
            Ok(SdResLogClean {
                cleaned_count: Some((before_count - after_count).max(0) as u64),
                retained_count: Some(after_count.max(0) as u64),
                cleaned_byte: (before_byte - after_byte).max(0) as u64,
                retained_byte: after_byte.max(0) as u64,
            })
        })?;

        // 删除完成后 vacuum, 回收日志数据库空间
        self.db.vacuum()?;
        Ok(r)
    }
}

/// 日志数据大小表达式 (所有字段字节长度之和)
const LOG_SIZE_EXPR: &str = "length(CAST(ts AS BLOB))
    + length(CAST(level AS BLOB))
    + COALESCE(length(CAST(unit AS BLOB)), 0)
    + length(CAST(src AS BLOB))
    + length(CAST(seq AS BLOB))
    + length(CAST(msg AS BLOB))";

/// 读取日志表当前条数
fn log_count(tx: &rusqlite::Transaction) -> Result<i64, DbError> {
    tx.query_row("SELECT COUNT(*) FROM log", [], |row| row.get(0))
        .map_err(|e| DbError::Sqlite(t!("logd.err_db_op", op = "log_count", err = e).to_string()))
}

/// 读取日志数据总大小 (按 [`LOG_SIZE_EXPR`] 计算)
fn log_total_size(tx: &rusqlite::Transaction) -> Result<i64, DbError> {
    tx.query_row(
        &format!("SELECT COALESCE(SUM({}), 0) FROM log", LOG_SIZE_EXPR),
        [],
        |row| row.get(0),
    )
    .map_err(|e| DbError::Sqlite(t!("logd.err_db_op", op = "log_total_size", err = e).to_string()))
}

/// 按总大小清理旧日志, 删除最旧的日志直到总大小不超过 `total_byte`.
///
/// 日志数据大小按所有字段的字节长度之和计算 (`ts`, `level`, `unit`, `msg`),
/// 不计算 sqlite 的索引等额外开销.
fn delete_for_total(tx: &rusqlite::Transaction, total_byte: u64) -> Result<usize, DbError> {
    let total = log_total_size(tx)?.max(0) as u64;
    if total <= total_byte {
        return Ok(0);
    }

    // 期望清理大小 = 总大小 - 保留大小. 清理大部分数据时从最新一侧扫描
    // (加法), 否则从最旧一侧扫描 (减法), 尽量少扫描日志条数.
    let desired_delete = total - total_byte;
    let cutoff = if desired_delete > total_byte {
        cutoff_from_newest(tx, total_byte)?
    } else {
        cutoff_from_oldest(tx, total_byte, total)?
    };

    let Some(cutoff) = cutoff else {
        return Ok(0);
    };
    // 使用 `<=` 一并删除最后一个时间戳上的所有日志, 避免同毫秒多条日志时清理后仍超限
    tx.execute("DELETE FROM log WHERE ts <= ?1", rusqlite::params![cutoff])
        .map_err(|e| {
            DbError::Sqlite(t!("logd.err_db_op", op = "log_delete_total", err = e).to_string())
        })
}

/// 从最旧一侧扫描, 累积需要删除的大小, 返回最后需要删除的时间戳
fn cutoff_from_oldest(
    tx: &rusqlite::Transaction,
    total_byte: u64,
    mut total: u64,
) -> Result<Option<String>, DbError> {
    let sql = format!("SELECT ts, {} FROM log ORDER BY ts, id", LOG_SIZE_EXPR);
    let mut stmt = tx.prepare(&sql).map_err(|e| {
        DbError::Sqlite(t!("logd.err_db_op", op = "log_delete_total", err = e).to_string())
    })?;
    let mut rows = stmt.query([]).map_err(|e| {
        DbError::Sqlite(t!("logd.err_db_op", op = "log_delete_total", err = e).to_string())
    })?;

    let mut cutoff = None;
    while let Some(row) = rows.next().map_err(|e| {
        DbError::Sqlite(t!("logd.err_db_op", op = "log_delete_total", err = e).to_string())
    })? {
        if total <= total_byte {
            break;
        }
        let ts: String = row.get(0).map_err(|e| {
            DbError::Sqlite(t!("logd.err_db_op", op = "log_delete_total", err = e).to_string())
        })?;
        let size: i64 = row.get(1).map_err(|e| {
            DbError::Sqlite(t!("logd.err_db_op", op = "log_delete_total", err = e).to_string())
        })?;
        cutoff = Some(ts);
        total = total.saturating_sub(size.max(0) as u64);
    }
    Ok(cutoff)
}

/// 从最新一侧扫描, 累积保留的大小, 返回第一个超出保留大小的日志时间戳
fn cutoff_from_newest(
    tx: &rusqlite::Transaction,
    total_byte: u64,
) -> Result<Option<String>, DbError> {
    let sql = format!(
        "SELECT ts, {} FROM log ORDER BY ts DESC, id DESC",
        LOG_SIZE_EXPR
    );
    let mut stmt = tx.prepare(&sql).map_err(|e| {
        DbError::Sqlite(t!("logd.err_db_op", op = "log_delete_total", err = e).to_string())
    })?;
    let mut rows = stmt.query([]).map_err(|e| {
        DbError::Sqlite(t!("logd.err_db_op", op = "log_delete_total", err = e).to_string())
    })?;

    let mut keep = 0u64;
    while let Some(row) = rows.next().map_err(|e| {
        DbError::Sqlite(t!("logd.err_db_op", op = "log_delete_total", err = e).to_string())
    })? {
        let ts: String = row.get(0).map_err(|e| {
            DbError::Sqlite(t!("logd.err_db_op", op = "log_delete_total", err = e).to_string())
        })?;
        let size: i64 = row.get(1).map_err(|e| {
            DbError::Sqlite(t!("logd.err_db_op", op = "log_delete_total", err = e).to_string())
        })?;
        keep = keep.saturating_add(size.max(0) as u64);
        if keep > total_byte {
            return Ok(Some(ts));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod test;
