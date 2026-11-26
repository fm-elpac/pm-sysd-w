//! 服务管理核心逻辑.
//!
//! 管理由 pm-sysd-init 启动的进程 (process).
//! 初版只支持 service 一种 unit 类型.
//!
//! 连接收到的请求统一由 [`server::route`] 路由:
//! 部分命令 (exit / soft-reboot / sqlite-vacuum / whoami)
//! 由 route 处理, 其余请求转发给 LogD / UnitD.
//!
//! LogD 与 UnitD 由 [`init`] 创建后交给 server.

pub mod init;
pub mod reload;

mod error;
mod server;
mod service_d;
mod service_s;
mod timer_d;
mod timer_s;
mod unit_d;
mod util;

#[cfg(test)]
mod test_util;

pub use error::SysdError;
pub use server::{Server, ServerSender, Shutdown};
pub use unit_d::{UnitD, UnitDM};
pub use util::send_reply;

/// 内置 target: `default.target`
///
/// 平时正常运行时的 target.
pub const TARGET_DEFAULT: &str = "default.target";
/// 内置 target: `exit.target`
///
/// 退出时的 target.
pub const TARGET_EXIT: &str = "exit.target";
