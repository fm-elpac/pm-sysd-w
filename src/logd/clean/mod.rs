//! 日志自动清理调度 (tokio async).
//!
//! 本模块负责两种自动清理:
//!
//! - 固定周期清理: 每隔 `log_clean_interval` 无条件计算清理边界时间, 并执行一次清理.
//! - 条件清理: 每隔 `log_clean_size_interval` 检查日志数据总大小, 只有超过
//!   `log_total_byte` 时才执行清理.
//!
//! 运行时配置 [`LogdConf`] 由 [`LogD::set_conf`](crate::logd::LogD::set_conf) 更新,
//! 内部 task 通过 watch 接收端感知变化: 间隔变化后按新间隔重新计时,
//! 其余参数在下一次使用时读取新值.
//!
//! 手动清理 ([`LogClean::clean`]) 把回复通道投递给同一个内部 task,
//! 只等待投递完成, 不等待清理完成. 所有清理都在内部 task 中阻塞完成, 因此同一时间只运行
//! 1 个 clean, 清理结果稍后通过回复通道返回.
//!
//! 手动清理与自动清理共享一个 "清理运行中" 标记. 已有清理正在运行时,
//! 新的手动清理请求立即通过回复通道返回错误 (提示有清理正在运行), 不会排队阻塞等待.
//!
//! 内部 task 向日志批发线程发送清理命令, 日志批发线程暂存命令,
//! 由日志写入线程下次批发时取走, 具体执行由 `db::log_w` (数据库模式)
//! 或 `log_file` (日志文件模式) 完成.

use std::{
    fs,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use chrono::{SecondsFormat, Utc};
use log::{debug, error};
use tokio::sync::{mpsc, oneshot, watch};

use crate::{
    jsonl::{SdRes, SdResErr, SdResLogClean},
    sysd::send_reply,
};

use super::{BatchIn, CleanReq, LogBatch, LogdConf, LogdError, log_file};

/// 日志数据位置 (条件清理时用于检查日志数据总大小)
#[derive(Debug, Clone)]
pub enum LogDataLoc {
    /// 日志数据库文件路径
    Db(String),
    /// 日志文件目录
    FileDir(String),
}

/// 日志清理调度句柄 (自动调度 + 手动触发).
///
/// 内部 task 持有日志批发线程句柄与清理参数, 因此调用方需要在退出时通过
/// [`Self::exit`] 显式通知其退出, 避免影响日志批发线程退出.
#[derive(Clone)]
pub struct LogClean {
    /// 通知调度 task 退出的通道
    stop: mpsc::Sender<()>,
    /// 手动清理请求 (携带回复通道), 只等待投递完成
    clean: mpsc::Sender<oneshot::Sender<SdRes>>,
    /// "清理运行中" 标记 (手动与自动清理共享)
    running: Arc<AtomicBool>,
}

impl LogClean {
    /// 启动日志自动清理调度 task, 返回句柄.
    ///
    /// `conf` 为运行时配置接收端 (由 [`LogD`](crate::logd::LogD) 持有发送端).
    /// `data` 为日志数据位置, 用于条件清理检查数据总大小.
    /// 为 `None` 时 (debug 空日志模式) 只执行固定周期清理.
    pub fn spawn(
        batch: LogBatch,
        mut conf: watch::Receiver<LogdConf>,
        data: Option<LogDataLoc>,
    ) -> Self {
        let (stop, mut stop_rx) = mpsc::channel::<()>(1);
        // 只排队 1 个手动清理请求: 清理期间新的手动请求等待投递
        let (clean, mut clean_rx) = mpsc::channel::<oneshot::Sender<SdRes>>(1);
        let batch_task = batch.clone();
        let data_task = data.clone();
        let running = Arc::new(AtomicBool::new(false));
        let running_task = running.clone();

        tokio::spawn(async move {
            let init = conf.borrow_and_update().clone();
            let mut next_clean = tokio::time::Instant::now() + init.log_clean_interval;
            let mut next_size = tokio::time::Instant::now() + init.log_clean_size_interval;
            // 配置发送端 (LogD) 是否仍存活
            let mut conf_alive = true;

            loop {
                tokio::select! {
                    _ = stop_rx.recv() => return,
                    // 运行时配置更新: 按新间隔重新计时, 立即生效
                    r = conf.changed(), if conf_alive => {
                        if r.is_err() {
                            // 发送端已丢弃 (LogD 退出), 之后不再等待配置通知
                            conf_alive = false;
                            continue;
                        }
                        let conf = conf.borrow_and_update().clone();
                        next_clean = tokio::time::Instant::now() + conf.log_clean_interval;
                        next_size = tokio::time::Instant::now() + conf.log_clean_size_interval;
                    }
                    // 手动清理: 运行标记已由 `LogClean::clean` 抢占, 清理完成后释放
                    Some(reply) = clean_rx.recv() => {
                        let conf = conf.borrow_and_update().clone();
                        let resp = match clean_blocking(
                            &batch_task,
                            conf.log_retention,
                            conf.log_total_byte,
                        )
                        .await
                        {
                            Ok(r) => SdRes::LogClean(r),
                            Err(e) => {
                                // 写入线程已记录清理错误, 这里只把错误回复给请求方
                                SdRes::Err(SdResErr::M(e.to_string()))
                            }
                        };
                        running_task.store(false, Ordering::Release);
                        send_reply(reply, resp);
                    }
                    _ = tokio::time::sleep_until(next_clean) => {
                        let conf = conf.borrow_and_update().clone();
                        next_clean = tokio::time::Instant::now() + conf.log_clean_interval;
                        // 已有清理在运行 (例如手动清理已投递但尚未开始), 本轮跳过
                        if try_acquire(&running_task) {
                            if let Err(e) =
                                clean_blocking(&batch_task, conf.log_retention, conf.log_total_byte).await
                            {
                                error!("{}", t!("logd.err_cleanup_error", err = e));
                            }
                            running_task.store(false, Ordering::Release);
                        }
                    }
                    _ = tokio::time::sleep_until(next_size) => {
                        let conf = conf.borrow_and_update().clone();
                        next_size = tokio::time::Instant::now() + conf.log_clean_size_interval;
                        let Some(data) = data_task.clone() else {
                            continue;
                        };
                        let size = match check_data_size(data).await {
                            Ok(size) => size,
                            Err(e) => {
                                error!("{}", t!("logd.err_clean_size_check", err = e));
                                continue;
                            }
                        };
                        if size > conf.log_total_byte {
                            // debug 属于开发诊断输出, 不做 i18n
                            debug!(
                                "log clean size check: total={} byte, limit={} byte, cleaning",
                                size, conf.log_total_byte
                            );
                            if try_acquire(&running_task) {
                                if let Err(e) =
                                    clean_blocking(&batch_task, conf.log_retention, conf.log_total_byte)
                                        .await
                                {
                                    error!("{}", t!("logd.err_cleanup_error", err = e));
                                }
                                running_task.store(false, Ordering::Release);
                            }
                        } else {
                            debug!(
                                "log clean size check: total={} byte, limit={} byte, skipping",
                                size, conf.log_total_byte
                            );
                        }
                    }
                }
            }
        });

        Self {
            stop,
            clean,
            running,
        }
    }

    /// 手动触发一次日志清理 (只等待投递完成, 不等待清理完成).
    ///
    /// 清理结果通过 `reply` 回复: 实际清理在内部 task 中阻塞完成,
    /// 完成后返回 [`SdRes::LogClean`] 或错误.
    ///
    /// 已有清理 (手动或自动) 正在运行时, 立即通过 `reply` 回复错误,
    /// 不排队阻塞等待.
    pub async fn clean(
        &self,
        reply: oneshot::Sender<SdRes>,
    ) -> Result<(), mpsc::error::SendError<oneshot::Sender<SdRes>>> {
        if !try_acquire(&self.running) {
            // 请求方可能已取消等待, send_reply 内部只记录错误
            send_reply(
                reply,
                SdRes::Err(SdResErr::M(t!("logd.err_clean_running").to_string())),
            );
            return Ok(());
        }
        if let Err(e) = self.clean.send(reply).await {
            // 内部 task 已退出, 释放标记, 避免后续请求被误判为有清理正在运行
            self.running.store(false, Ordering::Release);
            return Err(e);
        }
        Ok(())
    }

    /// 通知调度 task 退出 (非阻塞发送, 不等待处理完成)
    pub async fn exit(&self) {
        // 调度 task 可能已退出, 此时 receiver 已丢弃, 忽略发送失败
        let _ = self.stop.send(()).await;
    }
}

/// 尝试抢占 "清理运行中" 标记, 成功返回 `true`.
///
/// 手动清理由 [`LogClean::clean`] 抢占, 自动清理由调度 task 抢占.
fn try_acquire(running: &AtomicBool) -> bool {
    running
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
}

/// 执行一次清理, 并阻塞等待清理完成.
///
/// 阻塞发送清理命令并阻塞等待写入线程执行完成, 使内部 task 在清理期间不处理
/// 新的清理请求, 从而避免并发运行 2 个 clean.
async fn clean_blocking(
    batch: &LogBatch,
    retention: Duration,
    total_byte: u64,
) -> Result<SdResLogClean, LogdError> {
    let (reply_tx, reply_rx) = oneshot::channel();
    let cmd = CleanReq {
        // 清理边界在请求被处理时计算, 避免请求排队期间边界过时
        before: retention_before(retention),
        total_byte,
        reply: reply_tx,
    };
    let batch = batch.clone();
    // 用 spawn_blocking 执行阻塞的发送与等待, 不阻塞 async 线程
    tokio::task::spawn_blocking(move || {
        batch
            .send(BatchIn::Clean(cmd))
            .map_err(|e| LogdError::Msg(t!("logd.err_send_clean", err = e).to_string()))?;
        reply_rx
            .blocking_recv()
            .map_err(|_| LogdError::Msg(t!("logd.err_batch_stopped").to_string()))?
            .map_err(LogdError::Msg)
    })
    .await
    .map_err(|e| LogdError::Msg(t!("logd.err_clean_task", err = e).to_string()))?
}

/// 在阻塞线程中检查日志数据总大小, 避免阻塞 async 线程
async fn check_data_size(data: LogDataLoc) -> Result<u64, LogdError> {
    tokio::task::spawn_blocking(move || data_total_size(&data))
        .await
        .map_err(|e| LogdError::Msg(t!("logd.err_clean_size_task", err = e).to_string()))?
}

/// 检查日志数据总大小.
///
/// 数据库模式直接检查数据库文件大小, 日志文件模式检查日志文件总大小.
fn data_total_size(data: &LogDataLoc) -> Result<u64, LogdError> {
    match data {
        LogDataLoc::Db(path) => {
            let meta = fs::metadata(path).map_err(|e| {
                LogdError::Io(t!("logd.err_stat", path = path, err = e).to_string())
            })?;
            Ok(meta.len())
        }
        LogDataLoc::FileDir(dir) => log_file::total_size(dir),
    }
}

/// 计算清理边界时间 (UTC, ISO 8601, 毫秒精度), 时间戳早于此值的日志将被删除
pub fn retention_before(retention: Duration) -> String {
    (Utc::now() - chrono::Duration::seconds(retention.as_secs() as i64))
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}

#[cfg(test)]
mod test;
