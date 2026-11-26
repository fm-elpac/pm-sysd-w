//! 消息路由: 把连接收到的 [`SdReq`] 转发给对应组件.
//!
//! [`Route`] 是可 clone 句柄 (内部仅含 mpsc 发送端). [`Route::spawn`] 启动一个
//! tokio async task, 此 task 逐条读取 [`RouteM`] 并执行转发逻辑.
//!
//! 原 SysD 自身逻辑已合并到此处:
//!
//! - 无 pid 的 `whoami` 直接回复 init 自身信息.
//! - `sqlite-vacuum` 交给独立 task 写入数据库.
//! - `exit` / `soft-reboot` 发起退出序列: 先让 UnitD 停止所有 unit,
//!   完成后通知 Server 退出.
//! - 其余请求按组件转发: LogD 相关请求转 LogD, UnitD 相关请求转 UnitD.
//!
//! 转发只等待消息投递完成, 不等待处理/回执 (UnitD 与 LogD 均直接透传调用方回执).

use log::error;
use tokio::sync::{mpsc, oneshot};

use crate::{
    db::DbClient,
    jsonl::{SdReq, SdReqSysd, SdReqUnitdRO, SdRes, SdResErr, SdResWhoami, SdResWhoamiInit},
    logd::{LogD, LogSrc},
    sysd::{
        SysdError, TARGET_EXIT, send_reply,
        unit_d::{UnitD, UnitDM},
    },
    sysu::{DaemonSta, reached_target},
};

use super::{ServerSender, Shutdown};

/// 发给路由 task 的消息
enum RouteM {
    /// 设置路由依赖的组件 (由 init 创建后发送)
    Set(LogD, UnitD, DbClient, SdResWhoamiInit),
    /// 一条 ctl 请求, 回执为 [`SdRes`]
    ///
    /// `ro` 表示请求来源是否为只读管道.
    SdReq(SdReq, bool, oneshot::Sender<SdRes>),
    /// 外部优雅退出信号 (SIGTERM / Ctrl+C)
    SignalExit,
    /// UnitD 已停止所有 unit (退出序列后台 task 回报)
    ExitDone(
        Result<(), SysdError>,
        Shutdown,
        Option<oneshot::Sender<SdRes>>,
    ),
}

/// 消息路由句柄
#[derive(Clone)]
pub struct Route {
    tx: mpsc::Sender<RouteM>,
}

impl Route {
    /// 启动路由 task, 返回句柄.
    ///
    /// `capacity` 为消息通道容量, `server` 用于退出序列完成时请求 Server 退出.
    pub fn spawn(capacity: usize, server: ServerSender) -> Self {
        let (tx, rx) = mpsc::channel(capacity);
        let self_tx = tx.clone();
        tokio::spawn(Actor::new(rx, self_tx, server).run());

        Self { tx }
    }

    /// 无阻塞转发一条请求 (只等待投递完成, 不等待处理/回执)
    ///
    /// `ro` 表示请求来源是否为只读管道.
    pub async fn send(
        &self,
        cmd: SdReq,
        ro: bool,
        reply: oneshot::Sender<SdRes>,
    ) -> Result<(), SysdError> {
        self.tx
            .send(RouteM::SdReq(cmd, ro, reply))
            .await
            .map_err(|_| SysdError::Failed(t!("sysd.route_stopped").to_string()))
    }

    /// 设置路由依赖的组件 (只等待投递完成)
    pub async fn set_d(
        &self,
        logd: LogD,
        unitd: UnitD,
        db: DbClient,
        whoami: SdResWhoamiInit,
    ) -> Result<(), SysdError> {
        self.tx
            .send(RouteM::Set(logd, unitd, db, whoami))
            .await
            .map_err(|_| SysdError::Failed(t!("sysd.route_stopped").to_string()))
    }

    /// 请求处理外部退出信号 (只等待投递完成)
    pub async fn signal_exit(&self) -> Result<(), SysdError> {
        self.tx
            .send(RouteM::SignalExit)
            .await
            .map_err(|_| SysdError::Failed(t!("sysd.route_stopped").to_string()))
    }
}

/// 路由 task 本体
struct Actor {
    /// 消息接收端
    rx: mpsc::Receiver<RouteM>,
    /// 消息发送端 (供退出序列后台 task 回报)
    self_tx: mpsc::Sender<RouteM>,
    /// Server 控制句柄 (退出序列最后一步请求 Server 退出)
    server: ServerSender,
    /// LogD 句柄 (init 设置后为 Some)
    logd: Option<LogD>,
    /// UnitD 句柄 (init 设置后为 Some)
    unitd: Option<UnitD>,
    /// 数据库句柄 (sqlite-vacuum)
    db: Option<DbClient>,
    /// `whoami` (无 pid) 返回的自身信息
    whoami: Option<SdResWhoamiInit>,
    /// 路由自身日志写入句柄 (unit = None, 原 SysD 日志)
    log_src: Option<LogSrc>,
    /// 是否已进入退出阶段
    exiting: bool,
}

impl Actor {
    fn new(
        rx: mpsc::Receiver<RouteM>,
        self_tx: mpsc::Sender<RouteM>,
        server: ServerSender,
    ) -> Self {
        Self {
            rx,
            self_tx,
            server,
            logd: None,
            unitd: None,
            db: None,
            whoami: None,
            log_src: None,
            exiting: false,
        }
    }

    /// 路由 task 主循环
    async fn run(mut self) {
        while let Some(msg) = self.rx.recv().await {
            match msg {
                RouteM::Set(logd, unitd, db, whoami) => {
                    self.log_src = Some(logd.src("sysd").await);
                    self.logd = Some(logd);
                    self.unitd = Some(unitd);
                    self.db = Some(db);
                    self.whoami = Some(whoami);
                }
                RouteM::SdReq(cmd, ro, reply) => {
                    self.route_cmd(cmd, ro, reply).await;
                }
                RouteM::SignalExit => {
                    self.signal_exit().await;
                }
                RouteM::ExitDone(result, shutdown, reply) => {
                    self.finish_exit(result, shutdown, reply).await;
                    break;
                }
            }
        }
    }

    /// 处理一条 ctl 请求
    ///
    /// `ro` 表示请求来源是否为只读管道.
    async fn route_cmd(&mut self, cmd: SdReq, ro: bool, reply: oneshot::Sender<SdRes>) {
        match cmd {
            // is-system-running: init 阶段 (未设置组件) 直接回复 initializing,
            // 退出阶段直接回复 stopping (UnitD 可能已停止, 不再转发),
            // 其余情况转发 UnitD.
            SdReq::UnitdRO(SdReqUnitdRO::SystemState) => {
                if self.exiting {
                    send_reply(reply, SdRes::SystemState(DaemonSta::Stopping));
                } else if self.unitd.is_none() {
                    send_reply(reply, SdRes::SystemState(DaemonSta::Initializing));
                } else {
                    self.forward_unitd(SdReq::UnitdRO(SdReqUnitdRO::SystemState), reply)
                        .await;
                }
            }
            // 无 pid 的 whoami 直接回复自身信息
            SdReq::Whoami(w) if w.pid.is_none() => match self.whoami.clone() {
                Some(info) => send_reply(reply, SdRes::Whoami(SdResWhoami::Init(info))),
                None => send_reply(reply, res_not_ready()),
            },
            // sqlite-vacuum
            SdReq::SysD(SdReqSysd::SqliteVacuum) => {
                if self.exiting {
                    send_reply(reply, res_exiting());
                } else if let Some(db) = self.db.clone() {
                    spawn_vacuum(db, reply);
                } else {
                    send_reply(reply, res_not_ready());
                }
            }
            // exit
            SdReq::SysD(SdReqSysd::Exit) => {
                if self.exiting {
                    send_reply(reply, res_exiting());
                } else if self.unitd.is_none() {
                    send_reply(reply, res_not_ready());
                } else {
                    self.start_exit(Shutdown::Exit, Some(reply)).await;
                }
            }
            // soft-reboot
            SdReq::SysD(SdReqSysd::SoftReboot) => {
                if self.exiting {
                    send_reply(reply, res_exiting());
                } else if self.unitd.is_none() {
                    send_reply(reply, res_not_ready());
                } else {
                    self.start_exit(Shutdown::SoftReboot, Some(reply)).await;
                }
            }
            // LogD 查询: 退出阶段仍原样转发
            SdReq::LogRO(r) => {
                if self.logd.is_none() {
                    send_reply(reply, res_not_ready());
                } else {
                    self.forward_logd(SdReq::LogRO(r), ro, reply).await;
                }
            }
            // LogD 修改: 退出阶段返回错误
            SdReq::Log(l) => {
                if self.exiting {
                    send_reply(reply, res_exiting());
                } else if self.logd.is_none() {
                    send_reply(reply, res_not_ready());
                } else {
                    self.forward_logd(SdReq::Log(l), ro, reply).await;
                }
            }
            // UnitD 查询 (含 whoami 按 pid 查询)
            SdReq::UnitdRO(r) => {
                if self.unitd.is_none() {
                    send_reply(reply, res_not_ready());
                } else {
                    self.forward_unitd(SdReq::UnitdRO(r), reply).await;
                }
            }
            SdReq::UnitRO(r) => {
                if self.unitd.is_none() {
                    send_reply(reply, res_not_ready());
                } else {
                    self.forward_unitd(SdReq::UnitRO(r), reply).await;
                }
            }
            SdReq::Whoami(w) => {
                if self.unitd.is_none() {
                    send_reply(reply, res_not_ready());
                } else {
                    self.forward_unitd(SdReq::Whoami(w), reply).await;
                }
            }
            // UnitD 修改: 退出阶段返回错误
            SdReq::UnitD(r) => {
                if self.exiting {
                    send_reply(reply, res_exiting());
                } else if self.unitd.is_none() {
                    send_reply(reply, res_not_ready());
                } else {
                    self.forward_unitd(SdReq::UnitD(r), reply).await;
                }
            }
            SdReq::Unit(r) => {
                if self.exiting {
                    send_reply(reply, res_exiting());
                } else if self.unitd.is_none() {
                    send_reply(reply, res_not_ready());
                } else {
                    self.forward_unitd(SdReq::Unit(r), reply).await;
                }
            }
        }
    }

    /// 把请求转发给 UnitD (透传调用方回执, 只等待投递完成).
    ///
    /// 发送失败时直接向调用方返回错误.
    async fn forward_unitd(&self, cmd: SdReq, reply: oneshot::Sender<SdRes>) {
        let Some(unitd) = &self.unitd else {
            send_reply(reply, res_not_ready());
            return;
        };
        if let Err(e) = unitd.send(UnitDM::SdReq(cmd, reply)).await {
            error!("{}", t!("sysd.send_request_unitd"));
            let reply = match e.0 {
                UnitDM::SdReq(_, reply) => reply,
                _ => unreachable!("UnitD::send never sends internal events"),
            };
            send_reply(reply, res_unitd_stopped());
        }
    }

    /// 把请求转发给 LogD (透传调用方回执, 只等待投递完成).
    ///
    /// `ro` 表示请求来源是否为只读管道. 同时携带当前是否正在退出标志
    /// (`exiting`), 供 LogD 查询处理使用.
    ///
    /// 发送失败时回执已随消息丢弃, 调用方会收到自身回执通道关闭的错误.
    async fn forward_logd(&self, cmd: SdReq, ro: bool, reply: oneshot::Sender<SdRes>) {
        let Some(logd) = &self.logd else {
            send_reply(reply, res_not_ready());
            return;
        };
        if let Err(e) = logd.send(cmd, ro, self.exiting, reply).await {
            error!("{}", t!("sysd.send_request_logd", err = e));
        }
    }

    /// 处理外部退出信号
    async fn signal_exit(&mut self) {
        if self.exiting {
            return;
        }
        if self.unitd.is_none() {
            error!("{}", t!("sysd.exit_signal_not_started"));
            return;
        }
        self.start_exit(Shutdown::Exit, None).await;
    }

    /// 开始退出序列: 记录日志, 标记退出阶段, 并请求 UnitD 停止所有 unit
    async fn start_exit(&mut self, shutdown: Shutdown, reply: Option<oneshot::Sender<SdRes>>) {
        self.exiting = true;

        let log_src = self.log_src.as_ref().expect("route components ready");
        match shutdown {
            Shutdown::Exit => log_src.info(&t!("sysd.exit_requested")).await,
            Shutdown::SoftReboot => log_src.info(&t!("sysd.soft_reboot_requested")).await,
        }

        spawn_exit_wait(
            self.unitd.clone().expect("route components ready"),
            self.self_tx.clone(),
            shutdown,
            reply,
        );
    }

    /// 完成退出序列: 输出结果, 回复调用方, 并请求 Server 退出
    async fn finish_exit(
        &mut self,
        result: Result<(), SysdError>,
        shutdown: Shutdown,
        reply: Option<oneshot::Sender<SdRes>>,
    ) {
        let log_src = self.log_src.as_ref().expect("route components ready");
        if let Err(e) = result {
            log_src.error(&t!("sysd.stop_all_units", err = e)).await;
        } else {
            println!("{}", reached_target(TARGET_EXIT));
        }
        if let Some(reply) = reply {
            send_reply(reply, SdRes::Ok(None));
        }
        if let Err(e) = self.server.exit(Ok(shutdown)).await {
            error!("{}", t!("sysd.send_exit_to_server", err = e));
        }
    }
}

/// 请求 UnitD 停止所有 unit, 并仅在收到响应后回报 [`RouteM::ExitDone`]
fn spawn_exit_wait(
    unitd: UnitD,
    self_tx: mpsc::Sender<RouteM>,
    shutdown: Shutdown,
    reply: Option<oneshot::Sender<SdRes>>,
) {
    tokio::spawn(async move {
        let (tx, rx) = oneshot::channel();
        if unitd.send(UnitDM::Exit(tx)).await.is_err() {
            error!("{}", t!("sysd.send_exit_unitd"));
        }
        let result = rx
            .await
            .unwrap_or_else(|_| Err(SysdError::Failed(t!("sysd.unit_d_stopped").to_string())));
        if self_tx
            .send(RouteM::ExitDone(result, shutdown, reply))
            .await
            .is_err()
        {
            error!("{}", t!("sysd.send_exit_units_done"));
        }
    });
}

/// 在独立 task 中执行 sqlite-vacuum, 完成后回复调用方
fn spawn_vacuum(db: DbClient, reply: oneshot::Sender<SdRes>) {
    tokio::spawn(async move {
        let resp = match db.vacuum().await {
            Ok(()) => SdRes::Ok(None),
            Err(e) => SdRes::Err(SdResErr::M(e.to_string())),
        };
        send_reply(reply, resp);
    });
}

/// 构造 "尚未就绪" 错误响应
fn res_not_ready() -> SdRes {
    SdRes::Err(SdResErr::M(t!("sysd.sysd_not_ready").to_string()))
}

/// 构造 "正在退出" 错误响应
fn res_exiting() -> SdRes {
    SdRes::Err(SdResErr::M(t!("sysd.sysd_exiting").to_string()))
}

/// 构造 "UnitD 已停止" 错误响应
fn res_unitd_stopped() -> SdRes {
    SdRes::Err(SdResErr::M(t!("sysd.unit_d_stopped").to_string()))
}

#[cfg(test)]
mod test;
