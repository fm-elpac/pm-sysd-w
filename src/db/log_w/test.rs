//! db::log_w 模块测试 (日志写入底层操作).

use tokio::sync::oneshot;

use crate::{
    conf::limit::SysdLimit,
    jsonl::SdResLogI,
    logd::{BatchIn, LogBatch, LogD, LogdConf, LogdConf0},
    test::TempDir,
};

use super::super::init::Db;
use super::{DbLogW, LogW};

fn tmp_db(dir: &TempDir, name: &str) -> String {
    dir.path().join(name).to_string_lossy().into_owned()
}

fn open_log(dir: &TempDir, name: &str) -> (String, LogW) {
    let path = tmp_db(dir, name);
    let db = Db::open_log(&path, false).unwrap();
    (path, LogW { db })
}

fn msg(ts: &str, level: &str, unit: Option<&str>, text: &str) -> SdResLogI {
    SdResLogI {
        ts: ts.to_string(),
        level: level.to_string(),
        unit: unit.map(|s| s.to_string()),
        src: "test".to_string(),
        seq: 0,
        msg: text.to_string(),
    }
}

/// 用只读连接读取日志表条数 (测试辅助).
fn log_count(path: &str) -> i64 {
    let mut db = Db::open_log_readonly(path).unwrap();
    db.with_tx(|tx| {
        tx.query_row("SELECT COUNT(*) FROM log", [], |row| row.get(0))
            .map_err(|e| crate::db::DbError::Sqlite(format!("count: {}", e)))
    })
    .unwrap()
}

#[test]
fn log_append_batch_writes_all() {
    let dir = TempDir::new("db");
    let (path, mut log) = open_log(&dir, "a.db");

    let logs = vec![
        msg("2026-11-10T00:00:00.000Z", "info", None, "one"),
        msg(
            "2026-11-10T00:00:01.000Z",
            "error",
            Some("a.service"),
            "two",
        ),
    ];
    log.append_batch(&logs).unwrap();

    assert_eq!(log_count(&path), 2);
}

#[test]
fn log_clean_by_time() {
    let dir = TempDir::new("db");
    let (path, mut log) = open_log(&dir, "a.db");

    log.append_batch(&[
        msg("2026-11-10T00:00:00.000Z", "info", None, "old"),
        msg("2026-11-11T00:00:00.000Z", "info", None, "new"),
    ])
    .unwrap();

    let n = log.clean("2026-11-11T00:00:00.000Z", u64::MAX).unwrap();
    assert_eq!(n.cleaned_count, Some(1));
    assert_eq!(n.retained_count, Some(1));
    assert!(n.cleaned_byte > 0);
    assert!(n.retained_byte > 0);
    assert_eq!(log_count(&path), 1);
}

#[test]
fn log_clean_by_total_size() {
    let dir = TempDir::new("db");
    let (path, mut log) = open_log(&dir, "a.db");

    let a = msg("2026-11-10T00:00:00.000Z", "info", None, "a");
    let b = msg("2026-11-11T00:00:00.000Z", "info", None, "b");
    let c = msg("2026-11-12T00:00:00.000Z", "info", None, "c");

    let size = |m: &SdResLogI| {
        m.ts.len()
            + m.level.len()
            + m.unit.as_ref().map_or(0, |u| u.len())
            + m.src.len()
            + m.seq.to_string().len()
            + m.msg.len()
    };
    let limit = (size(&b) + size(&c)) as u64;

    log.append_batch(&[a, b, c]).unwrap();

    // 只保留最新 2 条, 应删除最旧的 1 条.
    let n = log.clean("1970-01-01T00:00:00.000Z", limit).unwrap();
    assert_eq!(n.cleaned_count, Some(1));
    assert_eq!(n.retained_count, Some(2));
    assert!(n.cleaned_byte > 0);
    assert!(n.retained_byte > 0);
    assert_eq!(log_count(&path), 2);
}

#[test]
fn log_clean_by_total_size_keeps_newest() {
    let dir = TempDir::new("db");
    let (path, mut log) = open_log(&dir, "a.db");

    let a = msg("2026-11-10T00:00:00.000Z", "info", None, "a");
    let b = msg("2026-11-11T00:00:00.000Z", "info", None, "b");
    let c = msg("2026-11-12T00:00:00.000Z", "info", None, "c");
    let d = msg("2026-11-13T00:00:00.000Z", "info", None, "d");

    let size = |m: &SdResLogI| {
        m.ts.len()
            + m.level.len()
            + m.unit.as_ref().map_or(0, |u| u.len())
            + m.src.len()
            + m.seq.to_string().len()
            + m.msg.len()
    };
    let keep = size(&d) as u64;

    log.append_batch(&[a, b, c, d]).unwrap();

    // 只保留最新 1 条, 期望清理大小大于保留大小, 走从最新一侧扫描的分支.
    let n = log.clean("1970-01-01T00:00:00.000Z", keep).unwrap();
    assert_eq!(n.cleaned_count, Some(3));
    assert_eq!(n.retained_count, Some(1));
    assert!(n.cleaned_byte > 0);
    assert!(n.retained_byte > 0);
    assert_eq!(log_count(&path), 1);
}

#[tokio::test]
async fn spawn_writes_and_exit() {
    let dir = TempDir::new("db");
    let path = tmp_db(&dir, "log.db");
    let limit = SysdLimit::default();
    let conf0 = LogdConf0 {
        db_log_path: path.clone(),
        db_log_no_index: false,
        log_file_dir: None,
    };
    let conf = LogdConf {
        log_file_byte: 100 * 1024 * 1024,
        log_total_byte: 2 * 1024 * 1024 * 1024,
        log_clean_interval: crate::conf::DEFAULT_SYSD_LOG_CLEAN_M,
        log_clean_size_interval: crate::conf::DEFAULT_SYSD_LOG_CLEAN_SIZE_S,
        log_retention: crate::conf::DEFAULT_SYSD_LOG_RETENTION_M,
        log_ro_query_timeout: std::time::Duration::from_millis(
            crate::conf::DEFAULT_SYSD_LOG_RO_QUERY_TIMEOUT_MS,
        ),
    };
    let logd = LogD::spawn(&limit, &conf0, &conf).unwrap();
    let src = logd.src("test").await;
    src.info("hello").await;
    // 先等待投递到日志批发线程, 再由 logd.flush 等待写入线程落盘
    src.flush().await;
    logd.flush().await.unwrap();

    // LogSrc 创建时会先写一条 "new" debug 日志
    assert_eq!(log_count(&path), 2);

    logd.exit().await.unwrap();
}

#[tokio::test]
async fn drops_over_long_log() {
    let dir = TempDir::new("db");
    let path = tmp_db(&dir, "log.db");
    let mut limit = SysdLimit::default();
    limit.log_line_byte = 4;

    let batch = LogBatch::spawn(&limit).unwrap();
    let log_w = DbLogW::spawn(&path, false, batch.clone(), &limit).unwrap();

    // 绕过 LogSrc 的超长拆分逻辑, 直接向批发线程投递一条超长日志
    batch
        .send(BatchIn::Log(vec![msg(
            "2026-11-10T00:00:00.000Z",
            "info",
            None,
            "toolong",
        )]))
        .unwrap();

    let (ack_tx, ack_rx) = oneshot::channel();
    batch.send(BatchIn::Flush(ack_tx)).unwrap();
    ack_rx.await.unwrap();

    assert_eq!(log_count(&path), 0);
    log_w.exit().unwrap();
}
