//! [`LogD`]: logd 模块入口句柄, 内部 actor 与日志写入线程.

use std::time::Duration;

use log::error;
use serde::Serialize;
use tokio::sync::{mpsc, oneshot, watch};

use crate::{
    conf::{Conf, limit::SysdLimit},
    db::DbLogW,
    jsonl::{SdReq, SdReqLog, SdRes, SdResErr, SdResLogDataInfo},
    sysd::send_reply,
};

use super::super::{
    BatchIn, LogBatch, LogClean, LogDataLoc, LogDebugNullW, LogFileW, LogdError, log_null_enabled,
    query::LogQuery,
};
use super::s::LogSrc;
use super::unit::{LogUnit, LogUnitSender};

/// logd 模块的不可变配置 (来自 `sysd::init` 的已加载配置)
///
/// 此部分配置只在 [`LogD::spawn`] 时使用, 修改后必须重启 pm-sysd-init 才生效.
#[derive(Debug, Clone)]
pub struct LogdConf0 {
    /// 日志数据库路径
    pub db_log_path: String,
    /// 日志表是否不创建索引
    pub db_log_no_index: bool,
    /// 日志文件目录 (设置后使用日志文件模式, 不使用日志数据库)
    pub log_file_dir: Option<String>,
}

/// logd 模块的运行时配置 (来自 `sysd::init` 的已加载配置)
///
/// 可通过 [`LogD::set_conf`] 在运行时更新, 更新后立即生效.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LogdConf {
    /// 单个日志文件最大字节数
    pub log_file_byte: u64,
    /// 存储的日志数据总大小上限 (字节)
    pub log_total_byte: u64,
    /// 日志自动清理间隔
    pub log_clean_interval: Duration,
    /// 日志数据大小检查间隔 (仅超过总大小上限时触发清理)
    pub log_clean_size_interval: Duration,
    /// 日志保留时长
    pub log_retention: Duration,
    /// 单次日志查询超时 (`Duration::ZERO` 表示不超时)
    pub log_ro_query_timeout: Duration,
}

impl From<&Conf> for LogdConf0 {
    fn from(conf: &Conf) -> Self {
        Self {
            db_log_path: conf.db_log_path.clone(),
            db_log_no_index: conf.db_log_no_index,
            log_file_dir: conf.log_file_dir.clone(),
        }
    }
}

impl From<&Conf> for LogdConf {
    fn from(conf: &Conf) -> Self {
        Self {
            log_file_byte: conf.log_file_byte,
            log_total_byte: conf.log_total_byte,
            log_clean_interval: conf.log_clean_interval,
            log_clean_size_interval: conf.log_clean_size_interval,
            log_retention: conf.log_retention,
            log_ro_query_timeout: conf.log_ro_query_timeout,
        }
    }
}

/// logd 模块的 API 入口 (可 clone)
#[derive(Clone)]
pub struct LogD {
    /// 日志批发线程句柄
    batch: LogBatch,
    /// unit = None 的日志汇集入口 (供 [`Self::src`] 使用)
    unit: LogUnitSender,
    /// 查询 task 句柄
    query: LogQuery,
    /// 内部 actor 消息通道 (处理 `SdReq` / exit)
    tx: mpsc::Sender<M>,
    /// 运行时配置 (watch 发送端, 由 [`Self::set_conf`] 更新)
    conf: watch::Sender<LogdConf>,
    /// 单条日志最大长度 (超长拆分)
    line_byte: usize,
    /// 丢弃日志警告的最小间隔
    warn_interval_min: Duration,
    /// 内部 actor 通道容量
    channel_capacity_n: usize,
}

/// 发给 [`LogD`] 内部 actor 的消息
enum M {
    /// 处理一条与 logd 相关的 SdReq 请求, 并回复结果
    Req(SdReq, oneshot::Sender<SdRes>),
    /// 请求退出 (回执用于确认 actor 已退出并返回退出结果)
    Exit(oneshot::Sender<Result<(), LogdError>>),
}

/// 日志写入线程 (数据库模式, 日志文件模式或 debug 空模式三选一)
enum LogWriter {
    /// 日志数据库写入线程
    Db(DbLogW),
    /// 日志文件写入线程
    File(LogFileW),
    /// debug 空日志写入线程 (丢弃数据, 只统计)
    Null(LogDebugNullW),
}

impl LogWriter {
    /// 请求日志写入线程退出
    fn exit(&self) -> Result<(), LogdError> {
        match self {
            Self::Db(w) => w.exit().map_err(|e| LogdError::Db(e.to_string())),
            Self::File(w) => w.exit(),
            Self::Null(w) => w.exit(),
        }
    }
}

impl LogD {
    /// 启动 logd 模块: 日志批发线程, 写入线程与内部 actor task.
    ///
    /// `conf0` 为不可变配置 (决定日志写入方式), `conf` 为运行时配置
    /// (之后可通过 [`Self::set_conf`] 更新).
    ///
    /// `sysd::init` 应调用本函数, 而不是自行组装日志设施.
    pub fn spawn(limit: &SysdLimit, conf0: &LogdConf0, conf: &LogdConf) -> Result<Self, LogdError> {
        let batch = LogBatch::spawn(limit)?;

        // 运行时配置通过 watch 通道共享: 清理调度与日志文件写入线程各持一个接收端
        let (conf_tx, conf_rx) = watch::channel(conf.clone());

        let null = log_null_enabled();
        let writer = if null {
            LogWriter::Null(LogDebugNullW::spawn(batch.clone())?)
        } else if let Some(dir) = &conf0.log_file_dir {
            LogWriter::File(LogFileW::spawn(dir, batch.clone(), limit, conf_rx.clone())?)
        } else {
            LogWriter::Db(
                DbLogW::spawn(
                    &conf0.db_log_path,
                    conf0.db_log_no_index,
                    batch.clone(),
                    limit,
                )
                .map_err(|e| LogdError::Db(e.to_string()))?,
            )
        };

        // debug 空日志模式不写日志数据, 无需检查数据大小
        let clean_data = if null {
            None
        } else if let Some(dir) = &conf0.log_file_dir {
            Some(LogDataLoc::FileDir(dir.clone()))
        } else {
            Some(LogDataLoc::Db(conf0.db_log_path.clone()))
        };

        let clean = LogClean::spawn(batch.clone(), conf_rx, clean_data);

        let di = SdResLogDataInfo {
            db_log_path: if conf0.log_file_dir.is_some() {
                None
            } else {
                Some(conf0.db_log_path.clone())
            },
            log_file_dir: conf0.log_file_dir.clone(),
        };

        // LogD 自身日志 (unit = None) 的汇集 task
        // 只保留 LogUnitSender: task 由发送端维持, 不持有不可 clone 的 LogUnit
        let unit = LogUnit::spawn(
            batch.clone(),
            None,
            limit.log_line_byte,
            limit.warn_interval_min,
            limit.channel_capacity_n,
            Duration::ZERO,
            0,
        )
        .sender();

        let (tx, rx) = mpsc::channel(limit.channel_capacity_n);
        tokio::spawn(
            Actor {
                rx,
                batch: batch.clone(),
                writer,
                clean,
            }
            .run(),
        );

        Ok(Self {
            batch,
            unit,
            query: LogQuery::spawn(di, limit, conf.log_ro_query_timeout),
            tx,
            conf: conf_tx,
            line_byte: limit.log_line_byte,
            warn_interval_min: limit.warn_interval_min,
            channel_capacity_n: limit.channel_capacity_n,
        })
    }

    /// 转发一条 `SdReq` 请求到对应内部 actor (只等待投递完成, 不等待处理完成).
    ///
    /// 日志查询请求直接转发给查询 task, 其余请求转发给内部 actor.
    /// `ro` 表示请求来源是否为只读管道, `exiting` 表示 init 是否正在退出.
    pub async fn send(
        &self,
        req: SdReq,
        ro: bool,
        exiting: bool,
        reply: oneshot::Sender<SdRes>,
    ) -> Result<(), mpsc::error::SendError<SdReq>> {
        let req = match req {
            SdReq::LogRO(cmd) => {
                return self
                    .query
                    .send(cmd, ro, exiting, reply)
                    .await
                    .map_err(|e| mpsc::error::SendError(SdReq::LogRO(e.0)));
            }
            req => req,
        };

        self.tx
            .send(M::Req(req, reply))
            .await
            .map_err(|e| match e.0 {
                M::Req(req, _) => mpsc::error::SendError(req),
                M::Exit(_) => unreachable!("LogD::send never sends exit"),
            })
    }

    /// 退出: 停止内部 actor (内部会 flush 剩余日志, 停止清理调度与写入线程)
    pub async fn exit(&self) -> Result<(), LogdError> {
        // 先停止日志查询代理 (kill 正在运行的 --query 进程)
        self.query.exit().await;

        let (tx, rx) = oneshot::channel();
        if self.tx.send(M::Exit(tx)).await.is_ok() {
            return match rx.await {
                Ok(r) => r,
                // actor 已停止 (回执通道关闭), 只剩冲刷批发线程
                Err(_) => self.flush().await,
            };
        }
        // actor 已停止, 不会再处理请求, 直接冲刷批发线程
        self.flush().await
    }

    /// 等待之前投递的日志全部写入 (用于优雅退出与测试).
    ///
    /// 只向日志批发线程发送 flush 消息, 不等待各 [`LogUnit`] 内部可能遗留的消息.
    pub async fn flush(&self) -> Result<(), LogdError> {
        flush_batch(self.batch.clone()).await
    }

    /// 更新运行时配置 (更新后立即生效).
    ///
    /// 配置与当前值相同时为 no-op.
    ///
    /// 清理调度会按新的间隔重新计时, 日志文件大小上限 / 保留时长 /
    /// 数据总大小上限在下一次使用时读取新值.
    ///
    /// 查询超时会在下一次查询开始时读取新值, 正在进行的查询仍使用旧值.
    ///
    /// 不可变配置 (见 [`LogdConf0`]) 不在此更新范围内, 需重启 pm-sysd-init.
    pub fn set_conf(&self, conf: LogdConf) {
        if *self.conf.borrow() == conf {
            return;
        }
        // 正在进行的查询已读取旧值, 这里只影响之后的查询
        self.query.set_timeout(conf.log_ro_query_timeout);
        // 接收端全部丢弃时 send_replace 只保存最新值, 不会失败
        self.conf.send_replace(conf);
    }

    /// 创建一个 unit 的日志汇集入口 (由 UnitD 调用并持有), 同时启动其内部 task.
    ///
    /// `rate_limit_interval` / `rate_limit_burst` 任一为 0 表示此 unit 不限速.
    pub fn spawn_unit(
        &self,
        name: &str,
        rate_limit_interval: Duration,
        rate_limit_burst: u32,
    ) -> LogUnit {
        LogUnit::spawn(
            self.batch.clone(),
            Some(name.to_string()),
            self.line_byte,
            self.warn_interval_min,
            self.channel_capacity_n,
            rate_limit_interval,
            rate_limit_burst,
        )
    }

    /// 创建 [`LogSrc`] (对应 unit = None)
    pub async fn src(&self, name: &str) -> LogSrc {
        self.unit.src(name).await
    }
}

/// 向日志批发线程发送 flush 消息, 并等待写入线程写入完成
async fn flush_batch(batch: LogBatch) -> Result<(), LogdError> {
    let (ack_tx, ack_rx) = oneshot::channel();
    // 用 spawn_blocking 执行阻塞的 send, 避免阻塞 async 线程
    let send_res = tokio::task::spawn_blocking(move || batch.send(BatchIn::Flush(ack_tx)))
        .await
        .map_err(|e| LogdError::Msg(t!("logd.err_flush_task", err = e).to_string()))?;

    send_res.map_err(|e| LogdError::Msg(t!("logd.err_flush_send", err = e).to_string()))?;
    ack_rx
        .await
        .map_err(|_| LogdError::Msg(t!("logd.err_batch_stopped").to_string()))
}

/// [`LogD`] 内部 actor: 处理与 logd 相关的 `SdReq` 请求, 持有写入线程等资源
struct Actor {
    rx: mpsc::Receiver<M>,
    /// 日志批发线程句柄 (退出时冲刷)
    batch: LogBatch,
    /// 日志写入线程 (数据库 / 文件 / debug 空模式三选一)
    writer: LogWriter,
    /// 日志自动清理调度句柄
    clean: LogClean,
}

impl Actor {
    async fn run(mut self) {
        while let Some(m) = self.rx.recv().await {
            match m {
                M::Req(req, reply) => self.handle(req, reply).await,
                M::Exit(ack) => {
                    let result = self.exit().await;
                    // 请求方可能已取消等待, 此时 receiver 已丢弃, 忽略发送失败
                    let _ = ack.send(result);
                    return;
                }
            }
        }
    }

    async fn handle(&self, req: SdReq, reply: oneshot::Sender<SdRes>) {
        match req {
            // 只等待投递完成, 不等待清理完成. 清理结果由 LogClean 内部 task
            // 之后通过 reply 回复.
            SdReq::Log(SdReqLog::Clean) => {
                if let Err(e) = self.clean.clean(reply).await {
                    error!("{}", t!("logd.err_send_clean", err = e));
                }
            }
            _ => send_reply(
                reply,
                SdRes::Err(SdResErr::M(t!("sysd.err_unsupported_request").to_string())),
            ),
        }
    }

    /// 退出流程: 冲刷剩余日志, 停止清理调度与写入线程.
    ///
    /// 即使冲刷失败, 仍继续停止清理调度与写入线程, 最后返回冲刷错误.
    async fn exit(self) -> Result<(), LogdError> {
        let flush = flush_batch(self.batch).await;

        // 先停止自动清理调度, 避免写入线程退出后仍发送清理命令
        self.clean.exit().await;
        let writer = self.writer.exit();

        flush?;
        writer
    }
}
