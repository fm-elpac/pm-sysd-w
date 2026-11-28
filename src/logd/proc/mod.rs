//! 进程 stdout/stderr 采集.

use log::warn;
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, BufReader},
    sync::mpsc,
};

use crate::pa::TextDecoder;

use super::i::{LEVEL_ERROR, LEVEL_STDERR, LEVEL_STDOUT, LogSrc, LogUnitSender};

/// 进程日志采集句柄.
///
/// 内部的采集 task 持有专用 [`LogSrc`] (src 为 `pid-XXX`), 并把 stdout/stderr
/// 按行写入对应 level. 由于同一时间 pid 不会重复, LogSrc 也不会重复.
///
/// stdout/stderr 读任务只把日志内容发送给采集 task.
pub struct LogProc {
    /// 采集 task 的消息发送端 (各读任务另外持有副本).
    ///
    /// 持有发送端即可让采集 task 与 [`LogSrc`] 存活, 直到本句柄与各读任务结束.
    _tx: mpsc::Sender<ProcMsg>,
}

impl LogProc {
    /// 创建 LogProc (只能由 [`LogUnitSender::proc`] 调用).
    ///
    /// `pid` 只用于生成 src (`pid-XXX`), 由本模块处理.
    /// `line_byte` 为单条日志最大长度 (超长拆分).
    /// `stdout` / `stderr` 分别为进程的 stdout / stderr 读端 (可为空).
    pub(super) async fn new<O, E>(
        sender: LogUnitSender,
        line_byte: usize,
        pid: u32,
        stdout: Option<O>,
        stderr: Option<E>,
    ) -> LogProc
    where
        O: AsyncRead + Unpin + Send + 'static,
        E: AsyncRead + Unpin + Send + 'static,
    {
        let src = sender.src(&format!("pid-{}", pid)).await;
        let name = src.name().to_string();
        let (tx, rx) = mpsc::channel(sender.channel_capacity_n);

        tokio::spawn(proc_worker(rx, src));

        if let Some(out) = stdout {
            spawn_reader(tx.clone(), name.clone(), LEVEL_STDOUT, line_byte, out);
        }
        if let Some(err) = stderr {
            spawn_reader(tx.clone(), name, LEVEL_STDERR, line_byte, err);
        }

        LogProc { _tx: tx }
    }
}

/// 读任务发给采集 task 的一条日志
struct ProcMsg {
    /// 日志级别
    level: &'static str,
    /// 日志内容 (已解码)
    msg: String,
}

/// 采集 task: 独占持有 [`LogSrc`], 把读任务发来的日志顺序写入
async fn proc_worker(mut rx: mpsc::Receiver<ProcMsg>, src: LogSrc) {
    while let Some(m) = rx.recv().await {
        src.log(m.level, &m.msg).await;
    }
}

/// 启动后台任务: 按行读取进程的 stdout/stderr, 发送给采集 task
fn spawn_reader<R>(
    tx: mpsc::Sender<ProcMsg>,
    name: String,
    level: &'static str,
    line_byte: usize,
    reader: R,
) where
    R: AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut reader = BufReader::new(reader);
        let mut decoder = TextDecoder::new();
        loop {
            let (mut buf, ended) = match read_log_chunk(&mut reader, line_byte).await {
                // 读到 EOF: 管道关闭 (进程退出), 结束本任务
                Ok(Some(v)) => v,
                Ok(None) => break,
                Err(e) => {
                    warn!(
                        "{}",
                        t!("logd.proc_read", name = name, level = level, err = e)
                    );
                    break;
                }
            };
            if ended {
                // 去掉行尾换行符 (Windows `\r\n` / Unix `\n`)
                while buf.last() == Some(&b'\r') {
                    buf.pop();
                }
            }

            let msg = match decoder.decode(&buf) {
                Ok(s) => s,
                // 解码失败 (Windows ACP 模式失败): 换成一条 error 日志
                Err(_) => {
                    let msg = t!("logd.err_utf8_decode_error", level = level).to_string();
                    if !send_log(&tx, LEVEL_ERROR, msg).await {
                        return;
                    }
                    continue;
                }
            };

            // 完整行 (含空行) 或非空解码结果才写入日志
            if (ended || !msg.is_empty()) && !send_log(&tx, level, msg).await {
                return;
            }
        }

        // EOF: 解码器内部可能残留未构成完整字符的字节
        match decoder.finish() {
            Ok(s) => {
                if !s.is_empty() {
                    // 采集 task 已停止时丢弃残留内容
                    send_log(&tx, level, s).await;
                }
            }
            Err(_) => {
                let msg = t!("logd.err_utf8_decode_error", level = level).to_string();
                // 采集 task 已停止时丢弃错误日志
                send_log(&tx, LEVEL_ERROR, msg).await;
            }
        }
    });
}

/// 向采集 task 发送一条日志, 返回采集 task 是否仍在接收
async fn send_log(tx: &mpsc::Sender<ProcMsg>, level: &'static str, msg: String) -> bool {
    tx.send(ProcMsg { level, msg }).await.is_ok()
}

/// 从 subprocess 输出中读取一段日志内容.
///
/// 最多读取 `max` 字节: 到换行符为止, 或填满 `max` 字节 (超长行拆成多段).
/// 返回 `(内容, 是否以换行结束)`. EOF 时返回 `None`.
pub(super) async fn read_log_chunk<R>(
    reader: &mut R,
    max: usize,
) -> std::io::Result<Option<(Vec<u8>, bool)>>
where
    R: AsyncBufRead + Unpin,
{
    let mut buf: Vec<u8> = Vec::with_capacity(max);
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            // EOF: 残留内容作为最后一段
            return Ok(Some((buf, false)));
        }

        let rem = max - buf.len();
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            if pos <= rem {
                buf.extend_from_slice(&available[..pos]);
                reader.consume(pos + 1);
                return Ok(Some((buf, true)));
            }
            // 换行在剩余容量之后: 先填满一段, 下一段再处理换行
            buf.extend_from_slice(&available[..rem]);
            reader.consume(rem);
            return Ok(Some((buf, false)));
        }

        let take = available.len().min(rem);
        buf.extend_from_slice(&available[..take]);
        reader.consume(take);
        if buf.len() == max {
            return Ok(Some((buf, false)));
        }
    }
}

#[cfg(test)]
mod test;
