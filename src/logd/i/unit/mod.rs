//! 单个 unit 的日志汇集 task, 及其操作句柄 [`LogUnitSender`].

use std::{collections::BTreeMap, pin::Pin, time::Duration};

use tokio::sync::mpsc;

use crate::jsonl::SdResLogI;

use super::super::{BatchIn, LogBatch, LogProc, warn_rate_limited};
use super::s::{LEVEL_LOST, LogSrc};

/// 单个 unit 日志限速丢失汇总的 src (内部使用)
const LOST_SRC: &str = "log-unit";

/// 发给 [`LogUnit`] 汇集 task 的消息
pub enum M {
    /// 转发一条日志批发消息
    Batch(BatchIn),
    /// 更新限速参数, 任一为 0 表示不限速.
    ///
    /// 与当前值相同时为 no-op.
    SetLimit {
        /// 限速窗口
        interval: Duration,
        /// 窗口内最多转发的条数
        burst: u32,
    },
    /// 命令 task 退出
    Exit,
}

/// 单个 unit 的日志汇集入口, 不可 clone.
///
/// 对应一个内部的 tokio async task, 把此 unit 的日志转发给日志批发线程.
/// 实现 "单个 unit 日志限速" 功能: 在 `rate_limit_interval` 窗口内最多转发
/// `rate_limit_burst` 条日志, 多余日志直接丢弃, 窗口结束时写一条 `lost` 汇总.
pub struct LogUnit {
    /// 写入入口 (持有 task 的发送端)
    sender: LogUnitSender,
}

impl LogUnit {
    /// 启动内部 tokio async task, 返回句柄.
    ///
    /// `rate_limit_interval` / `rate_limit_burst` 任一为 0 表示不限速.
    pub(super) fn spawn(
        batch: LogBatch,
        unit: Option<String>,
        line_byte: usize,
        warn_interval_min: Duration,
        capacity: usize,
        rate_limit_interval: Duration,
        rate_limit_burst: u32,
    ) -> Self {
        let (tx, rx) = mpsc::channel(capacity);
        let sender = LogUnitSender {
            unit,
            tx,
            line_byte,
            warn_interval_min,
            channel_capacity_n: capacity,
        };
        tokio::spawn(unit_worker(
            rx,
            batch,
            sender.clone(),
            warn_interval_min,
            rate_limit_interval,
            rate_limit_burst,
        ));

        Self { sender }
    }

    /// 获取 "操作 API", 以便从多个地方写入同一个 unit 的日志
    pub fn sender(&self) -> LogUnitSender {
        self.sender.clone()
    }

    /// 命令内部 task 退出.
    ///
    /// task 已退出时发送失败, 视为已经退出, 无需处理.
    pub async fn exit(&self) {
        // 通道已关闭说明 task 已退出, 忽略发送失败
        let _ = self.sender.tx.send(M::Exit).await;
    }

    /// 运行时更新限速参数 (任一为 0 表示不限速).
    ///
    /// 参数与当前值相同时为 no-op (不结束当前窗口).
    ///
    /// 参数变更视为当前窗口结束: 若有日志已丢弃, 先写一条 `lost` 汇总,
    /// 新参数从下一个窗口开始生效.
    ///
    /// task 已退出时发送失败, 忽略即可.
    pub async fn set_limit(&self, rate_limit_interval: Duration, rate_limit_burst: u32) {
        // 通道已关闭说明 task 已退出, 忽略发送失败
        let _ = self
            .sender
            .tx
            .send(M::SetLimit {
                interval: rate_limit_interval,
                burst: rate_limit_burst,
            })
            .await;
    }
}

/// 可操作 [`LogUnit`] 的 API (可 clone, 由 ServiceD / ServiceS 等组件持有).
///
/// 只是给 [`LogUnit`] 发消息的薄封装, 没有复杂逻辑.
#[derive(Clone)]
pub struct LogUnitSender {
    /// 关联 unit 名称 (None 表示 pm-sysd-init 自身)
    pub(super) unit: Option<String>,
    /// 汇集 task 的发送端
    pub(super) tx: mpsc::Sender<M>,
    /// 单条日志最大长度 (超长拆分)
    pub(super) line_byte: usize,
    /// 丢弃日志警告的最小间隔
    pub(super) warn_interval_min: Duration,
    /// 内部通道容量 (供 [`LogProc`] 的采集通道使用)
    pub(crate) channel_capacity_n: usize,
}

impl LogUnitSender {
    /// 创建 [`LogSrc`] (关联本 unit)
    pub async fn src(&self, name: &str) -> LogSrc {
        LogSrc::new(self.clone(), name.to_string()).await
    }

    /// 创建 [`LogProc`] (采集进程 stdout/stderr, src 为 `pid-XXX`)
    pub async fn proc<O, E>(&self, pid: u32, stdout: Option<O>, stderr: Option<E>) -> LogProc
    where
        O: tokio::io::AsyncRead + Unpin + Send + 'static,
        E: tokio::io::AsyncRead + Unpin + Send + 'static,
    {
        LogProc::new(self.clone(), self.line_byte, pid, stdout, stderr).await
    }
}

/// `unit_worker` 一轮 select 的结果
enum UnitEvent {
    /// 收到一条消息 (None 表示通道关闭)
    Msg(Option<M>),
    /// 限速 timer 到期
    Timer,
}

/// 单个 unit 汇集 task: 把此 unit 的日志转发到日志批发线程.
///
/// 不限速时只做透传, 日志用 `try_send` 转发 (可能丢弃). 限速开启时以
/// `rate_limit_interval` 为一个窗口, 每个窗口最多转发 `rate_limit_burst` 条,
/// 多余日志按 level 计数丢弃.
///
/// 窗口结束时若有丢弃则写一条 `lost` 汇总日志.
/// 窗口内转发过日志则继续下一个窗口, 否则停止 timer (长期无日志时无需 timer).
/// 限速参数可通过 [`M::SetLimit`] 在运行时更新, [`M::Exit`] 命令 task 退出.
///
/// [`LogSrc::flush`] 的 `Flush` 屏障只等待之前的日志都 (尝试)
/// 投递到日志批发线程, 不再向下转发.
async fn unit_worker(
    mut rx: mpsc::Receiver<M>,
    batch: LogBatch,
    sender: LogUnitSender,
    warn_interval_min: Duration,
    mut rate_limit_interval: Duration,
    mut rate_limit_burst: u32,
) {
    // 内部 lost 汇总专用 LogSrc (不写起始 new 日志)
    let lost_src = LogSrc::new_0(sender, LOST_SRC.to_string());

    // 限速 timer: None 表示当前没有计时窗口
    let mut sleep: Option<Pin<Box<tokio::time::Sleep>>> = None;
    // 当前窗口已转发的日志条数
    let mut forwarded: u64 = 0;
    // 当前窗口已丢弃的日志总条数
    let mut dropped: u64 = 0;
    // 当前窗口各 level 已丢弃的日志条数
    let mut dropped_levels: BTreeMap<String, u64> = BTreeMap::new();

    loop {
        let event = tokio::select! {
            msg = rx.recv() => UnitEvent::Msg(msg),
            _ = wait_timer(&mut sleep) => UnitEvent::Timer,
        };

        match event {
            UnitEvent::Msg(None) => return,
            UnitEvent::Msg(Some(M::Exit)) => return,
            UnitEvent::Msg(Some(M::SetLimit { interval, burst })) => {
                // 参数未变时相当于没有调用, 不结束当前窗口
                if interval == rate_limit_interval && burst == rate_limit_burst {
                    continue;
                }
                // 参数变更视为窗口结束: 先写出已丢弃日志的汇总
                write_lost(
                    &batch,
                    &lost_src,
                    warn_interval_min,
                    dropped,
                    &dropped_levels,
                );
                rate_limit_interval = interval;
                rate_limit_burst = burst;
                // 新参数从下一个窗口开始计时
                sleep = None;
                forwarded = 0;
                dropped = 0;
                dropped_levels.clear();
            }
            UnitEvent::Msg(Some(M::Batch(BatchIn::Log(logs)))) => {
                if limited(rate_limit_interval, rate_limit_burst) {
                    let mut accepted: Vec<SdResLogI> = Vec::new();
                    for log in logs {
                        if forwarded < u64::from(rate_limit_burst) {
                            forwarded += 1;
                            // 窗口内第一条日志启动 timer
                            if sleep.is_none() {
                                sleep = Some(Box::pin(tokio::time::sleep(rate_limit_interval)));
                            }
                            accepted.push(log);
                        } else {
                            dropped += 1;
                            *dropped_levels.entry(log.level.clone()).or_insert(0) += 1;
                        }
                    }
                    forward(&batch, accepted, warn_interval_min);
                } else {
                    // 不限速时直接透传
                    forward(&batch, logs, warn_interval_min);
                }
            }
            UnitEvent::Msg(Some(M::Batch(BatchIn::Flush(ack)))) => {
                // 请求方可能已取消等待, 此时 receiver 已丢弃, 忽略发送失败
                let _ = ack.send(());
            }
            // 其余消息 (取货 / clean) 与本 task 无关
            UnitEvent::Msg(Some(M::Batch(_))) => {}
            UnitEvent::Timer => {
                // 窗口到期: 若有丢弃则尽力写一条 lost 汇总, 再按需重启 timer
                write_lost(
                    &batch,
                    &lost_src,
                    warn_interval_min,
                    dropped,
                    &dropped_levels,
                );
                dropped = 0;
                dropped_levels.clear();

                if forwarded > 0 && limited(rate_limit_interval, rate_limit_burst) {
                    sleep = Some(Box::pin(tokio::time::sleep(rate_limit_interval)));
                } else {
                    sleep = None;
                }
                forwarded = 0;
            }
        }
    }
}

/// 限速参数是否生效 (任一为 0 表示不限速)
fn limited(rate_limit_interval: Duration, rate_limit_burst: u32) -> bool {
    rate_limit_interval > Duration::ZERO && rate_limit_burst > 0
}

/// 若当前窗口有丢弃, 尽力写一条 lost 汇总日志
fn write_lost(
    batch: &LogBatch,
    lost_src: &LogSrc,
    warn_interval_min: Duration,
    dropped: u64,
    dropped_levels: &BTreeMap<String, u64>,
) {
    if dropped == 0 {
        return;
    }
    let msg = format_lost(dropped, dropped_levels);
    // lost 汇总复用 LogSrc 构造, 直接转发给日志批发线程, 不再限速
    let i = lost_src.log_0(LEVEL_LOST, &msg);
    send_batch(batch, i, warn_interval_min);
}

/// 等待限速 timer 到期, 未启动 timer 时永不返回
async fn wait_timer(sleep: &mut Option<Pin<Box<tokio::time::Sleep>>>) {
    match sleep.as_mut() {
        Some(s) => s.await,
        None => std::future::pending::<()>().await,
    }
}

/// 尽力转发一批日志, 批发线程通道满或已停止时丢弃并限速警告
fn forward(batch: &LogBatch, logs: Vec<SdResLogI>, warn_interval_min: Duration) {
    if logs.is_empty() {
        return;
    }
    send_batch(batch, BatchIn::Log(logs), warn_interval_min);
}

/// 尽力向日志批发线程发送一条消息, 通道满或已停止时丢弃并限速警告
fn send_batch(batch: &LogBatch, i: BatchIn, warn_interval_min: Duration) {
    if batch.try_send(i).is_err() {
        warn_rate_limited(
            "log-unit-write-failed",
            &t!("logd.drop_log"),
            warn_interval_min,
        );
    }
}

/// 生成 lost 汇总内容: `lost ? (LEVEL ?, LEVEL ?, .. )`
fn format_lost(total: u64, levels: &BTreeMap<String, u64>) -> String {
    let mut parts = Vec::new();
    for (level, n) in levels {
        if *n > 0 {
            parts.push(format!("{} {}", level, n));
        }
    }
    if parts.is_empty() {
        format!("lost {}", total)
    } else {
        format!("lost {} ({})", total, parts.join(", "))
    }
}

#[cfg(test)]
mod test;
