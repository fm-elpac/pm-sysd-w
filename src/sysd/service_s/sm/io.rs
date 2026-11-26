//! ServiceS 状态机输入输出类型.

use serde::Serialize;

use crate::{
    sysd::{SysdError, service_d::ServiceOp},
    sysu::{ServiceSta, UnitSta},
};

use super::super::proc::{SpawnSpec, SubProcMI, SubProcMO, SubProcName};

/// 定时器类别
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub enum TimerKind {
    /// 自动重启
    Restart,
    /// 启动 / reload 阶段超时
    Start,
    /// 停止阶段超时
    Stop,
}

/// 状态机输入数据 (事件)
#[derive(Debug, Clone, Serialize)]
pub enum SmInput {
    /// 外部命令 (复用 ServiceOp)
    Cmd(ServiceOp),
    /// 查询 active / sub 状态
    QueryState,
    /// 查询详细状态
    QueryStatus,
    /// SubProc 事件 (已启动 / 已退出)
    SubProc(SubProcMO),
    /// SubProc 启动失败 (携带名称与错误)
    SubProcSpawnFailed { name: SubProcName, err: SysdError },
    /// 定时器到期
    Timer(TimerKind),
}

/// 状态机输出的动作 (由 ServiceS actor 执行)
#[derive(Debug, Clone, Serialize)]
pub enum SmOutput {
    /// 立即返回当前收到的 Cmd 响应 (同步完成 / 拒绝)
    ReplyCmd(Result<(), SysdError>),
    /// 当前操作完成: actor 回复当前 Cmd, 或之前挂起的 Cmd
    ReplyOp(Result<(), SysdError>),
    /// 返回被更高优先级命令中断的挂起 Cmd 响应
    ReplyPending(Result<(), SysdError>),
    /// 当前 Cmd 已接受, 挂起回执等待异步完成
    DeferCmd,
    /// 返回 QueryState 响应
    ReplyState((UnitSta, ServiceSta)),
    /// 返回 QueryStatus 响应
    ReplyStatus(ServiceStatusInfo),
    /// 按完整启动规格启动一个 SubProc
    SpawnSubProc(SpawnSpec),
    /// 向运行中的 SubProc 下发控制命令
    SubProc {
        /// SubProc 名称
        name: SubProcName,
        /// 控制命令
        cmd: SubProcMI,
    },
    /// 安排定时器
    ScheduleTimer { kind: TimerKind, secs: u32 },
    /// 取消定时器
    CancelTimer(TimerKind),
    /// 请求退出并上报终止状态 (ServiceS 不自行退出, 由 ServiceD 回发 Exit)
    RequestExit { status: ServiceStatus },
}

/// 一个 service 的详细运行状态快照 (供 `QueryStatus` 回复).
///
/// 同时用于 ServiceS 状态机查询结果与 ServiceD 的 status 查询.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct ServiceStatusInfo {
    /// 激活状态
    pub active: UnitSta,
    /// sub 状态
    pub sub: ServiceSta,
    /// 运行中进程 pid
    pub pid: Option<u32>,
    /// 自动重启次数
    pub restart_count: u32,
    /// 最后一次退出状态码
    pub exit_status: Option<i32>,
    /// 当前状态进入时间 (Unix 毫秒时间戳)
    pub since: Option<i64>,
}

impl ServiceStatusInfo {
    /// 未运行 (inactive / dead) 的默认快照
    pub fn inactive() -> Self {
        Self {
            active: UnitSta::Inactive,
            sub: ServiceSta::Dead,
            pid: None,
            restart_count: 0,
            exit_status: None,
            since: None,
        }
    }
}

/// 一个 service 的终止状态 (上报给 ServiceD, 用于保留最近状态)
#[derive(Debug, Clone, Copy, Serialize)]
pub struct ServiceStatus {
    /// 是否 failed
    pub failed: bool,
    /// 自动重启次数
    pub restart_count: u32,
    /// 最后一次退出状态码
    pub exit_status: Option<i32>,
    /// 当前状态进入时间 (Unix 毫秒时间戳)
    pub since: Option<i64>,
}

impl ServiceStatus {
    /// 由终止状态推导 active / sub 状态
    pub fn active_sub(&self) -> (UnitSta, ServiceSta) {
        if self.failed {
            (UnitSta::Failed, ServiceSta::Failed)
        } else {
            (UnitSta::Inactive, ServiceSta::Dead)
        }
    }
}
