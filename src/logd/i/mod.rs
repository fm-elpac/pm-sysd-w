//! logd 模块 pub API: [`LogD`] / [`LogUnit`] / [`LogUnitSender`] / [`LogSrc`]
//! 与日志级别常量.
//!
//! 日志层次为 `unit -> src`. 每条日志都带有 `src` 与 `seq` (`u32`, 从 0 递增,
//! 允许回卷). `seq` 由 [`LogSrc`] 在日志源头分配, 用于标记日志丢弃: 相同
//! `unit` / `src` 的日志 `seq` 不连续即说明中间发生了丢弃.
//!
//! [`LogD`] 是可 clone 的入口句柄: 只持有日志批发线程句柄, unit = None 的
//! [`LogUnitSender`] 与内部 actor 的消息发送端. 大部分数据 (写入线程 / 清理调度 /
//! 查询 task) 由内部 actor 持有.
//!
//! [`LogUnit`] 对应一个内部的 tokio async task, 负责把单个 unit 的日志转发给
//! 日志批发线程, 并实现单个 unit 日志限速 (超过窗口次数后丢弃并写 `lost` 汇总).
//!
//! [`LogUnit`] 支持运行时更新限速参数 ([`LogUnit::set_limit`]) 与退出
//! ([`LogUnit::exit`]).
//!
//! [`LogUnitSender`] 是给 [`LogUnit`] 发消息的薄封装,
//! [`LogSrc`] 是实际生成 `seq` 的写入句柄 (不可 clone).

mod d;
mod s;
mod unit;

pub use d::{LogD, LogdConf, LogdConf0};
pub use s::{
    LEVEL_DEBUG, LEVEL_ERROR, LEVEL_INFO, LEVEL_LOST, LEVEL_STDERR, LEVEL_STDOUT, LEVEL_WARN,
    LogSrc,
};
pub use unit::{LogUnit, LogUnitSender};
