//! logd::log_file 写入线程测试.

use std::{fs, io::Write, path::Path, time::Duration};

use tokio::sync::watch;
use ulid::Ulid;

use crate::{
    conf::limit::SysdLimit,
    db::LogPos,
    jsonl::{Hello, SdResLogI},
    logd::{LogD, LogFileQuery, LogdConf, LogdConf0},
    test::TempDir,
};

use super::{FileWriter, LOG_FILE_MAX_BYTE, clean_old_files, list_log_files, total_size};

/// 构造运行时配置 (只关心单个日志文件最大字节数)
fn conf(log_file_byte: u64) -> LogdConf {
    LogdConf {
        log_file_byte,
        log_total_byte: u64::MAX,
        log_clean_interval: Duration::from_secs(3600),
        log_clean_size_interval: Duration::from_secs(3600),
        log_retention: Duration::ZERO,
        log_ro_query_timeout: Duration::ZERO,
    }
}

/// 构造运行时配置接收端 (发送端丢弃后接收端仍可读取配置)
fn conf_rx(log_file_byte: u64) -> watch::Receiver<LogdConf> {
    let (tx, rx) = watch::channel(conf(log_file_byte));
    drop(tx);
    rx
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

/// 直接写入一个 `ULID.log` 测试文件 (第 1 行版本标记, 后续日志).
fn write_log_file(dir: &Path, ulid: &str, logs: &[SdResLogI]) {
    let path = dir.join(format!("{}.log", ulid));
    let mut f = fs::File::create(&path).unwrap();

    let hello = Hello::new();
    let line = serde_json::to_string(&hello).unwrap();
    f.write_all(line.as_bytes()).unwrap();
    f.write_all(b"\n").unwrap();

    for m in logs {
        let line = serde_json::to_string(m).unwrap();
        f.write_all(line.as_bytes()).unwrap();
        f.write_all(b"\n").unwrap();
    }
    f.flush().unwrap();
}

#[test]
fn total_size_sums_log_files() {
    let dir = TempDir::new("log-file");
    let log_dir = dir.path().join("logs");
    fs::create_dir_all(&log_dir).unwrap();

    let a = Ulid::from_parts(1_000_000, 0).to_string();
    let b = Ulid::from_parts(2_000_000, 0).to_string();
    write_log_file(
        &log_dir,
        &a,
        &[msg("1970-01-01T00:16:40.000Z", "info", None, "a")],
    );
    write_log_file(&log_dir, &b, &[]);
    // 非日志文件不参与统计
    fs::write(log_dir.join("other.txt"), b"xxxx").unwrap();

    let expected = fs::metadata(log_dir.join(format!("{}.log", a)))
        .unwrap()
        .len()
        + fs::metadata(log_dir.join(format!("{}.log", b)))
            .unwrap()
            .len();
    assert_eq!(total_size(&log_dir.to_string_lossy()).unwrap(), expected);
}

#[tokio::test]
async fn spawn_writes_and_flush() {
    let dir = TempDir::new("log-file");
    let log_dir = dir.path().join("logs");
    let log_dir_s = log_dir.to_string_lossy().into_owned();

    let limit = SysdLimit::default();
    let conf0 = LogdConf0 {
        db_log_path: String::new(),
        db_log_no_index: false,
        log_file_dir: Some(log_dir_s.clone()),
    };
    let conf = LogdConf {
        log_file_byte: LOG_FILE_MAX_BYTE,
        log_total_byte: 2 * 1024 * 1024 * 1024,
        log_clean_interval: crate::conf::DEFAULT_SYSD_LOG_CLEAN_M,
        log_clean_size_interval: crate::conf::DEFAULT_SYSD_LOG_CLEAN_SIZE_S,
        log_retention: crate::conf::DEFAULT_SYSD_LOG_RETENTION_M,
        log_ro_query_timeout: Duration::from_millis(
            crate::conf::DEFAULT_SYSD_LOG_RO_QUERY_TIMEOUT_MS,
        ),
    };
    let logd = LogD::spawn(&limit, &conf0, &conf).unwrap();

    let src = logd.src("test").await;
    src.info("hello").await;
    // 先等待日志投递到日志批发线程, 再由 logd.flush 等待写入线程落盘
    src.flush().await;
    logd.flush().await.unwrap();

    let q = LogFileQuery::open(&log_dir_s);
    let raw = q
        .page(None, true, LogPos::Start(0), 10, usize::MAX)
        .unwrap();
    // LogSrc 创建时先写一条 "new" debug 日志, 另有 info "hello"
    assert_eq!(raw.total, 0);
    assert_eq!(q.total(None).unwrap(), 2);
    assert!(raw.entries.iter().any(|e| e.1.msg == "hello"));

    logd.exit().await.unwrap();
}

#[test]
fn clean_rotates_and_deletes_old_files() {
    let dir = TempDir::new("log-file");
    let log_dir = dir.path().join("logs");
    fs::create_dir_all(&log_dir).unwrap();

    let old = Ulid::from_parts(1_000_000, 0).to_string();
    write_log_file(
        &log_dir,
        &old,
        &[msg("1970-01-01T00:16:40.000Z", "info", None, "old")],
    );

    let mut w = FileWriter::open_new(
        &log_dir,
        SysdLimit::default().log_pending_byte,
        conf_rx(LOG_FILE_MAX_BYTE),
    )
    .unwrap();
    w.append_batch(&[msg("2026-11-22T00:00:00.000Z", "info", None, "new")])
        .unwrap();

    let deleted = w.clean("2020-01-01T00:00:00.000Z", u64::MAX).unwrap();
    assert_eq!(deleted.cleaned_count, None);
    assert_eq!(deleted.retained_count, None);
    assert!(deleted.cleaned_byte > 0);
    assert!(deleted.retained_byte > 0);
    assert!(!log_dir.join(format!("{}.log", old)).exists());

    // clean 后当前文件仍然存在, 且列表至少保留当前文件.
    assert!(log_dir.join(&w.name).exists());
    let files = list_log_files(&log_dir).unwrap();
    assert!(!files.is_empty());
    assert!(
        files
            .iter()
            .any(|(_, p)| p.file_name().unwrap().to_string_lossy() == w.name)
    );
}

#[test]
fn clean_keeps_current_and_newest() {
    let dir = TempDir::new("log-file");
    let log_dir = dir.path().join("logs");
    fs::create_dir_all(&log_dir).unwrap();

    // 两个很旧的文件, 但其中一个是最新文件, clean 不能删除它.
    let older = Ulid::from_parts(1_000_000, 0).to_string();
    let newest = Ulid::from_parts(2_000_000, 0).to_string();
    write_log_file(&log_dir, &older, &[]);
    write_log_file(&log_dir, &newest, &[]);

    // 清理时间晚于两个文件的 ULID 时间, 但 newest 必须保留.
    let deleted =
        clean_old_files(&log_dir, &format!("{}.log", older), 3_000_000, u64::MAX).unwrap();
    assert_eq!(deleted, 0);
    assert!(log_dir.join(format!("{}.log", newest)).exists());
}

#[test]
fn clean_keeps_two_newest() {
    let dir = TempDir::new("log-file");
    let log_dir = dir.path().join("logs");
    fs::create_dir_all(&log_dir).unwrap();

    let oldest = Ulid::from_parts(1_000_000, 0).to_string();
    let middle = Ulid::from_parts(2_000_000, 0).to_string();
    let newest = Ulid::from_parts(3_000_000, 0).to_string();
    write_log_file(&log_dir, &oldest, &[]);
    write_log_file(&log_dir, &middle, &[]);
    write_log_file(&log_dir, &newest, &[]);

    // 三个文件都很旧, 但至少保留 2 个最新文件 (middle, newest).
    let deleted = clean_old_files(&log_dir, "not-in-list.log", 4_000_000, u64::MAX).unwrap();
    assert_eq!(deleted, 1);
    assert!(!log_dir.join(format!("{}.log", oldest)).exists());
    assert!(log_dir.join(format!("{}.log", middle)).exists());
    assert!(log_dir.join(format!("{}.log", newest)).exists());
}

#[test]
fn clean_deletes_oldest_when_total_exceeded() {
    let dir = TempDir::new("log-file");
    let log_dir = dir.path().join("logs");
    fs::create_dir_all(&log_dir).unwrap();

    let oldest = Ulid::from_parts(1_000_000, 0).to_string();
    let middle = Ulid::from_parts(2_000_000, 0).to_string();
    let newest = Ulid::from_parts(3_000_000, 0).to_string();
    write_log_file(&log_dir, &oldest, &[]);
    write_log_file(&log_dir, &middle, &[]);
    write_log_file(&log_dir, &newest, &[]);

    let size_middle = fs::metadata(log_dir.join(format!("{}.log", middle)))
        .unwrap()
        .len();
    let size_newest = fs::metadata(log_dir.join(format!("{}.log", newest)))
        .unwrap()
        .len();

    // 总大小只够保留 2 个最新文件, 应删除最旧的 oldest.
    let limit = size_middle + size_newest;
    let deleted = clean_old_files(&log_dir, "not-in-list.log", 0, limit).unwrap();
    assert_eq!(deleted, 1);
    assert!(!log_dir.join(format!("{}.log", oldest)).exists());
    assert!(log_dir.join(format!("{}.log", middle)).exists());
    assert!(log_dir.join(format!("{}.log", newest)).exists());
}

#[test]
fn append_rotates_at_max_byte() {
    let dir = TempDir::new("log-file");
    let log_dir = dir.path().join("logs");
    fs::create_dir_all(&log_dir).unwrap();

    // 用很小的上限验证换新逻辑, 避免测试写入真实的 4GB 数据.
    let max_byte = 200u64;
    let mut w = FileWriter::open_new(&log_dir, 4096, conf_rx(max_byte)).unwrap();

    let logs: Vec<_> = (0..20)
        .map(|i| {
            msg(
                "2026-11-22T00:00:00.000Z",
                "info",
                None,
                &format!("msg-{}", i),
            )
        })
        .collect();
    w.append_batch(&logs).unwrap();
    w.flush().unwrap();

    let files = list_log_files(&log_dir).unwrap();
    assert!(
        files.len() > 1,
        "expected rotation, got {} files",
        files.len()
    );

    for (_, path) in &files {
        let size = fs::metadata(path).unwrap().len();
        assert!(
            size <= max_byte,
            "file `{}` size {} exceeds {}",
            path.display(),
            size,
            max_byte
        );
    }
}

#[test]
fn append_uses_updated_max_byte() {
    let dir = TempDir::new("log-file");
    let log_dir = dir.path().join("logs");
    fs::create_dir_all(&log_dir).unwrap();

    // 上限很大: 第一次写入不换新文件
    let (tx, rx) = watch::channel(conf(u64::MAX));
    let mut w = FileWriter::open_new(&log_dir, 4096, rx).unwrap();
    w.append_batch(&[msg("2026-11-22T00:00:00.000Z", "info", None, "a")])
        .unwrap();
    let first = w.name.clone();

    // 运行时把上限调小, 下一次写入立即按新上限换新文件
    tx.send_replace(conf(10));
    w.append_batch(&[msg("2026-11-22T00:00:00.000Z", "info", None, "b")])
        .unwrap();
    assert_ne!(w.name, first);
}

#[test]
fn parse_before_ms_valid_and_invalid() {
    use super::parse_before_ms;

    assert_eq!(
        parse_before_ms("2020-01-01T00:00:00.000Z").unwrap(),
        1_577_836_800_000
    );
    assert!(parse_before_ms("not-a-time").is_err());
}
