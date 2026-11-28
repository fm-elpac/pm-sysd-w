//! Server: IPC 监听 / 连接处理 / 实例唯一性检测 / 退出协调.
//!
//! [`Server::new`] 创建 [`Server`] 与 [`ServerSender`]. 其它任务 (init 启动任务,
//! route) 通过 [`ServerSender`] 给 Server 主循环发消息.
//!
//! Server 主循环只负责: 接受连接并交给 route 转发, 监听外部信号, 汇聚退出结果.
//! 配置加载 / LogD / UnitD 创建等初始化工作由 init 启动任务完成, 完成后把组件
//! 交给 route.

use serde::Serialize;
use tokio::sync::mpsc;

use crate::{
    conf::limit::SysdLimit,
    db::DbClient,
    jsonl::SdResWhoamiInit,
    logd::LogD,
    pa::{Instance, SysdListener},
};

use super::{SysdError, UnitD};

mod accept;
mod bind;
mod conn;
mod route;

/// 退出方式
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Shutdown {
    /// 正常退出
    Exit,
    /// 重启自身 (soft-reboot)
    SoftReboot,
}

/// Server 主循环
pub struct Server {
    /// 实例 (决定 IPC 地址与 ACL)
    instance: Instance,
    /// 当前限制配置
    limit: SysdLimit,
    /// 主管道 / UNIX socket 监听器 (`bind` 后为 Some)
    listener: Option<SysdListener>,
    /// 只读管道监听器 (仅 Windows 的 `--system` 实例)
    ro_listener: Option<SysdListener>,
    /// 控制消息接收端
    rx: mpsc::Receiver<accept::ServerM>,
    /// 控制消息发送端 (route 退出序列使用)
    sender: ServerSender,
}

impl Server {
    /// 创建 Server 与对应的 [`ServerSender`]
    pub fn new(instance: Instance, limit: SysdLimit) -> (Self, ServerSender) {
        let (msg_tx, msg_rx) = mpsc::channel(limit.channel_capacity_n);

        let sender = ServerSender { tx: msg_tx };
        let server = Self {
            instance,
            limit,
            listener: None,
            ro_listener: None,
            rx: msg_rx,
            sender: sender.clone(),
        };
        (server, sender)
    }

    /// 绑定 IPC 监听 (同时完成实例唯一性检测).
    ///
    /// 成功后即持有监听器, 防止 TOCTOU.
    pub async fn bind(&mut self) -> Result<(), SysdError> {
        let (listener, ro_listener) = bind::bind(&self.instance, &self.limit)?;
        self.listener = Some(listener);
        self.ro_listener = ro_listener;
        Ok(())
    }

    /// 进入接受连接的主循环, 直到退出/错误后才返回.
    ///
    /// 返回的 [`Shutdown`] 由 route (或启动失败路径) 通过 [`ServerSender::exit`]
    /// 传入.
    pub async fn loop_accept(self) -> Result<Shutdown, SysdError> {
        let Self {
            listener,
            ro_listener,
            rx,
            sender,
            limit,
            ..
        } = self;
        accept::loop_accept(listener, ro_listener, rx, sender, limit).await
    }
}

/// Server 控制句柄, 可以从多个任务克隆并发送消息
#[derive(Clone)]
pub struct ServerSender {
    tx: mpsc::Sender<accept::ServerM>,
}

impl ServerSender {
    /// 请求退出 (等待消息投递完成, 不等待处理完成).
    ///
    /// `r` 为退出方式或错误. 错误会从 [`Server::loop_accept`] 返回.
    pub async fn exit(&self, r: Result<Shutdown, SysdError>) -> Result<(), SysdError> {
        self.tx
            .send(accept::ServerM::Exit(r))
            .await
            .map_err(|_| SysdError::Failed(t!("sysd.err_stopped", name = "server").to_string()))
    }

    /// 设置 route 依赖的组件 (由 init 启动任务在 LogD / UnitD 创建后发送)
    pub async fn set_d(
        &self,
        logd: LogD,
        unitd: UnitD,
        db: DbClient,
        whoami: SdResWhoamiInit,
    ) -> Result<(), SysdError> {
        self.tx
            .send(accept::ServerM::SetD(logd, unitd, db, whoami))
            .await
            .map_err(|_| SysdError::Failed(t!("sysd.err_stopped", name = "server").to_string()))
    }

    /// 更新限制配置 (由 init 启动任务在配置加载后发送)
    pub async fn set_limit(&self, limit: SysdLimit) -> Result<(), SysdError> {
        self.tx
            .send(accept::ServerM::SetLimit(limit))
            .await
            .map_err(|_| SysdError::Failed(t!("sysd.err_stopped", name = "server").to_string()))
    }
}
