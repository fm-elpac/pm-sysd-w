//! 日志查询: 读取日志数据 (client) 与 init 侧的查询请求处理 (server).
//!
//! - `client`: 读取日志数据的查询逻辑. 普通连接由 pm-sysd-log 本地查询,
//!   只读管道由 `pm-sysd-log --query` 代理查询.
//!
//! - `server`: pm-sysd-init 处理 `SdReqLogRO` 请求的查询 task.
//!   普通连接只返回日志数据位置 (`SdResLogDataInfo`),
//!   由 pm-sysd-log 自行打开数据库或日志文件目录.
//!   只读管道由 init 启动 `pm-sysd-log --query` 代理查询.

mod client;
mod server;

/// `--query` 进程读取日志数据库路径的环境变量 (init 与 pm-sysd-log 之间)
pub const ENV_LOG_DB_PATH: &str = "PM_SYSD_LOG_DB_PATH";
/// `--query` 进程读取日志文件目录的环境变量 (init 与 pm-sysd-log 之间)
pub const ENV_LOG_FILE_DIR: &str = "PM_SYSD_LOG_FILE_DIR";

pub use client::{DEFAULT_LIMIT, LogData, LogPage, page_entries, query_response, read_latest};
pub use server::LogQuery;
