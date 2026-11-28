//! ServiceS actor 消息类型.

use std::fmt;

use serde::{Serialize, Serializer, ser::SerializeStructVariant};
use tokio::sync::oneshot;

use crate::{
    sysd::{SysdError, service_d::ServiceOp},
    sysu::{ServiceSta, UnitSta},
};

use super::super::{
    proc::{SubProcMO, SubProcName},
    sm::{ServiceStatusInfo, TimerKind},
};

/// 命令回执
pub type CmdReply = oneshot::Sender<Result<(), SysdError>>;

/// 发给 ServiceS 的外部消息 (pub API).
///
/// 每条消息自带 oneshot 回执, 由调用方构造. ServiceS 处理完后通过此回执回复.
pub enum ServiceSM {
    /// 单个操作 (Start / Stop / ...), 回执为命令结果
    Cmd(ServiceOp, CmdReply),
    /// 查询 active / sub 状态
    QueryState(oneshot::Sender<(UnitSta, ServiceSta)>),
    /// 查询详细状态
    QueryStatus(oneshot::Sender<ServiceStatusInfo>),
    /// 退出 ServiceS actor 主循环 (由 ServiceD 在收到退出请求后发送)
    Exit,
}

/// 发给 actor 的内部消息 (外部消息与内部事件共用同一通道)
pub enum M {
    /// 外部消息包装
    M(ServiceSM),
    /// SubProc 事件 (已启动 / 已退出)
    SubProc(SubProcMO),
    /// SubProc 启动失败
    SubProcSpawnFailed { name: SubProcName, err: SysdError },
    /// SubProc 控制命令发送失败
    SubProcControlFailed { name: SubProcName, err: SysdError },
    /// 定时器到期
    Timer {
        /// 定时器类别
        kind: TimerKind,
        /// 定时器代数
        generation: u64,
    },
}

impl fmt::Debug for ServiceSM {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cmd(op, _) => f.debug_tuple("Cmd").field(op).finish(),
            Self::QueryState(_) => f.write_str("QueryState"),
            Self::QueryStatus(_) => f.write_str("QueryStatus"),
            Self::Exit => f.write_str("Exit"),
        }
    }
}

impl fmt::Debug for M {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::M(m) => f.debug_tuple("M").field(m).finish(),
            Self::SubProc(mo) => f.debug_tuple("SubProc").field(mo).finish(),
            Self::SubProcSpawnFailed { name, err } => f
                .debug_struct("SubProcSpawnFailed")
                .field("name", name)
                .field("err", err)
                .finish(),
            Self::SubProcControlFailed { name, err } => f
                .debug_struct("SubProcControlFailed")
                .field("name", name)
                .field("err", err)
                .finish(),
            Self::Timer { kind, generation } => f
                .debug_struct("Timer")
                .field("kind", kind)
                .field("generation", generation)
                .finish(),
        }
    }
}

impl Serialize for ServiceSM {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::Cmd(op, _) => serializer.serialize_newtype_variant("ServiceSM", 0, "Cmd", op),
            Self::QueryState(_) => serializer.serialize_unit_variant("ServiceSM", 1, "QueryState"),
            Self::QueryStatus(_) => {
                serializer.serialize_unit_variant("ServiceSM", 2, "QueryStatus")
            }
            Self::Exit => serializer.serialize_unit_variant("ServiceSM", 3, "Exit"),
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
            Self::SubProc(mo) => serializer.serialize_newtype_variant("M", 1, "SubProc", mo),
            Self::SubProcSpawnFailed { name, err } => {
                let mut v = serializer.serialize_struct_variant("M", 2, "SubProcSpawnFailed", 2)?;
                v.serialize_field("name", name)?;
                v.serialize_field("err", err)?;
                v.end()
            }
            Self::SubProcControlFailed { name, err } => {
                let mut v =
                    serializer.serialize_struct_variant("M", 4, "SubProcControlFailed", 2)?;
                v.serialize_field("name", name)?;
                v.serialize_field("err", err)?;
                v.end()
            }
            Self::Timer { kind, generation } => {
                let mut v = serializer.serialize_struct_variant("M", 3, "Timer", 2)?;
                v.serialize_field("kind", kind)?;
                v.serialize_field("generation", generation)?;
                v.end()
            }
        }
    }
}
