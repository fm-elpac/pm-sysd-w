//! 日志查询服务端: pm-sysd-init 处理 `SdReqLogRO` 请求 (pm-sysd-init 使用).
//!
//! pm-sysd-init 不读取日志数据. 只读管道 (`--system` 的 `_ro` 管道)
//! 的日志查询由本模块启动 `pm-sysd-log --query` 进程, 并通过 stdin/stdout
//! JSONL 协议转发查询请求 (代理查询). 普通连接 (非只读) 仍只返回日志数据位置.
//!
//! 读取日志数据的代码见 `client` 模块, `--query` 进程逻辑见 `cli::log`.

use std::{
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use log::error;
use tokio::{
    io::{AsyncReadExt, BufReader},
    process::{ChildStdin, ChildStdout},
    sync::{mpsc, oneshot},
    time::{sleep, timeout},
};

use crate::{
    conf::limit::SysdLimit,
    jsonl::{
        SdReq, SdReqLogRO, SdReqSysd, SdRes, SdResErr, SdResLog, SdResLogDataInfo, SdResLogPage,
        decode_frame, encode_frame,
    },
    pa::{NativeProc, PaError, SpawnOptions, recv_line, send_line},
    sysd::send_reply,
};

use super::{ENV_LOG_DB_PATH, ENV_LOG_FILE_DIR};

/// `--query` 进程空闲超时: 空闲超过此时间后, init 发送 Exit 并等待其退出
const QUERY_IDLE_TIMEOUT: Duration = Duration::from_secs(10);

/// 发给查询 task 的消息
enum M {
    /// 一条查询请求, 回执为 [`SdRes`].
    ///
    /// `ro` 表示请求来源是否为只读管道, `exiting` 表示 init 是否正在退出.
    /// `busy` 表示本次请求是否占用了查询串行标记, 处理完成后需要复位.
    Req {
        cmd: SdReqLogRO,
        ro: bool,
        exiting: bool,
        reply: oneshot::Sender<SdRes>,
        busy: bool,
    },
    /// 请求退出: 终止正在运行的 `--query` 进程.
    Exit(oneshot::Sender<()>),
}

/// 发给 `--query` 进程 actor 的命令
enum ProcCmd {
    /// 处理一条查询请求.
    ///
    /// `busy` 用于处理完成后复位查询串行标记.
    Query(SdReqLogRO, oneshot::Sender<SdRes>, Arc<AtomicBool>),
}

/// 日志查询句柄
#[derive(Clone)]
pub struct LogQuery {
    /// 查询 task 的发送端
    tx: mpsc::Sender<M>,
    /// 查询串行标记: 只读代理查询一次只处理一个, 忙时直接返回错误
    busy: Arc<AtomicBool>,
    /// 单次查询超时 (`Duration::ZERO` 表示不超时).
    ///
    /// 每条查询开始时读取一次, 因此运行时更新只影响之后的查询.
    timeout: Arc<RwLock<Duration>>,
}

impl LogQuery {
    /// 初始化/启动查询 task, 返回句柄.
    ///
    /// `di` 为返回给非只读查询方的日志数据位置, `limit` 为防御限制配置,
    /// `timeout` 为单次查询超时 (`Duration::ZERO` 表示不超时).
    pub fn spawn(di: SdResLogDataInfo, limit: &SysdLimit, timeout: Duration) -> Self {
        Self::spawn_with(di, limit, timeout, Arc::new(query_cmd))
    }

    /// 测试用: 使用自定义 `--query` 启动命令
    fn spawn_with(
        di: SdResLogDataInfo,
        limit: &SysdLimit,
        timeout: Duration,
        cmd_fn: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
    ) -> Self {
        let (tx, rx) = mpsc::channel(limit.channel_capacity_n);
        let busy = Arc::new(AtomicBool::new(false));
        let timeout = Arc::new(RwLock::new(timeout));
        tokio::spawn(query_worker(
            rx,
            di,
            limit.clone(),
            cmd_fn,
            busy.clone(),
            timeout.clone(),
        ));

        Self { tx, busy, timeout }
    }

    /// 更新单次查询超时 (`Duration::ZERO` 表示不超时).
    ///
    /// 正在进行的查询使用旧值, 下一次查询使用新值.
    pub fn set_timeout(&self, timeout: Duration) {
        *self.timeout.write().expect("query timeout lock poisoned") = timeout;
    }

    /// 无阻塞发送一条查询请求 (只等待投递完成, 不等待处理完成).
    ///
    /// `ro` 表示请求来源是否为只读管道, `exiting` 表示 init 是否正在退出.
    pub async fn send(
        &self,
        cmd: SdReqLogRO,
        ro: bool,
        exiting: bool,
        reply: oneshot::Sender<SdRes>,
    ) -> Result<(), mpsc::error::SendError<SdReqLogRO>> {
        // 只读代理查询一次只处理一个. 正在退出时跳过串行标记,
        // 仍把请求交给 worker, 由 worker 拒绝并终止进程.
        let busy = ro && !exiting;
        if busy
            && self
                .busy
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
        {
            send_reply(
                reply,
                SdRes::Err(SdResErr::M(t!("logd.err_query_busy").to_string())),
            );
            return Ok(());
        }

        let msg = M::Req {
            cmd,
            ro,
            exiting,
            reply,
            busy,
        };
        if let Err(e) = self.tx.send(msg).await {
            if busy {
                self.busy.store(false, Ordering::SeqCst);
            }
            let cmd = match e.0 {
                M::Req { cmd, .. } => cmd,
                M::Exit(_) => unreachable!("LogQuery::send never sends exit"),
            };
            return Err(mpsc::error::SendError(cmd));
        }
        Ok(())
    }

    /// 请求查询 task 退出, 并终止正在运行的 `--query` 进程
    pub async fn exit(&self) {
        let (tx, rx) = oneshot::channel();
        if self.tx.send(M::Exit(tx)).await.is_ok() {
            let _ = rx.await;
        }
    }
}

/// 查询 task: 逐条处理日志查询请求, 并管理 `--query` 进程 actor
async fn query_worker(
    mut rx: mpsc::Receiver<M>,
    di: SdResLogDataInfo,
    limit: SysdLimit,
    cmd_fn: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
    busy: Arc<AtomicBool>,
    timeout: Arc<RwLock<Duration>>,
) {
    let mut proc_tx: Option<mpsc::Sender<ProcCmd>> = None;
    let mut proc_task: Option<tokio::task::JoinHandle<()>> = None;

    while let Some(m) = rx.recv().await {
        match m {
            M::Req {
                cmd,
                ro,
                exiting,
                reply,
                busy: acquired,
            } => {
                if !ro {
                    send_reply(reply, log_ro(&di, &cmd));
                    continue;
                }

                if exiting {
                    kill_proc(&mut proc_tx, &mut proc_task).await;
                    send_reply(
                        reply,
                        SdRes::Err(SdResErr::M(
                            t!("sysd.err_exiting", name = "sysd").to_string(),
                        )),
                    );
                    continue;
                }

                ensure_proc(
                    &mut proc_tx,
                    &mut proc_task,
                    di.clone(),
                    limit.clone(),
                    cmd_fn.clone(),
                    timeout.clone(),
                );

                let Some(tx) = &proc_tx else {
                    // ensure_proc 失败时, proc_tx 仍为 None, 直接返回错误并复位标记
                    if acquired {
                        busy.store(false, Ordering::SeqCst);
                    }
                    send_reply(
                        reply,
                        SdRes::Err(SdResErr::M(t!("logd.err_query_stopped").to_string())),
                    );
                    continue;
                };

                if let Err(e) = tx.send(ProcCmd::Query(cmd, reply, busy.clone())).await {
                    kill_proc(&mut proc_tx, &mut proc_task).await;
                    if acquired {
                        busy.store(false, Ordering::SeqCst);
                    }
                    let reply = match e.0 {
                        ProcCmd::Query(_, reply, _) => reply,
                    };
                    send_reply(
                        reply,
                        SdRes::Err(SdResErr::M(t!("logd.err_query_stopped").to_string())),
                    );
                }
            }
            M::Exit(ack) => {
                kill_proc(&mut proc_tx, &mut proc_task).await;
                let _ = ack.send(());
                return;
            }
        }
    }

    // 查询 task 意外退出时, 确保进程 actor 被终止
    kill_proc(&mut proc_tx, &mut proc_task).await;
}

/// 启动 `--query` 进程 actor (若尚未启动)
fn ensure_proc(
    proc_tx: &mut Option<mpsc::Sender<ProcCmd>>,
    proc_task: &mut Option<tokio::task::JoinHandle<()>>,
    di: SdResLogDataInfo,
    limit: SysdLimit,
    cmd: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
    timeout: Arc<RwLock<Duration>>,
) {
    if proc_task.is_some() {
        return;
    }

    let (tx, rx) = mpsc::channel(1);
    let task = tokio::spawn(proc_actor(rx, di, limit, cmd, timeout));
    *proc_tx = Some(tx);
    *proc_task = Some(task);
}

/// 终止 `--query` 进程 actor, 并清空相关句柄
async fn kill_proc(
    proc_tx: &mut Option<mpsc::Sender<ProcCmd>>,
    proc_task: &mut Option<tokio::task::JoinHandle<()>>,
) {
    *proc_tx = None;
    if let Some(task) = proc_task.take() {
        task.abort();
        // 等待 abort 完成, 确保进程被 Drop (kill_on_drop 会终止进程)
        let _ = task.await;
    }
}

/// `--query` 进程 actor: 拥有进程, 串行处理查询并实现空闲退出
async fn proc_actor(
    mut rx: mpsc::Receiver<ProcCmd>,
    di: SdResLogDataInfo,
    limit: SysdLimit,
    cmd: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
    timeout: Arc<RwLock<Duration>>,
) {
    let mut proc: Option<QueryProc> = None;

    loop {
        let next = if proc.is_some() {
            tokio::select! {
                c = rx.recv() => c,
                _ = sleep(QUERY_IDLE_TIMEOUT) => {
                    exit_proc(&mut proc, &limit).await;
                    continue;
                }
            }
        } else {
            rx.recv().await
        };

        match next {
            Some(ProcCmd::Query(req, reply, busy)) => {
                if proc.is_none() {
                    match QueryProc::spawn(cmd(), &di) {
                        Ok(p) => proc = Some(p),
                        Err(e) => {
                            send_reply(reply, SdRes::Err(SdResErr::M(e.to_string())));
                            busy.store(false, Ordering::SeqCst);
                            continue;
                        }
                    }
                }

                // 每条查询开始时读取一次超时值: 运行中的查询不受 daemon-reload 影响
                let query_timeout = *timeout.read().expect("query timeout lock poisoned");
                let res = process_query(&mut proc, &req, &limit, query_timeout).await;
                busy.store(false, Ordering::SeqCst);
                send_reply(reply, res);
            }
            None => {
                // 主 worker 已退出
                exit_proc(&mut proc, &limit).await;
                return;
            }
        }
    }
}

/// 处理一条查询请求: 发送到 `--query` 并等待响应
async fn process_query(
    proc: &mut Option<QueryProc>,
    req: &SdReqLogRO,
    limit: &SysdLimit,
    query_timeout: Duration,
) -> SdRes {
    if proc.is_none() {
        return SdRes::Err(SdResErr::M(t!("logd.err_query_stopped").to_string()));
    }

    let exchange = query_roundtrip(proc, req, limit);
    let res = if query_timeout.is_zero() {
        exchange.await
    } else {
        match timeout(query_timeout, exchange).await {
            Ok(r) => r,
            Err(_) => {
                // 查询超时: 强制终止进程, 下次查询会重新启动新的 `--query`
                abort_proc(proc, limit).await;
                return SdRes::Err(SdResErr::M(
                    t!("logd.err_query_timeout", ms = query_timeout.as_millis()).to_string(),
                ));
            }
        }
    };

    match res {
        Ok(line) => match decode_frame::<SdRes>(&line) {
            Ok(res) => res,
            Err(e) => {
                exit_proc(proc, limit).await;
                SdRes::Err(SdResErr::M(e.to_string()))
            }
        },
        Err(e) => {
            exit_proc(proc, limit).await;
            SdRes::Err(SdResErr::M(e.to_string()))
        }
    }
}

/// 向 `--query` 进程发送一条查询, 并读取响应行
async fn query_roundtrip(
    proc: &mut Option<QueryProc>,
    req: &SdReqLogRO,
    limit: &SysdLimit,
) -> Result<String, PaError> {
    let Some(p) = proc.as_mut() else {
        return Err(PaError::Msg(t!("logd.err_query_stopped").to_string()));
    };

    let frame =
        encode_frame(&SdReq::LogRO(req.clone())).map_err(|e| PaError::Msg(e.to_string()))?;
    send_line(&mut p.stdin, &frame, limit.ipc_send_timeout).await?;
    recv_line(&mut p.stdout, limit.ipc_recv_timeout, limit.ipc_m_byte).await
}

/// 查询超时: 强制终止 `--query` 进程, 不等待优雅退出
async fn abort_proc(proc: &mut Option<QueryProc>, limit: &SysdLimit) {
    let Some(mut p) = proc.take() else {
        return;
    };

    let abort = async {
        // 进程可能已自行退出, 终止与回收失败只记录日志
        if let Err(e) = p.child.kill().await {
            error!("{}", t!("logd.err_query_abort", err = e));
        }
        if let Err(e) = p.child.wait().await {
            error!("{}", t!("logd.err_query_wait", err = e));
        }
    };

    // 避免终止操作本身阻塞查询 worker
    if timeout(limit.ipc_idle_timeout, abort).await.is_err() {
        error!("{}", t!("logd.err_query_abort_timeout"));
    }
}

/// 让 `--query` 进程退出: 先发送 Exit, 等待一小段时间, 超时则 kill
async fn exit_proc(proc: &mut Option<QueryProc>, limit: &SysdLimit) {
    let Some(p) = proc.take() else {
        return;
    };

    let QueryProc {
        mut child,
        mut stdin,
        ..
    } = p;

    if let Ok(line) = encode_frame(&SdReq::SysD(SdReqSysd::Exit)) {
        let _ = send_line(&mut stdin, &line, limit.ipc_send_timeout).await;
    }
    // 关闭 stdin, 让 `--query` 在未处理 Exit 时也能通过 stdin EOF 自行退出
    drop(stdin);

    match timeout(limit.ipc_idle_timeout, child.wait()).await {
        Ok(_) => {}
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
    }
}

/// `pm-sysd-log --query` 进程的已接管管道
struct QueryProc {
    /// 进程句柄
    child: NativeProc,
    /// 进程 stdin (写入查询请求)
    stdin: ChildStdin,
    /// 进程 stdout (读取查询响应)
    stdout: BufReader<ChildStdout>,
}

impl QueryProc {
    /// 启动 `--query` 进程, 并接管 stdin / stdout / stderr
    fn spawn(argv: Vec<String>, di: &SdResLogDataInfo) -> Result<Self, crate::pa::PaError> {
        let mut env: Vec<(String, String)> = Vec::new();
        if let Some(dir) = &di.log_file_dir {
            env.push((ENV_LOG_FILE_DIR.to_string(), dir.clone()));
        }
        if let Some(path) = &di.db_log_path {
            env.push((ENV_LOG_DB_PATH.to_string(), path.clone()));
        }

        let mut child = NativeProc::spawn(
            &argv,
            None,
            &env,
            SpawnOptions {
                create_no_window: true,
            },
        )?;
        let stdin = child.take_stdin().expect("query stdin must be piped");
        let stdout = BufReader::new(child.take_stdout().expect("query stdout must be piped"));

        // stderr 必须持续读取, 避免管道写满后阻塞进程, 内容仅用于调试
        if let Some(mut stderr) = child.take_stderr() {
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let _ = stderr.read_to_end(&mut buf).await;
            });
        }

        Ok(Self {
            child,
            stdin,
            stdout,
        })
    }
}

/// 处理一条非只读日志查询请求: 只返回日志数据位置, 分页返回空列表.
///
/// 日志数据由 pm-sysd-log 自行打开日志数据库或日志文件目录查询.
fn log_ro(di: &SdResLogDataInfo, cmd: &SdReqLogRO) -> SdRes {
    match cmd {
        SdReqLogRO::Query(_) => SdRes::Logs(SdResLog {
            di: di.clone(),
            page: SdResLogPage {
                total: 0,
                cursor: None,
                list: Vec::new(),
            },
        }),
    }
}

/// 默认的 `pm-sysd-log --query` 启动命令: 启动与 pm-sysd-init 同目录的
/// `pm-sysd-log` 可执行文件.
fn query_cmd() -> Vec<String> {
    // 当前进程必然有可执行文件路径, 取不到视为 BUG
    let exe = std::env::current_exe().expect("current exe must be available");
    let dir = exe.parent().expect("current exe must have parent dir");
    let name = format!("pm-sysd-log{}", std::env::consts::EXE_SUFFIX);
    vec![
        dir.join(name).to_string_lossy().into_owned(),
        "--query".to_string(),
    ]
}

#[cfg(test)]
mod test;
