//! ServiceS 状态机 (纯计算).
//!
//! [`Sm`] 持有单个 service 的全部动态状态与业务逻辑. ServiceS 把 [`super::ServiceSM`]
//! 消息与内部事件 (进程启动 / 退出 / 定时器到期) 统一喂给状态机,
//! 再逐条执行状态机返回的 [`SmOutput`] 动作.
//!
//! 状态机不接触 oneshot / 进程 / 日志, 也不暴露状态读取接口, 对外只有 `new()` 与 `t()`.
//!
//! ## 阶段 (stage)
//!
//! 一个 service 的生命周期由若干阶段组成, 每个阶段可能依次运行多个 subprocess:
//!
//! - `Start`: 依次启动 `ExecStart` (`start.0`, `start.1`, ..).
//!   最后一条命令退出后启动阶段结束.
//!
//! - `Stop`: 依次执行 `ExecStop` (`stop.0`, `stop.1`, ..).
//!   之后优雅终止主进程 (`Terminate`), 超时再强制终止.
//!
//!   启动已成功完成且 `RemainAfterExit=no` 时, 进程正常退出 (含 oneshot
//!   全部成功结束) 同样进入 `Stop` 阶段执行 `ExecStop`, 之后才进入终态.
//!   启动尚未完成 (`stop` 中断启动) 时不执行 `ExecStop`, 直接终止进程.
//!
//!   `ExecStop` 失败 / 无法启动 / 阶段超时记为 failed, 且失败后不再执行后续
//!   `ExecStop` 命令.
//!
//! - `Reload`: 依次执行 `ExecReload` (`reload.0`, `reload.1`, ..).
//!
//! `TimeoutStartSec` 是整个启动阶段的超时 (按 systemd 文档也适用于 reload),
//! `TimeoutStopSec` 是整个停止阶段的超时. SubProc 自身不处理超时.
//!
//! ## 命令并发
//!
//! 状态机不使用 `busy` 标志. 接受的命令记录在 [`Sm::op`] 中, 命令完成前不回复.
//! 同一时刻最多有一个正在执行的命令:
//!
//! - 重复命令, 或低优先级命令, 立即返回错误.
//!
//! - 更高优先级命令会立即中断当前命令 (被中断命令返回错误), 再执行新命令.
//!
//! - 优先级 (从低到高): start / reload < restart < stop < kill.
//!
//! 通过 `spawning` 记录已下发 `SpawnSubProc` 但尚未回报的进程,
//! 使命令中断时仍能感知 / 终止正在启动的进程.
//!
//! ## 状态使用说明
//!
//! 本状态机使用 [`ServiceSta`] 枚举追踪 service 状态. 当前功能集实际使用的状态:
//!
//! - `Dead`: 初始状态, 以及停止 / 自然退出 (未自动重启) 后的终态.
//!
//! - `Start`: 启动阶段. 对 `Type=oneshot` 同时也是 ExecStart 进程的运行阶段
//!   (systemd 的 oneshot 没有独立的 `Running` 状态).
//!
//! - `Running`: `Type=simple` 的主进程运行阶段.
//!
//! - `Exited`: `RemainAfterExit=yes` 且进程成功退出后的 active 状态.
//!   此时不会被自动重启 (单元仍然 active).
//!
//! - `Reload`: 正在执行 `ExecReload`.
//!
//! - `Stop`: 正在执行 `ExecStop`.
//!
//! - `StopSigterm`: 正在终止主进程 (先优雅, 超时后强制).
//!
//! - `Failed`: 启动失败 / 进程异常退出且未自动重启的失败状态.
//!
//! - `AutoRestartQueued`: 已决定自动重启, 等待 `RestartSec` 定时器.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    time::{Duration, Instant},
};

use log::trace;
use serde::{Serialize, Serializer};

use crate::{
    conf::{RestartPolicy, ServiceType, Unit},
    logd::{instant_iso, now_millis},
    sysd::{SysdError, service_d::ServiceOp},
    sysu::{ServiceSta, UnitSta},
};

use super::proc::{SpawnSpec, SubProcInfo, SubProcKind, SubProcMI, SubProcMO, SubProcName};

mod io;

pub use io::{ServiceStatus, ServiceStatusInfo, SmInput, SmOutput, TimerKind};

/// ServiceS 状态机 (所有动态状态都封装在这里, 由 ServiceS 单线程访问).
///
/// 对外只有 [`Sm::new`] 与 [`Sm::t`] 两个方法.
/// 状态读取通过 `SmInput` 查询事件与对应的 `SmOutput` 响应动作完成.
#[derive(Debug, Clone, Serialize)]
pub struct Sm {
    /// service 配置快照 (整个生命周期保持不变)
    conf: Unit,
    /// 当前 service 状态
    state: ServiceSta,
    /// 当前阶段
    stage: Stage,
    /// 所有 SubProc 信息 (含已退出, 供查询)
    subs: HashMap<SubProcName, SubProcInfo>,
    /// 当前主进程
    main: Option<SubProcName>,
    /// 当前正在执行的命令 (None 表示空闲)
    op: Option<Op>,
    /// 已下发 `SpawnSubProc` 但尚未回报 (Started / SpawnFailed) 的进程
    spawning: Option<SubProcName>,
    /// 已中断 / 不再关心的 subprocess (其退出 / 启动失败事件直接忽略)
    ignored: HashSet<SubProcName>,
    /// 自动重启次数
    restart_count: u32,
    /// 是否已安排定时重启
    restart_scheduled: bool,
    /// 最后一次退出状态码
    exit_status: Option<i32>,
    /// 当前状态进入时间 (Unix 毫秒时间戳). 初始 `Dead` 状态无时间.
    state_since: Option<i64>,
    /// 启动阶段是否已成功完成 (决定停止时是否执行 ExecStop)
    start_completed: bool,
    /// 是否已输出 `RequestExit` (之后拒绝一切有副作用的命令)
    exiting: bool,
    /// 启动尝试时间戳 (用于 StartLimitIntervalSec / StartLimitBurst)
    #[serde(serialize_with = "serialize_instants")]
    start_attempts: VecDeque<Instant>,
}

/// 当前正在执行的命令
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
enum Op {
    /// 启动
    Start,
    /// reload
    Reload,
    /// 重启 (停止 + 启动)
    Restart,
    /// 停止
    Stop,
    /// 强制终止
    Kill,
}

impl Op {
    /// 命令优先级 (数值越大优先级越高)
    fn priority(self) -> u8 {
        match self {
            Self::Start | Self::Reload => 1,
            Self::Restart => 2,
            Self::Stop => 3,
            Self::Kill => 4,
        }
    }

    /// 命令名称 (用于错误信息)
    fn name(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Reload => "reload",
            Self::Restart => "restart",
            Self::Stop => "stop",
            Self::Kill => "kill",
        }
    }
}

/// 一类 Exec 命令的顺序执行状态
#[derive(Debug, Clone, Serialize)]
struct ExecSeq {
    /// 下一条待执行的命令下标
    next: usize,
    /// 阶段超时定时器是否已安排
    timer: bool,
    /// 阶段超时是否已触发 (等待被终止的进程退出)
    timeout_hit: bool,
}

impl ExecSeq {
    /// 创建命令序列
    fn new() -> Self {
        Self {
            next: 0,
            timer: false,
            timeout_hit: false,
        }
    }
}

/// 当前阶段及其子状态
#[derive(Debug, Clone, Serialize)]
enum Stage {
    /// 无进行中的阶段
    Idle,
    /// 启动阶段
    Start(ExecSeq),
    /// 停止阶段
    Stop(StopStage),
    /// reload 阶段
    Reload(ReloadStage),
}

/// 停止阶段状态
#[derive(Debug, Clone, Serialize)]
struct StopStage {
    /// ExecStop 命令序列
    exec: ExecSeq,
    /// 当前停止步骤
    step: StopStep,
    /// 停止模式
    mode: StopMode,
    /// 停止原因
    reason: StopReason,
    /// 本次停止是否已失败 (ExecStop 失败 / 无法启动 / 超时)
    failed: bool,
}

/// 停止步骤
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
enum StopStep {
    /// 依次执行 `ExecStop`
    ExecStop,
    /// 等待进程退出
    Terminate,
}

/// 停止原因 (影响结束后的去向)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
enum StopReason {
    /// 停止 / kill 命令触发
    Command,
    /// restart 命令的停止部分 (完成后重新启动)
    Restart,
    /// 进程自然退出触发 (携带是否成功退出)
    Natural(bool),
}

impl StopReason {
    /// 是否由显式停止 / kill 命令触发
    fn requested(self) -> bool {
        !matches!(self, Self::Natural(_))
    }
}

/// reload 阶段状态
#[derive(Debug, Clone, Serialize)]
struct ReloadStage {
    /// ExecReload 命令序列
    exec: ExecSeq,
    /// reload 前的状态 (用于恢复)
    prev: ServiceSta,
}

/// 停止模式 (影响是否执行 ExecStop 与如何终止主进程)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
enum StopMode {
    /// 优雅停止 (执行 ExecStop, 之后先 Term 再 Kill)
    Stop,
    /// 强制终止 (不执行 ExecStop, 直接 Kill)
    Kill,
}

impl Sm {
    /// 用 service 配置快照创建
    pub fn new(conf: Unit) -> Self {
        Self {
            conf,
            state: ServiceSta::Dead,
            stage: Stage::Idle,
            subs: HashMap::new(),
            main: None,
            op: None,
            spawning: None,
            ignored: HashSet::new(),
            restart_count: 0,
            restart_scheduled: false,
            exit_status: None,
            state_since: None,
            start_completed: false,
            exiting: false,
            start_attempts: VecDeque::new(),
        }
    }

    /// 状态机主要处理逻辑 (入口)
    pub fn t(&mut self, input: SmInput) -> Vec<SmOutput> {
        trace!("{} in {:?}", self.name(), input);
        let out = self.it(input);
        trace!("{} out {:?}", self.name(), out);
        out
    }

    /// unit 名称
    fn name(&self) -> &str {
        &self.conf.name
    }

    /// 设置当前 service 状态, 并在状态变化时记录进入时间
    fn set_state(&mut self, new: ServiceSta) {
        if self.state != new {
            self.state = new;
            self.state_since = Some(now_millis());
        }
    }

    /// 状态机主要处理逻辑 (内部实现, 由 [`Sm::t`] 包装 trace)
    fn it(&mut self, input: SmInput) -> Vec<SmOutput> {
        match input {
            SmInput::Cmd(op) => self.handle_cmd(op),
            SmInput::QueryState => vec![SmOutput::ReplyState(self.active_sub())],
            SmInput::QueryStatus => vec![SmOutput::ReplyStatus(self.query_status())],
            SmInput::SubProc(mo) => self.handle_subproc(mo),
            SmInput::SubProcSpawnFailed { name, err } => self.handle_spawn_failed(name, err),
            SmInput::Timer(kind) => match kind {
                TimerKind::Restart => self.handle_restart_timer(),
                TimerKind::Start => self.handle_start_timeout(),
                TimerKind::Stop => self.handle_stop_timeout(),
            },
        }
    }

    /// 阶段快照 (启动)
    fn stage_start(&self) -> Option<&ExecSeq> {
        match &self.stage {
            Stage::Start(s) => Some(s),
            _ => None,
        }
    }

    /// 阶段快照 (启动, 可修改)
    fn stage_start_mut(&mut self) -> Option<&mut ExecSeq> {
        match &mut self.stage {
            Stage::Start(s) => Some(s),
            _ => None,
        }
    }

    /// 阶段快照 (停止)
    fn stage_stop(&self) -> Option<&StopStage> {
        match &self.stage {
            Stage::Stop(s) => Some(s),
            _ => None,
        }
    }

    /// 阶段快照 (停止, 可修改)
    fn stage_stop_mut(&mut self) -> Option<&mut StopStage> {
        match &mut self.stage {
            Stage::Stop(s) => Some(s),
            _ => None,
        }
    }

    /// 阶段快照 (reload)
    fn stage_reload(&self) -> Option<&ReloadStage> {
        match &self.stage {
            Stage::Reload(r) => Some(r),
            _ => None,
        }
    }

    /// 阶段快照 (reload, 可修改)
    fn stage_reload_mut(&mut self) -> Option<&mut ReloadStage> {
        match &mut self.stage {
            Stage::Reload(r) => Some(r),
            _ => None,
        }
    }

    /// 当前阶段中指定类别的命令序列
    fn stage_exec(&self, kind: SubProcKind) -> Option<&ExecSeq> {
        match (&self.stage, kind) {
            (Stage::Start(s), SubProcKind::Start) => Some(s),
            (Stage::Stop(s), SubProcKind::Stop) => Some(&s.exec),
            (Stage::Reload(s), SubProcKind::Reload) => Some(&s.exec),
            _ => None,
        }
    }

    /// 当前阶段中指定类别的命令序列 (可修改)
    fn stage_exec_mut(&mut self, kind: SubProcKind) -> Option<&mut ExecSeq> {
        match (&mut self.stage, kind) {
            (Stage::Start(s), SubProcKind::Start) => Some(s),
            (Stage::Stop(s), SubProcKind::Stop) => Some(&mut s.exec),
            (Stage::Reload(s), SubProcKind::Reload) => Some(&mut s.exec),
            _ => None,
        }
    }

    /// 设置停止步骤
    fn set_stop_step(&mut self, step: StopStep) {
        if let Some(s) = self.stage_stop_mut() {
            s.step = step;
        }
    }

    /// 安排启动 / reload 阶段超时定时器
    fn schedule_stage_timer(&mut self, actions: &mut Vec<SmOutput>) {
        match &mut self.stage {
            Stage::Start(s) => s.timer = true,
            Stage::Reload(r) => r.exec.timer = true,
            _ => {}
        }
        actions.push(SmOutput::ScheduleTimer {
            kind: TimerKind::Start,
            secs: self.conf.service.timeout_start_sec,
        });
    }

    /// 取消启动 / reload 阶段超时定时器 (若已安排)
    fn cancel_stage_timer(&mut self, actions: &mut Vec<SmOutput>) {
        match &mut self.stage {
            Stage::Start(s) if s.timer => {
                s.timer = false;
                actions.push(SmOutput::CancelTimer(TimerKind::Start));
            }
            Stage::Reload(r) if r.exec.timer => {
                r.exec.timer = false;
                actions.push(SmOutput::CancelTimer(TimerKind::Start));
            }
            _ => {}
        }
    }

    /// 清除与指定名称相同的 pending spawning
    fn clear_spawning(&mut self, name: &SubProcName) {
        if self.spawning.as_ref() == Some(name) {
            self.spawning = None;
        }
    }

    /// pending spawning 的类别是否符合
    fn spawning_kind(&self, kind: SubProcKind) -> bool {
        self.spawning.as_ref().is_some_and(|n| n.kind == kind)
    }

    /// 主进程 pid (取自主进程的运行中信息)
    fn child_pid(&self) -> Option<u32> {
        let main = self.main.as_ref()?;
        self.subs
            .get(main)
            .filter(|info| info.running())
            .and_then(|info| info.pid)
    }

    /// 是否有显式停止 / kill 请求 (停止后不再自动重启)
    fn stop_requested(&self) -> bool {
        self.stage_stop().is_some_and(|s| s.reason.requested())
    }

    /// 自然退出触发的停止阶段是否正在进行
    fn natural_stop(&self) -> bool {
        self.stage_stop()
            .is_some_and(|s| matches!(s.reason, StopReason::Natural(_)))
    }

    /// 清理某一类别上一次运行的进程信息
    fn clear_kind(&mut self, kind: SubProcKind) {
        self.subs.retain(|name, _| name.kind != kind);
        self.ignored.retain(|name| name.kind != kind);
    }

    /// 当前阶段需要执行的命令列表
    fn commands(&self, kind: SubProcKind) -> &[Vec<String>] {
        match kind {
            SubProcKind::Start => &self.conf.service.exec_start,
            SubProcKind::Stop => &self.conf.service.exec_stop,
            SubProcKind::Reload => &self.conf.service.exec_reload,
        }
    }

    /// 向匹配的运行中进程 (含 pending spawning) 下发控制命令,
    /// 返回已下发命令的进程名称
    fn command_running(
        &self,
        actions: &mut Vec<SmOutput>,
        cmd: SubProcMI,
        pred: impl Fn(&SubProcName) -> bool,
    ) -> HashSet<SubProcName> {
        let mut names = HashSet::new();
        for name in self
            .subs
            .iter()
            .filter(|(_, info)| info.running())
            .map(|(name, _)| name)
            .chain(self.spawning.iter())
        {
            if pred(name) && names.insert(name.clone()) {
                actions.push(SmOutput::SubProc {
                    name: name.clone(),
                    cmd,
                });
            }
        }
        names
    }

    /// 处理外部命令, 并显式标记需要异步完成的回执
    fn handle_cmd(&mut self, op: ServiceOp) -> Vec<SmOutput> {
        let mut actions = self.handle_cmd_inner(op);
        let replied = actions
            .iter()
            .any(|a| matches!(a, SmOutput::ReplyCmd(_) | SmOutput::ReplyOp(_)));
        if self.op.is_some() && !replied {
            actions.push(SmOutput::DeferCmd);
        }
        actions
    }

    /// 处理外部命令 (复用 ServiceOp)
    fn handle_cmd_inner(&mut self, op: ServiceOp) -> Vec<SmOutput> {
        // 已输出 `RequestExit`: ServiceS 即将退出, 不再接受有副作用的命令.
        // 停止类命令视为已完成 (对应 systemd 对 inactive unit 的 stop 直接成功).
        if self.exiting {
            return match op {
                ServiceOp::Stop
                | ServiceOp::Kill
                | ServiceOp::ResetFailed
                | ServiceOp::TryRestart
                | ServiceOp::TryReloadOrRestart => vec![SmOutput::ReplyCmd(Ok(()))],
                _ => vec![res_err(t!("sysd.service_exiting").to_string())],
            };
        }

        // 自然退出触发的停止阶段 (无挂起命令): 停止类命令接管, 其余命令拒绝.
        // 已有命令挂起时走下方正常路径, 由优先级规则处理.
        if self.natural_stop() && self.op.is_none() {
            return match op {
                ServiceOp::Stop => self.adopt_stop(StopMode::Stop),
                ServiceOp::Kill => self.adopt_stop(StopMode::Kill),
                ServiceOp::TryRestart | ServiceOp::TryReloadOrRestart => {
                    vec![SmOutput::ReplyCmd(Ok(()))]
                }
                ServiceOp::ResetFailed => {
                    self.reset_failed();
                    vec![SmOutput::ReplyCmd(Ok(()))]
                }
                _ => vec![res_err(t!("sysd.service_stopping").to_string())],
            };
        }

        match op {
            ServiceOp::Start => self.request(Op::Start),
            ServiceOp::Stop => self.request(Op::Stop),
            ServiceOp::Kill => self.request(Op::Kill),
            ServiceOp::Restart => self.request(Op::Restart),
            ServiceOp::TryRestart => {
                if self.service_active() {
                    self.request(Op::Restart)
                } else {
                    vec![SmOutput::ReplyCmd(Ok(()))]
                }
            }
            ServiceOp::Reload => {
                if self.conf.service.exec_reload.is_empty() {
                    return vec![res_err(
                        t!("sysd.no_execreload", name = self.conf.name).to_string(),
                    )];
                }
                self.request(Op::Reload)
            }
            ServiceOp::ReloadOrRestart => self.reload_or_restart(),
            ServiceOp::TryReloadOrRestart => {
                if self.service_active() {
                    self.reload_or_restart()
                } else {
                    vec![SmOutput::ReplyCmd(Ok(()))]
                }
            }
            ServiceOp::ResetFailed => {
                self.reset_failed();
                vec![SmOutput::ReplyCmd(Ok(()))]
            }
        }
    }

    /// reload 命令 (没有 `ExecReload` 时用 restart 代替)
    fn reload_or_restart(&mut self) -> Vec<SmOutput> {
        if self.conf.service.exec_reload.is_empty() {
            self.request(Op::Restart)
        } else {
            self.request(Op::Reload)
        }
    }

    /// 接受一条命令 (必要时中断当前命令)
    fn request(&mut self, new: Op) -> Vec<SmOutput> {
        let Some(cur) = self.op else {
            return self.begin_request(new);
        };

        // 重复命令或低优先级命令: 立即拒绝
        if new.priority() <= cur.priority() {
            return vec![res_err(
                t!("sysd.service_op_busy", cur = cur.name(), new = new.name()).to_string(),
            )];
        }

        // 启动阶段中的 start / reload / restart: 中断当前阶段, 再执行新命令
        if matches!(cur, Op::Start | Op::Reload)
            || (cur == Op::Restart && self.stage_start().is_some())
        {
            let mut actions = self.abort_child_op(cur, new);
            actions.extend(self.begin_request(new));
            return actions;
        }

        match cur {
            Op::Restart | Op::Stop => self.preempt_stopping(cur, new),
            _ => unreachable!("only start / reload / restart / stop can be preempted"),
        }
    }

    /// 中断启动 / reload 阶段, 为新命令做准备
    fn abort_child_op(&mut self, cur: Op, new: Op) -> Vec<SmOutput> {
        let mut actions = vec![SmOutput::ReplyPending(Err(preempted(new)))];

        self.cancel_stage_timer(&mut actions);
        if self.restart_scheduled {
            self.restart_scheduled = false;
            actions.push(SmOutput::CancelTimer(TimerKind::Restart));
        }

        // reload 进程不属于停止流程: 直接终止
        if cur == Op::Reload {
            let names = self.command_running(&mut actions, SubProcMI::Kill, |name| {
                name.kind == SubProcKind::Reload
            });
            self.ignored.extend(names);
        }

        // 启动阶段中断: 尚未回报的 start.* 进程接管为主进程, 交由后续停止流程终止
        let adopt = self.spawning.take().filter(|name| {
            matches!(cur, Op::Start | Op::Restart)
                && name.kind == SubProcKind::Start
                && self.main.is_none()
        });
        if let Some(name) = adopt {
            self.main = Some(name);
        }

        // reload 被中断: 恢复 reload 前的状态, 避免停留在 Reload
        if let Some(prev) = self.stage_reload().map(|r| r.prev) {
            self.set_state(prev);
        }
        self.stage = Stage::Idle;
        self.op = None;
        actions
    }

    /// 停止阶段被更高优先级命令中断 (restart 的停止部分 / stop)
    fn preempt_stopping(&mut self, cur: Op, new: Op) -> Vec<SmOutput> {
        let mut actions = vec![SmOutput::ReplyPending(Err(preempted(new)))];
        self.op = Some(new);

        match new {
            // restart 的停止部分被 stop 接管: 继续当前停止流程, 不再启动
            Op::Stop => {
                debug_assert!(matches!(cur, Op::Restart));
                if let Some(stop) = self.stage_stop_mut() {
                    stop.mode = StopMode::Stop;
                    if stop.reason == StopReason::Restart {
                        stop.reason = StopReason::Command;
                    }
                }
            }
            // stop / restart 的停止部分被 kill 接管: 立即强制终止
            Op::Kill => {
                if let Some(stop) = self.stage_stop_mut() {
                    stop.mode = StopMode::Kill;
                    if stop.reason == StopReason::Restart {
                        stop.reason = StopReason::Command;
                    }
                }
                actions.extend(self.kill_all_stopping());
            }
            _ => unreachable!("only stop / kill can preempt a stopping operation"),
        }
        actions
    }

    /// 自然退出触发的停止阶段中收到 stop / kill: 接管当前停止流程
    ///
    /// 只修改 `op`, 不重开阶段, 停止流程结束后统一回复.
    fn adopt_stop(&mut self, mode: StopMode) -> Vec<SmOutput> {
        match mode {
            StopMode::Stop => {
                self.op = Some(Op::Stop);
                Vec::new()
            }
            StopMode::Kill => {
                self.op = Some(Op::Kill);
                if let Some(stop) = self.stage_stop_mut() {
                    stop.mode = StopMode::Kill;
                }
                self.kill_all_stopping()
            }
        }
    }

    /// 强制终止停止流程中的所有进程, 并等待其退出
    fn kill_all_stopping(&mut self) -> Vec<SmOutput> {
        let mut actions = Vec::new();
        self.kill_stopping_processes(&mut actions);

        let stop_running = self.has_running_kind(SubProcKind::Stop);
        let stop_spawning = self.spawning_kind(SubProcKind::Stop);
        let finish_now = self.main.is_none() && !stop_running && !stop_spawning;
        if finish_now {
            actions.extend(self.finish_stop());
            return actions;
        }

        if self.main.is_some() {
            self.set_state(ServiceSta::StopSigterm);
        }
        self.set_stop_step(StopStep::Terminate);
        actions
    }

    /// 向停止流程涉及的所有进程下发强制终止
    fn kill_stopping_processes(&self, actions: &mut Vec<SmOutput>) {
        let mut names = self.command_running(actions, SubProcMI::Kill, |name| {
            name.kind == SubProcKind::Stop || self.main.as_ref() == Some(name)
        });
        // 主进程可能尚未出现在 subs 中 (启动中被接管)
        if let Some(main) = self.main.clone().filter(|main| names.insert(main.clone())) {
            actions.push(SmOutput::SubProc {
                name: main,
                cmd: SubProcMI::Kill,
            });
        }
    }

    /// 按命令类型开始执行 (此时没有正在执行的命令)
    fn begin_request(&mut self, op: Op) -> Vec<SmOutput> {
        match op {
            Op::Start => self.begin_start_cmd(),
            Op::Reload => self.begin_reload_cmd(),
            Op::Restart => self.begin_restart_cmd(),
            Op::Stop => self.begin_stop_cmd(StopMode::Stop),
            Op::Kill => self.begin_stop_cmd(StopMode::Kill),
        }
    }

    /// 处理 SubProc 事件
    fn handle_subproc(&mut self, mo: SubProcMO) -> Vec<SmOutput> {
        match mo {
            SubProcMO::Started(info) => self.handle_started(info),
            SubProcMO::Exited(info) | SubProcMO::WaitFailed { info, .. } => {
                self.handle_exited(info)
            }
        }
    }

    /// SubProc 已启动
    fn handle_started(&mut self, info: SubProcInfo) -> Vec<SmOutput> {
        let name = info.name.clone();
        self.subs.insert(name.clone(), info);
        self.clear_spawning(&name);

        match name.kind {
            SubProcKind::Start => self.handle_start_started(name),
            SubProcKind::Stop => self.handle_stop_started(name),
            SubProcKind::Reload => self.handle_reload_started(name),
        }
    }

    /// `ExecStart` 进程已启动
    fn handle_start_started(&mut self, name: SubProcName) -> Vec<SmOutput> {
        // 启动已被中断: 不再跟踪的进程直接强制终止
        if self.ignored.contains(&name) {
            return sub_cmd(name, SubProcMI::Kill);
        }

        let expected = self.stage_start().is_some();
        let known_main = self.main.as_ref() == Some(&name);
        if !expected && !known_main {
            self.ignored.insert(name.clone());
            return sub_cmd(name, SubProcMI::Kill);
        }

        self.main = Some(name.clone());

        // 启动超时已触发, 进程刚启动: 立即强制终止
        if self.stage_start().is_some_and(|s| s.timeout_hit) {
            return sub_cmd(name, SubProcMI::Kill);
        }

        // 启动已被中断 (已接管为主进程): 按停止模式终止
        if !expected {
            let cmd = self.stop_signal();
            return sub_cmd(name, cmd);
        }

        // simple 类型: 第一条 ExecStart 启动即视为启动完成
        if self.conf.service.service_type == ServiceType::Simple {
            self.start_completed = true;
            if matches!(self.op, Some(Op::Start | Op::Restart)) {
                return self.reply_op(Ok(())).into_iter().collect();
            }
        }
        Vec::new()
    }

    /// `ExecStop` 进程已启动
    fn handle_stop_started(&mut self, name: SubProcName) -> Vec<SmOutput> {
        if self.ignored.contains(&name) {
            return sub_cmd(name, SubProcMI::Kill);
        }
        if self.stage_stop().is_some_and(|s| s.exec.timeout_hit) {
            return sub_cmd(name, SubProcMI::Kill);
        }
        Vec::new()
    }

    /// `ExecReload` 进程已启动
    fn handle_reload_started(&mut self, name: SubProcName) -> Vec<SmOutput> {
        let Some(reload) = self.stage_reload() else {
            self.ignored.insert(name.clone());
            return sub_cmd(name, SubProcMI::Kill);
        };
        if self.ignored.contains(&name) || reload.exec.timeout_hit {
            self.ignored.insert(name.clone());
            return sub_cmd(name, SubProcMI::Kill);
        }
        Vec::new()
    }

    /// SubProc 已退出
    fn handle_exited(&mut self, info: SubProcInfo) -> Vec<SmOutput> {
        let name = info.name.clone();
        self.subs.insert(name.clone(), info.clone());
        self.clear_spawning(&name);

        // 已被中断 / 不再关心的进程: 忽略其退出
        if self.ignored.remove(&name) {
            if self.main.as_ref() == Some(&name) {
                self.main = None;
            }
            return Vec::new();
        }

        match name.kind {
            SubProcKind::Start => self.handle_start_exit(info),
            SubProcKind::Stop => self.handle_stop_exit(info),
            SubProcKind::Reload => self.handle_reload_exit(info),
        }
    }

    /// `ExecStart` 进程退出
    fn handle_start_exit(&mut self, info: SubProcInfo) -> Vec<SmOutput> {
        if self.main.as_ref() == Some(&info.name) {
            self.main = None;
        }
        self.exit_status = info.exit_code;

        let in_stop = self.stage_stop().is_some();
        let terminate = self
            .stage_stop()
            .is_some_and(|s| s.step == StopStep::Terminate);
        let stop_timeout = self.stage_stop().is_some_and(|s| s.exec.timeout_hit);
        let in_start = self.stage_start().is_some();
        let start_timeout = self.stage_start().is_some_and(|s| s.timeout_hit);
        let in_reload = self.stage_reload().is_some();

        // 停止阶段: 等待主进程退出
        if terminate {
            if self.has_running_kind(SubProcKind::Stop) {
                return Vec::new();
            }
            return self.finish_stop();
        }

        // ExecStop 阶段主进程自行退出: 继续等待 ExecStop 完成
        if in_stop {
            if stop_timeout && !self.has_running_stop() {
                return self.finish_stop();
            }
            return Vec::new();
        }

        // 启动阶段 (含启动超时: 已被强制终止, 按失败处理)
        if in_start {
            if start_timeout {
                self.stage = Stage::Idle;
                return self.finish_dead(false, Err(failed_err()));
            }
            if info.success {
                return self.spawn_next(SubProcKind::Start);
            }
            return self.complete_start(false);
        }

        // reload 过程中主进程退出: reload 失败, 之后按自然退出处理
        if in_reload {
            let mut actions = self.finish_reload(Err(failed_err()));
            actions.extend(self.complete_start(info.success));
            return actions;
        }

        // 已启动 / 自然退出
        self.complete_start(info.success)
    }

    /// `ExecStop` 进程退出
    fn handle_stop_exit(&mut self, info: SubProcInfo) -> Vec<SmOutput> {
        // 只有在正常执行 ExecStop 序列时的失败才算停止失败 (被强制终止的不算)
        if !info.success {
            self.mark_stop_failed();
        }
        self.advance_stop()
    }

    /// 标记本次停止为失败 (仅正常执行 ExecStop 序列时的失败)
    fn mark_stop_failed(&mut self) {
        let Some(stop) = self.stage_stop_mut() else {
            return;
        };
        if stop.mode == StopMode::Stop && matches!(stop.step, StopStep::ExecStop) {
            stop.failed = true;
        }
    }

    /// 停止阶段进程退出后推进流程
    fn advance_stop(&mut self) -> Vec<SmOutput> {
        let Some((step, mode, failed, timeout_hit)) = self
            .stage_stop()
            .map(|s| (s.step, s.mode, s.failed, s.exec.timeout_hit))
        else {
            return Vec::new();
        };

        if timeout_hit {
            return if self.has_running_stop() {
                Vec::new()
            } else {
                self.finish_stop()
            };
        }

        match step {
            StopStep::ExecStop => {
                if mode == StopMode::Kill {
                    if self.has_running_stop() {
                        Vec::new()
                    } else {
                        self.finish_stop()
                    }
                } else if failed {
                    self.terminate_main()
                } else {
                    self.spawn_next(SubProcKind::Stop)
                }
            }
            StopStep::Terminate => {
                if self.has_running_stop() {
                    Vec::new()
                } else {
                    self.finish_stop()
                }
            }
        }
    }

    /// `ExecReload` 进程退出
    fn handle_reload_exit(&mut self, info: SubProcInfo) -> Vec<SmOutput> {
        let Some(timeout_hit) = self.stage_reload().map(|r| r.exec.timeout_hit) else {
            return Vec::new();
        };
        if timeout_hit {
            return if self.has_running_kind(SubProcKind::Reload) {
                Vec::new()
            } else {
                self.finish_reload(Err(failed_err()))
            };
        }
        if !info.success {
            return self.finish_reload(Err(SysdError::Failed(
                t!("sysd.execreload_failed", name = self.conf.name).to_string(),
            )));
        }
        self.spawn_next(SubProcKind::Reload)
    }

    /// SubProc 启动失败
    fn handle_spawn_failed(&mut self, name: SubProcName, err: SysdError) -> Vec<SmOutput> {
        self.clear_spawning(&name);
        if self.ignored.remove(&name) {
            if self.main.as_ref() == Some(&name) {
                self.main = None;
            }
            return self.finish_after_main_gone();
        }

        match name.kind {
            SubProcKind::Start => self.handle_start_spawn_failed(name, err),
            SubProcKind::Stop => self.handle_stop_spawn_failed(),
            SubProcKind::Reload => {
                if self.stage_reload().is_some() {
                    self.finish_reload(Err(err))
                } else {
                    Vec::new()
                }
            }
        }
    }

    /// `ExecStart` 启动失败
    fn handle_start_spawn_failed(&mut self, name: SubProcName, err: SysdError) -> Vec<SmOutput> {
        // 启动已被中断: 此失败无需处理
        if self.stage_start().is_none() {
            if self.main.as_ref() == Some(&name) {
                self.main = None;
            }
            return self.finish_after_main_gone();
        }
        // 进程无法启动同样按失败处理, 并遵守 Restart 策略
        let mut actions = Vec::new();
        self.cancel_stage_timer(&mut actions);
        self.stage = Stage::Idle;
        actions.extend(self.finish_dead(false, Err(err)));
        actions
    }

    /// `ExecStop` 启动失败
    fn handle_stop_spawn_failed(&mut self) -> Vec<SmOutput> {
        // ExecStop 无法启动: 记为停止失败, 不再执行后续 ExecStop
        self.mark_stop_failed();
        self.advance_stop()
    }

    /// 主进程已消失时, 若停止流程只差它, 继续完成停止
    fn finish_after_main_gone(&mut self) -> Vec<SmOutput> {
        if self
            .stage_stop()
            .is_some_and(|s| s.step == StopStep::Terminate)
            && !self.has_running_stop()
        {
            return self.finish_stop();
        }
        Vec::new()
    }

    /// 当前 active / sub 状态
    fn active_sub(&self) -> (UnitSta, ServiceSta) {
        (UnitSta::from(self.state), self.state)
    }

    /// 当前详细状态快照
    fn query_status(&self) -> ServiceStatusInfo {
        let (active, sub) = self.active_sub();
        ServiceStatusInfo {
            active,
            sub,
            pid: self.child_pid(),
            restart_count: self.restart_count,
            exit_status: self.exit_status,
            since: self.state_since,
        }
    }

    /// 是否 failed
    fn failed(&self) -> bool {
        matches!(self.state, ServiceSta::Failed)
    }

    /// 当前终止状态快照
    fn status(&self) -> ServiceStatus {
        ServiceStatus {
            failed: self.failed(),
            restart_count: self.restart_count,
            exit_status: self.exit_status,
            since: self.state_since,
        }
    }

    /// 构造退出请求动作 (上报状态, 由 ServiceD 回发 Exit)
    ///
    /// 调用后 `exiting` 置位: 之后到达的命令一律拒绝 (只回 Ok 或错误), 避免出现
    /// "命令看似成功, 但进程随即被 ServiceS 退出清理" 的竞态.
    fn request_exit(&mut self) -> Vec<SmOutput> {
        self.exiting = true;
        vec![SmOutput::RequestExit {
            status: self.status(),
        }]
    }

    /// 是否 active (Run / Exited / Reload)
    ///
    /// 与 systemd 的 `UNIT_IS_ACTIVE_OR_RELOADING` 对应: reload 期间单元仍然算 active,
    /// 因此 `try-restart` / `try-reload-or-restart` 在 reload 中会真的重启.
    fn service_active(&self) -> bool {
        matches!(
            self.state,
            ServiceSta::Running | ServiceSta::Exited | ServiceSta::Reload
        )
    }

    /// 是否有指定类别的运行中 SubProc
    fn has_running_kind(&self, kind: SubProcKind) -> bool {
        self.subs
            .iter()
            .any(|(name, info)| name.kind == kind && info.running())
    }

    /// 是否有停止阶段需要等待的运行中 SubProc (主进程 + ExecStop)
    fn has_running_stop(&self) -> bool {
        self.main.is_some() || self.has_running_kind(SubProcKind::Stop)
    }

    /// 启动限流的统计截止时间 (未启用限流时为 None)
    fn start_limit_cutoff(&self) -> Option<Instant> {
        let interval = self.conf.start_limit_interval_sec;
        (interval > 0).then(|| Instant::now() - Duration::from_secs(interval as u64))
    }

    /// 是否达到启动限流
    fn start_limit_hit(&self) -> bool {
        if self.conf.start_limit_burst == 0 {
            return false;
        }
        let Some(cutoff) = self.start_limit_cutoff() else {
            return false;
        };
        self.start_attempts.iter().filter(|t| **t >= cutoff).count()
            >= self.conf.start_limit_burst as usize
    }

    /// 记录一次启动尝试 (用于启动限流)
    fn record_start_attempt(&mut self) {
        let Some(cutoff) = self.start_limit_cutoff() else {
            return;
        };
        while self.start_attempts.front().is_some_and(|t| *t < cutoff) {
            self.start_attempts.pop_front();
        }
        self.start_attempts.push_back(Instant::now());
    }

    /// 重置 failed 状态与启动限流计数
    fn reset_failed(&mut self) {
        self.start_attempts.clear();
        if matches!(self.state, ServiceSta::Failed) {
            self.set_state(ServiceSta::Dead);
        }
    }

    /// 完成当前命令并清除正在执行的操作, 由 actor 选择对应的回执
    fn reply_op(&mut self, result: Result<(), SysdError>) -> Option<SmOutput> {
        self.op.take().map(|_| SmOutput::ReplyOp(result))
    }

    /// 开始启动阶段 (设置状态并启动第一条 `ExecStart`)
    ///
    /// 不负责记录启动限流, 也不重置自动重启次数与 op. 由调用方处理.
    fn begin_start(&mut self) -> Vec<SmOutput> {
        self.clear_kind(SubProcKind::Start);
        self.main = None;
        self.exit_status = None;
        self.restart_scheduled = false;
        self.start_completed = false;
        self.stage = Stage::Start(ExecSeq::new());

        let oneshot = self.conf.service.service_type == ServiceType::Oneshot;
        self.set_state(if oneshot {
            ServiceSta::Start
        } else {
            ServiceSta::Running
        });

        let mut actions = Vec::new();
        if oneshot
            && self.conf.service.timeout_start_sec > 0
            && !self.conf.service.exec_start.is_empty()
        {
            self.schedule_stage_timer(&mut actions);
        }
        actions.extend(self.spawn_next(SubProcKind::Start));
        actions
    }

    /// 启动当前阶段的下一条命令 (或结束当前阶段)
    fn spawn_next(&mut self, kind: SubProcKind) -> Vec<SmOutput> {
        if kind == SubProcKind::Stop
            && self
                .stage_stop()
                .is_some_and(|s| s.step == StopStep::Terminate)
        {
            return Vec::new();
        }
        let Some(next) = self.stage_exec(kind).map(|s| s.next) else {
            return Vec::new();
        };
        if next >= self.commands(kind).len() {
            return self.finish_stage(kind);
        }

        let cmdline = self.commands(kind)[next].clone();
        let name = SubProcName::new(kind, next);
        self.stage_exec_mut(kind)
            .expect("stage and command kind already checked")
            .next = next + 1;
        self.ignored.remove(&name);
        self.spawning = Some(name.clone());
        let spec = SpawnSpec {
            name,
            cmdline,
            cwd: self.conf.service.working_directory.clone().map(Into::into),
            env: self.conf.service.environment.clone(),
            create_no_window: self.conf.win.create_no_window,
        };
        vec![SmOutput::SpawnSubProc(spec)]
    }

    /// 当前阶段的命令已全部执行完
    fn finish_stage(&mut self, kind: SubProcKind) -> Vec<SmOutput> {
        match kind {
            SubProcKind::Start => self.complete_start(true),
            SubProcKind::Stop => self.terminate_main(),
            SubProcKind::Reload => self.finish_reload(Ok(())),
        }
    }

    /// 启动阶段结束 (最后一条 `ExecStart` 已退出, 或没有 `ExecStart`)
    ///
    /// 成功结束且 `RemainAfterExit=no` 时, 先进入停止阶段执行 `ExecStop`,
    /// 之后再进入终态. 失败结束直接进入终态 (不执行 `ExecStop`).
    fn complete_start(&mut self, success: bool) -> Vec<SmOutput> {
        let mut actions = Vec::new();
        self.cancel_stage_timer(&mut actions);
        self.stage = Stage::Idle;
        self.main = None;
        self.start_completed = success;

        // 成功结束且不需要保持 active: 先执行 ExecStop, 再进入终态
        if success
            && !self.conf.service.remain_after_exit
            && !self.conf.service.exec_stop.is_empty()
        {
            actions.extend(self.begin_stop_stage(StopMode::Stop, StopReason::Natural(true), true));
            return actions;
        }

        let result = if success {
            Ok(())
        } else {
            Err(SysdError::Failed(
                t!(
                    "sysd.execstart_exited",
                    status = self.exit_status.unwrap_or(1)
                )
                .to_string(),
            ))
        };
        actions.extend(self.finish_dead(success, result));
        actions
    }

    /// 进入终态 (Dead / Exited / Failed), 并按 `Restart` 策略决定是否自动重启.
    ///
    /// `success` 为进程是否成功退出, `result` 用于回复挂起的命令.
    /// 对应 systemd 的 `service_enter_dead()`.
    fn finish_dead(&mut self, success: bool, result: Result<(), SysdError>) -> Vec<SmOutput> {
        let mut actions = Vec::new();
        self.cancel_stage_timer(&mut actions);
        self.stage = Stage::Idle;
        self.main = None;

        let remain = self.conf.service.remain_after_exit;
        self.set_state(if success {
            if remain {
                ServiceSta::Exited
            } else {
                ServiceSta::Dead
            }
        } else {
            ServiceSta::Failed
        });

        // 用户已请求停止, 或单元保持 active (`RemainAfterExit=yes`): 不自动重启.
        // 后者对应 systemd: 单元停在 `active (exited)`, 不会进入 `service_enter_dead()`.
        let should_restart = !self.stop_requested()
            && !matches!(self.state, ServiceSta::Exited)
            && match self.conf.service.restart {
                RestartPolicy::Always => true,
                RestartPolicy::OnFailure => !success,
                RestartPolicy::No => false,
            };

        if should_restart {
            if self.start_limit_hit() {
                self.set_state(ServiceSta::Failed);
                actions.extend(self.reply_op(Err(failed_err())));
                actions.extend(self.request_exit());
                return actions;
            }
            self.record_start_attempt();
            self.set_state(ServiceSta::AutoRestartQueued);
            self.restart_count += 1;
            self.restart_scheduled = true;
            actions.extend(self.reply_op(result));
            actions.push(SmOutput::ScheduleTimer {
                kind: TimerKind::Restart,
                secs: self.conf.service.restart_sec,
            });
            return actions;
        }

        if matches!(self.state, ServiceSta::Exited) {
            actions.extend(self.reply_op(Ok(())));
            return actions;
        }

        let result = if self.failed() {
            match result {
                Err(e) => Err(e),
                Ok(()) => Err(failed_err()),
            }
        } else {
            Ok(())
        };
        actions.extend(self.reply_op(result));
        actions.extend(self.request_exit());
        actions
    }

    /// Start 命令
    fn begin_start_cmd(&mut self) -> Vec<SmOutput> {
        if self.main.is_some() || self.service_active() || matches!(self.state, ServiceSta::Start) {
            return vec![SmOutput::ReplyCmd(Ok(()))];
        }
        if self.start_limit_hit() {
            return self.fail_start_limit();
        }

        let mut actions = Vec::new();
        if self.restart_scheduled {
            actions.push(SmOutput::CancelTimer(TimerKind::Restart));
            self.restart_scheduled = false;
        }
        self.record_start_attempt();
        self.restart_count = 0;
        self.op = Some(Op::Start);
        actions.extend(self.begin_start());
        actions
    }

    /// 启动限流命中: 单元进入 failed 并退出
    ///
    /// 对应 `service_test_startable()` 的 `service_enter_dead(SERVICE_FAILURE_START_LIMIT_HIT)`.
    fn fail_start_limit(&mut self) -> Vec<SmOutput> {
        let mut actions = vec![res_err(t!("sysd.start_limit_hit").to_string())];
        if self.restart_scheduled {
            self.restart_scheduled = false;
            actions.push(SmOutput::CancelTimer(TimerKind::Restart));
        }
        self.cancel_stage_timer(&mut actions);
        self.stage = Stage::Idle;
        self.set_state(ServiceSta::Failed);
        actions.extend(self.request_exit());
        actions
    }

    /// Reload 命令
    fn begin_reload_cmd(&mut self) -> Vec<SmOutput> {
        if !self.service_active() {
            return vec![res_err(
                t!("sysd.unit_is_not_running", name = self.conf.name).to_string(),
            )];
        }
        self.op = Some(Op::Reload);
        self.begin_reload()
    }

    /// Restart 命令 (先停止, 再启动)
    fn begin_restart_cmd(&mut self) -> Vec<SmOutput> {
        if self.main.is_some() || self.service_active() {
            if self.start_limit_hit() {
                return vec![res_err(t!("sysd.start_limit_hit").to_string())];
            }
            self.record_start_attempt();
            self.restart_count = 0;
            self.op = Some(Op::Restart);
            self.restart_stop_stage()
        } else {
            self.begin_start_cmd()
        }
    }

    /// Stop / Kill 命令
    fn begin_stop_cmd(&mut self, mode: StopMode) -> Vec<SmOutput> {
        let mut actions = Vec::new();
        if self.restart_scheduled {
            self.restart_scheduled = false;
            actions.push(SmOutput::CancelTimer(TimerKind::Restart));
        }
        self.cancel_stage_timer(&mut actions);

        let active = self.service_active();
        let have_main = self.main.is_some();
        // 启动尚未完成时不执行 ExecStop
        let have_exec_stop = mode == StopMode::Stop
            && !self.conf.service.exec_stop.is_empty()
            && self.start_completed;

        if have_main || (active && have_exec_stop) {
            self.op = Some(if mode == StopMode::Kill {
                Op::Kill
            } else {
                Op::Stop
            });
            actions.extend(self.begin_stop_stage(mode, StopReason::Command, have_exec_stop));
        } else {
            self.stage = Stage::Idle;
            self.set_state(ServiceSta::Dead);
            actions.push(SmOutput::ReplyCmd(Ok(())));
            actions.extend(self.request_exit());
        }
        actions
    }

    /// Restart 的停止阶段
    fn restart_stop_stage(&mut self) -> Vec<SmOutput> {
        self.restart_scheduled = false;
        let mut actions = Vec::new();
        self.cancel_stage_timer(&mut actions);
        let run_exec_stop = !self.conf.service.exec_stop.is_empty() && self.start_completed;
        actions.extend(self.begin_stop_stage(StopMode::Stop, StopReason::Restart, run_exec_stop));
        actions
    }

    /// 进入停止阶段 (依次执行 ExecStop, 然后终止主进程)
    ///
    /// `run_exec_stop` 为 false 时跳过 `ExecStop`, 直接终止主进程
    /// (启动尚未完成, 或停止模式为强制终止).
    fn begin_stop_stage(
        &mut self,
        mode: StopMode,
        reason: StopReason,
        run_exec_stop: bool,
    ) -> Vec<SmOutput> {
        self.set_state(ServiceSta::Stop);

        self.clear_kind(SubProcKind::Stop);

        let timer = self.conf.service.timeout_stop_sec > 0;
        self.stage = Stage::Stop(StopStage {
            exec: ExecSeq {
                next: 0,
                timer,
                timeout_hit: false,
            },
            step: StopStep::ExecStop,
            mode,
            reason,
            failed: false,
        });

        let mut actions = Vec::new();
        if timer {
            actions.push(SmOutput::ScheduleTimer {
                kind: TimerKind::Stop,
                secs: self.conf.service.timeout_stop_sec,
            });
        }

        if mode == StopMode::Stop && run_exec_stop {
            actions.extend(self.spawn_next(SubProcKind::Stop));
        } else if self.main.is_some() {
            actions.extend(self.terminate_main());
        } else {
            actions.extend(self.finish_stop());
        }
        actions
    }

    /// 停止主进程时使用的控制命令
    fn stop_signal(&self) -> SubProcMI {
        if self.stage_stop().is_some_and(|s| s.mode == StopMode::Kill) {
            SubProcMI::Kill
        } else {
            SubProcMI::Term
        }
    }

    /// ExecStop 全部完成 (或跳过), 终止主进程; 没有主进程时直接完成停止
    fn terminate_main(&mut self) -> Vec<SmOutput> {
        let Some(main) = self.main.clone() else {
            return self.finish_stop();
        };
        self.set_stop_step(StopStep::Terminate);
        self.set_state(ServiceSta::StopSigterm);
        let cmd = self.stop_signal();
        vec![SmOutput::SubProc { name: main, cmd }]
    }

    /// 停止阶段完成
    ///
    /// 停止结果 (ExecStop 失败 / 无法启动 / 超时) 记为 failed.
    fn finish_stop(&mut self) -> Vec<SmOutput> {
        let Some(stop) = self.stage_stop().cloned() else {
            return Vec::new();
        };
        self.stage = Stage::Idle;

        let failed = stop.failed || stop.exec.timeout_hit;
        let mut actions = Vec::new();
        if stop.exec.timer {
            actions.push(SmOutput::CancelTimer(TimerKind::Stop));
        }

        match stop.reason {
            // 停止后重新启动
            StopReason::Restart => {
                actions.extend(self.begin_start());
                return actions;
            }
            // 自然退出触发的停止阶段结束: 回到终态处理 (含 Restart 策略)
            StopReason::Natural(success) => {
                // 期间收到了 stop / kill 命令: 按显式停止收尾
                if self.op.is_some() {
                    self.set_state(ServiceSta::Dead);
                    actions.extend(self.reply_op(Ok(())));
                    actions.extend(self.request_exit());
                    return actions;
                }
                actions.extend(self.finish_dead(success && !failed, Ok(())));
                return actions;
            }
            StopReason::Command => {}
        }

        self.set_state(if failed {
            ServiceSta::Failed
        } else {
            ServiceSta::Dead
        });
        self.main = None;

        // 停止结果的失败只反映在状态上, 命令本身仍算成功
        actions.extend(self.reply_op(Ok(())));
        actions.extend(self.request_exit());
        actions
    }

    /// 进入 reload 阶段 (依次执行 ExecReload)
    fn begin_reload(&mut self) -> Vec<SmOutput> {
        let prev = if self.main.is_some() {
            ServiceSta::Running
        } else {
            ServiceSta::Exited
        };

        self.clear_kind(SubProcKind::Reload);

        self.stage = Stage::Reload(ReloadStage {
            exec: ExecSeq::new(),
            prev,
        });
        self.set_state(ServiceSta::Reload);

        let mut actions = Vec::new();
        if self.conf.service.timeout_start_sec > 0 {
            self.schedule_stage_timer(&mut actions);
        }
        actions.extend(self.spawn_next(SubProcKind::Reload));
        actions
    }

    /// reload 阶段结束, 恢复之前状态
    fn finish_reload(&mut self, result: Result<(), SysdError>) -> Vec<SmOutput> {
        let mut actions = Vec::new();
        self.cancel_stage_timer(&mut actions);
        let prev = self.stage_reload().map(|r| r.prev);
        self.stage = Stage::Idle;

        let st = prev.unwrap_or(if self.main.is_some() {
            ServiceSta::Running
        } else {
            ServiceSta::Exited
        });
        self.set_state(st);

        actions.extend(self.reply_op(result));
        actions
    }

    /// 重启定时器到期
    fn handle_restart_timer(&mut self) -> Vec<SmOutput> {
        if !self.restart_scheduled {
            return Vec::new();
        }
        self.restart_scheduled = false;
        if self.op.is_some() || self.stop_requested() {
            return Vec::new();
        }
        self.begin_start()
    }

    /// 启动 / reload 阶段超时
    fn handle_start_timeout(&mut self) -> Vec<SmOutput> {
        let start_timer = self.stage_start().is_some_and(|s| s.timer);
        if start_timer {
            if let Some(start) = self.stage_start_mut() {
                start.timer = false;
                start.timeout_hit = true;
            }
            self.set_state(ServiceSta::StopSigterm);
            return self
                .main
                .clone()
                .map(|main| sub_cmd(main, SubProcMI::Kill))
                .unwrap_or_default();
        }

        if self.stage_reload().is_some_and(|r| r.exec.timer) {
            if let Some(reload) = self.stage_reload_mut() {
                reload.exec.timer = false;
            }
            return self.handle_reload_timeout();
        }

        Vec::new()
    }

    /// 停止阶段超时: 强制终止所有相关 SubProc
    fn handle_stop_timeout(&mut self) -> Vec<SmOutput> {
        let Some(stop) = self.stage_stop_mut() else {
            return Vec::new();
        };
        if !stop.exec.timer {
            return Vec::new();
        }
        stop.exec.timer = false;
        stop.exec.timeout_hit = true;

        let mut actions = Vec::new();
        self.kill_stopping_processes(&mut actions);
        if !self.has_running_stop() && !self.spawning_kind(SubProcKind::Stop) {
            actions.extend(self.finish_stop());
        }
        actions
    }

    /// reload 阶段超时: 强制终止 reload 进程
    fn handle_reload_timeout(&mut self) -> Vec<SmOutput> {
        if let Some(reload) = self.stage_reload_mut() {
            reload.exec.timeout_hit = true;
        }

        let mut actions = Vec::new();
        self.command_running(&mut actions, SubProcMI::Kill, |name| {
            name.kind == SubProcKind::Reload
        });
        if !self.has_running_kind(SubProcKind::Reload) && !self.spawning_kind(SubProcKind::Reload) {
            actions.extend(self.finish_reload(Err(failed_err())));
        }
        actions
    }
}

/// 构造命令错误响应动作
fn res_err(msg: impl Into<String>) -> SmOutput {
    SmOutput::ReplyCmd(Err(SysdError::Failed(msg.into())))
}

/// 构造通用失败错误
fn failed_err() -> SysdError {
    SysdError::Failed(t!("sysd.service_failed").to_string())
}

/// 构造 "被更高优先级命令中断" 错误
fn preempted(op: Op) -> SysdError {
    SysdError::Failed(t!("sysd.service_op_preempted", op = op.name()).to_string())
}

/// 构造向 SubProc 下发控制命令的动作
fn sub_cmd(name: SubProcName, cmd: SubProcMI) -> Vec<SmOutput> {
    vec![SmOutput::SubProc { name, cmd }]
}

/// 序列化启动尝试时间戳 (ISO 格式)
fn serialize_instants<S>(v: &VecDeque<Instant>, s: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    let v: Vec<String> = v.iter().map(instant_iso).collect();
    v.serialize(s)
}

#[cfg(test)]
mod test;
