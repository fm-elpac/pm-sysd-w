//! ServiceS 的进程 (SubProc) 封装 / 管理.
//!
//! 一个 service 的生命周期中可能依次运行多个 subprocess:
//! [`SubProcMI`] 是 Sm / Actor 下发给 SubProc 的控制命令, [`SubProcMO`] 是 SubProc
//! 上报给 Sm / Actor 的事件. [`SubProcInfo`] 是 Sm 中保存的纯状态信息 (不涉及 IO),
//! [`SubProc`] 是 Actor 持有的运行中进程封装.
//!
//! SubProc 不处理超时: `TimeoutStartSec` / `TimeoutStopSec` 是整个阶段的超时,
//! 由 Sm / Actor 统一控制.
//!
//! 命名约定: [`SubProcName`] 由类别 (start / stop / reload) 与序号组成,
//! 显示为 `start.0`, `stop.1` 等.

use std::{fmt, path::PathBuf};

use log::error;
use serde::{Serialize, Serializer};
use tokio::{sync::mpsc, task::JoinHandle};

use crate::{
    logd::{LogUnitSender, now_millis},
    pa::{NativeProc, PaError, SpawnOptions},
    sysd::SysdError,
};

/// SubProc 类别 (决定命令行来源与事件处理)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SubProcKind {
    /// `ExecStart`
    Start,
    /// `ExecStop`
    Stop,
    /// `ExecReload`
    Reload,
}

impl SubProcKind {
    /// 名称前缀
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Reload => "reload",
        }
    }
}

/// SubProc 名称 (`<类别>.<序号>`, 例如 `start.0`)
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SubProcName {
    /// 类别
    pub kind: SubProcKind,
    /// 序号 (同一类别内的执行顺序)
    pub index: usize,
}

impl SubProcName {
    /// 创建
    pub fn new(kind: SubProcKind, index: usize) -> Self {
        Self { kind, index }
    }
}

impl fmt::Display for SubProcName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.kind.as_str(), self.index)
    }
}

impl Serialize for SubProcName {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.collect_str(self)
    }
}

/// SubProc 的 input 消息 (Sm / Actor 发送给 SubProc 的控制命令)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum SubProcMI {
    /// 优雅终止 (Linux: SIGTERM, Windows: taskkill /PID)
    Term,
    /// 强制终止 (Linux: SIGKILL)
    Kill,
}

/// SubProc 的 output 消息 (SubProc 发送给 Sm / Actor 的事件 / 状态变更)
#[derive(Debug, Clone, Serialize)]
pub enum SubProcMO {
    /// 进程已启动
    Started(SubProcInfo),
    /// 进程已退出
    Exited(SubProcInfo),
    /// 等待进程退出失败
    WaitFailed { info: SubProcInfo, err: SysdError },
    /// 强制终止进程失败 (进程可能仍在运行)
    ControlFailed { info: SubProcInfo, err: SysdError },
}

impl SubProcMO {
    /// 事件对应的进程信息
    pub fn info(&self) -> &SubProcInfo {
        match self {
            Self::Started(info)
            | Self::Exited(info)
            | Self::WaitFailed { info, .. }
            | Self::ControlFailed { info, .. } => info,
        }
    }
}

/// Sm 中保存的单个 SubProc 状态 / 信息 (不涉及 IO).
///
/// 即使 subprocess 已退出 / 终止, 信息仍可保留, 供查询.
#[derive(Debug, Clone, Serialize)]
pub struct SubProcInfo {
    /// SubProc 名称
    pub name: SubProcName,
    /// 命令行
    pub cmdline: Vec<String>,
    /// 进程号 (PID)
    pub pid: Option<u32>,
    /// 启动时间 (Unix 毫秒时间戳)
    pub start_at: Option<i64>,
    /// 终止时间 (Unix 毫秒时间戳)
    pub end_at: Option<i64>,
    /// 退出码 (被信号终止时为 `None`)
    pub exit_code: Option<i32>,
    /// 是否成功退出 (退出码为 0)
    pub success: bool,
    // TODO: CPU 占用 (保留)
    // TODO: 内存占用 (保留)
}

impl SubProcInfo {
    /// 是否仍在运行
    pub fn running(&self) -> bool {
        self.end_at.is_none()
    }
}

/// subprocess 启动规格
#[derive(Debug, Clone, Serialize)]
pub struct SpawnSpec {
    /// SubProc 名称
    pub name: SubProcName,
    /// 命令行
    pub cmdline: Vec<String>,
    /// 工作目录
    pub cwd: Option<PathBuf>,
    /// 额外环境变量
    pub env: Vec<(String, String)>,
    /// Windows: 不显示控制台窗口
    pub create_no_window: bool,
}

/// 运行中的 subprocess 封装 (由 Actor 持有)
pub struct SubProc {
    /// SubProc 名称 (用于日志)
    name: SubProcName,
    /// 进程号 (PID)
    pid: Option<u32>,
    /// 控制命令发送端
    mi_tx: mpsc::Sender<SubProcMI>,
    /// 监视任务 (Drop 时终止)
    task: JoinHandle<()>,
}

impl SubProc {
    /// 创建 / 启动 subprocess, 并启动内部监视任务.
    ///
    /// 监视任务先上报 [`SubProcMO::Started`], 再上报 [`SubProcMO::Exited`]
    /// 或 [`SubProcMO::WaitFailed`], 保证事件顺序.
    pub async fn spawn<M, F>(
        spec: SpawnSpec,
        sender: &LogUnitSender,
        tx: mpsc::Sender<M>,
        map_event: F,
    ) -> Result<Self, SysdError>
    where
        M: Send + 'static,
        F: Fn(SubProcMO) -> M + Send + Sync + 'static,
    {
        let SpawnSpec {
            name,
            cmdline,
            cwd,
            env,
            create_no_window,
        } = spec;
        if cmdline.is_empty() {
            return Err(SysdError::Failed(
                t!("sysd.err_exec_command_empty", name = &name).to_string(),
            ));
        }

        let opts = SpawnOptions { create_no_window };
        let mut child = NativeProc::spawn(&cmdline, cwd.as_deref(), &env, opts)
            .map_err(|e| SysdError::Failed(e.to_string()))?;

        // 获取 PID 不允许失败
        let pid = child.id().expect("child id right after spawn");
        let out = child.take_stdout();
        let err = child.take_stderr();
        sender.proc(pid, out, err).await;

        let info = SubProcInfo {
            name: name.clone(),
            cmdline,
            pid: Some(pid),
            start_at: Some(now_millis()),
            end_at: None,
            exit_code: None,
            success: false,
        };

        let (mi_tx, mi_rx) = mpsc::channel(4);
        let task = tokio::spawn(monitor(child, info, mi_rx, tx, map_event));

        Ok(Self {
            name,
            pid: Some(pid),
            mi_tx,
            task,
        })
    }

    /// SubProc 名称
    pub fn name(&self) -> &SubProcName {
        &self.name
    }

    /// 进程号 (PID)
    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    /// 优雅终止进程
    pub async fn term(&self) -> Result<(), SysdError> {
        self.send(SubProcMI::Term).await
    }

    /// 强制终止进程
    pub async fn kill(&self) -> Result<(), SysdError> {
        self.send(SubProcMI::Kill).await
    }

    /// 下发控制命令
    async fn send(&self, mi: SubProcMI) -> Result<(), SysdError> {
        self.mi_tx.send(mi).await.map_err(|_| {
            SysdError::Failed(t!("sysd.err_subproc_stopped", name = &self.name).to_string())
        })
    }
}

impl Drop for SubProc {
    fn drop(&mut self) {
        // 结束监视任务: 进程由 NativeProc 的 kill_on_drop 负责终止
        self.task.abort();
    }
}

impl std::fmt::Debug for SubProc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubProc")
            .field("name", &self.name)
            .field("pid", &self.pid)
            .finish()
    }
}

/// 进程监视任务: 等待退出并上报 [`SubProcMO::Exited`] 或 [`SubProcMO::WaitFailed`]
async fn monitor<M, F>(
    mut child: NativeProc,
    info: SubProcInfo,
    mut mi_rx: mpsc::Receiver<SubProcMI>,
    tx: mpsc::Sender<M>,
    map_event: F,
) where
    M: Send + 'static,
    F: Fn(SubProcMO) -> M + Send + Sync + 'static,
{
    /// 等待中的事件
    enum Next {
        Exited(Result<std::process::ExitStatus, PaError>),
        Cmd(Option<SubProcMI>),
    }

    // 先上报 Started, 保证 Started 先于 Exited 入队
    if tx
        .send(map_event(SubProcMO::Started(info.clone())))
        .await
        .is_err()
    {
        error!(
            "{}",
            t!("sysd.err_subproc_event_closed_sub", name = info.name)
        );
    }

    loop {
        // 在独立作用域中等待, 确保 `exit` future 在 kill 分支前释放
        let next = {
            let exit = child.wait();
            tokio::pin!(exit);
            tokio::select! {
                r = exit => Next::Exited(r),
                c = mi_rx.recv() => Next::Cmd(c),
            }
        };

        match next {
            Next::Exited(r) => {
                finish(&tx, &map_event, info, r).await;
                return;
            }
            Next::Cmd(Some(SubProcMI::Term)) => {
                if let Err(e) = child.term() {
                    error!(
                        "{}",
                        t!("sysd.err_subproc_term_failed", name = info.name, err = e)
                    );
                }
            }
            Next::Cmd(Some(SubProcMI::Kill)) => match child.kill().await {
                Ok(()) => {
                    let r = child.wait().await;
                    finish(&tx, &map_event, info, r).await;
                    return;
                }
                Err(e) => {
                    let err = SysdError::Failed(e.to_string());
                    error!(
                        "{}",
                        t!("sysd.err_subproc_kill_failed", name = info.name, err = e)
                    );
                    let name = info.name.clone();
                    if tx
                        .send(map_event(SubProcMO::ControlFailed { info, err }))
                        .await
                        .is_err()
                    {
                        error!("{}", t!("sysd.err_subproc_event_closed_sub", name = name));
                    }
                    return;
                }
            },
            Next::Cmd(None) => {
                // 控制端已关闭 (SubProc 被丢弃): 终止进程后退出 (失败已记录日志)
                if let Err(e) = child.kill().await {
                    error!(
                        "{}",
                        t!("sysd.err_subproc_kill_failed", name = info.name, err = e)
                    );
                }
                return;
            }
        }
    }
}

/// 补全退出信息并上报进程事件
async fn finish<M, F>(
    tx: &mpsc::Sender<M>,
    map_event: &F,
    mut info: SubProcInfo,
    r: Result<std::process::ExitStatus, PaError>,
) where
    F: Fn(SubProcMO) -> M + Sync,
{
    info.end_at = Some(now_millis());
    let event = match r {
        Ok(status) => {
            info.success = status.success();
            info.exit_code = status.code();
            SubProcMO::Exited(info)
        }
        Err(e) => SubProcMO::WaitFailed {
            info,
            err: SysdError::Failed(e.to_string()),
        },
    };
    let name = event.info().name.clone();
    if tx.send(map_event(event)).await.is_err() {
        error!("{}", t!("sysd.err_subproc_event_closed_sub", name = name));
    }
}
