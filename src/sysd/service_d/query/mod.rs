//! 单个 service 查询命令的 async task.
//!
//! 非广播查询 (指定单个 service) 由 ServiceD 转发给对应 ServiceS; 活跃 service
//! 需要等待 ServiceS 回复, 非活跃 service 直接由最近终止状态推导.
//! 广播查询 (`QueryStates` / `QueryPid`) 的数据由 ServiceS 变化时上报,
//! ServiceD actor 直接读缓存回复, 不经过本模块.

use tokio::sync::oneshot;

use crate::{
    sysd::{
        send_reply,
        service_s::{ServiceS, ServiceSM, ServiceStatusInfo},
    },
    sysu::{ServiceSta, UnitSta},
};

/// 查询 active / sub 状态
pub fn spawn_query_state(
    handle: Option<ServiceS>,
    last: Option<ServiceStatusInfo>,
    reply: oneshot::Sender<(UnitSta, ServiceSta)>,
) {
    match handle {
        Some(h) => {
            tokio::spawn(async move {
                let (tx, rx) = oneshot::channel();
                let state = if h.send(ServiceSM::QueryState(tx)).await.is_err() {
                    (UnitSta::Inactive, ServiceSta::Dead)
                } else {
                    rx.await.unwrap_or((UnitSta::Inactive, ServiceSta::Dead))
                };
                send_reply(reply, state);
            });
        }
        None => {
            send_reply(reply, active_sub_of(last.as_ref()));
        }
    }
}

/// 查询详细状态
///
/// `restart_count` 由 ServiceD 维护, 转发给 ServiceS 时在回复后填写
/// (ServiceS 恒上报 0).
pub fn spawn_query_status(
    handle: Option<ServiceS>,
    last: Option<ServiceStatusInfo>,
    restart_count: u32,
    reply: oneshot::Sender<ServiceStatusInfo>,
) {
    match handle {
        Some(h) => {
            tokio::spawn(async move {
                let (tx, rx) = oneshot::channel();
                let mut info = if h.send(ServiceSM::QueryStatus(tx)).await.is_err() {
                    ServiceStatusInfo::inactive()
                } else {
                    rx.await.unwrap_or_else(|_| ServiceStatusInfo::inactive())
                };
                info.restart_count = restart_count;
                send_reply(reply, info);
            });
        }
        None => {
            send_reply(reply, status_info_of(last.as_ref()));
        }
    }
}

/// 由终止状态推导 active / sub 状态 (无活跃 ServiceS 时)
pub fn active_sub_of(last: Option<&ServiceStatusInfo>) -> (UnitSta, ServiceSta) {
    match last {
        Some(s) => (s.active, s.sub),
        None => (UnitSta::Inactive, ServiceSta::Dead),
    }
}

/// 由终止状态推导详细状态
pub fn status_info_of(last: Option<&ServiceStatusInfo>) -> ServiceStatusInfo {
    match last {
        Some(s) => *s,
        None => ServiceStatusInfo::inactive(),
    }
}
