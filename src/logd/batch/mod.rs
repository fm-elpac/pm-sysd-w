//! 日志批发线程与日志批发协议.
//!
//! 日志写入方通过 [`LogD`](crate::logd::LogD) 投递日志, 批发线程缓存到内部缓冲区,
//! 并检查待写总条数与总大小限制.
//!
//! 日志写入线程通过 [`LogBatch`] 句柄向批发线程发送 [`BatchIn::Get`] 取货,
//! 批发线程通过此消息自带的回复通道返回 [`Vec<BatchOut>`].
//!
//! 批发线程不依赖具体的日志写入线程, 后续可以替换成别的日志写入方式.

use std::{collections::VecDeque, sync::mpsc, thread, time::Duration};

use log::error;
use tokio::sync::oneshot;

use crate::{
    conf::limit::SysdLimit,
    jsonl::{SdResLogClean, SdResLogI},
};

use super::{LogdError, warn_rate_limited};

mod w_null;

pub use w_null::{ENV_SYSD_DEBUG_LOG_NULL, LogDebugNullResult, LogDebugNullW, log_null_enabled};

/// 日志清理请求参数
#[derive(Debug)]
pub struct CleanReq {
    /// 清理边界时间 (UTC, ISO 8601, 毫秒精度), 时间戳早于此值的日志将被删除
    pub before: String,
    /// 存储的日志数据总大小上限 (字节)
    pub total_byte: u64,
    /// 完成回复通道: 日志写入线程执行完 clean 后发送结果
    pub reply: oneshot::Sender<Result<SdResLogClean, String>>,
}

/// 通过 MPSC 发给 `日志批发线程` 的所有消息
#[derive(Debug)]
pub enum BatchIn {
    /// 写入一条或多条日志数据 (方便批量, 减少发送消息开销)
    Log(Vec<SdResLogI>),
    /// 取货 (日志写入线程发来), 自带回复通道
    Get(mpsc::Sender<Vec<BatchOut>>),
    /// 冲刷写入所有剩余日志 (允许丢弃), 自带回复通道.
    ///
    /// 发给日志批发线程时由日志写入线程真正 flush, 发给 unit 汇集 task 时
    /// 只表示之前的日志都已 (尝试) 投递到日志批发线程 (见 `LogSrc::flush`).
    Flush(oneshot::Sender<()>),
    /// 日志清理请求, 自带参数与完成回复通道
    Clean(CleanReq),
}

/// `日志批发线程` 回复的数据 (取货), 以及可以另外发送给 `日志写入线程` 的消息
#[derive(Debug)]
pub enum BatchOut {
    /// "批发" 出来的一批日志数据, 与内部缓冲区类型相同, 方便直接交出整个缓冲区.
    ///
    /// 使用 [`VecDeque`] 支持在两端进行高效插入/删除.
    Log(VecDeque<SdResLogI>),
    /// flush 命令, 自带回复通道
    Flush(oneshot::Sender<()>),
    /// clean 请求, 自带参数与完成回复通道
    Clean(CleanReq),
    /// 请求日志写入线程退出. 日志批发线程不发这个, 用于外部命令日志写入线程退出
    Exit,
}

/// 日志批发线程句柄 (可向多个地方 clone).
///
/// 内部持有发送到日志批发线程的 MPSC 发送端. 所有发送端 drop 后, 通道断开,
/// 批发线程自动退出, 因此无需单独的退出命令.
#[derive(Clone)]
pub struct LogBatch {
    tx: mpsc::SyncSender<BatchIn>,
}

impl LogBatch {
    /// 启动日志批发线程, 返回句柄
    pub fn spawn(limit: &SysdLimit) -> Result<Self, LogdError> {
        let (tx, rx) = mpsc::sync_channel::<BatchIn>(limit.log_channel_capacity_n);
        let count_limit = limit.log_pending_n;
        let byte_limit = limit.log_pending_byte;
        let warn_interval_min = limit.warn_interval_min;

        thread::Builder::new()
            .name("pm-sysd-w-log-batch".to_string())
            .spawn(move || batch_worker(rx, count_limit, byte_limit, warn_interval_min))
            .map_err(|e| LogdError::Msg(t!("logd.err_spawn_batch", err = e).to_string()))?;

        Ok(Self { tx })
    }

    /// 阻塞发送 (不丢弃), 返回原发送错误
    pub fn send(&self, cmd: BatchIn) -> Result<(), mpsc::SendError<BatchIn>> {
        self.tx.send(cmd)
    }

    /// 无阻塞发送 (允许丢弃), 返回原发送错误
    pub fn try_send(&self, cmd: BatchIn) -> Result<(), mpsc::TrySendError<BatchIn>> {
        self.tx.try_send(cmd)
    }
}

/// 日志批发线程主循环.
///
/// 只读取一个 MPSC 通道 (`BatchIn`), 维护内部缓冲区. 缓冲区满时由 [`LogBuffer`]
/// 从最旧日志开始丢弃. 收到写入线程的 `Get` 请求时, 一次性组装暂存的全部数据,
/// 按 log, flush, clean 顺序回复.
fn batch_worker(
    rx: mpsc::Receiver<BatchIn>,
    count_limit: usize,
    byte_limit: usize,
    warn_interval_min: Duration,
) {
    let mut buf = LogBuffer::new(count_limit, byte_limit, warn_interval_min);

    // 写入线程已请求一批货, 但当前没有可发送内容, 正在等待数据
    let mut pending_get: Option<mpsc::Sender<Vec<BatchOut>>> = None;
    // 暂存的日志清理请求 (只保留最新 1 条)
    let mut pending_clean: Option<CleanReq> = None;
    // 待回执的 flush 请求 (按到达顺序保存, 等待之前的日志全部写入)
    let mut pending_flush: Vec<oneshot::Sender<()>> = Vec::new();

    while let Ok(cmd) = rx.recv() {
        match cmd {
            BatchIn::Log(logs) => {
                for m in logs {
                    buf.push(m);
                }
            }
            BatchIn::Clean(cmd) => pending_clean = Some(cmd),
            BatchIn::Flush(ack) => pending_flush.push(ack),
            BatchIn::Get(resp) => pending_get = Some(resp),
        }

        if let Some(resp) = pending_get.take() {
            let mut out = Vec::new();
            if !buf.is_empty() {
                out.push(BatchOut::Log(buf.take()));
            }
            out.extend(pending_flush.drain(..).map(BatchOut::Flush));
            if let Some(cmd) = pending_clean.take() {
                out.push(BatchOut::Clean(cmd));
            }
            // 没有可发送内容时继续等待, 避免向写入线程回复空货造成忙循环
            if out.is_empty() {
                pending_get = Some(resp);
            } else {
                send_out(resp, out);
            }
        }
    }
}

/// 把一批消息通过批发响应通道发给写入线程. 发送失败只记录并忽略, 不退出线程
fn send_out(resp: mpsc::Sender<Vec<BatchOut>>, out: Vec<BatchOut>) {
    if let Err(e) = resp.send(out) {
        error!("{}", t!("logd.err_send_batch_out", err = e));
    }
}

/// 日志批发线程的内部缓冲区
struct LogBuffer {
    logs: VecDeque<SdResLogI>,
    /// 当前缓冲区中日志数据总大小 (字节)
    bytes: usize,
    count_limit: usize,
    byte_limit: usize,
    warn_interval_min: Duration,
}

impl LogBuffer {
    fn new(count_limit: usize, byte_limit: usize, warn_interval_min: Duration) -> Self {
        Self {
            logs: VecDeque::new(),
            bytes: 0,
            count_limit,
            byte_limit,
            warn_interval_min,
        }
    }

    fn is_empty(&self) -> bool {
        self.logs.is_empty()
    }

    fn len(&self) -> usize {
        self.logs.len()
    }

    /// 放入一条日志; 缓冲区满时从最旧日志开始丢弃
    fn push(&mut self, m: SdResLogI) {
        let size = log_msg_size(&m);
        // 单条日志超过总大小限制, 或限制为 0, 无法容纳, 直接丢弃
        if self.count_limit == 0 || size > self.byte_limit {
            warn_rate_limited(
                "log-too-large",
                &t!("logd.too_large"),
                self.warn_interval_min,
            );
            return;
        }

        while self.len() >= self.count_limit {
            warn_rate_limited(
                "log-count-full",
                &t!("logd.buffer_count_full"),
                self.warn_interval_min,
            );
            self.pop_front();
        }
        while self.bytes.saturating_add(size) > self.byte_limit {
            warn_rate_limited(
                "log-size-full",
                &t!("logd.buffer_size_full"),
                self.warn_interval_min,
            );
            self.pop_front();
        }

        self.bytes = self.bytes.saturating_add(size);
        self.logs.push_back(m);
    }

    /// 从头部丢弃最旧的一条日志
    fn pop_front(&mut self) {
        if let Some(m) = self.logs.pop_front() {
            self.bytes = self.bytes.saturating_sub(log_msg_size(&m));
        }
    }

    /// 取走全部缓冲日志并清空计数
    fn take(&mut self) -> VecDeque<SdResLogI> {
        self.bytes = 0;
        std::mem::take(&mut self.logs)
    }
}

/// 计算一条日志数据的大小 (ts + level + unit + src + seq + msg 的字节数)
fn log_msg_size(m: &SdResLogI) -> usize {
    m.ts.len()
        .saturating_add(m.level.len())
        .saturating_add(m.unit.as_ref().map_or(0, |u| u.len()))
        .saturating_add(m.src.len())
        .saturating_add(m.seq.to_string().len())
        .saturating_add(m.msg.len())
}

#[cfg(test)]
mod test;
