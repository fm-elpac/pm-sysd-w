//! ServiceS actor 外壳 (tokio async task).
//!
//! [`ServiceS`] 是外部句柄 (MPSC 发送端), 外部消息 [`ServiceSM`] 以内部消息 [`M::M`]
//! 包装进入 actor.
//!
//! SubProc 的启动 / 退出事件通过 [`M::SubProc`] 回报, 启动失败通过
//! [`M::SubProcSpawnFailed`] 回报.
//!
//! 启动超时 / 停止超时定时器统一通过 [`M::Timer`] 回报,
//! 并携带代数以忽略已经取消但仍在队列中的旧事件.
//!
//! 外部消息与内部事件统一交给 [`Sm`] 状态机决策, actor 只逐条执行状态机输出的
//! [`SmOutput`] 动作, 不包含业务逻辑, 也不反复喂给状态机.
//!
//! actor 持有本 service 的所有运行中 SubProc (`sp: HashMap<String, SubProc>`),
//! 名称由状态机决定 (`start.0` / `stop.0` / `reload.0` 等).
//!
//! 状态变化时, actor 会先向 ServiceD 上报最新状态快照 (供广播查询使用),
//! 再执行状态机输出的动作与命令回执.
//!
//! ServiceS 不自行退出: 状态机需要退出时输出 [`SmOutput::RequestExit`], actor
//! 通过持有的 [`ServiceD`] 发送退出请求, 待 ServiceD 回发 [`ServiceSM::Exit`] 后退出.

use std::{collections::HashMap, fmt, sync::Arc};

use log::{debug, error, trace};
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
};

use crate::{
    conf::Unit,
    logd::{LogSrc, LogUnitSender},
    sysd::{
        SysdError, send_reply,
        service_d::{MS, ServiceD},
    },
    sysu::{ServiceSta, UnitSta},
};

use super::{
    proc::{SpawnSpec, SubProc, SubProcMI, SubProcMO, SubProcName},
    sm::{ServiceStatusInfo, Sm, SmInput, SmOutput, TimerKind},
};

mod m;

pub use m::{CmdReply, M, ServiceSM};

/// ServiceS 句柄 (供 ServiceD 发送消息)
#[derive(Clone)]
pub struct ServiceS {
    tx: mpsc::Sender<M>,
    /// unit 名称 (用于 Debug / 日志)
    name: String,
}

impl ServiceS {
    /// 启动一个 ServiceS, 返回句柄.
    ///
    /// `sd` 为 ServiceD 句柄, 供 ServiceS 发送退出请求.
    pub async fn spawn(
        conf: Unit,
        sender: LogUnitSender,
        sd: ServiceD,
        channel_capacity_n: usize,
    ) -> Self {
        let name = conf.name.clone();
        let log_src = Arc::new(sender.src("ServiceS").await);
        let (tx, rx) = mpsc::channel(channel_capacity_n);
        let self_tx = tx.clone();

        tokio::spawn(async move {
            Actor::new(rx, self_tx, conf, sender, log_src, sd)
                .run()
                .await
        });

        Self { tx, name }
    }

    /// 发送一条消息 (等待投递完成, 不等待处理/回执)
    pub async fn send(&self, msg: ServiceSM) -> Result<(), mpsc::error::SendError<ServiceSM>> {
        self.tx.send(M::M(msg)).await.map_err(|e| {
            mpsc::error::SendError(match e.0 {
                M::M(m) => m,
                _ => unreachable!("ServiceS::send never sends internal events"),
            })
        })
    }
}

impl fmt::Debug for ServiceS {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServiceS")
            .field("name", &self.name)
            .finish()
    }
}

/// actor 本体
pub struct Actor {
    /// 持有状态机
    sm: Sm,
    /// 消息接收端
    rx: mpsc::Receiver<M>,
    /// 消息发送端 (供后台任务回报内部事件)
    tx: mpsc::Sender<M>,
    /// unit 名称 (用于日志与退出请求)
    name: String,
    /// 当前 unit 的日志入口 (供创建 LogProc)
    sender: LogUnitSender,
    /// 当前 unit 的管理日志写入句柄 (src = "ServiceS")
    log_src: Arc<LogSrc>,
    /// ServiceD 句柄 (用于发送退出请求)
    sd: ServiceD,
    /// 本 service 的所有运行中 SubProc
    sp: HashMap<SubProcName, SubProc>,
    /// 定时器句柄与代数 (按类别取消或替换)
    timers: HashMap<TimerKind, (u64, JoinHandle<()>)>,
    /// 等待异步完成的命令回执 (同一时刻最多一个)
    pending_cmd: Option<CmdReply>,
    /// 最近一次上报给 ServiceD 的状态快照 (用于检测状态变化)
    reported: Option<ServiceStatusInfo>,
    /// 退出标记: 收到 [`ServiceSM::Exit`] 后主循环退出
    exit: bool,
}

impl Actor {
    /// 创建 actor (并构造初始状态机)
    fn new(
        rx: mpsc::Receiver<M>,
        tx: mpsc::Sender<M>,
        conf: Unit,
        sender: LogUnitSender,
        log_src: Arc<LogSrc>,
        sd: ServiceD,
    ) -> Self {
        trace!("{} new", conf.name);

        let name = conf.name.clone();
        Self {
            sm: Sm::new(conf),
            rx,
            tx,
            name,
            sender,
            log_src,
            sd,
            sp: HashMap::new(),
            timers: HashMap::new(),
            pending_cmd: None,
            reported: None,
            exit: false,
        }
    }

    /// actor 主循环
    pub async fn run(mut self) {
        trace!("{} run", self.name());

        // 初始状态上报: 让 ServiceD 无需创建即可持有最新快照
        self.report_status().await;

        while let Some(m) = self.rx.recv().await {
            trace!("{} recv {:?}", self.name(), m);

            match m {
                M::M(ServiceSM::Cmd(op, reply)) => {
                    let actions = self.step(SmInput::Cmd(op)).await;
                    // 同步完成的命令直接回复, 异步命令在动作执行完后挂起回执
                    self.exec_actions_cmd(actions, reply).await;
                }
                M::M(ServiceSM::QueryState(reply)) => {
                    let actions = self.step(SmInput::QueryState).await;
                    self.exec_actions_state(actions, reply).await;
                }
                M::M(ServiceSM::QueryStatus(reply)) => {
                    let actions = self.step(SmInput::QueryStatus).await;
                    self.exec_actions_status(actions, reply).await;
                }
                M::M(ServiceSM::Exit) => {
                    self.exit = true;
                }
                M::SubProc(mo) => {
                    self.log_subproc(&mo).await;
                    if !matches!(mo, SubProcMO::Started(_)) {
                        self.sp.remove(&mo.info().name);
                    }
                    let actions = self.step(SmInput::SubProc(mo)).await;
                    self.exec_actions(actions).await;
                }
                M::SubProcSpawnFailed { name, err } => {
                    error!(
                        "{}",
                        t!(
                            "sysd.err_subproc_spawn_failed",
                            name = self.name(),
                            sub = name,
                            err = err
                        )
                    );
                    let actions = self.step(SmInput::SubProcSpawnFailed { name, err }).await;
                    self.exec_actions(actions).await;
                }
                M::SubProcControlFailed { name, err } => {
                    let actions = self.step(SmInput::SubProcControlFailed { name, err }).await;
                    self.exec_actions(actions).await;
                }
                M::Timer { kind, generation } => {
                    // 旧定时器取消后其事件仍可能留在队列中, 只处理当前代数
                    let current = self
                        .timers
                        .get(&kind)
                        .is_some_and(|(g, _)| *g == generation);
                    if current {
                        self.timers.remove(&kind);
                        let actions = self.step(SmInput::Timer { kind, generation }).await;
                        self.exec_actions(actions).await;
                    } else {
                        trace!(
                            "{} ignore stale {:?} timer generation {}",
                            self.name(),
                            kind,
                            generation
                        );
                    }
                }
            }

            if self.exit {
                break;
            }
        }

        trace!("{} exit", self.name());
    }

    /// 处理一条状态机输入, 并在可观察状态变化时向 ServiceD 上报.
    ///
    /// 上报在动作执行之前完成, 保证 ServiceD 先更新缓存, 再收到命令回执.
    async fn step(&mut self, input: SmInput) -> Vec<SmOutput> {
        let actions = self.sm.t(input);
        self.report_status().await;
        actions
    }

    /// 状态变化时向 ServiceD 上报最新状态快照
    async fn report_status(&mut self) {
        let info = self.sm.status_info();
        if self.reported == Some(info) {
            return;
        }
        self.reported = Some(info);

        if self
            .sd
            .send_s(MS::StatusReport {
                name: self.name.clone(),
                status: info,
            })
            .await
            .is_err()
        {
            error!(
                "{}",
                t!("sysd.err_status_report_failed", name = self.name())
            );
        }
    }

    /// 逐条执行状态机输出的动作 (Cmd 命令路径).
    ///
    /// 先执行不依赖回执的动作 (见 [`Self::exec_action`]), 再处理回执.
    /// `SmOutput::ReplyCmd` 回复当前命令, `SmOutput::ReplyOp` 回复当前或之前挂起的
    /// 命令, `SmOutput::ReplyPending` 回复被中断的旧命令. `SmOutput::DeferCmd`
    /// 将当前命令挂起到 [`Actor::pending_cmd`].
    async fn exec_actions_cmd(&mut self, actions: Vec<SmOutput>, reply: CmdReply) {
        let mut reply = Some(reply);

        for a in actions {
            let Some(a) = self.exec_action(a).await else {
                continue;
            };
            match a {
                SmOutput::ReplyCmd(result) => {
                    send_reply(reply.take().unwrap(), result);
                }
                SmOutput::ReplyOp(result) => {
                    let t = match reply.take() {
                        Some(t) => t,
                        None => self
                            .pending_cmd
                            .take()
                            .expect("ReplyOp without current or pending Cmd"),
                    };
                    send_reply(t, result);
                }
                SmOutput::ReplyPending(result) => {
                    let t = self
                        .pending_cmd
                        .take()
                        .expect("ReplyPending without pending Cmd");
                    send_reply(t, result);
                }
                SmOutput::DeferCmd => {
                    let t = reply.take().unwrap();
                    assert!(
                        self.pending_cmd.is_none(),
                        "at most one command can be pending"
                    );
                    self.pending_cmd = Some(t);
                }
                _ => unreachable!("unexpected ServiceS action for Cmd reply"),
            }
        }

        if reply.is_some() {
            unreachable!("message reply was not used");
        }
    }

    /// 逐条执行状态机输出的动作 (QueryState 路径, 回执为 active / sub 状态)
    async fn exec_actions_state(
        &mut self,
        actions: Vec<SmOutput>,
        reply: oneshot::Sender<(UnitSta, ServiceSta)>,
    ) {
        let mut reply = Some(reply);

        for a in actions {
            let Some(a) = self.exec_action(a).await else {
                continue;
            };
            match a {
                SmOutput::ReplyState(state) => {
                    send_reply(reply.take().unwrap(), state);
                }
                _ => unreachable!("unexpected ServiceS action for state reply"),
            }
        }

        if reply.is_some() {
            unreachable!("message reply was not used");
        }
    }

    /// 逐条执行状态机输出的动作 (QueryStatus 路径, 回执为详细状态)
    async fn exec_actions_status(
        &mut self,
        actions: Vec<SmOutput>,
        reply: oneshot::Sender<ServiceStatusInfo>,
    ) {
        let mut reply = Some(reply);

        for a in actions {
            let Some(a) = self.exec_action(a).await else {
                continue;
            };
            match a {
                SmOutput::ReplyStatus(status) => {
                    send_reply(reply.take().unwrap(), status);
                }
                _ => unreachable!("unexpected ServiceS action for status reply"),
            }
        }

        if reply.is_some() {
            unreachable!("message reply was not used");
        }
    }

    /// 逐条执行状态机输出的动作 (内部事件路径, 无当前回执).
    ///
    /// SubProc 事件与定时器到期可能完成之前挂起的命令, 通过 [`Actor::pending_cmd`]
    /// 回复 (见 [`SmOutput::ReplyOp`] / [`SmOutput::ReplyPending`]).
    async fn exec_actions(&mut self, actions: Vec<SmOutput>) {
        for a in actions {
            let Some(a) = self.exec_action(a).await else {
                continue;
            };
            match a {
                SmOutput::ReplyOp(result) => {
                    let t = self
                        .pending_cmd
                        .take()
                        .expect("ReplyOp without pending Cmd");
                    send_reply(t, result);
                }
                SmOutput::ReplyPending(result) => {
                    let t = self
                        .pending_cmd
                        .take()
                        .expect("ReplyPending without pending Cmd");
                    send_reply(t, result);
                }
                _ => unreachable!("unexpected ServiceS action without reply"),
            }
        }
    }

    /// 执行一个不依赖回执类型的动作.
    ///
    /// 支持则执行并返回 `None`. 不支持则原样返回, 由调用方处理.
    async fn exec_action(&mut self, a: SmOutput) -> Option<SmOutput> {
        match a {
            SmOutput::SpawnSubProc(spec) => {
                self.spawn_subproc(spec).await;
                None
            }
            SmOutput::SubProc { name, cmd } => {
                match self.control_subproc(name.clone(), cmd).await {
                    Ok(()) => {}
                    Err(e) => {
                        if self
                            .tx
                            .send(M::SubProcControlFailed { name, err: e })
                            .await
                            .is_err()
                        {
                            error!(
                                "{}",
                                t!("sysd.err_subproc_event_closed", name = self.name())
                            );
                        }
                    }
                }
                None
            }
            SmOutput::ScheduleTimer {
                kind,
                secs,
                generation,
            } => {
                self.schedule_timer(kind, secs, generation);
                None
            }
            SmOutput::CancelTimer(kind) => {
                self.cancel_timer(kind);
                None
            }
            SmOutput::RequestExit { status, cause } => {
                debug!("service `{}` terminated", self.name());

                if self
                    .sd
                    .send_s(MS::ExitRequest {
                        name: self.name().to_string(),
                        status,
                        cause,
                    })
                    .await
                    .is_err()
                {
                    error!("{}", t!("sysd.err_exit_request_failed", name = self.name()));
                }
                None
            }
            o => Some(o),
        }
    }

    /// unit 名称
    fn name(&self) -> &str {
        &self.name
    }

    /// 记录 SubProc 事件日志
    async fn log_subproc(&self, mo: &SubProcMO) {
        match mo {
            SubProcMO::Started(info) => {
                self.log_src
                    .info(&t!(
                        "sysd.subproc_started",
                        name = info.name,
                        pid = info.pid.unwrap_or(0)
                    ))
                    .await;
            }
            SubProcMO::Exited(info) => {
                let code = match info.exit_code {
                    Some(c) => c.to_string(),
                    None => "-".to_string(),
                };
                if info.success {
                    self.log_src
                        .info(&t!("sysd.subproc_exited", name = info.name, code = code))
                        .await;
                } else {
                    self.log_src
                        .error(&t!(
                            "sysd.err_subproc_exited_failed",
                            name = info.name,
                            code = code
                        ))
                        .await;
                }
            }
            SubProcMO::WaitFailed { info, err } => {
                self.log_src
                    .error(&t!(
                        "sysd.err_subproc_wait_failed",
                        name = info.name,
                        err = err
                    ))
                    .await;
            }
            SubProcMO::ControlFailed { info, err } => {
                self.log_src
                    .error(&t!(
                        "sysd.err_subproc_kill_failed",
                        name = info.name,
                        err = err
                    ))
                    .await;
            }
        }
    }

    /// 启动一个 SubProc.
    ///
    /// 新 SubProc 由监视任务上报 [`SubProcMO::Started`], 成功后插入 [`Actor::sp`].
    async fn spawn_subproc(&mut self, spec: SpawnSpec) {
        let name = spec.name.clone();
        let sender = self.sender.clone();
        let tx = self.tx.clone();

        let r = SubProc::spawn(spec, &sender, tx, M::SubProc).await;

        match r {
            Ok(sp) => {
                debug!(
                    "service `{}` spawned subproc `{}` (pid {:?})",
                    self.name(),
                    sp.name(),
                    sp.pid()
                );
                self.sp.insert(name, sp);
            }
            Err(e) => {
                if self
                    .tx
                    .send(M::SubProcSpawnFailed { name, err: e })
                    .await
                    .is_err()
                {
                    error!(
                        "{}",
                        t!("sysd.err_subproc_event_closed", name = self.name())
                    );
                }
            }
        }
    }

    /// 向 SubProc 下发控制命令
    async fn control_subproc(
        &mut self,
        name: SubProcName,
        cmd: SubProcMI,
    ) -> Result<(), SysdError> {
        let Some(sp) = self.sp.get(&name) else {
            return Err(SysdError::Failed(
                t!("sysd.err_subproc_missing", name = self.name(), sub = name).to_string(),
            ));
        };
        let r = match cmd {
            SubProcMI::Term => sp.term().await,
            SubProcMI::Kill => sp.kill().await,
        };
        if let Err(ref e) = r {
            error!(
                "{}",
                t!(
                    "sysd.err_subproc_control_failed",
                    name = self.name(),
                    sub = name,
                    err = e
                )
            );
        }
        r
    }

    /// 安排定时器, 同时取消同类别的旧定时器
    fn schedule_timer(&mut self, kind: TimerKind, secs: u32, generation: u64) {
        self.cancel_timer(kind);
        let tx = self.tx.clone();
        let name = self.name().to_string();
        debug!(
            "service `{}` schedule {:?} generation {} in {}s",
            self.name(),
            kind,
            generation,
            secs
        );
        let handle = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(secs as u64)).await;
            if tx.send(M::Timer { kind, generation }).await.is_err() {
                debug!("service `{}` timer: ServiceS stopped", name);
            }
        });
        self.timers.insert(kind, (generation, handle));
    }

    /// 取消定时器
    fn cancel_timer(&mut self, kind: TimerKind) {
        if let Some((_, h)) = self.timers.remove(&kind) {
            h.abort();
        }
    }
}

impl fmt::Debug for Actor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ServiceSActor")
    }
}

#[cfg(test)]
mod test;
