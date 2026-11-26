//! 数据库 schema 定义.

/// 当前数据库 schema 版本 (整数, 每次 schema 变更时递增).
///
/// 在 v0.1.0 发布之前 (覆盖所有 0.1.0-* 预发布版本) 保持为 1,
/// 不升级 schema 版本.
pub const SCHEMA_VERSION: u32 = 1;

/// 主数据库的标识 (写入 `pm_sysd_w_meta` 表的 `program` 键, 打开时校验)
pub const PROGRAM_NAME: &str = "pm-sysd-w";

/// 日志数据库的标识 (写入 `pm_sysd_w_meta` 表的 `program` 键, 打开时校验)
pub const LOG_PROGRAM_NAME: &str = "pm-sysd-w.log";

/// 主数据库 v1 表结构 (meta + unit)
pub const MAIN_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS pm_sysd_w_meta (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS unit (
  name    TEXT PRIMARY KEY,
  enabled INTEGER NOT NULL DEFAULT 0,
  masked  INTEGER NOT NULL DEFAULT 0
);
"#;

/// 日志数据库 v1 表结构 (meta + log)
pub const LOG_SCHEMA_TABLES_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS pm_sysd_w_meta (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS log (
  id    INTEGER PRIMARY KEY AUTOINCREMENT,
  ts    TEXT NOT NULL,
  level TEXT NOT NULL,
  unit  TEXT,
  src   TEXT NOT NULL,
  seq   INTEGER NOT NULL,
  msg   TEXT NOT NULL
);
"#;

/// 日志数据库 v1 索引
pub const LOG_SCHEMA_INDEX_SQL: &str = r#"
CREATE INDEX IF NOT EXISTS idx_log_unit ON log(unit, id);
CREATE INDEX IF NOT EXISTS idx_log_ts ON log(ts);
"#;
