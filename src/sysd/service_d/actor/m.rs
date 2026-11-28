//! ServiceD actor 消息类型.

use std::{collections::HashMap, fmt};

use serde::{Serialize, Serializer, ser::SerializeStructVariant};
use tokio::sync::oneshot;

use crate::{
    conf::Unit,
    jsonl::SdRes,
    logd::{LogUnit, LogUnitSender},
    sysd::{
        SysdError,
        service_d::ServiceCmdUnit,
        service_s::{ServiceExitCause, ServiceStatusInfo},
    },
    sysu::{ServiceSta, UnitSta},
};

/// daemon-reload 成功后 UnitD 发给 ServiceD 的数据.
///
/// 携带 daemon-reload 后从配置中消失的 unit 的 [`LogUnit`]. 这些 unit
/// 可能仍在运行, 其日志仍需继续汇集, 因此由 ServiceD 代为持有, 直到对应
/// service 停止.
pub struct ServiceDR {
    /// 已从配置移除的 unit 名称 -> 日志汇集入口
    pub units: HashMap<String, LogUnit>,
}

/// 发给 ServiceD 的外部消息 (pub API).
///
/// 每条消息自带 oneshot 回执, 由调用方构造.
pub enum ServiceDM {
    /// 单个 unit 操作, 附带此 unit 的日志入口 (由 UnitD 转发时提供).
    /// 已从配置移除的 unit 不再由 UnitD 持有 [`LogUnit`], 此时为 `None`.
    /// 回执为 `SdRes`
    Unit(
        ServiceCmdUnit,
        Option<LogUnitSender>,
        oneshot::Sender<SdRes>,
    ),
    /// 批量启动 (default.target), 附带各 unit 的日志入口 (由 UnitD 提供),
    /// 回执为命令结果
    StartMany(
        Vec<(String, Box<Unit>)>,
        HashMap<String, LogUnitSender>,
        oneshot::Sender<Result<(), SysdError>>,
    ),
    /// 停止所有 service 并退出, 回执为命令结果
    StopAll(oneshot::Sender<Result<(), SysdError>>),
    /// 强制终止所有 service 并退出, 回执为命令结果
    KillAll(oneshot::Sender<Result<(), SysdError>>),
    /// daemon-reload 成功后同步已从配置移除的 unit 的 [`LogUnit`]
    Reload(ServiceDR),
    /// 查询 active / sub 状态
    QueryState {
        name: String,
        reply: oneshot::Sender<(UnitSta, ServiceSta)>,
    },
    /// 查询详细状态
    QueryStatus {
        name: String,
        reply: oneshot::Sender<ServiceStatusInfo>,
    },
    /// 批量查询 active / sub 状态
    QueryStates {
        names: Vec<String>,
        reply: oneshot::Sender<Vec<(String, UnitSta, ServiceSta)>>,
    },
    /// 读取运行中 service 的旧配置
    QueryRunningUnit {
        name: String,
        reply: oneshot::Sender<Option<Unit>>,
    },
    /// 读取全部运行中 service 的旧配置 (供 list-units 补齐)
    QueryRunningUnits {
        reply: oneshot::Sender<Vec<(String, Unit)>>,
    },
    /// 按 pid 反查运行中 service 名称 (`None` 表示未找到)
    QueryPid {
        pid: u32,
        reply: oneshot::Sender<Option<String>>,
    },
}

/// ServiceS 发给 ServiceD 的消息 (通过 [`super::ServiceD::send_s`] 投递)
pub enum MS {
    /// ServiceS 请求退出, 并上报终止状态与退出原因. ServiceD 收到后回发
    /// [`crate::sysd::service_s::ServiceSM::Exit`].
    ExitRequest {
        name: String,
        status: ServiceStatusInfo,
        cause: ServiceExitCause,
    },
    /// ServiceS 上报最新运行状态. 状态变化时发送, ServiceD 据此维护查询缓存.
    StatusReport {
        name: String,
        status: ServiceStatusInfo,
    },
}

/// 发给 actor 的内部消息 (外部消息与 ServiceS 回报共用同一通道)
pub enum M {
    /// 外部消息包装
    M(ServiceDM),
    /// ServiceS 回报包装
    S(MS),
    /// 批量启动已全部完成 (携带结果与原始回执)
    StartManyDone(
        Result<(), SysdError>,
        oneshot::Sender<Result<(), SysdError>>,
    ),
}

/// ServiceRestart 发给 ServiceD 的内部更新.
///
/// 仅用于更新查询缓存, ServiceD 不据此做任何重启决策.
#[derive(Debug, Clone, Serialize)]
pub enum RS {
    /// 更新自动重启次数
    RestartCount {
        /// unit 名称
        name: String,
        /// 重启次数
        count: u32,
    },
    /// 更新最近状态缓存
    LastStatus {
        /// unit 名称
        name: String,
        /// 状态快照
        status: ServiceStatusInfo,
    },
}

impl fmt::Debug for ServiceDM {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unit(cmd, _, _) => f.debug_tuple("Unit").field(cmd).finish(),
            Self::StartMany(services, _, _) => f.debug_tuple("StartMany").field(services).finish(),
            Self::StopAll(_) => f.write_str("StopAll"),
            Self::KillAll(_) => f.write_str("KillAll"),
            Self::Reload(r) => f.debug_tuple("Reload").field(&r.units.keys()).finish(),
            Self::QueryState { name, .. } => {
                f.debug_struct("QueryState").field("name", name).finish()
            }
            Self::QueryStatus { name, .. } => {
                f.debug_struct("QueryStatus").field("name", name).finish()
            }
            Self::QueryStates { names, .. } => {
                f.debug_struct("QueryStates").field("names", names).finish()
            }
            Self::QueryRunningUnit { name, .. } => f
                .debug_struct("QueryRunningUnit")
                .field("name", name)
                .finish(),
            Self::QueryRunningUnits { .. } => f.write_str("QueryRunningUnits"),
            Self::QueryPid { pid, .. } => f.debug_struct("QueryPid").field("pid", pid).finish(),
        }
    }
}

impl fmt::Debug for MS {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StatusReport { name, status } => f
                .debug_struct("StatusReport")
                .field("name", name)
                .field("status", status)
                .finish(),
            Self::ExitRequest {
                name,
                status,
                cause,
            } => f
                .debug_struct("ExitRequest")
                .field("name", name)
                .field("status", status)
                .field("cause", cause)
                .finish(),
        }
    }
}

impl fmt::Debug for M {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::M(m) => f.debug_tuple("M").field(m).finish(),
            Self::S(m) => f.debug_tuple("S").field(m).finish(),
            Self::StartManyDone(result, _) => f.debug_tuple("StartManyDone").field(result).finish(),
        }
    }
}

impl Serialize for ServiceDM {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::Unit(cmd, _, _) => {
                serializer.serialize_newtype_variant("ServiceDM", 0, "Unit", cmd)
            }
            Self::StartMany(services, _, _) => {
                serializer.serialize_newtype_variant("ServiceDM", 1, "StartMany", services)
            }
            Self::StopAll(_) => serializer.serialize_unit_variant("ServiceDM", 2, "StopAll"),
            Self::KillAll(_) => serializer.serialize_unit_variant("ServiceDM", 3, "KillAll"),
            Self::Reload(r) => {
                let names: Vec<&String> = r.units.keys().collect();
                let mut v = serializer.serialize_struct_variant("ServiceDM", 10, "Reload", 1)?;
                v.serialize_field("units", &names)?;
                v.end()
            }
            Self::QueryState { name, .. } => {
                let mut v = serializer.serialize_struct_variant("ServiceDM", 4, "QueryState", 1)?;
                v.serialize_field("name", name)?;
                v.end()
            }
            Self::QueryStatus { name, .. } => {
                let mut v =
                    serializer.serialize_struct_variant("ServiceDM", 5, "QueryStatus", 1)?;
                v.serialize_field("name", name)?;
                v.end()
            }
            Self::QueryStates { names, .. } => {
                let mut v =
                    serializer.serialize_struct_variant("ServiceDM", 6, "QueryStates", 1)?;
                v.serialize_field("names", names)?;
                v.end()
            }
            Self::QueryRunningUnit { name, .. } => {
                let mut v =
                    serializer.serialize_struct_variant("ServiceDM", 7, "QueryRunningUnit", 1)?;
                v.serialize_field("name", name)?;
                v.end()
            }
            Self::QueryRunningUnits { .. } => {
                serializer.serialize_unit_variant("ServiceDM", 8, "QueryRunningUnits")
            }
            Self::QueryPid { pid, .. } => {
                let mut v = serializer.serialize_struct_variant("ServiceDM", 9, "QueryPid", 1)?;
                v.serialize_field("pid", pid)?;
                v.end()
            }
        }
    }
}

impl Serialize for MS {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::ExitRequest {
                name,
                status,
                cause,
            } => {
                let mut v = serializer.serialize_struct_variant("MS", 0, "ExitRequest", 3)?;
                v.serialize_field("name", name)?;
                v.serialize_field("status", status)?;
                v.serialize_field("cause", cause)?;
                v.end()
            }
            Self::StatusReport { name, status } => {
                let mut v = serializer.serialize_struct_variant("MS", 1, "StatusReport", 2)?;
                v.serialize_field("name", name)?;
                v.serialize_field("status", status)?;
                v.end()
            }
        }
    }
}

impl Serialize for M {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::M(m) => serializer.serialize_newtype_variant("M", 0, "M", m),
            Self::S(m) => serializer.serialize_newtype_variant("M", 1, "S", m),
            Self::StartManyDone(result, _) => {
                serializer.serialize_newtype_variant("M", 2, "StartManyDone", result)
            }
        }
    }
}
