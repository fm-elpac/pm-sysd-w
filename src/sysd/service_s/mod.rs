//! ServiceS: 管理单个 service 的单次运行 (启动, 停止, reload 等).
//!
//! ServiceS 是 `tokio::spawn` 的 async task, 只管理一个 service 的一次运行
//! (从 start 到停止 / 自然退出). restart 命令按特殊 stop 执行 (优先级低于
//! stop), 退出时把原因标记为 restart; 真正的重启由 ServiceRestart 实现.
//!
//! 内部持有纯计算状态机 (`service_s::sm`), actor (`service_s::actor`)
//! 只执行状态机输出的 IO 请求. 进程相关逻辑位于 `proc`.

mod actor;
mod proc;
mod sm;

pub use actor::{ServiceS, ServiceSM};
pub use sm::{ServiceExitCause, ServiceStatusInfo};
