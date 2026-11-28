//! ServiceD 状态机输入输出类型.

use serde::Serialize;

use crate::{
    conf::Unit,
    jsonl::SdRes,
    sysd::{
        SysdError,
        service_d::ServiceCmdUnit,
        service_s::{ServiceExitCause, ServiceStatusInfo},
    },
};

/// 状态机输入数据 (事件)
#[derive(Debug, Clone, Serialize)]
pub enum SmInput {
    /// 单个 unit 操作
    Unit(ServiceCmdUnit),
    /// 批量启动 (default.target)
    StartMany(Vec<(String, Box<Unit>)>),
    /// 批量启动已全部完成 (携带结果)
    StartManyDone(Result<(), SysdError>),
    /// 停止所有 service 并退出 (优雅停止)
    StopAll,
    /// 强制终止所有 service 并退出
    KillAll,
    /// ServiceD actor 已直接创建 ServiceS (携带 name 与配置)
    ServiceStarted { name: String, conf: Box<Unit> },
    /// ServiceS 上报最新运行状态
    StatusReport {
        name: String,
        status: ServiceStatusInfo,
    },
    /// ServiceS 请求退出 (携带状态与退出原因)
    ServiceTerminated {
        name: String,
        status: ServiceStatusInfo,
        cause: ServiceExitCause,
    },
    /// ServiceRestart 更新自动重启次数缓存 (仅用于查询)
    SetRestartCount { name: String, count: u32 },
    /// ServiceRestart 更新最近状态缓存 (仅用于查询)
    SetLastStatus {
        name: String,
        status: ServiceStatusInfo,
    },
    /// 所有 service 已终止 (退出序列最后一步)
    AllStopped,
}

/// 状态机输出的动作 (由 ServiceD actor 执行)
#[derive(Debug, Clone, Serialize)]
pub enum SmOutput {
    /// 立即返回 SdReq 响应 (Unit 命令路径)
    Reply(SdRes),
    /// 立即返回 StartMany / Exit 响应
    ReplyResult(Result<(), SysdError>),
    /// StartMany 中某个 service 未能启动 (继续处理其余 service)
    StartManyError(SysdError),
    /// 转发命令给单个 ServiceS.
    ///
    /// Unit 命令路径等待回执并回复调用方; StartMany 路径不等待回执, 失败仅记录日志.
    SendServiceS { name: String, op: ServiceOp },
    /// 直接创建并启动 ServiceS (Unit 命令路径 / StartMany 路径).
    StartService { name: String, conf: Box<Unit> },
    /// 停止所有 service (等待 ServiceS 终止)
    StopAll,
    /// 强制终止所有 service (等待 ServiceS 终止)
    KillAll,
    /// 退出 ServiceD 主循环
    Exit,
}

/// 转发给 ServiceS 的单个命令 (不含回执, 由 ServiceD 执行时注入回执)
#[derive(Debug, Clone, Copy, Serialize)]
pub enum ServiceOp {
    Start,
    /// 重启的停止部分: 按 stop 执行, 退出原因标记为 restart
    Restart,
    Stop,
    Kill,
    Reload,
}
