//! 数据库连接与底层操作 (`Db`).
//!
//! `Db` 是对 sqlite 连接的通用抽象: 不可 clone, 只能单线程使用, 独享连接.
//! 主数据库读写线程, 日志写入线程, 日志查询 (每次查询) 各自打开自己的 `Db`.

use std::{fmt, fs, path::Path};

use rusqlite::{Connection, OpenFlags, Transaction, params};

use super::{
    error::DbError,
    schema::{
        LOG_PROGRAM_NAME, LOG_SCHEMA_INDEX_SQL, LOG_SCHEMA_TABLES_SQL, MAIN_SCHEMA_SQL,
        PROGRAM_NAME, SCHEMA_VERSION,
    },
};

/// 数据库类型 (决定 schema 与 `program` 校验值)
#[derive(Debug, Clone, Copy)]
enum DbKind {
    /// 主数据库 (unit 状态)
    Main,
    /// 日志数据库 (`no_index` 控制新建时是否创建日志索引)
    Log { no_index: bool },
}

impl DbKind {
    fn program(self) -> &'static str {
        match self {
            Self::Main => PROGRAM_NAME,
            Self::Log { .. } => LOG_PROGRAM_NAME,
        }
    }

    fn tables_sql(self) -> &'static str {
        match self {
            Self::Main => MAIN_SCHEMA_SQL,
            Self::Log { .. } => LOG_SCHEMA_TABLES_SQL,
        }
    }

    fn index_sql(self) -> Option<&'static str> {
        match self {
            Self::Main => None,
            Self::Log { no_index: false } => Some(LOG_SCHEMA_INDEX_SQL),
            Self::Log { no_index: true } => None,
        }
    }
}

/// 数据库连接 (封装 sqlite), 不可 clone, 单线程使用
pub struct Db {
    conn: Connection,
    kind: DbKind,
}

impl Db {
    /// 打开 (或创建) 主数据库
    pub fn open_main(path: &str) -> Result<Self, DbError> {
        Self::open_impl(path, DbKind::Main)
    }

    /// 打开 (或创建) 日志数据库.
    ///
    /// `no_index` 为 `true` 时, 新建数据库的日志表不创建索引 (写入优化模式).
    pub fn open_log(path: &str, no_index: bool) -> Result<Self, DbError> {
        Self::open_impl(path, DbKind::Log { no_index })
    }

    /// 打开日志数据库 (只读), 只做版本检查, 不创建 / 修改数据库
    pub fn open_log_readonly(path: &str) -> Result<Self, DbError> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| DbError::Sqlite(t!("logd.err_open", path = path, err = e).to_string()))?;
        let db = Self {
            conn,
            kind: DbKind::Log { no_index: false },
        };
        db.check_readonly(path)?;
        Ok(db)
    }

    /// 打开 (或创建) 数据库的内部实现
    fn open_impl(path: &str, kind: DbKind) -> Result<Self, DbError> {
        if let Some(parent) = Path::new(path).parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|e| {
                    DbError::Sqlite(
                        t!("db.err_create_dir", path = parent : {:?}, err = e).to_string(),
                    )
                })?;
            }
        }

        let conn = Connection::open(path)
            .map_err(|e| DbError::Sqlite(t!("db.err_open", path = path, err = e).to_string()))?;
        let mut db = Self { conn, kind };
        db.init_or_upgrade(path)?;
        Ok(db)
    }

    /// 在单个事务中完成: 版本检查, 初始化, 升级 (仅用于可写打开)
    fn init_or_upgrade(&mut self, path: &str) -> Result<(), DbError> {
        let kind = self.kind;
        self.with_tx(|tx| {
            if !meta_table_exists(tx)? {
                init_new_db(tx, kind)?;
                return Ok(());
            }

            check_meta(tx, path, kind)?;

            let current = meta_schema_version(tx)?;
            if current > SCHEMA_VERSION {
                return Err(DbError::Version(
                    t!(
                        "db.err_schema_too_new",
                        current = current,
                        supported = SCHEMA_VERSION
                    )
                    .to_string(),
                ));
            }

            if current < SCHEMA_VERSION {
                upgrade(tx, current, kind)?;
            }
            Ok(())
        })
    }

    /// 只读打开时检查版本 (只读, 不修改数据库)
    fn check_readonly(&self, path: &str) -> Result<(), DbError> {
        if !meta_table_exists(&self.conn)? {
            return Err(DbError::Corrupt(
                t!("logd.err_log_db_no_meta", path = path).to_string(),
            ));
        }

        check_meta(&self.conn, path, self.kind)?;

        let current = meta_schema_version(&self.conn)?;
        if current > SCHEMA_VERSION {
            return Err(DbError::Version(
                t!(
                    "db.err_schema_too_new",
                    current = current,
                    supported = SCHEMA_VERSION
                )
                .to_string(),
            ));
        }
        // 只读打开不升级, 也不修改数据库
        Ok(())
    }

    /// 对数据库执行 vacuum (sqlite `VACUUM`).
    ///
    /// sqlite 不允许 `VACUUM` 在事务内执行, 因此这是唯一不创建事务的操作.
    pub fn vacuum(&mut self) -> Result<(), DbError> {
        self.conn
            .execute_batch("VACUUM;")
            .map_err(|e| DbError::Sqlite(t!("db.err_op", op = "vacuum", err = e).to_string()))
    }

    /// 锁数据库连接一次并创建单个事务, 执行 `f`, 成功后提交.
    ///
    /// `f` 返回错误时, 事务随 `tx` 丢弃而回滚.
    pub fn with_tx<T>(
        &mut self,
        f: impl FnOnce(&Transaction) -> Result<T, DbError>,
    ) -> Result<T, DbError> {
        let tx = self
            .conn
            .transaction()
            .map_err(|e| DbError::Sqlite(t!("db.err_begin_tx", err = e).to_string()))?;

        match f(&tx) {
            Ok(v) => {
                tx.commit()
                    .map_err(|e| DbError::Sqlite(t!("db.err_commit_tx", err = e).to_string()))?;
                Ok(v)
            }
            Err(e) => Err(e),
        }
    }

    /// 读取 meta 键值 (仅测试使用)
    #[cfg(test)]
    fn meta_get(&self, key: &str) -> Result<Option<String>, DbError> {
        meta_get_on(&self.conn, key)
    }

    /// 写入 meta 键值 (覆盖) (仅测试使用)
    #[cfg(test)]
    fn meta_set(&mut self, key: &str, value: &str) -> Result<(), DbError> {
        meta_set_on(&self.conn, key, value)
    }
}

impl fmt::Debug for Db {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Db").finish_non_exhaustive()
    }
}

/// 检查 `pm_sysd_w_meta` 表是否存在 (只读)
fn meta_table_exists(conn: &Connection) -> Result<bool, DbError> {
    let n: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master
             WHERE type = 'table' AND name = 'pm_sysd_w_meta'",
            [],
            |row| row.get(0),
        )
        .map_err(|e| {
            DbError::Sqlite(t!("db.err_op", op = "meta_table_exists", err = e).to_string())
        })?;
    Ok(n > 0)
}

/// 校验 `pm_sysd_w_meta` 表中的 `program` 标识
fn check_meta(conn: &Connection, path: &str, kind: DbKind) -> Result<(), DbError> {
    let program = meta_get_on(conn, "program")?
        .ok_or_else(|| DbError::Corrupt(t!("db.err_missing_program_key").to_string()))?;
    if program != kind.program() {
        return Err(DbError::Program(
            t!(
                "db.err_wrong_program",
                path = path,
                actual = program,
                expected = kind.program()
            )
            .to_string(),
        ));
    }
    Ok(())
}

/// 在给定连接 (或其事务) 上读取 meta 键值
fn meta_get_on(conn: &Connection, key: &str) -> Result<Option<String>, DbError> {
    let mut stmt = conn
        .prepare("SELECT value FROM pm_sysd_w_meta WHERE key = ?1")
        .map_err(|e| DbError::Sqlite(t!("db.err_op", op = "meta_get", err = e).to_string()))?;
    let mut rows = stmt
        .query_map(params![key], |row| row.get::<_, String>(0))
        .map_err(|e| DbError::Sqlite(t!("db.err_op", op = "meta_get", err = e).to_string()))?;
    match rows.next() {
        Some(v) => v
            .map(Some)
            .map_err(|e| DbError::Sqlite(t!("db.err_op", op = "meta_get", err = e).to_string())),
        None => Ok(None),
    }
}

/// 在给定连接 (或其事务) 上写入 meta 键值 (覆盖)
fn meta_set_on(conn: &Connection, key: &str, value: &str) -> Result<(), DbError> {
    conn.execute(
        "INSERT INTO pm_sysd_w_meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )
    .map_err(|e| DbError::Sqlite(t!("db.err_op", op = "meta_set", err = e).to_string()))?;
    Ok(())
}

/// 读取并解析 `schema_version` 键
fn meta_schema_version(conn: &Connection) -> Result<u32, DbError> {
    meta_get_on(conn, "schema_version")?
        .and_then(|v| v.parse::<u32>().ok())
        .ok_or_else(|| DbError::Corrupt(t!("db.err_missing_schema_version").to_string()))
}

/// 初始化新建数据库: 建表 / 建索引 并写入初始元信息
fn init_new_db(tx: &Transaction, kind: DbKind) -> Result<(), DbError> {
    create_schema(tx, kind)?;

    let now = crate::logd::now_iso();
    let version = env!("CARGO_PKG_VERSION");

    meta_set_on(tx, "program", kind.program())?;
    meta_set_on(tx, "schema_version", &SCHEMA_VERSION.to_string())?;
    meta_set_on(tx, "created_by_version", version)?;
    meta_set_on(tx, "last_upgrade_version", version)?;
    meta_set_on(tx, "created_at", &now)?;
    meta_set_on(tx, "updated_at", &now)?;
    Ok(())
}

/// 按数据库类型执行建表与 (可选的) 建索引 SQL
fn create_schema(tx: &Transaction, kind: DbKind) -> Result<(), DbError> {
    tx.execute_batch(kind.tables_sql())
        .map_err(|e| DbError::Sqlite(t!("db.err_create_tables", err = e).to_string()))?;
    if let Some(idx) = kind.index_sql() {
        tx.execute_batch(idx)
            .map_err(|e| DbError::Sqlite(t!("db.err_create_indexes", err = e).to_string()))?;
    }
    Ok(())
}

/// 把数据库从 `current` 版本逐步升级到 [`SCHEMA_VERSION`]
fn upgrade(tx: &Transaction, current: u32, kind: DbKind) -> Result<(), DbError> {
    for target in (current + 1)..=SCHEMA_VERSION {
        if target == 1 {
            // v1 为基础表结构 (幂等建表, 用于异常的低版本号)
            create_schema(tx, kind)?;
        } else {
            return Err(DbError::Version(
                t!("db.err_unknown_migration", target = target).to_string(),
            ));
        }
    }

    meta_set_on(tx, "schema_version", &SCHEMA_VERSION.to_string())?;
    meta_set_on(tx, "last_upgrade_version", env!("CARGO_PKG_VERSION"))?;
    meta_set_on(tx, "updated_at", &crate::logd::now_iso())?;
    Ok(())
}

#[cfg(test)]
mod test;
