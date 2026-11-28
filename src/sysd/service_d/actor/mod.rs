//! ServiceD actor 外壳 (tokio async task).
//!
//! [`ServiceD`] 是外部句柄 (MPSC 发送端), 外部消息 [`ServiceDM`] 以内部消息 [`M::M`]
//! 包装进入 actor, ServiceS 通过 [`M::S`] 回报退出请求.
//!
//! actor 持有 ServiceS 句柄, 负责创建 / 启动 ServiceS, 转发命令,
//! 维护查询缓存与启动限流.
//! 重启相关逻辑由并行的 [`ServiceRestart`] actor 处理.
//!
//! ## 与 ServiceRestart 的协作
//!
//! - restart 类命令: 先转发给 ServiceRestart 决策. 活跃 service 由本 actor 向
//!   ServiceS 发送 [`ServiceOp::Restart`]. 不活跃 service 由 ServiceRestart 经
//!   UnitD 启动.
//!
//! - start / stop / kill 等命令: 先通知 ServiceRestart
//!   确认并取消等待中的自动重启.
//!   只有 stop / kill 会取消已交给 ServiceS 的手动 restart,
//!   再按原逻辑转发给 ServiceS, 避免重启与停止的竞态.
//!
//! - ServiceS 退出: 本 actor 记录查询缓存后, 把退出事件转发给 ServiceRestart,
//!   后续处理不再参与.
//!
//! - ServiceRestart 通过独立的 unbounded 通道更新重启次数 / 最近状态缓存.
//!
//! - daemon-reload 成功后, UnitD 把已从配置移除但仍运行的 unit 的 `LogUnit`
//!   通过 [`ServiceDM::Reload`] 交给本 actor 代为持有. 对应 service 停止或
//!   actor 退出时, 先调用 `LogUnit::exit()` 再丢弃.
//!
//! 创建 ServiceS 时, 先同步登记句柄与 active 状态, 再投递初始命令,
//! 消除 "ServiceS 提前退出回报先于句柄登记" 的竞态.

use std::{
    collections::{HashMap, hash_map::Entry},
    fmt,
};

use log::{error, trace};
use tokio::sync::{mpsc, oneshot};

use crate::{
    conf::Unit,
    jsonl::{SdReqUnitOp, SdRes},
    logd::{LogUnit, LogUnitSender},
    sysd::{
        SysdError, send_reply,
        service_d::{
            ServiceCmdUnit,
            restart::{RestartAck, ServiceRestart, ServiceRestartM},
        },
        service_s::{ServiceExitCause, ServiceS, ServiceSM, ServiceStatusInfo},
        unit_d::UnitD,
    },
};

use super::{
    query,
    sm::{ServiceOp, Sm, SmInput, SmOutput},
};

mod m;

pub use m::{M, MS, RS, ServiceDM, ServiceDR};

impl ServiceOp {
    /// 构造携带回执的 [`ServiceSM`] 消息
    fn into_sm(self, reply: oneshot::Sender<Result<(), SysdError>>) -> ServiceSM {
        ServiceSM::Cmd(self, reply)
    }
}

/// ServiceD 句柄
#[derive(Clone)]
pub struct ServiceD {
    tx: mpsc::Sender<M>,
    rs_tx: mpsc::UnboundedSender<RS>,
}

impl ServiceD {
    /// 启动 ServiceD actor (同时启动内部的 ServiceRestart), 返回句柄
    pub fn spawn(channel_capacity_n: usize, unitd: UnitD) -> Self {
        let (tx, rx) = mpsc::channel(channel_capacity_n);
        let (rs_tx, rs_rx) = mpsc::unbounded_channel();

        let restart = ServiceRestart::spawn(
            channel_capacity_n,
            unitd,
            Self {
                tx: tx.clone(),
                rs_tx: rs_tx.clone(),
            },
        );

        let self_tx = tx.clone();
        let actor_rs_tx = rs_tx.clone();
        tokio::spawn(async move {
            Actor::new(rx, rs_rx, self_tx, actor_rs_tx, channel_capacity_n, restart)
                .run()
                .await
        });

        Self { tx, rs_tx }
    }

    /// 发送一条消息 (等待投递完成, 不等待处理/回执)
    pub async fn send(&self, m: ServiceDM) -> Result<(), mpsc::error::SendError<ServiceDM>> {
        self.tx.send(M::M(m)).await.map_err(|e| {
            mpsc::error::SendError(match e.0 {
                M::M(m) => m,
                _ => unreachable!("ServiceD::send never sends ServiceS messages"),
            })
        })
    }

    /// 发送一条 ServiceS 回报消息 (等待投递完成, 不等待处理/回执)
    pub async fn send_s(&self, m: MS) -> Result<(), mpsc::error::SendError<MS>> {
        self.tx.send(M::S(m)).await.map_err(|e| {
            mpsc::error::SendError(match e.0 {
                M::S(m) => m,
                _ => unreachable!("ServiceD::send_s never sends external messages"),
            })
        })
    }

    /// 发送一条 ServiceRestart 的缓存更新 (仅用于查询)
    pub fn send_r(&self, rs: RS) -> Result<(), mpsc::error::SendError<RS>> {
        self.rs_tx.send(rs)
    }
}

impl fmt::Debug for ServiceD {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ServiceD")
    }
}

/// actor 本体
pub struct Actor {
    /// 持有状态机
    sm: Sm,
    /// 消息接收端
    rx: mpsc::Receiver<M>,
    /// ServiceRestart 缓存更新接收端
    rs_rx: mpsc::UnboundedReceiver<RS>,
    /// 消息发送端 (供构造 ServiceS 持有的 ServiceD 句柄)
    tx: mpsc::Sender<M>,
    /// ServiceRestart 缓存更新发送端 (供构造 ServiceS 持有的 ServiceD 句柄)
    rs_tx: mpsc::UnboundedSender<RS>,
    /// ServiceS 邮箱通道容量
    channel_capacity_n: usize,
    /// ServiceRestart 句柄
    restart: ServiceRestart,
    /// 活跃 ServiceS 句柄 (状态机不持有句柄, 由 actor 持有)
    handles: HashMap<String, ServiceS>,
    /// daemon-reload 后从配置移除, 但仍有运行中 service 的 unit 日志入口.
    ///
    /// 对应 service 停止后调用 [`LogUnit::exit`] 再丢弃.
    retired: HashMap<String, LogUnit>,
    /// 等待 StopAll 完成后的回执 (发起 StopAll 时设置)
    pending_stop_all: Option<oneshot::Sender<Result<(), SysdError>>>,
    /// 等待 KillAll 完成后的回执 (发起 KillAll 时设置)
    pending_kill_all: Option<oneshot::Sender<Result<(), SysdError>>>,
    /// 退出标记: 收到 [`SmOutput::Exit`] 后主循环退出
    exit: bool,
}

impl Actor {
    /// 创建 actor
    fn new(
        rx: mpsc::Receiver<M>,
        rs_rx: mpsc::UnboundedReceiver<RS>,
        tx: mpsc::Sender<M>,
        rs_tx: mpsc::UnboundedSender<RS>,
        channel_capacity_n: usize,
        restart: ServiceRestart,
    ) -> Self {
        trace!("new");

        Self {
            sm: Sm::new(),
            rx,
            rs_rx,
            tx,
            rs_tx,
            channel_capacity_n,
            restart,
            handles: HashMap::new(),
            retired: HashMap::new(),
            pending_stop_all: None,
            pending_kill_all: None,
            exit: false,
        }
    }

    /// actor 主循环
    pub async fn run(mut self) {
        trace!("run");

        loop {
            tokio::select! {
                biased;
                Some(rs) = self.rs_rx.recv() => {
                    let a = self.sm.t(match rs {
                        RS::RestartCount { name, count } => {
                            SmInput::SetRestartCount { name, count }
                        }
                        RS::LastStatus { name, status } => {
                            SmInput::SetLastStatus { name, status }
                        }
                    });
                    debug_assert!(a.is_empty());
                }
                msg = self.rx.recv() => {
                    let Some(m) = msg else {
                        break;
                    };
                    trace!("recv {:?}", m);

                    match m {
                        M::M(ServiceDM::Unit(cmd, log, reply)) => {
                            self.handle_unit(cmd, log, reply).await;
                        }
                        M::M(ServiceDM::StartMany(services, logs, reply)) => {
                            let names = services.iter().map(|(name, _)| name.clone()).collect();
                            match self.confirm_start_many(names).await {
                                Ok(()) => {
                                    let a = self.sm.t(SmInput::StartMany(services));
                                    self.exec_start_many(a, logs, reply).await;
                                }
                                Err(e) => {
                                    error!("{}", t!("sysd.err_start_confirm", err = e));
                                    send_reply(reply, Err(e));
                                }
                            }
                        }
                        M::StartManyDone(result, reply) => {
                            let a = self.sm.t(SmInput::StartManyDone(result));
                            self.exec_actions_d(a, None, reply).await;
                        }
                        M::M(ServiceDM::StopAll(reply)) => {
                            self.cancel_restart_all().await;
                            let a = self.sm.t(SmInput::StopAll);
                            self.exec_actions_d(a, None, reply).await;
                        }
                        M::M(ServiceDM::KillAll(reply)) => {
                            self.cancel_restart_all().await;
                            let a = self.sm.t(SmInput::KillAll);
                            self.exec_actions_d(a, None, reply).await;
                        }
                        M::M(ServiceDM::Reload(r)) => {
                            self.handle_reload(r).await;
                        }
                        M::M(ServiceDM::QueryState { name, reply }) => {
                            query::spawn_query_state(
                                self.handles.get(&name).cloned(),
                                self.sm.last_status(&name),
                                reply,
                            );
                        }
                        M::M(ServiceDM::QueryStatus { name, reply }) => {
                            query::spawn_query_status(
                                self.handles.get(&name).cloned(),
                                self.sm.last_status(&name),
                                self.sm.restart_count(&name),
                                reply,
                            );
                        }
                        M::M(ServiceDM::QueryStates { names, reply }) => {
                            let items = names
                                .into_iter()
                                .map(|name| {
                                    let (active, sub) = self.sm.active_sub(&name);
                                    (name, active, sub)
                                })
                                .collect();
                            send_reply(reply, items);
                        }
                        M::M(ServiceDM::QueryRunningUnit { name, reply }) => {
                            send_reply(reply, self.sm.running_unit(&name));
                        }
                        M::M(ServiceDM::QueryRunningUnits { reply }) => {
                            send_reply(reply, self.sm.running_units());
                        }
                        M::M(ServiceDM::QueryPid { pid, reply }) => {
                            send_reply(reply, self.sm.pid_service(pid));
                        }
                        M::S(MS::StatusReport { name, status }) => {
                            let a = self.sm.t(SmInput::StatusReport { name, status });
                            debug_assert!(a.is_empty());
                        }
                        M::S(MS::ExitRequest {
                            name,
                            status,
                            cause,
                        }) => {
                            self.handle_exit_request(name, status, cause).await;
                        }
                    }
                }
            }
            if self.exit {
                break;
            }
        }

        self.exit_retired().await;
        trace!("exit");
    }

    /// 处理一条单个 unit 操作
    async fn handle_unit(
        &mut self,
        cmd: ServiceCmdUnit,
        log: Option<LogUnitSender>,
        reply: oneshot::Sender<SdRes>,
    ) {
        if cmd.op.is_restart() {
            self.handle_restart_cmd(cmd, reply).await;
            return;
        }

        if matches!(cmd.op, SdReqUnitOp::Start) {
            if let Err(e) = self.confirm_start(&cmd.name, cmd.from_restart).await {
                error!("{}", t!("sysd.err_start_confirm", err = e));
                send_reply(reply, SdRes::err(e.to_string()));
                return;
            }
        } else if matches!(cmd.op, SdReqUnitOp::Reload) && !self.handles.contains_key(&cmd.name) {
            // 未运行时的 reload 只会返回错误, 不取消等待中的自动重启
        } else {
            self.cancel_restart(&cmd.name, cmd.op.clone()).await;
        }

        let a = self.sm.t(SmInput::Unit(cmd));
        self.exec_actions_r(a, log, reply).await;
    }

    /// 处理 restart 类命令
    async fn handle_restart_cmd(&mut self, cmd: ServiceCmdUnit, reply: oneshot::Sender<SdRes>) {
        let name = cmd.name.clone();
        let active = self.handles.contains_key(&name);
        let pass_cmd = cmd.clone();
        let (ack_tx, ack_rx) = oneshot::channel();

        if self
            .restart
            .send(ServiceRestartM::Restart {
                cmd,
                active,
                reply,
                ack: ack_tx,
            })
            .await
            .is_err()
        {
            error!(
                "{}",
                t!(
                    "sysd.err_send_stopped",
                    what = "restart command",
                    dest = "ServiceRestart"
                )
            );
            return;
        }

        match ack_rx.await {
            Ok(RestartAck::Pass(reply)) => {
                let a = self.sm.t(SmInput::Unit(pass_cmd));
                self.exec_actions_r(a, None, reply).await;
            }
            Ok(RestartAck::SendRestart) => {
                self.send_restart_to_service_s(name).await;
            }
            Ok(RestartAck::Done) => {}
            Err(_) => {
                error!(
                    "{}",
                    t!(
                        "sysd.err_send_stopped",
                        what = "restart ack",
                        dest = "ServiceRestart"
                    )
                );
            }
        }
    }

    /// 向 ServiceS 发送 restart 命令, 并把失败结果回传给 ServiceRestart
    async fn send_restart_to_service_s(&mut self, name: String) {
        let Some(handle) = self.handles.get(&name).cloned() else {
            error!("{}", t!("sysd.err_not_running", name = name));
            let msg = t!("sysd.err_unit_not_running", name = name).to_string();
            self.notify_restart_command_failed(name, msg).await;
            return;
        };

        let (svc_tx, svc_rx) = oneshot::channel();
        if handle
            .send(ServiceSM::Cmd(ServiceOp::Restart, svc_tx))
            .await
            .is_err()
        {
            error!("{}", t!("sysd.err_stopped_before_command", name = name));
            let msg = t!("sysd.err_stopped", name = "service").to_string();
            self.notify_restart_command_failed(name, msg).await;
            return;
        }

        let restart = self.restart.clone();
        tokio::spawn(async move {
            let result = match svc_rx.await {
                // restart 命令被 ServiceS 接受: 等待退出事件
                Ok(Ok(())) => return,
                Ok(Err(e)) => e,
                Err(_) => SysdError::failed(t!("sysd.err_stopped", name = "service").to_string()),
            };
            send_restart_command_done(&restart, name, Err(result), "restart-command-done").await;
        });
    }

    /// 通知 ServiceRestart: 向 ServiceS 发送 restart 失败
    async fn notify_restart_command_failed(&self, name: String, msg: String) {
        send_restart_command_done(
            &self.restart,
            name,
            Err(SysdError::failed(msg)),
            "restart-command-failed",
        )
        .await;
    }

    /// 向 ServiceRestart 发送取消消息并等待确认
    async fn cancel_restart_msg(
        &self,
        what: &'static str,
        what_ack: &'static str,
        m: impl FnOnce(oneshot::Sender<()>) -> ServiceRestartM,
    ) {
        let (tx, rx) = oneshot::channel();
        if self.restart.send(m(tx)).await.is_err() {
            error!(
                "{}",
                t!(
                    "sysd.err_send_stopped",
                    what = what,
                    dest = "ServiceRestart"
                )
            );
            return;
        }
        if rx.await.is_err() {
            error!(
                "{}",
                t!(
                    "sysd.err_send_stopped",
                    what = what_ack,
                    dest = "ServiceRestart"
                )
            );
        }
    }

    /// 命令前同步: 取消一个 unit 等待中的重启
    async fn cancel_restart(&mut self, name: &str, op: SdReqUnitOp) {
        let name = name.to_string();
        self.cancel_restart_msg("restart-cancel", "restart-cancel-ack", |reply| {
            ServiceRestartM::Cancel { name, op, reply }
        })
        .await;
    }

    /// 执行单个 start 前, 让 ServiceRestart 确认并取消失效的旧启动
    async fn confirm_start(&self, name: &str, from_restart: Option<u64>) -> Result<(), SysdError> {
        let (tx, rx) = oneshot::channel();
        self.restart
            .send(ServiceRestartM::Start {
                name: name.to_string(),
                from_restart,
                reply: tx,
            })
            .await
            .map_err(|_| {
                SysdError::Failed(t!("sysd.err_stopped", name = "ServiceRestart").to_string())
            })?;
        rx.await.map_err(|_| {
            SysdError::Failed(t!("sysd.err_stopped", name = "ServiceRestart").to_string())
        })?
    }

    /// 执行批量 start 前, 让 ServiceRestart 确认并取消失效的旧启动
    async fn confirm_start_many(&self, names: Vec<String>) -> Result<(), SysdError> {
        let (tx, rx) = oneshot::channel();
        self.restart
            .send(ServiceRestartM::StartMany { names, reply: tx })
            .await
            .map_err(|_| {
                SysdError::Failed(t!("sysd.err_stopped", name = "ServiceRestart").to_string())
            })?;
        rx.await.map_err(|_| {
            SysdError::Failed(t!("sysd.err_stopped", name = "ServiceRestart").to_string())
        })?
    }

    /// 退出前取消全部等待中的重启
    async fn cancel_restart_all(&mut self) {
        self.cancel_restart_msg("restart-cancel-all", "restart-cancel-all-ack", |reply| {
            ServiceRestartM::CancelAll { reply }
        })
        .await;
    }

    /// 处理 ServiceS 退出请求
    async fn handle_exit_request(
        &mut self,
        name: String,
        status: ServiceStatusInfo,
        cause: ServiceExitCause,
    ) {
        let handle = self.handles.remove(&name);
        let a = self.sm.t(SmInput::ServiceTerminated {
            name: name.clone(),
            status,
            cause,
        });
        debug_assert!(a.is_empty());

        if self
            .restart
            .send(ServiceRestartM::ServiceExit {
                name: name.clone(),
                status,
                cause,
            })
            .await
            .is_err()
        {
            error!(
                "{}",
                t!(
                    "sysd.err_send_stopped",
                    what = "service-exit",
                    dest = "ServiceRestart"
                )
            );
        }

        match handle {
            Some(h) => {
                if h.send(ServiceSM::Exit).await.is_err() {
                    error!("{}", t!("sysd.err_stopped_before_exit", name = name));
                }
            }
            None => {
                error!("{}", t!("sysd.err_exit_no_handle", name = name));
            }
        }
        // 对应 service 已退出: 丢弃为其保留的 LogUnit (若有)
        if let Some(unit) = self.retired.remove(&name) {
            unit.exit().await;
        }
        self.maybe_finish_exit();
    }

    /// 处理 daemon-reload 成功后同步的 LogUnit.
    ///
    /// 仍有运行中 service 的 unit 继续保留 (直到 service 退出).
    /// 没有运行中 service 的 unit 立即退出其 LogUnit 并丢弃.
    async fn handle_reload(&mut self, r: ServiceDR) {
        for (name, unit) in r.units {
            if !self.handles.contains_key(&name) {
                unit.exit().await;
                continue;
            }
            // 已有更早回收的 LogUnit (仍被运行中 service 使用), 丢弃新的
            match self.retired.entry(name) {
                Entry::Occupied(_) => unit.exit().await,
                Entry::Vacant(v) => {
                    v.insert(unit);
                }
            }
        }
    }

    /// 退出前丢弃全部保留的 LogUnit
    async fn exit_retired(&mut self) {
        for (_, unit) in std::mem::take(&mut self.retired) {
            unit.exit().await;
        }
    }

    /// 读取 retained LogUnit 的日志写入入口
    fn retired_sender(&self, name: &str) -> Option<LogUnitSender> {
        self.retired.get(name).map(|u| u.sender())
    }

    /// 执行状态机输出的动作列表 (Unit 命令路径, 回执为 `SdRes`)
    async fn exec_actions_r(
        &mut self,
        actions: Vec<SmOutput>,
        log: Option<LogUnitSender>,
        reply: oneshot::Sender<SdRes>,
    ) {
        // reply 只能使用一次, 重复使用说明状态机输出有 BUG
        let mut reply = Some(reply);
        let mut log = log;

        for a in actions {
            match a {
                SmOutput::Reply(resp) => {
                    send_reply(reply.take().unwrap(), resp);
                }
                SmOutput::SendServiceS { name, op } => {
                    let t = reply.take().unwrap();
                    self.send_service_s(name, op, t).await;
                }
                SmOutput::StartService { name, conf } => {
                    let t = reply.take().unwrap();
                    let sender = log
                        .take()
                        .or_else(|| self.retired_sender(&name))
                        .expect("StartService without LogUnitSender");
                    self.start_service(name, conf, sender, Some(t)).await;
                }
                _ => unreachable!("unexpected ServiceD action for SdRes reply"),
            }
        }

        if reply.is_some() {
            unreachable!("message reply was not used");
        }
    }

    /// 执行状态机输出的动作列表 (StartMany / Exit 路径, 回执为命令结果)
    async fn exec_actions_d(
        &mut self,
        actions: Vec<SmOutput>,
        log: Option<LogUnitSender>,
        reply: oneshot::Sender<Result<(), SysdError>>,
    ) {
        // reply 只能使用一次, 重复使用说明状态机输出有 BUG
        let mut reply = Some(reply);
        let mut log = log;

        for a in actions {
            match a {
                SmOutput::ReplyResult(resp) => {
                    send_reply(reply.take().unwrap(), resp);
                }
                SmOutput::SendServiceS { name, op } => match self.handles.get(&name) {
                    Some(handle) => {
                        let (svc_tx, svc_rx) = oneshot::channel();
                        if handle.send(op.into_sm(svc_tx)).await.is_err() {
                            error!("{}", t!("sysd.err_stopped_before_command", name = name));
                        } else {
                            spawn_cmd_log(svc_rx, name);
                        }
                    }
                    None => {
                        error!("{}", t!("sysd.err_not_running", name = name));
                    }
                },
                SmOutput::StartService { name, conf } => {
                    let sender = log
                        .take()
                        .or_else(|| self.retired_sender(&name))
                        .expect("StartService without LogUnitSender");
                    self.start_service(name, conf, sender, None).await;
                }
                SmOutput::StopAll => {
                    let t = reply.take().unwrap();
                    self.begin_exit(t, ServiceOp::Stop);
                }
                SmOutput::KillAll => {
                    let t = reply.take().unwrap();
                    self.begin_exit(t, ServiceOp::Kill);
                }
                SmOutput::Exit => {
                    self.exit = true;
                }
                _ => unreachable!("unexpected ServiceD action for Result reply"),
            }
        }
    }

    /// 执行批量启动 (StartMany) 的动作列表.
    ///
    /// 若状态机直接返回 ReplyResult (例如已退出), 立即回复. 否则收集各 service
    /// 的启动回执, 后台汇总后通过内部事件回投, 不阻塞 actor 主循环.
    async fn exec_start_many(
        &mut self,
        actions: Vec<SmOutput>,
        logs: HashMap<String, LogUnitSender>,
        reply: oneshot::Sender<Result<(), SysdError>>,
    ) {
        if actions
            .iter()
            .any(|a| matches!(a, SmOutput::ReplyResult(_)))
        {
            self.exec_actions_d(actions, None, reply).await;
            return;
        }

        let mut result: Result<(), SysdError> = Ok(());
        let mut rxs: Vec<oneshot::Receiver<Result<(), SysdError>>> = Vec::new();

        for a in actions {
            match a {
                SmOutput::StartService { name, conf } => {
                    let log = logs
                        .get(&name)
                        .cloned()
                        .or_else(|| self.retired_sender(&name))
                        .expect("StartService without LogUnitSender");
                    let handle = self.spawn_service(name.clone(), conf, log).await;
                    let (svc_tx, svc_rx) = oneshot::channel();
                    if handle
                        .send(ServiceSM::Cmd(ServiceOp::Start, svc_tx))
                        .await
                        .is_err()
                    {
                        error!("{}", t!("sysd.err_stopped_before_start", name = name));
                        result = Err(SysdError::Failed(
                            t!("sysd.err_stopped_before_start", name = name).to_string(),
                        ));
                    } else {
                        rxs.push(svc_rx);
                    }
                }
                SmOutput::StartManyError(e) => {
                    if result.is_ok() {
                        result = Err(e);
                    }
                }
                SmOutput::SendServiceS { name, op } => match self.handles.get(&name) {
                    Some(handle) => {
                        let (svc_tx, svc_rx) = oneshot::channel();
                        if handle.send(op.into_sm(svc_tx)).await.is_err() {
                            error!("{}", t!("sysd.err_stopped_before_command", name = name));
                            result = Err(SysdError::Failed(
                                t!("sysd.err_stopped_before_command", name = name).to_string(),
                            ));
                        } else {
                            rxs.push(svc_rx);
                        }
                    }
                    None => {
                        error!("{}", t!("sysd.err_not_running", name = name));
                        result = Err(SysdError::Failed(
                            t!("sysd.err_not_running", name = name).to_string(),
                        ));
                    }
                },
                _ => unreachable!("unexpected ServiceD action for StartMany"),
            }
        }

        spawn_start_many_wait(self.tx.clone(), rxs, result, reply);
    }

    /// 向 ServiceS 发送命令, 并把命令回执映射为 `SdRes` 回复调用方
    async fn send_service_s(&mut self, name: String, op: ServiceOp, reply: oneshot::Sender<SdRes>) {
        match self.handles.get(&name) {
            Some(handle) => {
                let (svc_tx, svc_rx) = oneshot::channel();
                if handle.send(op.into_sm(svc_tx)).await.is_err() {
                    error!("{}", t!("sysd.err_stopped_before_command", name = name));
                    send_reply(
                        reply,
                        SdRes::err(t!("sysd.err_stopped", name = "service").to_string()),
                    );
                } else {
                    spawn_cmd_mapping(svc_rx, reply);
                }
            }
            None => {
                error!("{}", t!("sysd.err_not_running", name = name));
                send_reply(
                    reply,
                    SdRes::err(t!("sysd.err_unit_not_running", name = name).to_string()),
                );
            }
        }
    }

    /// 创建 ServiceS 并发送 start; `reply` 为 None 时仅记录命令结果
    async fn start_service(
        &mut self,
        name: String,
        conf: Box<Unit>,
        sender: LogUnitSender,
        reply: Option<oneshot::Sender<SdRes>>,
    ) {
        let handle = self.spawn_service(name.clone(), conf, sender).await;
        let (svc_tx, svc_rx) = oneshot::channel();
        if handle
            .send(ServiceSM::Cmd(ServiceOp::Start, svc_tx))
            .await
            .is_err()
        {
            error!("{}", t!("sysd.err_stopped_before_start", name = name));
            if let Some(t) = reply {
                send_reply(
                    t,
                    SdRes::err(t!("sysd.err_stopped", name = "service").to_string()),
                );
            }
        } else if let Some(t) = reply {
            spawn_cmd_mapping(svc_rx, t);
        } else {
            spawn_cmd_log(svc_rx, name);
        }
    }

    /// 直接创建并登记一个 ServiceS, 返回句柄.
    ///
    /// 先同步登记句柄与状态机 active 状态, 再让调用方投递初始命令, 保证 ServiceS
    /// 的退出请求不会先于句柄登记到达.
    async fn spawn_service(
        &mut self,
        name: String,
        conf: Box<Unit>,
        sender: LogUnitSender,
    ) -> ServiceS {
        let sd = ServiceD {
            tx: self.tx.clone(),
            rs_tx: self.rs_tx.clone(),
        };
        let handle =
            ServiceS::spawn((*conf).clone(), sender.clone(), sd, self.channel_capacity_n).await;
        let a = self.sm.t(SmInput::ServiceStarted {
            name: name.clone(),
            conf: Box::new((*conf).clone()),
        });
        debug_assert!(a.is_empty());
        self.handles.insert(name.clone(), handle.clone());

        if self
            .restart
            .send(ServiceRestartM::ServiceStarted { name, conf })
            .await
            .is_err()
        {
            error!(
                "{}",
                t!(
                    "sysd.err_send_stopped",
                    what = "service-started",
                    dest = "ServiceRestart"
                )
            );
        }
        handle
    }

    /// 发起停止 / 强制终止所有 service, 不等待命令完成.
    ///
    /// 命令在后台 task 中并行发送, actor 主循环在此期间继续响应其它消息.
    /// 最终完成由 [`Self::maybe_finish_exit`] 在所有句柄移除后触发.
    fn begin_exit(&mut self, reply: oneshot::Sender<Result<(), SysdError>>, op: ServiceOp) {
        match op {
            ServiceOp::Stop => self.pending_stop_all = Some(reply),
            ServiceOp::Kill => self.pending_kill_all = Some(reply),
            _ => unreachable!("unsupported exit operation: {:?}", op),
        }

        if self.handles.is_empty() {
            self.finish_exit();
            return;
        }

        let handles = self
            .handles
            .iter()
            .map(|(name, h)| (name.clone(), h.clone()))
            .collect();
        spawn_broadcast(handles, op);
    }

    /// 所有 service 已终止: 回复等待中的退出回执, 并退出主循环
    fn finish_exit(&mut self) {
        let actions = self.sm.t(SmInput::AllStopped);
        for a in actions {
            match a {
                SmOutput::ReplyResult(result) => {
                    for reply in [self.pending_stop_all.take(), self.pending_kill_all.take()]
                        .into_iter()
                        .flatten()
                    {
                        send_reply(reply, result.clone());
                    }
                }
                SmOutput::Exit => {
                    self.exit = true;
                }
                _ => unreachable!("unexpected ServiceD action for all-stopped"),
            }
        }
    }

    /// 所有句柄都已移除且正在等待退出完成时, 推进退出序列最后一步
    fn maybe_finish_exit(&mut self) {
        if self.handles.is_empty()
            && (self.pending_stop_all.is_some() || self.pending_kill_all.is_some())
        {
            self.finish_exit();
        }
    }
}

impl fmt::Debug for Actor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ServiceDActor")
    }
}

/// 通知 ServiceRestart: 发给 ServiceS 的 restart 命令失败
async fn send_restart_command_done(
    restart: &ServiceRestart,
    name: String,
    result: Result<(), SysdError>,
    what: &'static str,
) {
    if restart
        .send(ServiceRestartM::RestartCommandDone { name, result })
        .await
        .is_err()
    {
        error!(
            "{}",
            t!(
                "sysd.err_send_stopped",
                what = what,
                dest = "ServiceRestart"
            )
        );
    }
}

/// 等待批量启动的全部 ServiceS 命令回执, 汇总后回投内部事件
fn spawn_start_many_wait(
    self_tx: mpsc::Sender<M>,
    rxs: Vec<oneshot::Receiver<Result<(), SysdError>>>,
    mut result: Result<(), SysdError>,
    reply: oneshot::Sender<Result<(), SysdError>>,
) {
    tokio::spawn(async move {
        for rx in rxs {
            match rx.await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    if result.is_ok() {
                        result = Err(e);
                    }
                }
                Err(_) => {
                    if result.is_ok() {
                        result = Err(SysdError::Failed(
                            t!("sysd.err_stopped", name = "service").to_string(),
                        ));
                    }
                }
            }
        }
        if self_tx.send(M::StartManyDone(result, reply)).await.is_err() {
            error!(
                "{}",
                t!(
                    "sysd.err_send_stopped",
                    what = "start-many-done",
                    dest = "ServiceD actor"
                )
            );
        }
    });
}

/// 并行向所有 ServiceS 发送同一个命令, 不等待命令完成.
///
/// 每个 ServiceS 使用独立 task 发送并等待回执, 避免一个 ServiceS
/// 的通道拥塞阻塞其它 ServiceS, 也不阻塞 actor 主循环.
/// 失败仅记录日志.
fn spawn_broadcast(handles: Vec<(String, ServiceS)>, op: ServiceOp) {
    for (name, h) in handles {
        tokio::spawn(async move {
            let (tx, rx) = oneshot::channel();
            if h.send(op.into_sm(tx)).await.is_err() {
                error!("{}", t!("sysd.err_stopped_before_command", name = name));
                return;
            }
            match rx.await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => error!("{}", t!("sysd.err_command_failed", name = name, err = e)),
                Err(_) => error!("{}", t!("sysd.err_stopped_before_command", name = name)),
            }
        });
    }
}

/// 等待一个 ServiceS 命令回执, 映射为 `SdRes` (独立 task, 不阻塞主循环)
fn spawn_cmd_mapping(rx: oneshot::Receiver<Result<(), SysdError>>, tx: oneshot::Sender<SdRes>) {
    tokio::spawn(async move {
        let resp = match rx.await {
            Ok(Ok(())) => SdRes::Ok(None),
            Ok(Err(e)) => SdRes::err(e.to_string()),
            Err(_) => SdRes::err(t!("sysd.err_stopped", name = "service").to_string()),
        };
        send_reply(tx, resp);
    });
}

/// 等待一个 ServiceS 命令回执, 失败仅记录日志 (用于批量启动等无需回复场景)
fn spawn_cmd_log(rx: oneshot::Receiver<Result<(), SysdError>>, name: String) {
    tokio::spawn(async move {
        if let Ok(Err(e)) = rx.await {
            error!("{}", t!("sysd.err_command_failed", name = name, err = e));
        }
    });
}

#[cfg(test)]
mod test;
