//! 日志文件模式 (替代日志数据库).
//!
//! 配置 `[env] SYSD_LOG_FILE_DIR` 后启用: 不再使用 sqlite 日志数据库, 日志数据
//! 写入此目录下的多个 JSONL 文件. 每个文件名为 `ULID.log`, 其中 ULID 使用
//! [`ulid`](https://crates.io/crates/ulid) 生成, 自带创建时间戳.
//!
//! 文件格式为 JSONL (单行 JSON, `\n` 换行):
//!
//! - 第 1 行为版本标记, 内容与 [`Hello`] 相同.
//! - 后续每行为一条日志数据, 内容与 [`SdResLogI`] 相同.
//!
//! [`LogFileW`] 是日志写入线程句柄, 工作方式类似 `db::log_w::DbLogW`,
//! 通过日志批发线程取货并写入文件. 查询见 [`LogFileQuery`].

use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::Duration,
};

use chrono::DateTime;
use log::{debug, error, info};
use tokio::sync::watch;
use ulid::{ULID_LEN, Ulid};

use crate::{
    conf::limit::SysdLimit,
    jsonl::{Hello, SdResLogClean, SdResLogI, encode_hello},
    logd::{BatchIn, BatchOut, LogBatch, LogdConf, LogdError, warn_rate_limited},
};

mod query;

pub use query::LogFileQuery;

/// 单个日志文件最大字节数 (4 GiB, 对应 32 bit 字节寻址上限)
pub const LOG_FILE_MAX_BYTE: u64 = 4 * 1024 * 1024 * 1024;

/// 日志文件写入线程句柄
#[derive(Clone)]
pub struct LogFileW {
    /// 日志写入线程消息通道 (发送 `BatchOut::Exit` 命令)
    tx: mpsc::Sender<Vec<BatchOut>>,
}

impl LogFileW {
    /// 创建日志文件目录, 打开首个 `ULID.log`, 并启动日志文件写入线程.
    ///
    /// `batch` 为日志批发线程句柄, 告诉日志写入线程去哪里取货.
    /// `conf` 为运行时配置接收端, 每次写入时读取单个日志文件最大字节数.
    pub fn spawn(
        dir: &str,
        batch: LogBatch,
        limit: &SysdLimit,
        conf: watch::Receiver<LogdConf>,
    ) -> Result<Self, LogdError> {
        let dir = PathBuf::from(dir);
        fs::create_dir_all(&dir).map_err(|e| {
            LogdError::Io(t!("logd.err_create_dir", path = dir.display(), err = e).to_string())
        })?;

        let writer = FileWriter::open_new(&dir, limit.log_pending_byte, conf)?;

        let (tx, rx) = mpsc::channel::<Vec<BatchOut>>();
        let log_line_byte = limit.log_line_byte;
        let warn_interval_min = limit.warn_interval_min;

        let tx_w = tx.clone();
        thread::Builder::new()
            .name("pm-sysd-w-log-file".to_string())
            .spawn(move || {
                log_file_writer(writer, batch, tx_w, rx, log_line_byte, warn_interval_min)
            })
            .map_err(|e| LogdError::Msg(t!("logd.err_spawn_writer", err = e).to_string()))?;

        Ok(Self { tx })
    }

    /// 请求日志文件写入线程退出 (非阻塞, 不等待处理完成)
    pub fn exit(&self) -> Result<(), LogdError> {
        self.tx
            .send(vec![BatchOut::Exit])
            .map_err(|_| LogdError::Msg(t!("logd.err_writer_stopped").to_string()))
    }
}

/// 日志文件写入线程主循环.
///
/// 与 `db::log_w` 的写入线程主循环一致: 从日志批发线程取货,
/// 处理日志 / flush / clean 命令, 处理完再请求下一批货.
fn log_file_writer(
    mut writer: FileWriter,
    batch: LogBatch,
    tx: mpsc::Sender<Vec<BatchOut>>,
    rx: mpsc::Receiver<Vec<BatchOut>>,
    log_line_byte: usize,
    warn_interval_min: Duration,
) {
    // 启动后先请求第一批货
    if let Err(e) = batch.send(BatchIn::Get(tx.clone())) {
        error!("{}", t!("logd.err_writer_send_first_get", err = e));
        return;
    }

    while let Ok(cmds) = rx.recv() {
        let mut exit = false;
        for cmd in cmds {
            match cmd {
                BatchOut::Log(logs) => {
                    // 防御性检查: 正常情况下发送方已拆分, 不应出现超长日志
                    let mut valid = Vec::with_capacity(logs.len());
                    for m in logs {
                        if m.msg.len() > log_line_byte {
                            warn_rate_limited(
                                "log-over-long",
                                &t!("logd.writer_drop_overlong"),
                                warn_interval_min,
                            );
                            continue;
                        }
                        valid.push(m);
                    }

                    if !valid.is_empty() {
                        if let Err(e) = writer.append_batch(&valid) {
                            error!("{}", t!("logd.err_write", err = e));
                        }
                    }
                }
                BatchOut::Clean(cmd) => {
                    let result = writer
                        .clean(&cmd.before, cmd.total_byte)
                        .map_err(|e| e.to_string());
                    match &result {
                        Ok(r) => {
                            if r.cleaned_byte > 0 {
                                info!(
                                    "{}",
                                    t!("logd.cleanup_deleted_bytes", bytes = r.cleaned_byte)
                                );
                            }
                        }
                        Err(e) => error!("{}", t!("logd.err_cleanup_error", err = e)),
                    }
                    // 请求方可能已取消等待, 此时 receiver 已丢弃, 忽略发送失败
                    let _ = cmd.reply.send(result);
                }
                BatchOut::Flush(ack) => {
                    if let Err(e) = writer.flush() {
                        error!("{}", t!("logd.err_flush", err = e));
                    }
                    // 请求方可能已取消等待, 此时 receiver 已丢弃, 忽略发送失败
                    let _ = ack.send(());
                }
                BatchOut::Exit => {
                    exit = true;
                }
            }
        }
        if exit {
            return;
        }

        // 处理完成, 请求下一批货
        if let Err(e) = batch.send(BatchIn::Get(tx.clone())) {
            error!("{}", t!("logd.err_writer_send_get", err = e));
            return;
        }
    }
}

/// 当前正在写入的日志文件
struct FileWriter {
    /// 日志文件目录
    dir: PathBuf,
    /// 当前日志文件 (BufWriter 缓冲, 缓冲容量同 `SYSD_LIMIT_LOG_PENDING_BYTE`)
    file: BufWriter<File>,
    /// 当前日志文件名 (`ULID.log`)
    name: String,
    /// BufWriter 缓冲容量 (字节), 换新文件时复用
    buf_capacity: usize,
    /// 运行时配置 (每次写入时读取单个日志文件最大字节数)
    conf: watch::Receiver<LogdConf>,
    /// 当前文件已写入字节数 (含版本标记行)
    written: u64,
}

impl FileWriter {
    /// 以追加模式创建新的 `ULID.log`, 写入版本标记并 flush.
    ///
    /// `buf_capacity` 为 BufWriter 缓冲容量, 取值同 `SYSD_LIMIT_LOG_PENDING_BYTE`.
    /// `conf` 为运行时配置接收端, 单文件最大字节数由它提供.
    fn open_new(
        dir: &Path,
        buf_capacity: usize,
        conf: watch::Receiver<LogdConf>,
    ) -> Result<Self, LogdError> {
        let id = Ulid::generate().to_string();
        let name = format!("{}.log", id);
        let path = dir.join(&name);

        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| {
                LogdError::Io(
                    t!("logd.err_open_append", path = path.display(), err = e).to_string(),
                )
            })?;
        let mut file = BufWriter::with_capacity(buf_capacity, file);

        let hello = Hello::new();
        let line = encode_hello(&hello)
            .map_err(|e| LogdError::Msg(t!("logd.err_hello_encode", err = e).to_string()))?;
        file.write_all(line.as_bytes()).map_err(|e| {
            LogdError::Io(t!("logd.err_write_path", path = path.display(), err = e).to_string())
        })?;
        file.write_all(b"\n").map_err(|e| {
            LogdError::Io(t!("logd.err_write_path", path = path.display(), err = e).to_string())
        })?;
        file.flush().map_err(|e| {
            LogdError::Io(t!("logd.err_flush_path", path = path.display(), err = e).to_string())
        })?;

        Ok(Self {
            dir: dir.to_path_buf(),
            file,
            name,
            buf_capacity,
            conf,
            written: line.len() as u64 + 1,
        })
    }

    /// 批量追加多条日志 (JSONL, `\n` 换行)
    fn append_batch(&mut self, logs: &[SdResLogI]) -> Result<(), LogdError> {
        // 每批读取一次运行时配置, 配置更新后立即按新上限换新文件
        let max_byte = self.conf.borrow().log_file_byte;
        for m in logs {
            let line = serde_json::to_string(m)
                .map_err(|e| LogdError::Msg(t!("logd.err_encode", err = e).to_string()))?;
            // 本条写入后文件大小将超过上限, 先关闭当前文件并换新文件
            let line_byte = line.len() as u64 + 1;
            if self.written + line_byte > max_byte {
                self.rotate()?;
            }
            self.file.write_all(line.as_bytes()).map_err(|e| {
                LogdError::Io(t!("logd.err_write_path", path = self.name, err = e).to_string())
            })?;
            self.file.write_all(b"\n").map_err(|e| {
                LogdError::Io(t!("logd.err_write_path", path = self.name, err = e).to_string())
            })?;
            self.written += line_byte;
        }
        Ok(())
    }

    /// flush 当前日志文件
    fn flush(&mut self) -> Result<(), LogdError> {
        self.file.flush().map_err(|e| {
            LogdError::Io(t!("logd.err_flush_path", path = self.name, err = e).to_string())
        })
    }

    /// 关闭当前文件并创建新文件 (分段存储), 不删除旧文件.
    ///
    /// 供 clean 命令与单文件达到大小上限时换新使用.
    fn rotate(&mut self) -> Result<(), LogdError> {
        if let Err(e) = self.flush() {
            error!("{}", t!("logd.err_rotate_flush", err = e));
        }
        let new = Self::open_new(&self.dir, self.buf_capacity, self.conf.clone())?;
        self.file = new.file;
        self.name = new.name;
        self.written = new.written;
        Ok(())
    }

    /// 执行 clean 命令: 关闭当前文件并创建新文件, 然后删除过期文件
    fn clean(&mut self, before: &str, total_byte: u64) -> Result<SdResLogClean, LogdError> {
        let before_ms = parse_before_ms(before)?;

        // 每次 clean 都更换当前日志文件 (分段存储)
        self.rotate()?;

        let before_byte = files_total_size(&list_log_files(&self.dir)?)?;
        clean_old_files(&self.dir, &self.name, before_ms, total_byte)?;
        let retained_byte = files_total_size(&list_log_files(&self.dir)?)?;

        Ok(SdResLogClean {
            cleaned_count: None,
            retained_count: None,
            cleaned_byte: before_byte.saturating_sub(retained_byte),
            retained_byte,
        })
    }
}

/// 把 clean 命令中的 ISO 8601 时间解析为毫秒时间戳
fn parse_before_ms(before: &str) -> Result<i64, LogdError> {
    DateTime::parse_from_rfc3339(before)
        .map(|dt| dt.timestamp_millis())
        .map_err(|e| {
            LogdError::Msg(t!("logd.err_invalid_cleanup_time", time = before, err = e).to_string())
        })
}

/// 计算日志文件列表的总字节数
fn files_total_size(files: &[(Ulid, PathBuf)]) -> Result<u64, LogdError> {
    let mut total = 0u64;
    for (_, path) in files {
        let size = fs::metadata(path).map_err(|e| {
            LogdError::Io(t!("logd.err_stat", path = path.display(), err = e).to_string())
        })?;
        total += size.len();
    }
    Ok(total)
}

/// 统计日志文件目录中所有日志文件的总字节数.
///
/// 只统计文件名符合 `ULID.log` 的日志文件, 其他文件忽略.
pub fn total_size(dir: &str) -> Result<u64, LogdError> {
    let files = list_log_files(Path::new(dir))?;
    files_total_size(&files)
}

/// 删除目录中时间戳早于 `before_ms` 的旧日志文件.
///
/// 保留规则:
///
/// - 始终保留当前文件 (正在写入的文件).
/// - 至少保留 2 个最新的 `ULID.log` 文件 (按 ULID 时间戳判断).
///
/// 除按时间清理外, 还会检查所有日志文件总大小, 超过 `total_byte` 时按 ULID
/// 时间戳从旧到新继续删除, 直到总大小不再超限或只剩保留文件.
fn clean_old_files(
    dir: &Path,
    current: &str,
    before_ms: i64,
    total_byte: u64,
) -> Result<u64, LogdError> {
    let files = list_log_files(dir)?;

    // 至少保留 2 个最新文件 (列表已按 ULID 升序)
    let mut protected: HashSet<Ulid> = files.iter().rev().take(2).map(|(u, _)| *u).collect();

    // 当前文件也应保留. 当前文件名由 ULID 生成, 解析失败时按不保护处理
    // (此时它通常已包含在上面 2 个最新文件里).
    if let Some(stem) = current.strip_suffix(".log") {
        if let Ok(u) = Ulid::from_string(stem) {
            protected.insert(u);
        }
    }

    let is_protected = |u: &Ulid| protected.contains(u);

    let mut deleted = 0u64;

    // 先按清理时间删除旧文件
    for (u, path) in &files {
        if is_protected(u) {
            continue;
        }
        if (u.timestamp_ms() as i64) < before_ms {
            remove_file(path)?;
            deleted += 1;
        }
    }

    // 再检查剩余文件总大小, 超限时优先删除更旧的文件
    let remaining = list_log_files(dir)?;
    let mut total = files_total_size(&remaining)?;

    if total > total_byte {
        for (u, path) in &remaining {
            if total <= total_byte {
                break;
            }
            if is_protected(u) {
                continue;
            }
            let size = fs::metadata(path).map_err(|e| {
                LogdError::Io(t!("logd.err_stat", path = path.display(), err = e).to_string())
            })?;
            remove_file(path)?;
            total = total.saturating_sub(size.len());
            deleted += 1;
        }
    }

    Ok(deleted)
}

/// 删除单个日志文件, 统一错误处理
fn remove_file(path: &Path) -> Result<(), LogdError> {
    fs::remove_file(path).map_err(|e| {
        LogdError::Io(t!("logd.err_remove", path = path.display(), err = e).to_string())
    })
}

/// 列出目录中所有文件名符合 `ULID.log` 的日志文件, 按 ULID 升序排列
fn list_log_files(dir: &Path) -> Result<Vec<(Ulid, PathBuf)>, LogdError> {
    let mut out = Vec::new();
    let rd = fs::read_dir(dir).map_err(|e| {
        LogdError::Io(t!("logd.err_read_dir", path = dir.display(), err = e).to_string())
    })?;

    for entry in rd {
        let entry =
            entry.map_err(|e| LogdError::Io(t!("logd.err_read_dir_entry", err = e).to_string()))?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Some(stem) = name.strip_suffix(".log") else {
            debug!("{}", t!("logd.ignore_log_file", name = name));
            continue;
        };
        if stem.len() != ULID_LEN {
            debug!("{}", t!("logd.ignore_log_file", name = name));
            continue;
        }
        // 文件名不满足 ULID 格式的文件不属于日志文件, 忽略
        match Ulid::from_string(stem) {
            Ok(u) => out.push((u, entry.path())),
            Err(_) => {
                debug!("{}", t!("logd.ignore_log_file", name = name));
            }
        }
    }

    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

#[cfg(test)]
mod test;
