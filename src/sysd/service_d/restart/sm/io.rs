//! ServiceRestart 状态机输入输出类型.

use serde::Serialize;
use tokio::sync::oneshot;

use crate::{
    conf::Unit,
    jsonl::{SdReqUnitOp, SdRes},
    sysd::{
        SysdError,
        service_d::ServiceCmdUnit,
        service_s::{ServiceExitCause, ServiceStatusInfo},
    },
};

/// 通过 UnitD 启动 service 的类别
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum StartKind {
    /// 手动 restart / 不活跃时的 restart
    Manual,
    /// `Restart` 策略驱动的自动重启
    Auto,
}

/// 状态机输入数据 (事件)
#[derive(Debug, Clone, Serialize)]
pub enum SmInput {
    /// restart 类命令 (由 ServiceD 转发, 携带当前是否活跃)
    Restart {
        /// 命令内容 (`conf` 不使用, 重启时由 UnitD 提供最新配置)
        cmd: ServiceCmdUnit,
        /// ServiceD 当前是否持有对应 ServiceS
        active: bool,
    },
    /// 执行 start 前确认 (由 ServiceD 转发).
    ///
    /// `from_restart` 为 `Some(代号)` 时, 只有对应代号仍在启动中才允许执行,
    /// 从而拒绝 stop / kill 之后迟到的旧重启启动.
    Start {
        /// unit 名称
        name: String,
        /// 由 ServiceRestart 发出的 start 代号, 其它来源为 None
        from_restart: Option<u64>,
    },
    /// 批量执行 start 前确认 (default.target).
    StartMany {
        /// unit 名称
        names: Vec<String>,
    },
    /// 命令前同步: stop / kill 取消等待中的重启, 其它操作只取消自动重启
    Cancel {
        /// unit 名称
        name: String,
        /// 即将执行的命令操作
        op: SdReqUnitOp,
    },
    /// 退出前取消全部等待中的重启
    CancelAll,
    /// ServiceD 已创建 ServiceS
    ServiceStarted {
        /// unit 名称
        name: String,
        /// 本次运行的配置快照
        conf: Box<Unit>,
    },
    /// ServiceS 已退出 (由 ServiceD 转发)
    ServiceExit {
        /// unit 名称
        name: String,
        /// 终止状态
        status: ServiceStatusInfo,
        /// 退出原因
        cause: ServiceExitCause,
    },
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
    /// 发给 ServiceS 的 restart 命令完成 (仅失败时需要处理)
    RestartCommandDone {
        /// unit 名称
        name: String,
        /// 命令结果
        result: Result<(), SysdError>,
    },
    /// 自动重启定时器到期 (`generation` 用于忽略过期的定时器)
    RestartTimer {
        /// unit 名称
        name: String,
        /// 定时器代数
        generation: u64,
    },
}

/// 状态机输出的动作 (由 ServiceRestart actor 执行)
#[derive(Debug, Clone, Serialize)]
pub enum SmOutput {
    /// 该命令交回 ServiceD 按正常路径处理 (可 reload 的 reload-or-restart)
    Pass,
    /// 由 ServiceD 向 ServiceS 发送 restart 命令 (调用方回执由 ServiceRestart 持有)
    SendRestart {
        /// unit 名称
        name: String,
    },
    /// 通过 UnitD 启动 service
    StartViaUnit {
        /// unit 名称
        name: String,
        /// 本次启动代号
        generation: u64,
        /// 启动类别
        kind: StartKind,
    },
    /// start 确认结果, 由 actor 回复 ServiceD
    StartAck(Result<(), SysdError>),
    /// 本次 StartDone 与当前启动记录匹配
    StartDoneMatched,
    /// 立即回复当前 restart 命令
    ReplyRestart(Result<(), SysdError>),
    /// 取消等待中的手动 restart, 回复 "重启已取消"
    CancelPending {
        /// unit 名称
        name: String,
    },
    /// 通知 ServiceD 更新重启次数缓存
    SetRestartCount {
        /// unit 名称
        name: String,
        /// 重启次数
        count: u32,
    },
    /// 通知 ServiceD 更新最近状态缓存
    SetLastStatus {
        /// unit 名称
        name: String,
        /// 状态快照
        status: ServiceStatusInfo,
    },
    /// 安排自动重启定时器 (`RestartSec`)
    ScheduleRestartTimer {
        /// unit 名称
        name: String,
        /// 延时秒数
        secs: u32,
        /// 定时器代数
        generation: u64,
    },
    /// 取消自动重启定时器
    CancelRestartTimer {
        /// unit 名称
        name: String,
    },
}

/// restart 类命令中, ServiceD 的后续动作
#[derive(Debug)]
pub enum RestartAck {
    /// ServiceD 按正常命令路径处理, 归还调用方回执
    Pass(oneshot::Sender<SdRes>),
    /// ServiceD 向 ServiceS 发送 restart 命令 (回执由 ServiceRestart 持有)
    SendRestart,
    /// ServiceRestart 已接管回执 (直接开始 / 立即回复 / 等待退出)
    Done,
}
