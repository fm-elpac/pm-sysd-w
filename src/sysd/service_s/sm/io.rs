//! ServiceS 状态机输入输出类型.

use serde::Serialize;

use crate::{
    logd::now_millis,
    sysd::{SysdError, service_d::ServiceOp},
    sysu::{ServiceSta, UnitSta},
};

use super::super::proc::{SpawnSpec, SubProcMI, SubProcMO, SubProcName};

/// 定时器类别
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub enum TimerKind {
    /// 启动 / reload 阶段超时
    Start,
    /// 停止阶段超时
    Stop,
}

/// ServiceS 退出的原因
///
/// ServiceS 只上报本次运行如何结束. 是否自动重启, 以及 restart
/// 命令的后续启动, 由 ServiceRestart 根据此原因处理.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ServiceExitCause {
    /// 停止 / kill 命令完成 (不应自动重启)
    Stopped,
    /// restart 命令的停止部分完成 (ServiceRestart 应启动新实例)
    Restart,
    /// 进程自然退出 / 启动失败等 (`success` 表示是否成功退出)
    Natural { success: bool },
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
    /// SubProc 控制命令发送失败 (进程可能仍未退出)
    SubProcControlFailed { name: SubProcName, err: SysdError },
    /// 定时器到期
    Timer {
        /// 定时器类别
        kind: TimerKind,
        /// 定时器代数 (用于忽略已取消的旧定时器)
        generation: u64,
    },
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
    ScheduleTimer {
        /// 定时器类别
        kind: TimerKind,
        /// 延时秒数
        secs: u32,
        /// 定时器代数
        generation: u64,
    },
    /// 取消定时器
    CancelTimer(TimerKind),
    /// 请求退出并上报终止状态与退出原因 (ServiceS 不自行退出, 由 ServiceD 回发 Exit)
    RequestExit {
        status: ServiceStatusInfo,
        cause: ServiceExitCause,
    },
}

/// 一个 service 的详细运行状态快照 (供 `QueryStatus` 回复).
///
/// 同时用于 ServiceS 状态机查询结果, ServiceD 的 status 查询,
/// 状态变化上报与终止状态上报.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ServiceStatusInfo {
    /// 激活状态
    pub active: UnitSta,
    /// sub 状态
    pub sub: ServiceSta,
    /// 运行中进程 pid
    pub pid: Option<u32>,
    /// 自动重启次数
    ///
    /// ServiceS 不处理重启, 该字段恒为 0, 由 ServiceD 在缓存 / 查询时填写.
    pub restart_count: u32,
    /// 最后一次退出状态码
    pub exit_status: Option<i32>,
    /// 当前状态进入时间 (Unix 毫秒时间戳)
    pub since: Option<i64>,
}

impl ServiceStatusInfo {
    /// 构造状态快照 (`pid` 置空)
    pub fn new(
        active: UnitSta,
        sub: ServiceSta,
        restart_count: u32,
        exit_status: Option<i32>,
        since: Option<i64>,
    ) -> Self {
        Self {
            active,
            sub,
            pid: None,
            restart_count,
            exit_status,
            since,
        }
    }

    /// 未运行 (inactive / dead) 的默认快照
    pub fn inactive() -> Self {
        Self::new(UnitSta::Inactive, ServiceSta::Dead, 0, None, None)
    }

    /// 失败状态快照
    pub fn failed(restart_count: u32, exit_status: Option<i32>) -> Self {
        Self::new(
            UnitSta::Failed,
            ServiceSta::Failed,
            restart_count,
            exit_status,
            Some(now_millis()),
        )
    }

    /// 等待自动重启的状态快照
    pub fn auto_restart_queued(restart_count: u32, exit_status: Option<i32>) -> Self {
        Self::new(
            UnitSta::Activating,
            ServiceSta::AutoRestartQueued,
            restart_count,
            exit_status,
            Some(now_millis()),
        )
    }
}
