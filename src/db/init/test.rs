//! db::init 模块测试 (Db 打开 / 初始化 / 事务 / schema).

use crate::test::TempDir;

use super::Db;

fn tmp_db(dir: &TempDir, name: &str) -> String {
    dir.path().join(name).to_string_lossy().into_owned()
}

fn table_exists(conn: &rusqlite::Connection, name: &str) -> i64 {
    conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        rusqlite::params![name],
        |row| row.get(0),
    )
    .unwrap()
}

fn index_exists(conn: &rusqlite::Connection, name: &str) -> i64 {
    conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = ?1",
        rusqlite::params![name],
        |row| row.get(0),
    )
    .unwrap()
}

#[test]
fn new_main_db_meta() {
    let dir = TempDir::new("db");
    let path = tmp_db(&dir, "a.db");

    let db = Db::open_main(&path).unwrap();
    assert_eq!(
        db.meta_get("program").unwrap().as_deref(),
        Some("pm-sysd-w")
    );
    assert_eq!(
        db.meta_get("created_by_version").unwrap().as_deref(),
        Some(env!("CARGO_PKG_VERSION"))
    );
    assert_eq!(
        db.meta_get("last_upgrade_version").unwrap().as_deref(),
        Some(env!("CARGO_PKG_VERSION"))
    );

    let created = db.meta_get("created_at").unwrap();
    let updated = db.meta_get("updated_at").unwrap();
    assert!(created.is_some());
    assert_eq!(created, updated);
}

#[test]
fn main_db_has_no_log_table() {
    let dir = TempDir::new("db");
    let path = tmp_db(&dir, "a.db");

    let db = Db::open_main(&path).unwrap();
    assert_eq!(table_exists(&db.conn, "unit"), 1);
    assert_eq!(table_exists(&db.conn, "log"), 0);
}

#[test]
fn open_main_program_mismatch() {
    let dir = TempDir::new("db");
    let path = tmp_db(&dir, "a.db");

    {
        let mut db = Db::open_main(&path).unwrap();
        db.meta_set("program", "other").unwrap();
    }

    let e = Db::open_main(&path).unwrap_err();
    assert!(e.to_string().contains("other"));
}

#[test]
fn open_newer_schema() {
    let dir = TempDir::new("db");
    let path = tmp_db(&dir, "a.db");

    {
        let mut db = Db::open_main(&path).unwrap();
        db.meta_set("schema_version", "999").unwrap();
    }

    let e = Db::open_main(&path).unwrap_err();
    assert!(e.to_string().contains("newer"));
}

#[test]
fn open_older_schema_upgrades() {
    let dir = TempDir::new("db");
    let path = tmp_db(&dir, "a.db");

    {
        let mut db = Db::open_main(&path).unwrap();
        db.meta_set("schema_version", "0").unwrap();
    }

    let db = Db::open_main(&path).unwrap();
    assert_eq!(db.meta_get("schema_version").unwrap().as_deref(), Some("1"));
}

#[test]
fn log_db_meta_program() {
    let dir = TempDir::new("db");
    let path = tmp_db(&dir, "log.db");

    let db = Db::open_log(&path, false).unwrap();
    assert_eq!(
        db.meta_get("program").unwrap().as_deref(),
        Some("pm-sysd-w.log")
    );
    assert_eq!(table_exists(&db.conn, "log"), 1);
    assert_eq!(table_exists(&db.conn, "unit"), 0);
}

#[test]
fn fresh_log_db_has_indexes() {
    let dir = TempDir::new("db");
    let path = tmp_db(&dir, "log.db");

    let db = Db::open_log(&path, false).unwrap();
    assert_eq!(index_exists(&db.conn, "idx_log_unit"), 1);
    assert_eq!(index_exists(&db.conn, "idx_log_ts"), 1);
}

#[test]
fn fresh_log_db_no_index_has_no_log_indexes() {
    let dir = TempDir::new("db");
    let path = tmp_db(&dir, "log.db");

    let db = Db::open_log(&path, true).unwrap();
    assert_eq!(index_exists(&db.conn, "idx_log_unit"), 0);
    assert_eq!(index_exists(&db.conn, "idx_log_ts"), 0);
    // 日志表仍然存在
    assert_eq!(table_exists(&db.conn, "log"), 1);
}

#[test]
fn log_db_readonly_version_check_ok() {
    let dir = TempDir::new("db");
    let path = tmp_db(&dir, "log.db");

    drop(Db::open_log(&path, false).unwrap());
    let db = Db::open_log_readonly(&path).unwrap();
    assert_eq!(
        db.meta_get("program").unwrap().as_deref(),
        Some("pm-sysd-w.log")
    );
}

#[test]
fn log_db_readonly_program_mismatch() {
    let dir = TempDir::new("db");
    let path = tmp_db(&dir, "main.db");

    drop(Db::open_main(&path).unwrap());
    let e = Db::open_log_readonly(&path).unwrap_err();
    assert!(e.to_string().contains("pm-sysd-w.log"));
}

#[test]
fn open_creates_parent_dir() {
    let dir = TempDir::new("db");
    let path = dir
        .path()
        .join("sub")
        .join("nested")
        .join("a.db")
        .to_string_lossy()
        .into_owned();

    let db = Db::open_main(&path).unwrap();
    assert_eq!(
        db.meta_get("program").unwrap().as_deref(),
        Some("pm-sysd-w")
    );
}

#[test]
fn log_db_readonly_newer_schema() {
    let dir = TempDir::new("db");
    let path = tmp_db(&dir, "log.db");

    {
        let mut db = Db::open_log(&path, false).unwrap();
        db.meta_set("schema_version", "999").unwrap();
    }

    let e = Db::open_log_readonly(&path).unwrap_err();
    assert!(e.to_string().contains("newer"));
}

#[test]
fn log_db_readonly_missing_meta_table() {
    let dir = TempDir::new("db");
    let path = tmp_db(&dir, "empty.db");

    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute("CREATE TABLE t (a INTEGER)", []).unwrap();
    }

    let e = Db::open_log_readonly(&path).unwrap_err();
    assert!(e.to_string().contains("has no `pm_sysd_w_meta` table"));
}

#[test]
fn open_invalid_schema_version() {
    let dir = TempDir::new("db");
    let path = tmp_db(&dir, "a.db");

    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE pm_sysd_w_meta (
               key TEXT PRIMARY KEY,
               value TEXT NOT NULL
             );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO pm_sysd_w_meta (key, value) VALUES ('program', 'pm-sysd-w')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO pm_sysd_w_meta (key, value) VALUES ('schema_version', 'abc')",
            [],
        )
        .unwrap();
    }

    let e = Db::open_main(&path).unwrap_err();
    assert!(e.to_string().contains("missing valid `schema_version` key"));
}

#[test]
fn open_missing_program_key() {
    let dir = TempDir::new("db");
    let path = tmp_db(&dir, "a.db");

    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE pm_sysd_w_meta (
               key TEXT PRIMARY KEY,
               value TEXT NOT NULL
             );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO pm_sysd_w_meta (key, value) VALUES ('schema_version', '1')",
            [],
        )
        .unwrap();
    }

    let e = Db::open_main(&path).unwrap_err();
    assert!(e.to_string().contains("missing `program` key"));
}
