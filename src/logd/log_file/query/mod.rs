//! 日志文件查询.
//!
//! [`LogFileQuery`] 供 pm-sysd-log 查询日志文件目录. 由于文件没有索引:
//!
//! - 以 [`LogPos::Start`] 开始查询时从最旧一端扫描, 以 [`LogPos::End`]
//!   开始时从最新一端反向扫描, 跳过指定条数后读取一页, 不需要全量扫描.
//!
//! - 以 [`LogPos::Cursor`] 开始查询时, 只从游标指向的日志文件与字节位置继续扫描,
//!   不重新扫描所有日志文件. 升序正向读取, 降序反向读取 (固定大小缓冲区).
//!
//! 分页查询不统计匹配日志的总条数 (`total` 恒为 0), 需要时调用
//! [`LogFileQuery::total`].
//!
//! 游标格式见 [`SdLogCursor`].

use std::{
    fs::{self, File},
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

use log::warn;
use ulid::Ulid;

use crate::{
    db::{LogPageRaw, LogPos},
    jsonl::{SdLogCursor, SdResLogI, SdResLogWithCursor, check_version, decode_hello},
    logd::LogdError,
};

use super::{LOG_FILE_MAX_BYTE, list_log_files};

/// 反向读取日志文件时单次读取的字节数.
///
/// 缓冲区大小固定, 不随文件大小增长 (单行超过此值时缓冲区增长到能容纳此行,
/// 与正向读取一致).
const REV_BUF_BYTE: usize = 64 * 1024;

/// 日志文件中的一条日志 (含文件内字节位置)
struct FileEntry {
    /// 所属日志文件的 ULID
    ulid: Ulid,
    /// 记录开始字节偏移 (行首)
    start: u64,
    /// 记录结束字节偏移 (行尾换行之后)
    end: u64,
    /// 日志数据
    m: SdResLogI,
}

/// 日志读取接收器: 返回 `false` 表示不再需要更多日志
type Sink<'a> = &'a mut dyn FnMut(FileEntry) -> bool;

/// 日志文件查询句柄
#[derive(Clone)]
pub struct LogFileQuery {
    /// 日志文件目录
    dir: String,
}

impl LogFileQuery {
    /// 用日志文件目录创建查询句柄
    pub fn open(dir: &str) -> Self {
        Self {
            dir: dir.to_string(),
        }
    }

    /// 读取日志分页 (按请求方向排序).
    ///
    /// `asc` 为 `true` 时按时间升序, `false` 时降序. 每条日志的游标,
    /// 以及页码游标均使用 [`SdLogCursor`] 的日志文件形式.
    ///
    /// 不统计匹配条件的日志总条数, 返回的 `total` 恒为 `0`.
    /// 需要总条数时调用 [`Self::total`].
    pub fn page(
        &self,
        unit: Option<&str>,
        asc: bool,
        pos: LogPos,
        limit: u32,
        max_msg_bytes: usize,
    ) -> Result<LogPageRaw, LogdError> {
        let dir = Path::new(&self.dir);
        let files = list_log_files(dir)?;

        match pos {
            LogPos::Cursor(c) => page_cursor(&files, unit, asc, &c, limit, max_msg_bytes),
            // 从最旧一端扫描, 跳过 `n` 条后读取一页
            LogPos::Start(n) => match skip_forward(&files, unit, n)? {
                Some(p) => page_from(&files, unit, asc, &p, limit, max_msg_bytes),
                None => Ok(empty_page()),
            },
            // 从最新一端反向扫描, 跳过 `n` 条后读取一页
            LogPos::End(n) => match skip_backward(&files, unit, n)? {
                Some(p) => page_from(&files, unit, asc, &p, limit, max_msg_bytes),
                // 跳过条数超过已有条数: 降序为空, 升序从最旧数据开始
                None if asc => page_first(&files, unit, limit, max_msg_bytes),
                None => Ok(empty_page()),
            },
        }
    }

    /// 统计匹配条件的日志总条数.
    ///
    /// 日志文件没有索引, 需要全量扫描目录中的所有日志文件, 较慢.
    /// 分页查询不计算总条数, 只在真正需要时调用本函数.
    pub fn total(&self, unit: Option<&str>) -> Result<u64, LogdError> {
        let dir = Path::new(&self.dir);
        let files = list_log_files(dir)?;

        let mut n = 0u64;
        for (ulid, path) in &files {
            read_log_file(path, *ulid, unit, 0, u64::MAX, &mut |_| {
                n += 1;
                true
            })?;
        }
        Ok(n)
    }
}

/// 按条数定位到的日志位置
struct EntryPos {
    /// 所属日志文件的 ULID
    ulid: Ulid,
    /// 记录开始字节偏移 (行首)
    start: u64,
    /// 记录结束字节偏移 (行尾换行之后)
    end: u64,
}

/// 从最旧一端正向扫描, 跳过 `n` 条匹配日志, 返回第 `n` 条 (下标 `n`) 的位置.
///
/// 没有第 `n` 条时返回 `None`.
fn skip_forward(
    files: &[(Ulid, PathBuf)],
    unit: Option<&str>,
    n: usize,
) -> Result<Option<EntryPos>, LogdError> {
    let mut skipped = 0usize;
    let mut found: Option<EntryPos> = None;
    for (ulid, path) in files {
        if found.is_some() {
            break;
        }
        read_log_file(path, *ulid, unit, 0, u64::MAX, &mut |e| {
            if skipped < n {
                skipped += 1;
                return true;
            }
            found = Some(EntryPos {
                ulid: e.ulid,
                start: e.start,
                end: e.end,
            });
            false
        })?;
    }
    Ok(found)
}

/// 从最新一端反向扫描, 跳过 `n` 条匹配日志, 返回跳过之后的第 1 条的位置.
///
/// 日志条数不足 `n` 条时返回 `None`.
fn skip_backward(
    files: &[(Ulid, PathBuf)],
    unit: Option<&str>,
    n: usize,
) -> Result<Option<EntryPos>, LogdError> {
    let mut skipped = 0usize;
    let mut found: Option<EntryPos> = None;
    for i in (0..files.len()).rev() {
        if found.is_some() {
            break;
        }
        let (ulid, path) = &files[i];
        read_log_file_rev(path, *ulid, unit, u64::MAX, &mut |e| {
            if skipped < n {
                skipped += 1;
                return true;
            }
            found = Some(EntryPos {
                ulid: e.ulid,
                start: e.start,
                end: e.end,
            });
            false
        })?;
    }
    Ok(found)
}

/// 从给定位置开始 (含此条日志) 读取一页.
///
/// 升序从此条日志开始向更新方向读取, 降序从此条日志开始向更旧方向读取.
fn page_from(
    files: &[(Ulid, PathBuf)],
    unit: Option<&str>,
    asc: bool,
    p: &EntryPos,
    limit: u32,
    max_msg_bytes: usize,
) -> Result<LogPageRaw, LogdError> {
    // 升序从记录开始处 (含) 读取, 降序从记录结束处向更旧方向读取
    let offset = if asc { p.start } else { p.end };
    let c = (pack_cursor(0, offset), Some(p.ulid.to_string()));
    page_cursor(files, unit, asc, &c, limit, max_msg_bytes)
}

/// 从最旧一条日志开始, 按升序读取一页
fn page_first(
    files: &[(Ulid, PathBuf)],
    unit: Option<&str>,
    limit: u32,
    max_msg_bytes: usize,
) -> Result<LogPageRaw, LogdError> {
    let Some((ulid, _)) = files.first() else {
        return Ok(empty_page());
    };
    // 第一个文件的开头 (版本标记行会被跳过)
    let c = (pack_cursor(0, 0), Some(ulid.to_string()));
    page_cursor(files, unit, true, &c, limit, max_msg_bytes)
}

/// 空分页结果
fn empty_page() -> LogPageRaw {
    LogPageRaw {
        total: 0,
        entries: Vec::new(),
        size_limited: false,
    }
}

/// 从给定游标位置开始扫描一页, 只读取此位置及其之后的日志.
///
/// 不做全量统计, 返回的 `total` 为 `0`. 游标指向的基准日志文件不存在时返回错误.
fn page_cursor(
    files: &[(Ulid, PathBuf)],
    unit: Option<&str>,
    asc: bool,
    c: &SdLogCursor,
    limit: u32,
    max_msg_bytes: usize,
) -> Result<LogPageRaw, LogdError> {
    let (target, offset) = resolve_cursor(files, c)?;
    let limit_n = limit as usize;

    let mut all: Vec<FileEntry> = Vec::new();
    if asc {
        // 升序: 从游标文件向后 (更新) 扫描, 读够一页即停止
        for (i, (ulid, path)) in files.iter().enumerate().skip(target) {
            let from = if i == target { offset } else { 0 };
            read_log_file(path, *ulid, unit, from, u64::MAX, &mut |e| {
                all.push(e);
                all.len() < limit_n
            })?;
            if all.len() >= limit_n {
                break;
            }
        }
    } else {
        // 降序: 从游标文件向前 (更旧) 反向读取, 读够一页即停止
        for i in (0..=target).rev() {
            let (ulid, path) = &files[i];
            let before = if i == target { offset } else { u64::MAX };
            read_log_file_rev(path, *ulid, unit, before, &mut |e| {
                all.push(e);
                all.len() < limit_n
            })?;
            if all.len() >= limit_n {
                break;
            }
        }
    }

    let (entries, size_limited) = page_entries(all.into_iter(), asc, limit, max_msg_bytes);
    Ok(LogPageRaw {
        total: 0,
        entries,
        size_limited,
    })
}

/// 把已按请求方向排序的日志转换为分页数据, 并按累计内容长度限制截断.
///
/// 至少返回 1 条, 之后累计 `msg` 字节超过 `max_msg_bytes` 时提前停止.
fn page_entries(
    iter: impl Iterator<Item = FileEntry>,
    asc: bool,
    limit: u32,
    max_msg_bytes: usize,
) -> (Vec<SdResLogWithCursor>, bool) {
    let mut out = Vec::new();
    let mut total_bytes = 0usize;
    let mut size_limited = false;
    for e in iter.take(limit as usize) {
        if !out.is_empty() && total_bytes.saturating_add(e.m.msg.len()) > max_msg_bytes {
            size_limited = true;
            break;
        }
        total_bytes = total_bytes.saturating_add(e.m.msg.len());
        out.push(to_page_entry(e, asc));
    }
    (out, size_limited)
}

/// 把一条日志转换为分页数据 (含游标).
///
/// 升序时游标指向记录结束 (下一条记录的起点), 降序时指向记录开始,
/// 便于下次查询直接从游标处继续.
fn to_page_entry(e: FileEntry, asc: bool) -> SdResLogWithCursor {
    let offset = if asc { e.end } else { e.start };
    ((pack_cursor(0, offset), Some(e.ulid.to_string())), e.m)
}

/// 把 "文件序号 + 文件内字节偏移" 打包为游标数值.
///
/// 高 32 bit 为文件序号, 低 32 bit 为字节偏移. 偏移超过 `u32` 上限时
/// (只可能出现在恰好 4 GiB 的文件末尾) 饱和为 `u32::MAX`.
fn pack_cursor(seq: i32, offset: u64) -> i64 {
    let offset = offset.min(u32::MAX as u64) as u32;
    ((seq as i64) << 32) | offset as i64
}

/// 从游标数值解出 "文件序号 + 文件内字节偏移"
fn unpack_cursor(v: i64) -> (i32, u64) {
    ((v >> 32) as i32, (v as u64) & 0xFFFF_FFFF)
}

/// 解析游标, 返回 (目标日志文件下标, 文件内字节偏移).
///
/// 基准日志文件不存在或不可用时返回错误.
fn resolve_cursor(files: &[(Ulid, PathBuf)], c: &SdLogCursor) -> Result<(usize, u64), LogdError> {
    // 日志文件模式的游标必然带基准文件名, 数据库游标不能用于日志文件
    let Some(base) = c.1.as_deref() else {
        return Err(LogdError::Msg(
            t!("logd.err_invalid_log_cursor").to_string(),
        ));
    };
    let base_ulid = Ulid::from_string(base)
        .map_err(|_| LogdError::Msg(t!("logd.err_invalid_log_cursor").to_string()))?;
    let base_idx = files
        .iter()
        .position(|(u, _)| *u == base_ulid)
        .ok_or_else(|| {
            LogdError::Msg(t!("logd.err_cursor_file_missing", name = base).to_string())
        })?;

    // 序号为正表示更旧的文件, 对应的下标更小
    let (seq, offset) = unpack_cursor(c.0);
    let target = base_idx as i64 - seq as i64;
    if target < 0 || target >= files.len() as i64 {
        return Err(LogdError::Msg(
            t!("logd.err_invalid_log_cursor").to_string(),
        ));
    }
    Ok((target as usize, offset))
}

/// 正向读取一个日志文件, 把开始字节偏移位于 `[from, to)`
/// 且匹配过滤条件的日志交给 `f`. `f` 返回 `false` 时提前停止读取.
///
/// 先检查文件大小 (超过 4GB 上限则跳过), 再检查第 1 行版本标记
/// (与 jsonl 握手逻辑相同). 文件按行流式读取, 不一次性读入内存.
///
/// 文件超过 4GB, 版本标记无法识别, 或版本不一致时, 用 `warn!` 提示并跳过整个文件.
fn read_log_file(
    path: &Path,
    ulid: Ulid,
    unit: Option<&str>,
    from: u64,
    to: u64,
    f: Sink<'_>,
) -> Result<(), LogdError> {
    if !check_file_size(path)? {
        return Ok(());
    }

    let file = File::open(path).map_err(|e| {
        LogdError::Io(t!("logd.err_open", path = path.display(), err = e).to_string())
    })?;
    let mut reader = BufReader::new(file);
    let mut buf: Vec<u8> = Vec::new();
    // 下一行的起始字节偏移
    let mut pos: u64 = 0;
    // 当前行号 (从 1 开始, 第 1 行为版本标记)
    let mut line_no: u64 = 0;

    loop {
        buf.clear();
        let n = reader.read_until(b'\n', &mut buf).map_err(|e| {
            LogdError::Io(t!("logd.err_read", path = path.display(), err = e).to_string())
        })?;
        if n == 0 {
            // 文件结束
            break;
        }
        let start = pos;
        pos += n as u64;
        line_no += 1;

        let line = line_str(&buf, path)?;

        // 第 1 行是版本标记, 检查通过后才继续读取后续日志
        if line_no == 1 {
            if !check_marker_line(path, line) {
                return Ok(());
            }
            continue;
        }

        // 已到查询范围之外, 不必继续读取
        if start >= to {
            break;
        }
        if start < from || line.is_empty() {
            continue;
        }

        match parse_line(line, unit) {
            Ok(Some(m)) => {
                if !f(FileEntry {
                    ulid,
                    start,
                    end: pos,
                    m,
                }) {
                    break;
                }
            }
            Ok(None) => {}
            Err(e) => {
                // 损坏的行跳过, 不让单条坏数据影响整个查询. 行号从 2 开始,
                // 因为第 1 行是版本标记.
                warn!(
                    "{}",
                    t!(
                        "logd.invalid_log_json",
                        path = path.display(),
                        line = line_no,
                        err = e
                    )
                );
            }
        }
    }
    Ok(())
}

/// 反向读取一个日志文件, 把开始字节偏移小于 `before`
/// 且匹配过滤条件的日志交给 `f`. `f` 返回 `false` 时提前停止读取.
///
/// 从 `before` 位置向前按固定大小缓冲区逐行读取, 不从头扫描文件.
/// 文件超过 4GB, 版本标记无法识别, 或版本不一致时, 用 `warn!` 提示并跳过整个文件.
fn read_log_file_rev(
    path: &Path,
    ulid: Ulid,
    unit: Option<&str>,
    before: u64,
    f: Sink<'_>,
) -> Result<(), LogdError> {
    if !check_file_size(path)? {
        return Ok(());
    }

    let mut file = File::open(path).map_err(|e| {
        LogdError::Io(t!("logd.err_open", path = path.display(), err = e).to_string())
    })?;

    // 第 1 行是版本标记, 反向读取时会最后读到, 所以先单独检查
    if !check_marker(path, &mut file)? {
        return Ok(());
    }

    let len = file
        .metadata()
        .map_err(|e| {
            LogdError::Io(t!("logd.err_stat", path = path.display(), err = e).to_string())
        })?
        .len();
    let mut rev = RevLines::new(file, path, len.min(before))?;

    while let Some(l) = rev.next_line(path)? {
        // 第 1 行为版本标记, 已在上面检查
        if l.start == 0 {
            break;
        }
        if l.start >= before {
            continue;
        }

        let line = rev.line();
        if line.is_empty() {
            continue;
        }
        let line = std::str::from_utf8(line).map_err(|e| {
            LogdError::Io(t!("logd.err_read", path = path.display(), err = e).to_string())
        })?;

        match parse_line(line, unit) {
            Ok(Some(m)) => {
                if !f(FileEntry {
                    ulid,
                    start: l.start,
                    end: l.end,
                    m,
                }) {
                    break;
                }
            }
            Ok(None) => {}
            Err(e) => {
                warn!(
                    "{}",
                    t!(
                        "logd.invalid_log_json_offset",
                        path = path.display(),
                        offset = l.start,
                        err = e
                    )
                );
            }
        }
    }
    Ok(())
}

/// 检查日志文件大小, 超过 4GB 上限时用 `warn!` 提示并返回 `false`
fn check_file_size(path: &Path) -> Result<bool, LogdError> {
    let meta = fs::metadata(path).map_err(|e| {
        LogdError::Io(t!("logd.err_stat", path = path.display(), err = e).to_string())
    })?;
    if meta.len() > LOG_FILE_MAX_BYTE {
        warn!(
            "{}",
            t!(
                "logd.file_too_large",
                path = path.display(),
                bytes = LOG_FILE_MAX_BYTE
            )
        );
        return Ok(false);
    }
    Ok(true)
}

/// 检查日志文件第 1 行版本标记.
///
/// 文件为空或版本标记不可用时用 `warn!` 提示并返回 `false`.
fn check_marker(path: &Path, file: &mut File) -> Result<bool, LogdError> {
    let mut reader = BufReader::new(file);
    let mut buf: Vec<u8> = Vec::new();
    let n = reader.read_until(b'\n', &mut buf).map_err(|e| {
        LogdError::Io(t!("logd.err_read", path = path.display(), err = e).to_string())
    })?;
    if n == 0 {
        warn!("{}", t!("logd.no_version_marker", path = path.display()));
        return Ok(false);
    }
    let line = line_str(&buf, path)?;
    Ok(check_marker_line(path, line))
}

/// 检查版本标记行的内容, 不合法时用 `warn!` 提示并返回 `false`
fn check_marker_line(path: &Path, line: &str) -> bool {
    match decode_hello(line) {
        Ok(hello) => match check_version(&hello) {
            Ok(()) => true,
            Err(e) => {
                warn!(
                    "{}",
                    t!("logd.version_mismatch", path = path.display(), err = e)
                );
                false
            }
        },
        Err(e) => {
            warn!(
                "{}",
                t!(
                    "logd.unrecognized_version_marker",
                    path = path.display(),
                    err = e
                )
            );
            false
        }
    }
}

/// 去掉行尾的 `\n` / `\r`, 并把一行字节解码为 utf-8 文本
fn line_str<'a>(buf: &'a [u8], path: &Path) -> Result<&'a str, LogdError> {
    let mut end = buf.len();
    if end > 0 && buf[end - 1] == b'\n' {
        end -= 1;
    }
    if end > 0 && buf[end - 1] == b'\r' {
        end -= 1;
    }
    std::str::from_utf8(&buf[..end])
        .map_err(|e| LogdError::Io(t!("logd.err_read", path = path.display(), err = e).to_string()))
}

/// 解析一行日志并检查过滤条件.
///
/// 返回 `Ok(None)` 表示此行不满足过滤条件, 应跳过.
fn parse_line(line: &str, unit: Option<&str>) -> Result<Option<SdResLogI>, serde_json::Error> {
    match serde_json::from_str::<SdResLogI>(line) {
        Ok(m) => {
            if let Some(u) = unit {
                if m.unit.as_deref() != Some(u) {
                    return Ok(None);
                }
            }
            Ok(Some(m))
        }
        Err(e) => Err(e),
    }
}

/// 从文件末尾向前逐行读取 (固定大小缓冲区)
struct RevLines {
    /// 日志文件
    file: File,
    /// 已读入的字节, 对应文件 `[end - buf.len(), end)` 范围
    buf: Vec<u8>,
    /// 已读入字节的结束位置 (绝对偏移), 此位置 (若存在) 为当前行的行尾换行
    end: u64,
    /// `end` 位置是否为当前行的行尾换行
    has_nl: bool,
    /// 当前行的内容 (不含行尾换行)
    line: Vec<u8>,
}

/// 反向读取的一行
struct RevLine {
    /// 行起始字节偏移
    start: u64,
    /// 行结束字节偏移 (行尾换行之后)
    end: u64,
}

impl RevLines {
    /// 从 `len` 位置开始向前读取 (通常为文件长度或游标位置)
    fn new(mut file: File, path: &Path, len: u64) -> Result<Self, LogdError> {
        let mut end = len;
        let mut has_nl = false;
        if len > 0 {
            file.seek(SeekFrom::Start(len - 1))
                .map_err(|e| read_err(path, e))?;
            let mut b = [0u8; 1];
            file.read_exact(&mut b).map_err(|e| read_err(path, e))?;
            if b[0] == b'\n' {
                end = len - 1;
                has_nl = true;
            }
        }
        Ok(Self {
            file,
            buf: Vec::new(),
            end,
            has_nl,
            line: Vec::new(),
        })
    }

    /// 读取上一行, 返回 `None` 表示已到文件开头
    fn next_line(&mut self, path: &Path) -> Result<Option<RevLine>, LogdError> {
        loop {
            if self.buf.is_empty() && self.end > 0 {
                self.read_chunk(path)?;
            }

            match self.buf.iter().rposition(|&b| b == b'\n') {
                Some(i) => {
                    let buf_start = self.end - self.buf.len() as u64;
                    let nl = buf_start + i as u64;
                    let end = self.end + u64::from(self.has_nl);

                    self.line.clear();
                    self.line.extend_from_slice(&self.buf[i + 1..]);
                    self.buf.truncate(i);
                    self.end = nl;
                    // 当前位置是换行, 即上一行的行尾
                    self.has_nl = true;

                    // 文件 (剩余部分) 以换行结尾时没有内容可读
                    if self.line.is_empty() {
                        continue;
                    }
                    trim_cr(&mut self.line);
                    return Ok(Some(RevLine { start: nl + 1, end }));
                }
                None => {
                    let buf_start = self.end - self.buf.len() as u64;
                    if buf_start > 0 {
                        self.read_chunk(path)?;
                        continue;
                    }

                    // 已到文件开头, 剩余内容为第 1 行
                    let end = self.end + u64::from(self.has_nl);
                    self.line.clear();
                    self.line.append(&mut self.buf);
                    self.end = 0;
                    self.has_nl = false;
                    if self.line.is_empty() {
                        return Ok(None);
                    }
                    trim_cr(&mut self.line);
                    return Ok(Some(RevLine { start: 0, end }));
                }
            }
        }
    }

    /// 当前行的内容 (不含行尾换行)
    fn line(&self) -> &[u8] {
        &self.line
    }

    /// 在已读入数据的前面再读入一块数据 (缓冲区仍以 `end` 为结束位置)
    fn read_chunk(&mut self, path: &Path) -> Result<(), LogdError> {
        let buf_start = self.end - self.buf.len() as u64;
        let start = buf_start.saturating_sub(REV_BUF_BYTE as u64);
        let n = (buf_start - start) as usize;
        let mut chunk = vec![0u8; n];
        self.file
            .seek(SeekFrom::Start(start))
            .map_err(|e| read_err(path, e))?;
        self.file
            .read_exact(&mut chunk)
            .map_err(|e| read_err(path, e))?;
        chunk.extend_from_slice(&self.buf);
        self.buf = chunk;
        Ok(())
    }
}

/// 构造日志文件读取错误
fn read_err(path: &Path, e: std::io::Error) -> LogdError {
    LogdError::Io(t!("logd.err_read", path = path.display(), err = e).to_string())
}

/// 去掉行尾的回车符 (兼容 `\r\n` 换行)
fn trim_cr(line: &mut Vec<u8>) {
    if line.last() == Some(&b'\r') {
        line.pop();
    }
}

#[cfg(test)]
mod test;
