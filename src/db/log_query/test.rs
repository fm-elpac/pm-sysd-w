//! db::log_query 模块测试 (日志查询底层操作).

use crate::test::TempDir;

use super::super::init::Db;
use super::{DbLogQuery, LogPos};

fn tmp_db(dir: &TempDir, name: &str) -> String {
    dir.path().join(name).to_string_lossy().into_owned()
}

/// 写入日志数据并返回日志数据库路径 (测试辅助).
fn seed(dir: &TempDir, name: &str, rows: &[(&str, &str, Option<&str>, &str)]) -> String {
    let path = tmp_db(dir, name);
    let mut db = Db::open_log(&path, false).unwrap();
    db.with_tx(|tx| {
        let mut stmt = tx
            .prepare(
                "INSERT INTO log (ts, level, unit, src, seq, msg) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )
            .unwrap();
        for (ts, level, unit, msg) in rows {
            stmt.execute(rusqlite::params![ts, level, unit, "test", 0, msg])
                .unwrap();
        }
        Ok(())
    })
    .unwrap();
    path
}

#[test]
fn log_page_filter() {
    let dir = TempDir::new("db");
    let path = seed(
        &dir,
        "a.db",
        &[
            ("2026-11-10T00:00:00.000Z", "info", None, "hello"),
            (
                "2026-11-10T00:00:01.000Z",
                "error",
                Some("a.service"),
                "boom",
            ),
        ],
    );

    let q = DbLogQuery::open(&path);

    // 按 id 倒序返回.
    let all = q.page(None, false, LogPos::End(0), 10, usize::MAX).unwrap();
    assert_eq!(all.total, 2);
    assert_eq!(all.entries.len(), 2);
    assert_eq!(all.entries[0].1.msg, "boom");
    assert_eq!(all.entries[1].1.msg, "hello");

    let one = q
        .page(Some("a.service"), false, LogPos::End(0), 10, usize::MAX)
        .unwrap();
    assert_eq!(one.total, 1);
    assert_eq!(one.entries.len(), 1);
    assert_eq!(one.entries[0].1.msg, "boom");
}

#[test]
fn log_page_limit_and_order() {
    let dir = TempDir::new("db");
    let rows: Vec<(String, &str, Option<&str>, String)> = (0..5)
        .map(|i| {
            (
                format!("2026-11-10T00:00:0{i}.000Z"),
                "info",
                None,
                format!("m{i}"),
            )
        })
        .collect();
    let refs: Vec<(&str, &str, Option<&str>, &str)> = rows
        .iter()
        .map(|(ts, level, unit, msg)| (ts.as_str(), *level, *unit, msg.as_str()))
        .collect();
    let path = seed(&dir, "a.db", &refs);

    let q = DbLogQuery::open(&path);
    let page = q.page(None, false, LogPos::End(0), 3, usize::MAX).unwrap();
    assert_eq!(page.total, 5);
    assert_eq!(page.entries.len(), 3);
    // 按 id 倒序返回, 只取最新 3 条.
    assert_eq!(page.entries[0].1.msg, "m4");
    assert_eq!(page.entries[2].1.msg, "m2");
}

#[test]
fn log_total_counts_filtered() {
    let dir = TempDir::new("db");
    let path = seed(
        &dir,
        "a.db",
        &[
            ("2026-11-10T00:00:00.000Z", "info", None, "hello"),
            (
                "2026-11-10T00:00:01.000Z",
                "error",
                Some("a.service"),
                "boom",
            ),
        ],
    );

    let q = DbLogQuery::open(&path);
    assert_eq!(q.total(None).unwrap(), 2);
    assert_eq!(q.total(Some("a.service")).unwrap(), 1);
    assert_eq!(q.total(Some("b.service")).unwrap(), 0);
}
