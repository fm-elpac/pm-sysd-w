//! 数据库 (sqlite) 相关功能的抽象/封装.
//!
//! pm-sysd-init 使用两个 sqlite 数据库存储持久状态:
//!
//! - 主数据库 (默认 `pm_sysd_w_v1.db`): 存储 unit 的 enable / mask 状态.
//! - 日志数据库 (默认 `pm_sysd_w_v1.log.db`): 存储日志数据.
//!
//! 数据库格式属于内部 API, 不作为外部稳定 API 提供.
//! 数据库 schema 见 `schema` 模块, 版本与升级规则见 `doc/dev/db.md`.
//!
//! ## 线程模型
//!
//! sqlite 访问只发生在几个专用 (同步) 线程中:
//!
//! - 主数据库读写线程: 处理 [`DbClient`] 通过 MPSC 发来的读写请求,
//!   并把结果通过请求中携带的响应 oneshot 发回.
//!
//! - 日志批发线程: 见 `crate::logd`.
//!
//! - 日志写入线程: 通过日志批发句柄取走一批日志, 在单个 sqlite 事务内批量写入.
//!
//! - 日志查询: 每次查询打开一个只读日志数据库连接, 同步查询 (仅由
//!   `pm-sysd-log` 直接调用).
//!
//! tokio 的 async 线程不直接访问数据库, 因此不会被 sqlite IO 阻塞.
//!
//! ## 事务约定
//!
//! 每个 pub API 的单次操作 (打开 / 读 / 写) 都通过 `Db::with_tx` 处理:
//! 锁数据库连接一次, 创建事务一次, 全部 sqlite 读写都在此事务内完成.
//!
//! 唯一的例外是 `vacuum`, 因为 sqlite 不允许 `VACUUM` 在事务内执行.

mod error;
mod init;
mod log_query;
mod log_w;
mod rw;
mod schema;

pub use error::DbError;
pub use init::Db;
pub use log_query::{DbLogQuery, LogPageRaw, LogPos};
pub use log_w::DbLogW;
pub use rw::{DbClient, UnitState};
pub use schema::{LOG_PROGRAM_NAME, PROGRAM_NAME, SCHEMA_VERSION};
