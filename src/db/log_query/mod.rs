//! 日志查询 (数据库部分): [`DbLogQuery`] 与日志查询底层操作.

#[cfg(test)]
mod test;

use rusqlite::ToSql;

use crate::jsonl::{SdLogCursor, SdResLogI, SdResLogWithCursor};

use super::{DbError, init::Db};

/// 日志分页原始查询结果
#[derive(Debug, Clone)]
pub struct LogPageRaw {
    /// 匹配条件的日志总量 (不受分页影响)
    pub total: u64,
    /// 查询到的日志 (按请求方向排序)
    pub entries: Vec<SdResLogWithCursor>,
    /// 是否因累计日志内容长度达到上限而提前停止 (仍有更多匹配日志)
    pub size_limited: bool,
}

/// 日志查询开始位置 (内部表示).
///
/// 与 jsonl 的 [`SdReqPagePos`](crate::jsonl::SdReqPagePos) 对应.
/// 返回条数由查询方向 (`asc`) 与 `limit` 决定, 本枚举不限定范围.
#[derive(Debug, Clone)]
pub enum LogPos {
    /// 从游标的下一条/上一条开始 (不含游标), 方向由 `asc` 决定
    Cursor(SdLogCursor),
    /// 从最旧数据开始, 向后跳过 `n` 条
    Start(usize),
    /// 从最新数据开始, 向前跳过 `n` 条
    End(usize),
}

/// 日志查询 (底层) API, 类似 [`super::rw::DbClient`].
///
/// 每次查询打开一个只读日志数据库连接, 同步查询. 目前仅由 `pm-sysd-log`
/// 直接调用, 不需要后台线程.
#[derive(Clone)]
pub struct DbLogQuery {
    /// 日志数据库路径
    path: String,
}

impl DbLogQuery {
    /// 用日志数据库路径创建日志查询句柄
    pub fn open(path: &str) -> Self {
        Self {
            path: path.to_string(),
        }
    }

    /// 统计匹配条件的日志总条数.
    ///
    /// 分页查询 [`Self::page`] 已返回总条数, 通常无需单独调用.
    pub fn total(&self, unit: Option<&str>) -> Result<u64, DbError> {
        let db = Db::open_log_readonly(&self.path)?;
        let mut q = LogQuery { db };
        q.total(unit)
    }

    /// 读取日志分页 (按请求方向排序), 并返回匹配条件的日志总量.
    ///
    /// `asc` 为 `true` 时按 id 升序, `false` 时按 id 降序.
    /// `pos` 为开始位置 (游标 / 跳过条数), 详见 [`LogPos`].
    /// `limit` 为最多读取条数, 上层通常会多取 1 条以判断是否还有下一页.
    /// `max_msg_bytes` 为累计日志内容 (msg) 长度上限, 超出则提前停止.
    pub fn page(
        &self,
        unit: Option<&str>,
        asc: bool,
        pos: LogPos,
        limit: u32,
        max_msg_bytes: usize,
    ) -> Result<LogPageRaw, DbError> {
        let db = Db::open_log_readonly(&self.path)?;
        let mut q = LogQuery { db };
        q.page(unit, asc, pos, limit, max_msg_bytes)
    }
}

/// 日志查询的数据库操作
struct LogQuery {
    db: Db,
}

impl LogQuery {
    /// 统计匹配条件的日志总条数
    fn total(&mut self, unit: Option<&str>) -> Result<u64, DbError> {
        let (cond_sql, params) = log_conds(unit);
        let sql = count_sql(&cond_sql);
        self.db.with_tx(|tx| {
            let total: i64 = tx
                .query_row(&sql, dyn_params(&params).as_slice(), |row| row.get(0))
                .map_err(|e| {
                    DbError::Sqlite(t!("logd.err_db_op", op = "log_page", err = e).to_string())
                })?;
            Ok(total as u64)
        })
    }

    /// 读取日志分页 (按请求方向排序), 并返回匹配条件的日志总量
    fn page(
        &mut self,
        unit: Option<&str>,
        asc: bool,
        pos: LogPos,
        limit: u32,
        max_msg_bytes: usize,
    ) -> Result<LogPageRaw, DbError> {
        self.db.with_tx(|tx| {
            let (cond_sql, params) = log_conds(unit);
            let sql = count_sql(&cond_sql);
            let total: i64 = tx
                .query_row(&sql, dyn_params(&params).as_slice(), |row| row.get(0))
                .map_err(|e| DbError::Sqlite(t!("logd.err_db_op", op = "log_page", err = e).to_string()))?;
            let total_u = total as u64;

            let order = if asc { "ASC" } else { "DESC" };

            // 根据开始位置计算: 游标条件 / 结果顺序中的偏移.
            // 返回条数只由 `limit` 决定, 不在此处截断范围.
            let mut cond_sql = cond_sql;
            let mut params = params;
            let mut offset: u64 = 0;

            match pos {
                LogPos::Cursor(c) => {
                    // 数据库模式的游标为 `(id, None)`, 只使用 id
                    let op = if asc { ">" } else { "<" };
                    let extra = format!("(id {} ?)", op);
                    cond_sql = if cond_sql.is_empty() {
                        extra
                    } else {
                        format!("{} AND {}", cond_sql, extra)
                    };
                    params.push(Box::new(c.0));
                }
                LogPos::Start(n) => {
                    let n = n as u64;
                    offset = if asc {
                        n
                    } else if n < total_u {
                        total_u - 1 - n
                    } else {
                        // 跳过条数超过已有条数, 结果为空
                        total_u
                    };
                }
                LogPos::End(n) => {
                    let n = n as u64;
                    offset = if asc {
                        if n < total_u {
                            total_u - 1 - n
                        } else {
                            // 跳过条数超过已有条数时, 升序从最旧数据开始
                            0
                        }
                    } else {
                        n
                    };
                }
            }

            let effective_limit = limit as u64;

            let where_sql = if cond_sql.is_empty() {
                String::new()
            } else {
                format!("WHERE {}", cond_sql)
            };
            let sql = format!(
                "SELECT id, ts, level, unit, src, seq, msg FROM log {} ORDER BY id {} LIMIT ? OFFSET ?",
                where_sql, order
            );
            let mut stmt = tx
                .prepare(&sql)
                .map_err(|e| DbError::Sqlite(t!("logd.err_db_op", op = "log_page", err = e).to_string()))?;

            let limit_i64 = effective_limit.min(i64::MAX as u64) as i64;
            let offset_i64 = offset.min(i64::MAX as u64) as i64;
            let mut param_refs = dyn_params(&params);
            param_refs.push(&limit_i64);
            param_refs.push(&offset_i64);

            let rows = stmt
                .query_map(param_refs.as_slice(), log_from_row)
                .map_err(|e| DbError::Sqlite(t!("logd.err_db_op", op = "log_page", err = e).to_string()))?;

            let mut out = Vec::new();
            let mut total_bytes = 0usize;
            let mut size_limited = false;
            for r in rows {
                let e = r.map_err(|e| DbError::Sqlite(t!("logd.err_db_op", op = "log_page", err = e).to_string()))?;
                // 至少返回 1 条, 之后按累计内容长度提前停止
                if !out.is_empty() && total_bytes.saturating_add(e.1.msg.len()) > max_msg_bytes {
                    size_limited = true;
                    break;
                }
                total_bytes = total_bytes.saturating_add(e.1.msg.len());
                out.push(e);
            }
            Ok(LogPageRaw {
                total: total_u,
                entries: out,
                size_limited,
            })
        })
    }
}

/// 把日志查询结果行转换为 [`SdResLogWithCursor`]
///
/// 数据库模式的游标为 `(id, None)`.
fn log_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SdResLogWithCursor> {
    Ok((
        (row.get(0)?, None),
        SdResLogI {
            ts: row.get(1)?,
            level: row.get(2)?,
            unit: row.get(3)?,
            src: row.get(4)?,
            seq: row.get(5)?,
            msg: row.get(6)?,
        },
    ))
}

/// 构造日志总条数统计 SQL
fn count_sql(cond_sql: &str) -> String {
    if cond_sql.is_empty() {
        "SELECT COUNT(*) FROM log".to_string()
    } else {
        format!("SELECT COUNT(*) FROM log WHERE {}", cond_sql)
    }
}

/// 根据 unit 过滤条件构造日志查询的 WHERE 片段与对应参数.
///
/// 返回的片段不含 `WHERE` 关键字, 可为空字符串. 条件为 `unit = ?`,
/// 可被 `idx_log_unit` 索引使用. 不用 `? IS NULL OR ...`, 避免索引失效.
fn log_conds(unit: Option<&str>) -> (String, Vec<Box<dyn ToSql>>) {
    let mut conds: Vec<&str> = Vec::new();
    let mut params: Vec<Box<dyn ToSql>> = Vec::new();

    if let Some(u) = unit {
        conds.push("(unit = ?)");
        params.push(Box::new(u.to_string()));
    }

    (conds.join(" AND "), params)
}

/// 把自有参数列表转换为 rusqlite 接受的 `&dyn ToSql` 引用切片
fn dyn_params(params: &[Box<dyn ToSql>]) -> Vec<&dyn ToSql> {
    params.iter().map(|p| p.as_ref() as &dyn ToSql).collect()
}
