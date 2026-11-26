//! logd::log_file::query 模块测试.

use std::{fs, io::Write, path::Path};

use ulid::Ulid;

use crate::{
    db::{LogPageRaw, LogPos},
    jsonl::{Hello, SdResLogI},
    logd::LogFileQuery,
    test::TempDir,
};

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
    let hello = serde_json::to_string(&Hello::new()).unwrap();
    write_log_file_with_first(dir, ulid, &hello, logs);
}

/// 直接写入一个 `ULID.log` 测试文件 (自定义首行, 后续日志).
fn write_log_file_with_first(dir: &Path, ulid: &str, first: &str, logs: &[SdResLogI]) {
    let path = dir.join(format!("{}.log", ulid));
    let mut f = fs::File::create(&path).unwrap();

    f.write_all(first.as_bytes()).unwrap();
    f.write_all(b"\n").unwrap();

    for m in logs {
        let line = serde_json::to_string(m).unwrap();
        f.write_all(line.as_bytes()).unwrap();
        f.write_all(b"\n").unwrap();
    }
    f.flush().unwrap();
}

#[test]
fn query_reads_files_in_ulid_order() {
    let dir = TempDir::new("log-file");
    let log_dir = dir.path().join("logs");
    fs::create_dir_all(&log_dir).unwrap();
    let log_dir_s = log_dir.to_string_lossy().into_owned();

    let old = Ulid::from_parts(1_000_000, 0).to_string();
    let new = Ulid::from_parts(2_000_000, 0).to_string();
    write_log_file(
        &log_dir,
        &old,
        &[msg("1970-01-01T00:16:40.000Z", "info", None, "old")],
    );
    write_log_file(
        &log_dir,
        &new,
        &[msg("1970-01-01T00:33:20.000Z", "info", None, "new")],
    );

    let q = LogFileQuery::open(&log_dir_s);

    // 升序: 最旧在前
    let asc = q
        .page(None, true, LogPos::Start(0), 10, usize::MAX)
        .unwrap();
    // 分页查询不统计总条数, 需要时单独调用 total
    assert_eq!(asc.total, 0);
    assert_eq!(q.total(None).unwrap(), 2);
    assert_eq!(asc.entries[0].1.msg, "old");
    assert_eq!(asc.entries[1].1.msg, "new");

    // 降序: 最新在前
    let desc = q.page(None, false, LogPos::End(0), 10, usize::MAX).unwrap();
    assert_eq!(desc.entries[0].1.msg, "new");
    assert_eq!(desc.entries[1].1.msg, "old");

    // End(0) 升序: 只返回最新一条
    let last = q.page(None, true, LogPos::End(0), 10, usize::MAX).unwrap();
    assert_eq!(last.entries.len(), 1);
    assert_eq!(last.entries[0].1.msg, "new");
}

#[test]
fn query_filters_and_cursor() {
    let dir = TempDir::new("log-file");
    let log_dir = dir.path().join("logs");
    fs::create_dir_all(&log_dir).unwrap();
    let log_dir_s = log_dir.to_string_lossy().into_owned();

    let old = Ulid::from_parts(1_000_000, 0).to_string();
    let new = Ulid::from_parts(2_000_000, 0).to_string();
    write_log_file(
        &log_dir,
        &old,
        &[
            msg(
                "1970-01-01T00:16:40.000Z",
                "info",
                Some("a.service"),
                "a-old",
            ),
            msg("1970-01-01T00:16:41.000Z", "error", None, "no-unit"),
        ],
    );
    write_log_file(
        &log_dir,
        &new,
        &[msg(
            "1970-01-01T00:33:20.000Z",
            "info",
            Some("a.service"),
            "a-new",
        )],
    );

    let q = LogFileQuery::open(&log_dir_s);

    // 按 unit 过滤
    let a = q
        .page(Some("a.service"), true, LogPos::Start(0), 10, usize::MAX)
        .unwrap();
    assert_eq!(a.total, 0);
    assert_eq!(q.total(Some("a.service")).unwrap(), 2);
    assert_eq!(a.entries[0].1.msg, "a-old");
    assert_eq!(a.entries[1].1.msg, "a-new");

    // Start(n) 的跳过条数只统计匹配过滤条件的日志
    let skip = q
        .page(Some("a.service"), true, LogPos::Start(1), 10, usize::MAX)
        .unwrap();
    assert_eq!(skip.entries.len(), 1);
    assert_eq!(skip.entries[0].1.msg, "a-new");

    // 升序游标翻页: 游标指向 "a-old" 记录结束处
    let p1 = q.page(None, true, LogPos::Start(0), 1, usize::MAX).unwrap();
    assert_eq!(p1.entries.len(), 1);
    assert_eq!(p1.entries[0].1.msg, "a-old");
    let cursor = p1.entries[0].0.clone();
    // 游标基准文件即为此记录所在的文件
    assert_eq!(cursor.1.as_deref(), Some(old.as_str()));

    let p2 = q
        .page(None, true, LogPos::Cursor(cursor), 10, usize::MAX)
        .unwrap();
    assert_eq!(p2.entries.len(), 2);
    assert_eq!(p2.entries[0].1.msg, "no-unit");
    assert_eq!(p2.entries[1].1.msg, "a-new");
    // 从游标继续查询时不做全量统计
    assert_eq!(p2.total, 0);
}

#[test]
fn query_skips_file_with_version_mismatch() {
    let dir = TempDir::new("log-file");
    let log_dir = dir.path().join("logs");
    fs::create_dir_all(&log_dir).unwrap();
    let log_dir_s = log_dir.to_string_lossy().into_owned();

    let old = Ulid::from_parts(1_000_000, 0).to_string();
    let new = Ulid::from_parts(2_000_000, 0).to_string();
    write_log_file(
        &log_dir,
        &old,
        &[msg("1970-01-01T00:16:40.000Z", "info", None, "good")],
    );
    write_log_file_with_first(
        &log_dir,
        &new,
        "{\"pm-sysd-w\":1,\"data\":{\"version\":\"0.0.0\"}}",
        &[msg("1970-01-01T00:33:20.000Z", "info", None, "bad")],
    );

    let q = LogFileQuery::open(&log_dir_s);
    let page = q
        .page(None, true, LogPos::Start(0), 10, usize::MAX)
        .unwrap();
    assert_eq!(page.total, 0);
    assert_eq!(q.total(None).unwrap(), 1);
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].1.msg, "good");
}

#[test]
fn query_skips_file_with_unrecognized_marker() {
    let dir = TempDir::new("log-file");
    let log_dir = dir.path().join("logs");
    fs::create_dir_all(&log_dir).unwrap();
    let log_dir_s = log_dir.to_string_lossy().into_owned();

    let old = Ulid::from_parts(1_000_000, 0).to_string();
    write_log_file_with_first(
        &log_dir,
        &old,
        "not-json",
        &[msg("1970-01-01T00:16:40.000Z", "info", None, "bad")],
    );

    let q = LogFileQuery::open(&log_dir_s);
    let page = q
        .page(None, true, LogPos::Start(0), 10, usize::MAX)
        .unwrap();
    assert_eq!(q.total(None).unwrap(), 0);
    assert!(page.entries.is_empty());
}

#[test]
fn query_skips_file_without_marker() {
    let dir = TempDir::new("log-file");
    let log_dir = dir.path().join("logs");
    fs::create_dir_all(&log_dir).unwrap();
    let log_dir_s = log_dir.to_string_lossy().into_owned();

    let old = Ulid::from_parts(1_000_000, 0).to_string();
    let path = log_dir.join(format!("{}.log", old));
    fs::File::create(&path).unwrap();

    let q = LogFileQuery::open(&log_dir_s);
    let page = q
        .page(None, true, LogPos::Start(0), 10, usize::MAX)
        .unwrap();
    assert_eq!(q.total(None).unwrap(), 0);
    assert!(page.entries.is_empty());
}

#[cfg(target_os = "linux")]
#[test]
fn query_skips_file_over_4gb() {
    let dir = TempDir::new("log-file");
    let log_dir = dir.path().join("logs");
    fs::create_dir_all(&log_dir).unwrap();
    let log_dir_s = log_dir.to_string_lossy().into_owned();

    let old = Ulid::from_parts(1_000_000, 0).to_string();
    write_log_file(
        &log_dir,
        &old,
        &[msg("1970-01-01T00:16:40.000Z", "info", None, "good")],
    );

    // 用稀疏文件模拟超过 4GB 的单个日志文件, 查询应跳过它并保留正常文件.
    let big = Ulid::from_parts(2_000_000, 0).to_string();
    let big_path = log_dir.join(format!("{}.log", big));
    let f = fs::File::create(&big_path).unwrap();
    f.set_len(super::super::LOG_FILE_MAX_BYTE + 1).unwrap();

    let q = LogFileQuery::open(&log_dir_s);
    let page = q
        .page(None, true, LogPos::Start(0), 10, usize::MAX)
        .unwrap();
    assert_eq!(q.total(None).unwrap(), 1);
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].1.msg, "good");
}

#[test]
fn cursor_pack_roundtrip() {
    use super::{pack_cursor, unpack_cursor};

    // 基准文件序号 0, 字节偏移原样保留
    assert_eq!(unpack_cursor(pack_cursor(0, 0)), (0, 0));
    assert_eq!(unpack_cursor(pack_cursor(0, 100)), (0, 100));

    // 更旧的文件序号 > 0, 更新的文件序号 < 0
    assert_eq!(unpack_cursor(pack_cursor(3, 7)), (3, 7));
    assert_eq!(
        unpack_cursor(pack_cursor(-2, 4_294_967_295)),
        (-2, 4_294_967_295)
    );

    // 低 32 bit 只有字节偏移, 高 32 bit 只有文件序号
    assert_eq!(pack_cursor(1, 0), 1i64 << 32);
    assert_eq!(pack_cursor(-1, 0), -1i64 << 32);

    // 超出 u32 的偏移饱和到 u32::MAX (只可能出现在恰好 4 GiB 的文件末尾)
    assert_eq!(
        unpack_cursor(pack_cursor(0, 4 * 1024 * 1024 * 1024)).1,
        u32::MAX as u64
    );
}

/// 准备两个日志文件 (旧文件 2 条, 新文件 2 条), 返回到询句柄与文件名 (测试辅助).
fn setup_two_files(dir: &Path) -> (String, String, String) {
    let log_dir = dir.join("logs");
    fs::create_dir_all(&log_dir).unwrap();
    let log_dir_s = log_dir.to_string_lossy().into_owned();

    let old = Ulid::from_parts(1_000_000, 0).to_string();
    let new = Ulid::from_parts(2_000_000, 0).to_string();
    write_log_file(
        &log_dir,
        &old,
        &[
            msg("1970-01-01T00:16:40.000Z", "info", None, "m0"),
            msg("1970-01-01T00:16:41.000Z", "info", None, "m1"),
        ],
    );
    write_log_file(
        &log_dir,
        &new,
        &[
            msg("1970-01-01T00:33:20.000Z", "info", None, "m2"),
            msg("1970-01-01T00:33:21.000Z", "info", None, "m3"),
        ],
    );
    (log_dir_s, old, new)
}

/// 逐页拉取全部日志 (升序), 返回按顺序的 msg (测试辅助).
fn page_all_asc(q: &LogFileQuery, first: LogPos, limit: u32) -> Vec<String> {
    let mut out = Vec::new();
    let mut pos = first;
    loop {
        let page = q.page(None, true, pos, limit, usize::MAX).unwrap();
        let n = page.entries.len();
        for e in &page.entries {
            out.push(e.1.msg.clone());
        }
        // 满一页时按最后一条的游标继续
        if n < limit as usize {
            break;
        }
        pos = LogPos::Cursor(page.entries.last().unwrap().0.clone());
        if out.len() > 16 {
            panic!("too many pages");
        }
    }
    out
}

#[test]
fn cursor_continues_asc_across_files() {
    let dir = TempDir::new("log-file");
    let (log_dir_s, _, _) = setup_two_files(dir.path());
    let q = LogFileQuery::open(&log_dir_s);

    // 从最旧开始, 每页 1 条, 应依次读到 m0, m1, m2, m3
    let all = page_all_asc(&q, LogPos::Start(0), 1);
    assert_eq!(all, vec!["m0", "m1", "m2", "m3"]);

    // 从中间 (最新 1 条) 开始, 只读到 m3
    let all = page_all_asc(&q, LogPos::End(0), 1);
    assert_eq!(all, vec!["m3"]);
}

#[test]
fn cursor_continues_desc() {
    let dir = TempDir::new("log-file");
    let (log_dir_s, _, _) = setup_two_files(dir.path());
    let q = LogFileQuery::open(&log_dir_s);

    let mut out = Vec::new();
    let mut pos = LogPos::End(0);
    loop {
        let page = q.page(None, false, pos, 1, usize::MAX).unwrap();
        let n = page.entries.len();
        for e in &page.entries {
            out.push(e.1.msg.clone());
        }
        if n == 0 {
            break;
        }
        pos = LogPos::Cursor(page.entries.last().unwrap().0.clone());
    }
    // 降序逐页: m3, m2, m1, m0
    assert_eq!(out, vec!["m3", "m2", "m1", "m0"]);
}

/// 逐个文件反向读取 (从文件末尾向前), 返回 (行起始偏移, 行内容) (测试辅助).
fn rev_lines(path: &Path) -> Vec<(u64, String)> {
    use super::RevLines;

    let file = fs::File::open(path).unwrap();
    let len = file.metadata().unwrap().len();
    let mut rev = RevLines::new(file, path, len).unwrap();
    let mut out = Vec::new();
    while let Some(l) = rev.next_line(path).unwrap() {
        let text = String::from_utf8(rev.line().to_vec()).unwrap();
        out.push((l.start, text));
    }
    out
}

#[test]
fn rev_lines_reads_lines_backwards() {
    let dir = TempDir::new("log-file");
    let path = dir.path().join("a.log");

    // 以换行结尾, 中间有空行 (空行跳过)
    fs::write(&path, b"a\nbb\n\nccc\n").unwrap();
    assert_eq!(
        rev_lines(&path),
        vec![
            (6, "ccc".to_string()),
            (2, "bb".to_string()),
            (0, "a".to_string())
        ]
    );

    // 不以换行结尾
    fs::write(&path, b"a\nb").unwrap();
    assert_eq!(
        rev_lines(&path),
        vec![(2, "b".to_string()), (0, "a".to_string())]
    );

    // CRLF 换行, 去掉行尾回车
    fs::write(&path, b"x\r\ny\r\n").unwrap();
    assert_eq!(
        rev_lines(&path),
        vec![(3, "y".to_string()), (0, "x".to_string())]
    );

    // 空文件
    fs::write(&path, b"").unwrap();
    assert!(rev_lines(&path).is_empty());
}

#[test]
fn rev_lines_reads_line_longer_than_buffer() {
    use super::REV_BUF_BYTE;

    let dir = TempDir::new("log-file");
    let path = dir.path().join("a.log");

    // 单行超过反向读取缓冲区, 缓冲区应能容纳整行
    let long = "x".repeat(REV_BUF_BYTE + 10);
    fs::write(&path, format!("a\n{}\n", long)).unwrap();

    let out = rev_lines(&path);
    assert_eq!(out.len(), 2);
    assert_eq!(out[0].0, 2);
    assert_eq!(out[0].1.len(), REV_BUF_BYTE + 10);
    assert_eq!(out[1], (0, "a".to_string()));
}

/// 准备 3 个日志文件, 每个 3 条 (m0 .. m8), 返回日志文件目录 (测试辅助).
fn setup_three_files(dir: &Path) -> String {
    let log_dir = dir.join("logs");
    fs::create_dir_all(&log_dir).unwrap();

    for f in 0..3u32 {
        let ulid = Ulid::from_parts(1_000_000 * (f as u64 + 1), 0).to_string();
        let logs: Vec<SdResLogI> = (0..3)
            .map(|i| {
                msg(
                    "1970-01-01T00:16:40.000Z",
                    "info",
                    None,
                    &format!("m{}", f * 3 + i),
                )
            })
            .collect();
        write_log_file(&log_dir, &ulid, &logs);
    }

    log_dir.to_string_lossy().into_owned()
}

#[test]
fn cursor_desc_pages_across_three_files() {
    let dir = TempDir::new("log-file");
    let log_dir_s = setup_three_files(dir.path());

    let q = LogFileQuery::open(&log_dir_s);

    // 降序每页 2 条, 反复从游标续查 (反向读取)
    let mut out = Vec::new();
    let mut pos = LogPos::End(0);
    loop {
        let page = q.page(None, false, pos, 2, usize::MAX).unwrap();
        assert_eq!(page.total, 0);
        if page.entries.is_empty() {
            break;
        }
        out.extend(page.entries.iter().map(|e| e.1.msg.clone()));
        pos = LogPos::Cursor(page.entries.last().unwrap().0.clone());
        if out.len() > 9 {
            panic!("too many entries");
        }
    }
    let expect: Vec<String> = (0..9).rev().map(|i| format!("m{}", i)).collect();
    assert_eq!(out, expect);
}

#[test]
fn start_end_positions_asc_and_desc() {
    let dir = TempDir::new("log-file");
    let log_dir_s = setup_three_files(dir.path());
    let q = LogFileQuery::open(&log_dir_s);

    let msgs =
        |p: &LogPageRaw| -> Vec<String> { p.entries.iter().map(|e| e.1.msg.clone()).collect() };
    let page = |pos: LogPos, asc: bool, limit: u32| -> LogPageRaw {
        let p = q.page(None, asc, pos, limit, usize::MAX).unwrap();
        assert_eq!(p.total, 0);
        p
    };

    // Start(n): 从最旧数起, 第 n 条为开始位置
    assert_eq!(
        msgs(&page(LogPos::Start(4), true, 3)),
        vec!["m4", "m5", "m6"]
    );
    // 降序: 从第 n 条向更旧方向读取 (含第 n 条)
    assert_eq!(
        msgs(&page(LogPos::Start(4), false, 3)),
        vec!["m4", "m3", "m2"]
    );
    // 第 0 条降序只有 1 条
    assert_eq!(msgs(&page(LogPos::Start(0), false, 3)), vec!["m0"]);

    // End(n): 从最新数起, 第 n 条为开始位置
    assert_eq!(msgs(&page(LogPos::End(4), true, 3)), vec!["m4", "m5", "m6"]);
    assert_eq!(
        msgs(&page(LogPos::End(4), false, 3)),
        vec!["m4", "m3", "m2"]
    );
    // 从最新 1 条开始升序, 只有最后 1 条
    assert_eq!(msgs(&page(LogPos::End(0), true, 3)), vec!["m8"]);

    // 跳过条数超过已有条数: 升序从最旧开始, 降序为空
    assert_eq!(
        msgs(&page(LogPos::End(100), true, 3)),
        vec!["m0", "m1", "m2"]
    );
    assert!(msgs(&page(LogPos::End(100), false, 3)).is_empty());

    // Start 跳过条数超过已有条数: 两方向均为空
    assert!(msgs(&page(LogPos::Start(100), true, 3)).is_empty());
    assert!(msgs(&page(LogPos::Start(100), false, 3)).is_empty());

    // limit 超过剩余条数时只返回剩余条数
    assert_eq!(msgs(&page(LogPos::Start(7), true, 10)), vec!["m7", "m8"]);
}

#[test]
fn cursor_with_missing_base_file_errors() {
    let dir = TempDir::new("log-file");
    let (log_dir_s, old, _) = setup_two_files(dir.path());
    let q = LogFileQuery::open(&log_dir_s);

    // 基准文件存在: 正常
    let page = q
        .page(
            None,
            true,
            LogPos::Cursor((0, Some(old.clone()))),
            10,
            usize::MAX,
        )
        .unwrap();
    assert_eq!(page.entries.len(), 4);

    // 基准文件不存在: 报错 (错误消息包含基准文件名)
    let missing = Ulid::from_parts(9_000_000, 0).to_string();
    let err = q
        .page(
            None,
            true,
            LogPos::Cursor((0, Some(missing.clone()))),
            10,
            usize::MAX,
        )
        .unwrap_err();
    assert!(err.to_string().contains(&missing), "{err}");

    // 数据库游标 (无基准文件名) 不能用于日志文件
    let err = q
        .page(None, true, LogPos::Cursor((7, None)), 10, usize::MAX)
        .unwrap_err();
    assert!(!err.to_string().is_empty());
}

#[test]
fn cursor_file_seq_points_to_older_file() {
    let dir = TempDir::new("log-file");
    let (log_dir_s, _, new) = setup_two_files(dir.path());
    let q = LogFileQuery::open(&log_dir_s);

    // 基准文件为新文件, 序号 1 表示更旧的文件 (旧文件), 偏移 0 起
    let page = q
        .page(
            None,
            true,
            LogPos::Cursor((1i64 << 32, Some(new))),
            10,
            usize::MAX,
        )
        .unwrap();
    assert_eq!(page.entries.len(), 4);
    assert_eq!(page.entries[0].1.msg, "m0");
}
