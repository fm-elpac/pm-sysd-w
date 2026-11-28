//! ServiceD: 管理所有 service (service 集合).
//!
//! ServiceD 是 `tokio::spawn` 的 async task, 内部持有纯计算状态机 (`service_d::sm`)
//! 与活跃 ServiceS 的句柄映射; actor (`service_d::actor`) 只执行状态机输出的 IO
//! 请求. 单目标查询由 actor 转发给对应 ServiceS, 广播查询读取 ServiceS 上报的缓存.
//!
//! ServiceS 只负责单次运行, ServiceD 负责管理 service 集合, 启动限流与查询缓存.
//! 重启相关的逻辑由内部并行 actor [`restart::ServiceRestart`] 处理.
//!
//! ServiceS 由 ServiceD actor 直接创建 / 启动: actor 先同步登记句柄与 active 状态,
//! 再投递初始命令, 避免创建与 ServiceS 退出之间的异步竞态.

use serde::Serialize;

use crate::{conf::Unit, jsonl::SdReqUnitOp};

mod actor;
mod query;
mod restart;
mod sm;

pub use actor::{MS, RS, ServiceD, ServiceDM, ServiceDR};
pub use sm::ServiceOp;

/// 单个 unit 操作 (统一结构)
#[derive(Debug, Clone, Serialize)]
pub struct ServiceCmdUnit {
    /// unit 名称 (ResetFailed 时 "" 表示全部)
    pub name: String,
    /// 当前配置中的 unit 配置 (None = daemon-reload 后已从配置中移除)
    pub conf: Option<Box<Unit>>,
    /// 具体操作 (复用 SdReqUnitOp)
    pub op: SdReqUnitOp,
    /// 由 ServiceRestart 发出的 start 携带启动代号, 其它来源为 None.
    ///
    /// ServiceD 会先让 ServiceRestart 确认 start, 代号用于拒绝已被取消的旧启动.
    pub from_restart: Option<u64>,
}
