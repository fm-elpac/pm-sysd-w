//! 日志查询 (读取日志数据).
//!
//! 本模块负责实际读取日志数据. 普通连接由 pm-sysd-log 在本地读取, 不经过 IPC
//! 传输日志内容. 只读管道由 `pm-sysd-log --query` 读取, 再由 init 代理转发
//! (受 IPC 大小限制).
//!
//! - [`LogData`] 与 [`read_latest`]: pm-sysd-log 打开日志数据库或日志文件目录,
//!   读取最新一页日志.
//!
//! - [`page_entries`] 与 [`LogPage`]: 按 unit 过滤的分页读取.
//!
//! - [`query_response`]: 生成一条日志查询请求的响应 (分页 + IPC 大小限制),
//!   供 `--system` 只读管道的代理查询使用 (`pm-sysd-log --query`).
//!
//! 数据库侧的日志查询见 `crate::db::log_query`, 日志文件侧的查询见
//! [`LogFileQuery`](crate::logd::LogFileQuery).

use crate::{
    db::{DbLogQuery, LogPageRaw, LogPos},
    jsonl::{
        SdLogCursor, SdReqLogRO, SdReqPagePos, SdRes, SdResErr, SdResLog, SdResLogDataInfo,
        SdResLogI, SdResLogPage, SdResLogWithCursor, encode_frame,
    },
    logd::{LogFileQuery, LogdError},
};

/// 默认 最多读取条数 (pm-sysd-log 一次输出的日志条数)
pub const DEFAULT_LIMIT: u32 = 1000;

/// 日志查询句柄 (数据库模式或日志文件模式二选一)
pub enum LogData {
    /// 日志数据库查询
    Db(DbLogQuery),
    /// 日志文件查询
    File(LogFileQuery),
}

impl LogData {
    /// 打开日志数据库查询句柄
    pub fn open_db(path: &str) -> Self {
        Self::Db(DbLogQuery::open(path))
    }

    /// 打开日志文件目录查询句柄
    pub fn open_file(dir: &str) -> Self {
        Self::File(LogFileQuery::open(dir))
    }

    /// 根据 init 返回的日志数据位置创建查询句柄.
    ///
    /// 优先使用日志文件目录, 否则使用日志数据库路径. 两者都为空时报错.
    pub fn from_data_info(di: &SdResLogDataInfo) -> Result<Self, LogdError> {
        if let Some(dir) = di.log_file_dir.as_deref() {
            return Ok(Self::open_file(dir));
        }
        match di.db_log_path.as_deref() {
            Some(path) => Ok(Self::open_db(path)),
            // 非只读连接由 init 返回日志数据位置, 正常情况下至少有一个不为空.
            // 只读管道的查询由 init 启动 `pm-sysd-log --query` 代理完成,
            // 不经过本函数.
            None => Err(LogdError::Msg(
                t!("logd.err_db_path_unavailable").to_string(),
            )),
        }
    }

    /// 统计匹配条件的日志总条数.
    ///
    /// 数据库模式直接计数, 日志文件模式需要全量扫描所有日志文件 (较慢),
    /// 只在确实需要总条数时调用. 分页查询本身不返回日志文件模式的总条数.
    pub fn total(&self, unit: Option<&str>) -> Result<u64, LogdError> {
        match self {
            Self::Db(q) => q.total(unit).map_err(|e| LogdError::Db(e.to_string())),
            Self::File(q) => q.total(unit),
        }
    }

    /// 读取日志分页
    fn page(
        &self,
        unit: Option<&str>,
        asc: bool,
        pos: LogPos,
        limit: u32,
        max_msg_bytes: usize,
    ) -> Result<LogPageRaw, LogdError> {
        match self {
            Self::Db(q) => q
                .page(unit, asc, pos, limit, max_msg_bytes)
                .map_err(|e| LogdError::Db(e.to_string())),
            Self::File(q) => q.page(unit, asc, pos, limit, max_msg_bytes),
        }
    }
}

/// 读取最新 [`DEFAULT_LIMIT`] 条日志 (按 id 升序).
///
/// 相当于 pm-sysd-log 的默认 `-e` 行为: 跳到日志末尾, 取最新一页.
/// `unit` 为可选过滤条件.
pub fn read_latest(q: &LogData, unit: Option<&str>) -> Result<Vec<SdResLogI>, LogdError> {
    // 首次请求直接取最新 DEFAULT_LIMIT 条 (升序), 若单页装不下则按游标继续拉取.
    // 全程使用 asc=true, 页面内与页面间都保持升序, 无需 reverse/sort.
    let mut cursor: Option<SdLogCursor> = None;
    let mut all: Vec<SdResLogI> = Vec::new();
    let mut first = true;
    while (all.len() as u32) < DEFAULT_LIMIT {
        let limit = DEFAULT_LIMIT - all.len() as u32;
        let pos = if first {
            // 从最新数据向前跳过 (DEFAULT_LIMIT - 1) 条, 即从第 DEFAULT_LIMIT 条
            // 最新数据开始, 升序返回最新 DEFAULT_LIMIT 条.
            LogPos::End((DEFAULT_LIMIT - 1) as usize)
        } else {
            LogPos::Cursor(cursor.expect("continue page needs cursor"))
        };
        first = false;

        // 多取 1 条, 用于判断是否还有下一页
        let fetch = limit.saturating_add(1).max(1);
        let raw = q.page(unit, true, pos, fetch, usize::MAX)?;
        let mut entries = raw.entries;

        let has_more = entries.len() as u32 > limit;
        if has_more {
            entries.truncate(limit as usize);
        }
        let next_cursor = if has_more {
            entries.last().map(|e| e.0.clone())
        } else {
            None
        };

        let count = entries.len();
        all.extend(entries.into_iter().map(|e| e.1));
        cursor = next_cursor;
        if count == 0 || cursor.is_none() {
            break;
        }
    }

    Ok(all)
}

/// 日志分页结果
#[derive(Debug, Clone)]
pub struct LogPage {
    /// 匹配条件的日志总量 (日志文件模式下不统计, 恒为 0)
    pub total: u64,
    /// 下一页游标 (无更多日志时为空)
    ///
    /// 游标方向与本次查询方向一致: 升序查询时下一页为游标之后,
    /// 降序查询时下一页为游标之前.
    pub cursor: Option<SdLogCursor>,
    /// 本页日志列表 (按请求方向排序)
    pub entries: Vec<SdResLogWithCursor>,
}

/// 分页读取日志 (可选按 unit 过滤).
///
/// `asc` 决定返回方向 (`true` 升序 / `false` 降序), `pos` 决定开始位置.
/// 返回: 总量 / 下一页游标 / 本页日志 (按 `asc` 方向排序).
pub async fn page_entries(
    q: &LogData,
    unit: Option<&str>,
    asc: bool,
    pos: SdReqPagePos<SdLogCursor>,
    limit: u32,
    ipc_m_byte: usize,
) -> Result<LogPage, LogdError> {
    // 多取 1 条, 用于判断是否还有下一页
    let fetch = limit.saturating_add(1).max(1);
    let raw = q.page(unit, asc, to_log_pos(pos), fetch, ipc_m_byte)?;
    let total = raw.total;
    let mut rows = raw.entries;

    let has_more = raw.size_limited || rows.len() as u64 > limit as u64;
    if rows.len() as u64 > limit as u64 {
        rows.truncate(limit as usize);
    }

    // 本页最后一条 (在请求方向上) 就是下一页游标
    let next_cursor = if has_more {
        rows.last().map(|e| e.0.clone())
    } else {
        None
    };

    Ok(LogPage {
        total,
        cursor: next_cursor,
        entries: rows,
    })
}

/// 把 jsonl 的分页位置转换为查询内部表示
fn to_log_pos(pos: SdReqPagePos<SdLogCursor>) -> LogPos {
    match pos {
        SdReqPagePos::Cursor(c) => LogPos::Cursor(c),
        SdReqPagePos::Start(n) => LogPos::Start(n),
        SdReqPagePos::End(n) => LogPos::End(n),
    }
}

/// 处理日志查询请求, 返回响应 (只读管道代理查询使用)
pub async fn query_response(
    q: &LogData,
    cmd: &SdReqLogRO,
    ipc_m_byte: usize,
    log_page_n: usize,
) -> SdRes {
    match cmd {
        SdReqLogRO::Query(query) => {
            // 外部请求的一页条数超过硬限制时, 自动按限制截断
            let log_page_n = log_page_n.min(u32::MAX as usize) as u32;
            let limit = query.limit.min(log_page_n);
            let asc = query.asc;
            let pos = query.pos.clone();

            let page =
                match page_entries(q, query.filter.unit.as_deref(), asc, pos, limit, ipc_m_byte)
                    .await
                {
                    Ok(page) => page,
                    Err(e) => return SdRes::Err(SdResErr::M(e.to_string())),
                };

            // 数据库或日志文件已按请求方向返回
            let mut items = page.entries;

            let total = page.total;
            let original_len = items.len();
            let selected = select_logs_by_estimate(&items, ipc_m_byte);
            items.truncate(selected);

            // 估算截断时, 游标指向本页保留的最后一条 (被截断的数据下次继续拉取).
            // 未截断时保持原游标.
            let mut cursor = if selected < original_len {
                items.last().map(|e| e.0.clone())
            } else {
                page.cursor
            };

            // 兜底: encode 实测一次. 若仍超限且不止 1 条, 从末尾移除
            loop {
                let resp = SdRes::Logs(SdResLog {
                    di: SdResLogDataInfo {
                        db_log_path: None,
                        log_file_dir: None,
                    },
                    page: SdResLogPage {
                        total,
                        cursor,
                        list: items.clone(),
                    },
                });
                let line = match encode_frame(&resp) {
                    Ok(line) => line,
                    Err(e) => return SdRes::Err(SdResErr::M(e.to_string())),
                };
                if items.len() <= 1 || line.len() <= ipc_m_byte {
                    return resp;
                }
                items.pop();
                cursor = items.last().map(|e| e.0.clone());
            }
        }
    }
}

/// JSON 编码放大系数 (根据 test/log-encode-bench.js 实测, 含 30% 余量)
const LOG_JSON_EXPAND: f64 = 7.8;

/// 每条日志 JSON 固定开销 (同上, 单位: 字节)
const LOG_JSON_OVERHEAD: f64 = 137.0;

/// 估算单条日志 JSON 编码后的字节数
fn estimate_log_entry_len(e: &SdResLogWithCursor) -> usize {
    (e.1.msg.len() as f64 * LOG_JSON_EXPAND
        + e.1.ts.len() as f64
        + e.1.level.len() as f64
        + e.1.unit.as_ref().map_or(0.0, |u| u.len() as f64)
        + e.1.src.len() as f64
        + e.1.seq.to_string().len() as f64
        + e.0.1.as_ref().map_or(0.0, |u| u.len() as f64)
        + LOG_JSON_OVERHEAD)
        .ceil() as usize
}

/// 从日志列表 (按请求方向排序) 选择前缀, 使估算总长度不超过 `max`.
///
/// 若列表非空, 至少返回 1 条.
fn select_logs_by_estimate(logs: &[SdResLogWithCursor], max: usize) -> usize {
    let mut total = 0usize;
    for (i, e) in logs.iter().enumerate() {
        let add = estimate_log_entry_len(e);
        if i > 0 && total.saturating_add(add) > max {
            return i;
        }
        total = total.saturating_add(add);
    }
    logs.len()
}

#[cfg(test)]
mod test;
