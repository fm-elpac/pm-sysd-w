//! ServiceRestart actor 消息类型.

use tokio::sync::oneshot;

use crate::{
    conf::Unit,
    jsonl::{SdReqUnitOp, SdRes},
    sysd::{
        SysdError,
        service_d::{ServiceCmdUnit, restart::sm::RestartAck},
        service_s::{ServiceExitCause, ServiceStatusInfo},
    },
};

use super::super::sm::StartKind;

/// 发给 ServiceRestart 的外部消息 (ServiceD 内部 API).
///
/// 每条消息由 ServiceD 构造, 部分消息带 oneshot 确认 / 回执.
#[derive(Debug)]
pub enum ServiceRestartM {
    /// restart 类命令, `ack` 用于 ServiceD 决定后续动作
    Restart {
        /// 命令内容
        cmd: ServiceCmdUnit,
        /// ServiceD 当前是否持有对应 ServiceS
        active: bool,
        /// 调用方回执 (由 ServiceRestart 接管)
        reply: oneshot::Sender<SdRes>,
        /// 给 ServiceD 的确认
        ack: oneshot::Sender<RestartAck>,
    },
    /// 执行 start 前确认 (`from_restart` 为 ServiceRestart 发出的启动代号)
    Start {
        /// unit 名称
        name: String,
        /// 由 ServiceRestart 发出的 start 代号, 其它来源为 None
        from_restart: Option<u64>,
        /// 确认结果
        reply: oneshot::Sender<Result<(), SysdError>>,
    },
    /// 批量执行 start 前确认 (default.target)
    StartMany {
        /// unit 名称
        names: Vec<String>,
        /// 确认结果
        reply: oneshot::Sender<Result<(), SysdError>>,
    },
    /// 命令前同步: 取消等待中的重启 (按命令决定是否取消手动 restart)
    Cancel {
        /// unit 名称
        name: String,
        /// 即将执行的命令操作
        op: SdReqUnitOp,
        /// 确认 (取消完成后回复)
        reply: oneshot::Sender<()>,
    },
    /// 退出前取消全部等待中的重启
    CancelAll {
        /// 确认
        reply: oneshot::Sender<()>,
    },
    /// ServiceD 已创建 ServiceS
    ServiceStarted {
        /// unit 名称
        name: String,
        /// 本次运行的配置快照
        conf: Box<Unit>,
    },
    /// ServiceS 已退出
    ServiceExit {
        /// unit 名称
        name: String,
        /// 终止状态
        status: ServiceStatusInfo,
        /// 退出原因
        cause: ServiceExitCause,
    },
    /// 发给 ServiceS 的 restart 命令完成 (仅失败时需要处理)
    RestartCommandDone {
        /// unit 名称
        name: String,
        /// 命令结果
        result: Result<(), SysdError>,
    },
}

/// 发给 actor 的内部消息 (外部消息与内部事件共用同一通道)
#[derive(Debug)]
pub enum M {
    /// 外部消息包装
    M(ServiceRestartM),
    /// 经 UnitD 启动完成
    StartDone {
        /// unit 名称
        name: String,
        /// 本次启动代号
        generation: u64,
        /// 启动类别
        kind: StartKind,
        /// 启动结果
        result: Result<(), SysdError>,
    },
    /// 自动重启定时器到期
    RestartTimer {
        /// unit 名称
        name: String,
        /// 定时器代数
        generation: u64,
    },
}
