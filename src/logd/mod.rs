//! 日志核心逻辑 (类似 journald, 但简化实现).
//!
//! 本模块提供日志写入的 pub API (日志批发线程). 日志写入线程与日志查询已拆分到
//! `db` 模块, 分别见 `db::log_w` 与 `db::log_query`.
//!
//! 写入路径为 `LogSrc -> LogUnit -> 日志批发线程`. [`LogSrc`] 负责分配 `seq`,
//! 并把日志投递到所属 unit 的 [`LogUnit`] (等待投递完成). [`LogUnit`] 用
//! `try_send` 转发给日志批发线程, 批发线程持有内部缓冲区 (限制总条数与总大小),
//! 通道满或缓冲区满时丢弃日志.
//! 日志写入线程每次批发一批日志, 并在单个 sqlite 事务内批量写入.
//!
//! 防御性处理 (内存目标见 `doc/dev/limit.md`):
//!
//! - 单条日志最大长度见 [`SysdLimit::log_line_byte`](crate::conf::limit::SysdLimit::log_line_byte),
//!   超长由发送方拆分为多条.
//! - [`LogSrc`] 投递失败 (unit task 已退出), [`LogUnit`] 转发失败 (批发通道满 /
//!   批发线程停止) 与批发缓冲区满时丢弃并限速警告.
//! - 每个 unit 可按配置限速, 窗口内超过次数后丢弃日志并写 `lost` 汇总
//!   (见 `Service.LogRateLimitIntervalSec` / `Service.LogRateLimitBurst`).

pub mod log_file;
pub mod query;

mod batch;
mod clean;
mod error;
mod i;
mod proc;
mod util;
mod warn;

pub use batch::{BatchIn, BatchOut, CleanReq, LogBatch};
pub use batch::{ENV_SYSD_DEBUG_LOG_NULL, LogDebugNullResult, LogDebugNullW, log_null_enabled};
pub use clean::{LogClean, LogDataLoc};
pub use error::LogdError;
pub use i::{
    LEVEL_DEBUG, LEVEL_ERROR, LEVEL_INFO, LEVEL_LOST, LEVEL_STDERR, LEVEL_STDOUT, LEVEL_WARN, LogD,
    LogSrc, LogUnit, LogUnitSender, LogdConf, LogdConf0,
};
pub use log_file::{LOG_FILE_MAX_BYTE, LogFileQuery, LogFileW, total_size};
pub use proc::LogProc;
pub use query::LogPage;
pub use util::{instant_iso, now_iso, now_millis};
pub use warn::warn_rate_limited;
