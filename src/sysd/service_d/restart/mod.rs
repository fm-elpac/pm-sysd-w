//! ServiceRestart: 管理 service 的重启逻辑.
//!
//! ServiceRestart 是 ServiceD 内部的 actor, 与 ServiceD 主 actor 并行运行.
//! ServiceD 只负责 ServiceS 的创建 / 命令转发 / 查询缓存, 重启相关的状态
//! (手动 restart 的等待, `Restart` 策略驱动的自动重启, `RestartSec` 定时器,
//! 重启次数) 全部由 ServiceRestart 处理.
//!
//! 命名对照: [`ServiceRestart`] 对应 ServiceD, [`ServiceRestartM`] 对应 ServiceDM.
//!
//! ## 交互
//!
//! - restart 类命令 (`restart` / `try-restart` / `reload-or-restart` /
//!   `try-reload-or-restart`) 由 ServiceD 转发给 ServiceRestart 决策. 活跃
//!   service 由 ServiceD 向 ServiceS 发送 [`crate::sysd::service_d::ServiceOp::Restart`],
//!   不活跃 service 由 ServiceRestart 经 UnitD 发送 start.
//!
//! - start / stop / kill 等命令转发给 ServiceS 之前, ServiceD 先通知
//!   ServiceRestart 确认并取消等待中的自动重启. 只有 stop / kill 会取消已交给
//!   ServiceS 的手动 restart, 避免出现 "回执已取消但重启仍在继续" 的状态.
//!
//! - ServiceS 退出时, ServiceD 把退出事件转发给 ServiceRestart, 之后不再参与.
//!
//! - ServiceRestart 通过 UnitD 发送 start 来启动 (重启) service, 由 UnitD
//!   重新提供最新配置. 因此 daemon-reload 后的 restart 会使用新配置,
//!   配置中已移除的 service 则会在 stop 成功后启动失败.

mod actor;
mod sm;

pub use actor::{RestartAck, ServiceRestart, ServiceRestartM};
