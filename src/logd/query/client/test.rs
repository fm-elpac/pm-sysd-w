//! logd::query::client 模块测试.

use tokio::sync::oneshot;

use crate::{
    conf::limit::SysdLimit,
    db::DbLogW,
    jsonl::{
        SdReqLogQuery, SdReqLogQueryFilter, SdReqLogRO, SdReqPagePos, SdRes, SdResLog, SdResLogI,
        encode_frame,
    },
    logd::{BatchIn, LogBatch},
    test::TempDir,
};

use super::{DEFAULT_LIMIT, LogData, page_entries, query_response, read_latest};

/// 构造一条测试日志
fn msg(level: &str, unit: Option<&str>, text: &str) -> SdResLogI {
    SdResLogI {
        ts: "2026-11-24T00:00:00.000Z".to_string(),
        level: level.to_string(),
        unit: unit.map(|s| s.to_string()),
        src: "test".to_string(),
        seq: 0,
        msg: text.to_string(),
    }
}

/// 组装日志批发线程, 日志写入线程与日志查询句柄 (测试辅助).
fn setup(dir: &TempDir) -> (LogBatch, DbLogW, LogData) {
    let path = dir.path().join("log.db").to_string_lossy().into_owned();
    let limit = SysdLimit::default();
    let batch = LogBatch::spawn(&limit).unwrap();
    let log_w = DbLogW::spawn(&path, false, batch.clone(), &limit).unwrap();
    let q = LogData::open_db(&path);
    (batch, log_w, q)
}

/// 等待之前投递的日志全部写入 (测试辅助).
async fn flush(batch: &LogBatch) {
    let (tx, rx) = oneshot::channel();
    batch.send(BatchIn::Flush(tx)).unwrap();
    rx.await.unwrap();
}

#[tokio::test]
async fn write_and_page_entries() {
    let dir = TempDir::new("logd");
    let (batch, _log_w, q) = setup(&dir);
    let limit = SysdLimit::default();

    batch
        .send(BatchIn::Log(vec![
            msg("info", None, "hello"),
            msg("error", Some("a.service"), "boom"),
        ]))
        .unwrap();
    flush(&batch).await;

    let all = page_entries(&q, None, true, SdReqPagePos::Start(0), 10, limit.ipc_m_byte)
        .await
        .unwrap();
    assert_eq!(all.total, 2);
    assert_eq!(all.entries.len(), 2);
    assert!(all.entries.iter().any(|e| e.1.msg == "hello"));

    let one = page_entries(
        &q,
        Some("a.service"),
        true,
        SdReqPagePos::Start(0),
        10,
        limit.ipc_m_byte,
    )
    .await
    .unwrap();
    assert_eq!(one.total, 1);
    assert_eq!(one.entries.len(), 1);
    assert_eq!(one.entries[0].1.level, "error");
    assert_eq!(one.entries[0].1.unit.as_deref(), Some("a.service"));
    assert_eq!(one.entries[0].1.msg, "boom");
}

#[tokio::test]
async fn page_entries_pagination() {
    let dir = TempDir::new("logd");
    let (batch, _log_w, q) = setup(&dir);
    let limit = SysdLimit::default();

    let logs: Vec<SdResLogI> = (0..5)
        .map(|i| msg("info", None, &format!("m{}", i)))
        .collect();
    batch.send(BatchIn::Log(logs)).unwrap();
    flush(&batch).await;

    // 第一页: 从最旧开始, 升序取 2 条.
    let p1 = page_entries(&q, None, true, SdReqPagePos::Start(0), 2, limit.ipc_m_byte)
        .await
        .unwrap();
    assert_eq!(p1.total, 5);
    assert_eq!(p1.entries.len(), 2);
    assert_eq!(p1.entries[0].1.msg, "m0");
    assert_eq!(p1.entries[1].1.msg, "m1");
    let c1 = p1.cursor.expect("next cursor");

    // 第二页: 从游标继续升序读取.
    let p2 = page_entries(
        &q,
        None,
        true,
        SdReqPagePos::Cursor(c1),
        2,
        limit.ipc_m_byte,
    )
    .await
    .unwrap();
    assert_eq!(p2.total, 5);
    assert_eq!(p2.entries.len(), 2);
    assert_eq!(p2.entries[0].1.msg, "m2");
    assert_eq!(p2.entries[1].1.msg, "m3");
    let c2 = p2.cursor.expect("next cursor");

    // 第三页: 最后 1 条, 无下一页.
    let p3 = page_entries(
        &q,
        None,
        true,
        SdReqPagePos::Cursor(c2),
        2,
        limit.ipc_m_byte,
    )
    .await
    .unwrap();
    assert_eq!(p3.entries.len(), 1);
    assert_eq!(p3.entries[0].1.msg, "m4");
    assert_eq!(p3.cursor, None);
}

#[tokio::test]
async fn page_entries_end_asc_position() {
    let dir = TempDir::new("logd");
    let (batch, _log_w, q) = setup(&dir);
    let limit = SysdLimit::default();

    let logs: Vec<SdResLogI> = (0..5)
        .map(|i| msg("info", None, &format!("m{}", i)))
        .collect();
    batch.send(BatchIn::Log(logs)).unwrap();
    flush(&batch).await;

    let page = page_entries(&q, None, true, SdReqPagePos::End(2), 10, limit.ipc_m_byte)
        .await
        .unwrap();
    assert_eq!(page.total, 5);
    assert_eq!(page.entries.len(), 3);
    assert_eq!(page.entries[0].1.msg, "m2");
    assert_eq!(page.entries[1].1.msg, "m3");
    assert_eq!(page.entries[2].1.msg, "m4");
    assert_eq!(page.cursor, None);
}

#[tokio::test]
async fn page_entries_end_asc_skip_larger_than_total() {
    let dir = TempDir::new("logd");
    let (batch, _log_w, q) = setup(&dir);
    let limit = SysdLimit::default();

    let logs: Vec<SdResLogI> = (0..3)
        .map(|i| msg("info", None, &format!("m{}", i)))
        .collect();
    batch.send(BatchIn::Log(logs)).unwrap();
    flush(&batch).await;

    let page = page_entries(
        &q,
        None,
        true,
        SdReqPagePos::End(1000),
        1000,
        limit.ipc_m_byte,
    )
    .await
    .unwrap();
    assert_eq!(page.total, 3);
    assert_eq!(page.entries.len(), 3);
    assert_eq!(page.entries[0].1.msg, "m0");
    assert_eq!(page.entries[2].1.msg, "m2");
    assert_eq!(page.cursor, None);
}

#[tokio::test]
async fn page_entries_start_asc_position() {
    let dir = TempDir::new("logd");
    let (batch, _log_w, q) = setup(&dir);
    let limit = SysdLimit::default();

    let logs: Vec<SdResLogI> = (0..5)
        .map(|i| msg("info", None, &format!("m{}", i)))
        .collect();
    batch.send(BatchIn::Log(logs)).unwrap();
    flush(&batch).await;

    let page = page_entries(&q, None, true, SdReqPagePos::Start(2), 10, limit.ipc_m_byte)
        .await
        .unwrap();
    assert_eq!(page.total, 5);
    assert_eq!(page.entries.len(), 3);
    assert_eq!(page.entries[0].1.msg, "m2");
    assert_eq!(page.entries[2].1.msg, "m4");
    assert_eq!(page.cursor, None);
}

#[tokio::test]
async fn page_entries_start_desc_position() {
    let dir = TempDir::new("logd");
    let (batch, _log_w, q) = setup(&dir);
    let limit = SysdLimit::default();

    let logs: Vec<SdResLogI> = (0..5)
        .map(|i| msg("info", None, &format!("m{}", i)))
        .collect();
    batch.send(BatchIn::Log(logs)).unwrap();
    flush(&batch).await;

    let page = page_entries(
        &q,
        None,
        false,
        SdReqPagePos::Start(2),
        10,
        limit.ipc_m_byte,
    )
    .await
    .unwrap();
    assert_eq!(page.total, 5);
    assert_eq!(page.entries.len(), 3);
    assert_eq!(page.entries[0].1.msg, "m2");
    assert_eq!(page.entries[1].1.msg, "m1");
    assert_eq!(page.entries[2].1.msg, "m0");
    assert_eq!(page.cursor, None);
}

#[tokio::test]
async fn page_entries_end_desc() {
    let dir = TempDir::new("logd");
    let (batch, _log_w, q) = setup(&dir);
    let limit = SysdLimit::default();

    let logs: Vec<SdResLogI> = (0..5)
        .map(|i| msg("info", None, &format!("m{}", i)))
        .collect();
    batch.send(BatchIn::Log(logs)).unwrap();
    flush(&batch).await;

    let page = page_entries(&q, None, false, SdReqPagePos::End(0), 3, limit.ipc_m_byte)
        .await
        .unwrap();
    assert_eq!(page.total, 5);
    assert_eq!(page.entries.len(), 3);
    assert_eq!(page.entries[0].1.msg, "m4");
    assert_eq!(page.entries[1].1.msg, "m3");
    assert_eq!(page.entries[2].1.msg, "m2");
    assert!(page.cursor.is_some());
}

/// 组装日志批发线程与日志写入线程, 返回日志数据库查询句柄 (测试辅助).
fn setup_q(dir: &TempDir) -> (LogBatch, DbLogW, LogData) {
    let path = dir.path().join("log.db").to_string_lossy().into_owned();
    let limit = SysdLimit::default();
    let batch = LogBatch::spawn(&limit).unwrap();
    let log_w = DbLogW::spawn(&path, false, batch.clone(), &limit).unwrap();
    let q = LogData::open_db(&path);
    (batch, log_w, q)
}

#[tokio::test]
async fn read_latest_returns_newest_asc() {
    let dir = TempDir::new("logd");
    let (batch, _log_w, q) = setup_q(&dir);

    let logs: Vec<SdResLogI> = (0..5)
        .map(|i| msg("info", None, &format!("m{}", i)))
        .collect();
    batch.send(BatchIn::Log(logs)).unwrap();
    flush(&batch).await;

    let all = read_latest(&q, None).unwrap();
    assert_eq!(all.len(), 5);
    assert_eq!(all[0].msg, "m0");
    assert_eq!(all[4].msg, "m4");
}

#[tokio::test]
async fn read_latest_filters_by_unit() {
    let dir = TempDir::new("logd");
    let (batch, _log_w, q) = setup_q(&dir);

    batch
        .send(BatchIn::Log(vec![
            msg("info", Some("a.service"), "a1"),
            msg("info", Some("b.service"), "b1"),
            msg("info", Some("a.service"), "a2"),
        ]))
        .unwrap();
    flush(&batch).await;

    let all = read_latest(&q, Some("a.service")).unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].msg, "a1");
    assert_eq!(all[1].msg, "a2");
}

#[tokio::test]
async fn read_latest_paginates_over_limit() {
    let dir = TempDir::new("logd");
    let (batch, _log_w, q) = setup_q(&dir);

    let n = DEFAULT_LIMIT as usize + 3;
    let logs: Vec<SdResLogI> = (0..n)
        .map(|i| msg("info", None, &format!("m{}", i)))
        .collect();
    batch.send(BatchIn::Log(logs)).unwrap();
    flush(&batch).await;

    let all = read_latest(&q, None).unwrap();
    assert_eq!(all.len(), DEFAULT_LIMIT as usize);
    // 返回最新的 DEFAULT_LIMIT 条, 即从 m3 到 m(n-1), 升序.
    assert_eq!(all[0].msg, "m3");
    assert_eq!(all.last().unwrap().msg, format!("m{}", n - 1));
}

/// 写入一个 `ULID.log` 测试文件 (第 1 行版本标记, 后续日志).
fn write_log_file(dir: &std::path::Path, ulid: &str, logs: &[SdResLogI]) {
    use std::io::Write;

    let path = dir.join(format!("{}.log", ulid));
    let mut f = std::fs::File::create(&path).unwrap();
    let hello = crate::jsonl::encode_hello(&crate::jsonl::Hello::new()).unwrap();
    f.write_all(hello.as_bytes()).unwrap();
    f.write_all(b"\n").unwrap();
    for m in logs {
        let line = serde_json::to_string(m).unwrap();
        f.write_all(line.as_bytes()).unwrap();
        f.write_all(b"\n").unwrap();
    }
    f.flush().unwrap();
}

#[tokio::test]
async fn page_entries_file_mode_cursor() {
    use ulid::Ulid;

    let dir = TempDir::new("logd");
    let log_dir = dir.path().join("logs");
    std::fs::create_dir_all(&log_dir).unwrap();
    let log_dir_s = log_dir.to_string_lossy().into_owned();
    let limit = SysdLimit::default();

    let old = Ulid::from_parts(1_000_000, 0).to_string();
    let new = Ulid::from_parts(2_000_000, 0).to_string();
    write_log_file(
        &log_dir,
        &old,
        &[msg("info", None, "m0"), msg("info", None, "m1")],
    );
    write_log_file(&log_dir, &new, &[msg("info", None, "m2")]);

    let q = LogData::open_file(&log_dir_s);

    // 第一页: 升序 2 条, 下一页游标带基准日志文件名
    let p1 = page_entries(&q, None, true, SdReqPagePos::Start(0), 2, limit.ipc_m_byte)
        .await
        .unwrap();
    // 分页查询不统计总条数, 需要时单独调用
    assert_eq!(p1.total, 0);
    assert_eq!(q.total(None).unwrap(), 3);
    assert_eq!(p1.entries.len(), 2);
    assert_eq!(p1.entries[0].1.msg, "m0");
    assert_eq!(p1.entries[1].1.msg, "m1");
    let c1 = p1.cursor.clone().expect("next cursor");
    assert_eq!(c1.1.as_deref(), Some(old.as_str()));

    // 第二页: 从游标继续, 只读到最后 1 条
    let p2 = page_entries(
        &q,
        None,
        true,
        SdReqPagePos::Cursor(c1),
        2,
        limit.ipc_m_byte,
    )
    .await
    .unwrap();
    assert_eq!(p2.entries.len(), 1);
    assert_eq!(p2.entries[0].1.msg, "m2");
    assert_eq!(p2.cursor, None);

    // 最新一页 (升序), 日志不足 DEFAULT_LIMIT 条时全部返回
    let all = read_latest(&q, None).unwrap();
    assert_eq!(all.len(), 3);
    assert_eq!(all[0].msg, "m0");
    assert_eq!(all[1].msg, "m1");
    assert_eq!(all[2].msg, "m2");
}

/// 处理一条日志查询请求, 返回响应 (测试辅助).
async fn run_query(
    q: &LogData,
    query: SdReqLogQuery,
    ipc_m_byte: usize,
    log_page_n: usize,
) -> SdRes {
    query_response(q, &SdReqLogRO::Query(query), ipc_m_byte, log_page_n).await
}

/// 取响应中的日志分页 (测试辅助).
fn logs_of(res: SdRes) -> SdResLog {
    match res {
        SdRes::Logs(log) => log,
        other => panic!("expect logs response, got {:?}", other),
    }
}

/// 全部日志的查询条件 (从最旧开始, 升序)
fn query_all(limit: u32) -> SdReqLogQuery {
    SdReqLogQuery {
        filter: SdReqLogQueryFilter { unit: None },
        pos: SdReqPagePos::Start(0),
        asc: true,
        limit,
    }
}

#[tokio::test]
async fn run_replies_with_page() {
    let dir = TempDir::new("logd");
    let (batch, _log_w, q) = setup(&dir);
    let limit = SysdLimit::default();

    let logs: Vec<SdResLogI> = (0..3)
        .map(|i| msg("info", None, &format!("m{}", i)))
        .collect();
    batch.send(BatchIn::Log(logs)).unwrap();
    flush(&batch).await;

    let res = run_query(&q, query_all(10), limit.ipc_m_byte, 100).await;
    let log = logs_of(res);
    assert_eq!(log.page.total, 3);
    assert_eq!(log.page.list.len(), 3);
    assert_eq!(log.page.list[0].1.msg, "m0");
    assert_eq!(log.page.list[2].1.msg, "m2");
    assert_eq!(log.page.cursor, None);
}

#[tokio::test]
async fn run_truncates_to_ipc_limit() {
    let dir = TempDir::new("logd");
    let (batch, _log_w, q) = setup(&dir);

    let logs: Vec<SdResLogI> = (0..5)
        .map(|i| msg("info", None, &format!("m{}", i)))
        .collect();
    batch.send(BatchIn::Log(logs)).unwrap();
    flush(&batch).await;

    // 限制足够小: 一页装不下 5 条, 但至少保留 1 条, 且游标指向保留的最后一条.
    let ipc_m_byte = 400;
    let res = run_query(&q, query_all(10), ipc_m_byte, 100).await;
    let line = encode_frame(&res).expect("encode response");
    let log = logs_of(res);

    assert_eq!(log.page.total, 5);
    assert!(!log.page.list.is_empty());
    assert!(log.page.list.len() < 5);
    assert!(line.len() <= ipc_m_byte);
    assert_eq!(log.page.cursor, log.page.list.last().map(|e| e.0.clone()));
}

#[tokio::test]
async fn run_truncates_limit_to_log_page_n() {
    let dir = TempDir::new("logd");
    let (batch, _log_w, q) = setup(&dir);
    let limit = SysdLimit::default();

    let logs: Vec<SdResLogI> = (0..5)
        .map(|i| msg("info", None, &format!("m{}", i)))
        .collect();
    batch.send(BatchIn::Log(logs)).unwrap();
    flush(&batch).await;

    // 请求 10 条, 但服务端硬限制为 2 条.
    let res = run_query(&q, query_all(10), limit.ipc_m_byte, 2).await;
    let log = logs_of(res);
    assert_eq!(log.page.total, 5);
    assert_eq!(log.page.list.len(), 2);
    assert_eq!(log.page.list[0].1.msg, "m0");
    assert_eq!(log.page.list[1].1.msg, "m1");
    assert!(log.page.cursor.is_some());
}
