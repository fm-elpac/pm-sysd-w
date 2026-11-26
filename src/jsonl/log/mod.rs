//! 日志分页查询.

use serde::{Deserialize, Serialize};

use super::{SdReqPagePos, SdResPage};

/// 日志只读查询请求
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum SdReqLogRO {
    /// 查询日志
    Query(SdReqLogQuery),
}

/// 日志修改操作请求
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum SdReqLog {
    /// 手动触发一次日志清理
    Clean,
}

/// 日志分页游标.
///
/// 第一部分为位置数值, 第二部分区分日志数据来源:
///
/// - 日志数据库: `(id, None)`, `id` 为日志数据库中的自增 id.
///
/// - 日志文件: `(pos, Some(ulid))`, `ulid` 为基准日志文件名 (不含 `.log` 后缀).
///
///   `pos` 的高 32 bit 为日志文件序号 (i32): 基准文件为 0, 更旧的文件 > 0,
///   更新的文件 < 0 (按 ULID 比较新旧).
///
///   `pos` 的低 32 bit 为单个日志文件内的字节偏移 (u32),
///   指向一条日志记录的开始 (降序) 或结束 (升序).
///
/// 单个日志文件不超过 4 GiB, 所以 32 bit 字节偏移可以完整寻址.
pub type SdLogCursor = (i64, Option<String>);

/// 日志分页查询条件.
///
/// 比如, 查询最新的 1000 条日志, 升序排序, 应使用:
///
/// ```rust,ignore
/// SdReqLogQuery {
///     filter: SdReqLogQueryFilter { unit: None },
///     // 从最新数据向前跳过 999 条, 即从第 1000 条最新数据开始
///     pos: SdReqPagePos::End(999),
///     asc: true,
///     limit: 1000,
/// }
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SdReqLogQuery {
    /// 过滤条件
    pub filter: SdReqLogQueryFilter,
    /// 开始查询位置
    pub pos: SdReqPagePos<SdLogCursor>,
    /// 查询方向 (升序).
    ///
    /// - `false`: 结果降序排序 (最新数据在前).
    /// - `true`: 结果升序排序 (最旧数据在前).
    pub asc: bool,
    /// 此页最多读取条数
    pub limit: u32,
}

/// 日志查询过滤条件: 所有条件必须同时满足, 省略某条件则不按其过滤
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SdReqLogQueryFilter {
    /// 按 unit 过滤
    #[serde(default)]
    pub unit: Option<String>,
}

/// 一条日志的所有数据 (字段), 不含游标
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SdResLogI {
    /// 时间戳 (UTC, ISO 8601)
    pub ts: String,
    /// 日志级别
    pub level: String,
    /// 关联 unit 名 (可为空)
    pub unit: Option<String>,
    /// 日志来源 (src)
    pub src: String,
    /// 日志序列号 (对应 src, 32 bit, 允许回卷)
    pub seq: u32,
    /// 日志内容
    pub msg: String,
}

/// 一条日志的所有数据 (字段), 连同其游标
pub type SdResLogWithCursor = (SdLogCursor, SdResLogI);

/// 日志清理结果 (pm-sysd-log --clean 的返回数据).
///
/// 条数字段仅数据库模式返回, 日志文件模式不逐条记录, 因此条数为 `None`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SdResLogClean {
    /// 清理的条数
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleaned_count: Option<u64>,
    /// 保留的条数
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retained_count: Option<u64>,
    /// 清理的字节
    pub cleaned_byte: u64,
    /// 保留的字节
    pub retained_byte: u64,
}

/// 日志分页查询结果.
///
/// 数据库模式返回匹配条件的日志总条数.
/// 日志文件模式不做统计, `total` 恒为 `0`.
pub type SdResLogPage = SdResPage<SdResLogWithCursor, SdLogCursor>;

/// 日志数据位置.
///
/// 未来可能支持更多 "日志数据位置", 所以 `db_log_path` 为 `Option`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SdResLogDataInfo {
    /// 日志数据库路径
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_log_path: Option<String>,
    /// 日志文件目录 (设置后使用日志文件模式, 不使用日志数据库)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_file_dir: Option<String>,
}

/// 日志查询的 pm-sysd-init 返回结果.
///
/// 普通 (非只读) 连接只返回日志数据位置, `page` 为空列表, 日志由客户端自行读取.
/// 只读管道由 init 代理查询, `page` 携带实际的日志分页数据.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SdResLog {
    /// 返回 "日志数据" 位置
    pub di: SdResLogDataInfo,
    /// 日志分页 (普通连接为空列表)
    pub page: SdResLogPage,
}
