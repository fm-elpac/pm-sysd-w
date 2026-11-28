//! ServiceRestart actor 外壳 (tokio async task).
//!
//! [`ServiceRestart`] 是 ServiceD 内部的句柄 (MPSC 发送端), 与 ServiceD 主 actor
//! 并行运行. 外部消息 [`ServiceRestartM`] 以内部消息 [`M::M`] 包装进入 actor,
//! 后台启动任务与自动重启定时器通过 [`M::StartDone`] / [`M::RestartTimer`] 回报.
//!
//! actor 只持有状态机 [`Sm`], 并执行状态机输出的 [`SmOutput`] 动作:
//!
//! - 经 UnitD 发送 start (重启时由 UnitD 重新提供最新配置)
//! - 安排 / 取消 `RestartSec` 定时器
//! - 更新 ServiceD 的查询缓存 (restart_count / 最近状态)
//! - 回复挂起的手动 restart 命令
//!
//! actor 不会在消息处理中同步等待 UnitD 或 ServiceD,
//! 避免与 ServiceD 的命令同步确认形成环路.

use std::{collections::HashMap, fmt, time::Duration};

use log::{debug, error, trace};
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
};

use crate::{
    jsonl::{SdReq, SdReqUnit, SdReqUnitOp, SdRes},
    sysd::{
        SysdError, send_reply,
        service_d::{RS, ServiceCmdUnit, ServiceD},
        service_s::ServiceStatusInfo,
        unit_d::{UnitD, UnitDM},
    },
};

pub use super::sm::RestartAck;
use super::sm::{Sm, SmInput, SmOutput, StartKind, restart_cancelled};

mod m;

pub use m::{M, ServiceRestartM};

/// ServiceRestart 句柄
#[derive(Clone)]
pub struct ServiceRestart {
    tx: mpsc::Sender<M>,
}

impl ServiceRestart {
    /// 启动 ServiceRestart actor, 返回句柄.
    ///
    /// `unitd` 用于发送 start, `sd` 用于更新 ServiceD 的查询缓存.
    pub fn spawn(channel_capacity_n: usize, unitd: UnitD, sd: ServiceD) -> Self {
        let (tx, rx) = mpsc::channel(channel_capacity_n);
        let self_tx = tx.clone();

        tokio::spawn(async move { Actor::new(rx, self_tx, unitd, sd).run().await });

        Self { tx }
    }

    /// 发送一条消息 (等待投递完成, 不等待处理/回执)
    pub async fn send(
        &self,
        m: ServiceRestartM,
    ) -> Result<(), mpsc::error::SendError<ServiceRestartM>> {
        self.tx.send(M::M(m)).await.map_err(|e| {
            mpsc::error::SendError(match e.0 {
                M::M(m) => m,
                _ => unreachable!("ServiceRestart::send never sends internal events"),
            })
        })
    }
}

impl fmt::Debug for ServiceRestart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ServiceRestart")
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
    /// UnitD 句柄 (启动 / 重启 service)
    unitd: UnitD,
    /// ServiceD 句柄 (更新查询缓存)
    sd: ServiceD,
    /// 等待手动 restart 完成的调用方回执
    manual_replies: HashMap<String, oneshot::Sender<SdRes>>,
    /// 自动重启定时器
    timers: HashMap<String, JoinHandle<()>>,
}

impl Actor {
    /// 创建 actor
    fn new(rx: mpsc::Receiver<M>, tx: mpsc::Sender<M>, unitd: UnitD, sd: ServiceD) -> Self {
        trace!("new");

        Self {
            sm: Sm::new(),
            rx,
            tx,
            unitd,
            sd,
            manual_replies: HashMap::new(),
            timers: HashMap::new(),
        }
    }

    /// actor 主循环
    pub async fn run(mut self) {
        trace!("run");

        while let Some(m) = self.rx.recv().await {
            trace!("recv {:?}", m);

            match m {
                M::M(ServiceRestartM::Restart {
                    cmd,
                    active,
                    reply,
                    ack,
                }) => {
                    self.handle_restart(cmd, active, reply, ack).await;
                }
                M::M(ServiceRestartM::Start {
                    name,
                    from_restart,
                    reply,
                }) => {
                    let actions = self.sm.t(SmInput::Start { name, from_restart });
                    self.exec_start_ack(actions, reply).await;
                }
                M::M(ServiceRestartM::StartMany { names, reply }) => {
                    let actions = self.sm.t(SmInput::StartMany { names });
                    self.exec_start_ack(actions, reply).await;
                }
                M::M(ServiceRestartM::Cancel { name, op, reply }) => {
                    let actions = self.sm.t(SmInput::Cancel { name, op });
                    send_reply(reply, ());
                    self.exec_actions(actions, None).await;
                }
                M::M(ServiceRestartM::CancelAll { reply }) => {
                    let actions = self.sm.t(SmInput::CancelAll);
                    send_reply(reply, ());
                    self.exec_actions(actions, None).await;
                }
                M::M(ServiceRestartM::ServiceStarted { name, conf }) => {
                    let actions = self.sm.t(SmInput::ServiceStarted { name, conf });
                    debug_assert!(actions.is_empty());
                }
                M::M(ServiceRestartM::ServiceExit {
                    name,
                    status,
                    cause,
                }) => {
                    let actions = self.sm.t(SmInput::ServiceExit {
                        name,
                        status,
                        cause,
                    });
                    self.exec_actions(actions, None).await;
                }
                M::M(ServiceRestartM::RestartCommandDone { name, result }) => {
                    let actions = self.sm.t(SmInput::RestartCommandDone { name, result });
                    self.exec_actions(actions, None).await;
                }
                M::StartDone {
                    name,
                    generation,
                    kind,
                    result,
                } => {
                    let actions = self.sm.t(SmInput::StartDone {
                        name: name.clone(),
                        generation,
                        kind,
                        result: result.clone(),
                    });
                    let matched = actions
                        .iter()
                        .any(|a| matches!(a, SmOutput::StartDoneMatched));
                    let actions = actions
                        .into_iter()
                        .filter(|a| !matches!(a, SmOutput::StartDoneMatched))
                        .collect();
                    self.exec_actions(actions, None).await;
                    if kind == StartKind::Manual && matched {
                        self.reply_manual(&name, result);
                    }
                }
                M::RestartTimer { name, generation } => {
                    self.timers.remove(&name);
                    let actions = self.sm.t(SmInput::RestartTimer { name, generation });
                    self.exec_actions(actions, None).await;
                }
            }
        }

        trace!("exit");
    }

    /// 处理 restart 类命令
    async fn handle_restart(
        &mut self,
        cmd: ServiceCmdUnit,
        active: bool,
        reply: oneshot::Sender<SdRes>,
        ack: oneshot::Sender<RestartAck>,
    ) {
        let actions = self.sm.t(SmInput::Restart { cmd, active });

        let mut pass = false;
        let mut send_restart = None;
        let mut rest = Vec::new();
        for a in actions {
            match a {
                SmOutput::Pass => pass = true,
                SmOutput::SendRestart { name } => send_restart = Some(name),
                a => rest.push(a),
            }
        }

        if pass {
            self.exec_actions(rest, None).await;
            send_reply(ack, RestartAck::Pass(reply));
            return;
        }

        match send_restart {
            Some(name) => {
                // 先执行取消旧 pending 的动作, 再保存本次回执.
                // 顺序相反会让 CancelPending 取消刚插入的新回执.
                self.exec_actions(rest, None).await;
                self.manual_replies.insert(name, reply);
                send_reply(ack, RestartAck::SendRestart);
            }
            None => {
                self.exec_actions(rest, Some(reply)).await;
                send_reply(ack, RestartAck::Done);
            }
        }
    }

    /// 执行 start 确认动作, 先完成取消等副作用, 再回复 ServiceD
    async fn exec_start_ack(
        &mut self,
        actions: Vec<SmOutput>,
        reply: oneshot::Sender<Result<(), SysdError>>,
    ) {
        let mut ack = None;
        let mut rest = Vec::new();
        for a in actions {
            if let SmOutput::StartAck(r) = a {
                ack = Some(r);
            } else {
                rest.push(a);
            }
        }
        self.exec_actions(rest, None).await;
        send_reply(
            reply,
            ack.expect("start confirmation without StartAck action"),
        );
    }

    /// 逐条执行状态机输出的动作
    ///
    /// `reply` 为当前 restart 命令的调用方回执, 仅命令路径使用.
    async fn exec_actions(
        &mut self,
        actions: Vec<SmOutput>,
        mut reply: Option<oneshot::Sender<SdRes>>,
    ) {
        for a in actions {
            match a {
                SmOutput::ReplyRestart(result) => {
                    let t = reply
                        .take()
                        .expect("ReplyRestart without current command reply");
                    send_reply(t, to_res(result));
                }
                SmOutput::StartViaUnit {
                    name,
                    generation,
                    kind,
                } => {
                    let manual = if kind == StartKind::Manual {
                        reply.take()
                    } else {
                        None
                    };
                    if let Some(t) = manual {
                        self.manual_replies.insert(name.clone(), t);
                    }
                    self.start_via_unit(name, generation, kind);
                }
                SmOutput::CancelPending { name } => self.cancel_pending(&name),
                SmOutput::SetRestartCount { name, count } => self.set_restart_count(name, count),
                SmOutput::SetLastStatus { name, status } => self.set_last_status(name, status),
                SmOutput::ScheduleRestartTimer {
                    name,
                    secs,
                    generation,
                } => self.schedule_timer(name, secs, generation),
                SmOutput::CancelRestartTimer { name } => self.cancel_timer(&name),
                SmOutput::Pass
                | SmOutput::SendRestart { .. }
                | SmOutput::StartAck(_)
                | SmOutput::StartDoneMatched => {
                    unreachable!("restart-only action reached exec_actions")
                }
            }
        }

        if reply.is_some() {
            unreachable!("restart command reply was not used");
        }
    }

    /// 回复挂起的手动 restart 命令
    fn reply_manual(&mut self, name: &str, result: Result<(), SysdError>) {
        match self.manual_replies.remove(name) {
            Some(t) => send_reply(t, to_res(result)),
            None => error!("{}", t!("sysd.err_restart_reply_missing", name = name)),
        }
    }

    /// 取消挂起的手动 restart 命令
    fn cancel_pending(&mut self, name: &str) {
        match self.manual_replies.remove(name) {
            Some(t) => send_reply(t, SdRes::err(restart_cancelled().to_string())),
            None => error!("{}", t!("sysd.err_restart_reply_missing", name = name)),
        }
    }

    /// 更新 ServiceD 的重启次数缓存
    fn set_restart_count(&self, name: String, count: u32) {
        if self.sd.send_r(RS::RestartCount { name, count }).is_err() {
            error!("{}", t!("sysd.err_restart_cache_stopped"));
        }
    }

    /// 更新 ServiceD 的最近状态缓存
    fn set_last_status(&self, name: String, status: ServiceStatusInfo) {
        if self.sd.send_r(RS::LastStatus { name, status }).is_err() {
            error!("{}", t!("sysd.err_restart_cache_stopped"));
        }
    }

    /// 经 UnitD 启动 service (后台 task, 不阻塞 actor)
    fn start_via_unit(&self, name: String, generation: u64, kind: StartKind) {
        let unitd = self.unitd.clone();
        let tx = self.tx.clone();

        tokio::spawn(async move {
            let (reply_tx, reply_rx) = oneshot::channel();
            let req = SdReq::Unit(SdReqUnit {
                name: name.clone(),
                op: SdReqUnitOp::Start,
            });

            let result = if unitd
                .send(UnitDM::SdReq {
                    req,
                    from_restart: Some(generation),
                    reply: reply_tx,
                })
                .await
                .is_err()
            {
                Err(SysdError::Failed(
                    t!("sysd.err_stopped", name = "UnitD").to_string(),
                ))
            } else {
                match reply_rx.await {
                    Ok(SdRes::Ok(_)) => Ok(()),
                    Ok(SdRes::Err(e)) => Err(SysdError::Failed(e.msg())),
                    Ok(_) => Err(SysdError::Failed(
                        t!("sysd.err_unsupported_request").to_string(),
                    )),
                    Err(_) => Err(SysdError::Failed(
                        t!("sysd.err_stopped", name = "UnitD").to_string(),
                    )),
                }
            };

            if tx
                .send(M::StartDone {
                    name: name.clone(),
                    generation,
                    kind,
                    result,
                })
                .await
                .is_err()
            {
                error!(
                    "{}",
                    t!(
                        "sysd.err_send_stopped",
                        what = "start-done",
                        dest = "ServiceRestart actor"
                    )
                );
            }
        });
    }

    /// 安排自动重启定时器 (同时取消同 unit 的旧定时器)
    fn schedule_timer(&mut self, name: String, secs: u32, generation: u64) {
        self.cancel_timer(&name);
        let tx = self.tx.clone();
        let timer_name = name.clone();
        debug!("service `{}` auto restart in {}s", name, secs);
        let handle = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(secs as u64)).await;
            if tx
                .send(M::RestartTimer {
                    name: timer_name.clone(),
                    generation,
                })
                .await
                .is_err()
            {
                debug!(
                    "service `{}` restart timer: ServiceRestart stopped",
                    timer_name
                );
            }
        });
        self.timers.insert(name, handle);
    }

    /// 取消自动重启定时器
    fn cancel_timer(&mut self, name: &str) {
        if let Some(h) = self.timers.remove(name) {
            h.abort();
        }
    }
}

impl fmt::Debug for Actor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ServiceRestartActor")
    }
}

/// 把命令结果转换为 `SdRes`
fn to_res(result: Result<(), SysdError>) -> SdRes {
    match result {
        Ok(()) => SdRes::Ok(None),
        Err(e) => SdRes::err(e.to_string()),
    }
}
