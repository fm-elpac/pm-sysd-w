//! Server 主循环: 接受连接 / 监听外部信号 / 汇聚退出结果.

use log::{error, trace};
use tokio::sync::mpsc;

use crate::{
    conf::limit::SysdLimit,
    db::DbClient,
    jsonl::SdResWhoamiInit,
    logd::LogD,
    pa::{PaError, SysdConn, SysdListener, spawn_signal_watch},
    sysd::{SysdError, UnitD},
};

use super::{
    ServerSender, Shutdown,
    conn::{Conn, ConnClose, handle_accept},
    route::Route,
};

/// 发给 Server 主循环的控制消息
pub(super) enum ServerM {
    /// 设置 route 依赖的组件 (LogD / UnitD 创建后, 由 init 启动任务发送)
    SetD(LogD, UnitD, DbClient, SdResWhoamiInit),
    /// 更新限制配置 (配置加载后发送)
    SetLimit(SysdLimit),
    /// 请求退出, 携带退出方式或错误 (由 route / init 启动任务发送)
    Exit(Result<Shutdown, SysdError>),
}

/// 进入接受连接的主循环, 直到退出/错误后才返回.
///
/// 返回的 [`Shutdown`] 由 route (或启动失败路径) 通过 [`super::ServerSender::exit`]
/// 传入.
pub(super) async fn loop_accept(
    listener: Option<SysdListener>,
    ro_listener: Option<SysdListener>,
    mut rx: mpsc::Receiver<ServerM>,
    sender: ServerSender,
    mut limit: SysdLimit,
) -> Result<Shutdown, SysdError> {
    // 并发连接计数: 主管道与只读管道分开计算
    let mut main_conn_n: usize = 0;
    let mut ro_conn_n: usize = 0;

    // 外部信号 (SIGTERM / Ctrl+C)
    let (sig_tx, mut sig_rx) = mpsc::channel::<()>(1);
    spawn_signal_watch(sig_tx);
    // 信号只处理一次. 发送端关闭后必须禁用该分支, 否则 `None` 会反复触发退出
    let mut signal_open = true;

    // 接受连接放在独立任务中: 若直接放在 select 分支里,
    // 分支未被选中时已建立的连接会被取消并丢弃
    // (Windows 上表现为客户端写失败 "The pipe is being closed").
    // 独立任务把已接受的连接送入通道, 主循环取消通道接收不会丢失连接.
    let (main_tx, mut main_rx) =
        mpsc::channel::<Result<SysdConn, PaError>>(limit.channel_capacity_n);
    let (ro_tx, mut ro_rx) = mpsc::channel::<Result<SysdConn, PaError>>(limit.channel_capacity_n);
    // 连接关闭通知 (供主循环恢复并发计数)
    let (close_tx, mut close_rx) = mpsc::channel::<ConnClose>(limit.channel_capacity_n);

    // 注意: 对应监听器为 None 时不能移动发送端 (不能用 Option::map),
    // 否则接收端会立即关闭, 主循环会误判接受任务已停止.
    #[allow(clippy::manual_map)]
    let main_task = match listener {
        Some(l) => Some(tokio::spawn(accept_loop(l, main_tx))),
        None => None,
    };
    #[allow(clippy::manual_map)]
    let ro_task = match ro_listener {
        Some(l) => Some(tokio::spawn(accept_loop(l, ro_tx))),
        None => None,
    };

    // 单一路由 task 处理所有连接的 SdReq 转发
    let route = Route::spawn(limit.channel_capacity_n, sender);

    let mut conn_seq: u64 = 0;
    trace!("accept loop start");

    let result = loop {
        tokio::select! {
            msg = rx.recv() => {
                match msg {
                    Some(ServerM::SetD(logd, unitd, db, whoami)) => {
                        if let Err(e) = route.set_d(logd, unitd, db, whoami).await {
                            error!("{}", t!("sysd.err_route_send_failed", err = e));
                        }
                    }
                    Some(ServerM::SetLimit(l)) => {
                        limit = l;
                    }
                    Some(ServerM::Exit(r)) => {
                        trace!("accept loop exit: {:?}", r);
                        break r;
                    }
                    None => {
                        error!("{}", t!("sysd.err_server_sender_dropped_before_exit"));
                        break Err(SysdError::Failed(
                            t!("sysd.err_server_sender_dropped").to_string(),
                        ));
                    }
                }
            }
            sig = sig_rx.recv(), if signal_open => {
                match sig {
                    Some(()) => {
                        if let Err(e) = route.signal_exit().await {
                            error!("{}", t!("sysd.err_route_send_failed", err = e));
                        }
                    }
                    None => {
                        trace!("signal watch stopped");
                        signal_open = false;
                    }
                }
            }
            accepted = main_rx.recv() => {
                match accepted {
                    Some(Ok(conn)) => handle_accepted_conn(
                        conn, false, &mut main_conn_n, &mut conn_seq, &route, &limit, &close_tx,
                    ),
                    Some(Err(e)) => {
                        error!("{}", t!("sysd.err_accept_error", err = e));
                    }
                    None => {
                        error!("{}", t!("sysd.err_accept_stopped", kind = "main"));
                        break Err(SysdError::Failed(
                            t!("sysd.err_accept_stopped_short", kind = "main").to_string(),
                        ));
                    }
                }
            }
            accepted_ro = ro_rx.recv() => {
                match accepted_ro {
                    Some(Ok(conn)) => handle_accepted_conn(
                        conn, true, &mut ro_conn_n, &mut conn_seq, &route, &limit, &close_tx,
                    ),
                    Some(Err(e)) => {
                        error!("{}", t!("sysd.err_accept_error", err = e));
                    }
                    None => {
                        error!("{}", t!("sysd.err_accept_stopped", kind = "ro"));
                        break Err(SysdError::Failed(
                            t!("sysd.err_accept_stopped_short", kind = "ro").to_string(),
                        ));
                    }
                }
            }
            closed = close_rx.recv() => {
                match closed {
                    Some(ConnClose { ro }) => {
                        if ro {
                            ro_conn_n = ro_conn_n.saturating_sub(1);
                        } else {
                            main_conn_n = main_conn_n.saturating_sub(1);
                        }
                    }
                    None => {
                        // close 发送端已全部被丢弃, 不再有连接关闭事件
                    }
                }
            }
        }
    };

    // 结束接受任务并等待退出, 确保 listener 被 Drop (Linux 删除 socket 文件)
    if let Some(task) = main_task {
        task.abort();
        let _ = task.await;
    }
    if let Some(task) = ro_task {
        task.abort();
        let _ = task.await;
    }

    result
}

/// 处理一个被接受的连接: 分配序号并应用并发限制, 然后交给 [`handle_accept`].
///
/// `conn_n` 为对应管道 (普通 / 只读) 的当前连接计数.
fn handle_accepted_conn(
    conn: SysdConn,
    ro: bool,
    conn_n: &mut usize,
    conn_seq: &mut u64,
    route: &Route,
    limit: &SysdLimit,
    close_tx: &mpsc::Sender<ConnClose>,
) {
    *conn_seq += 1;
    let seq = *conn_seq;
    trace!("accept #{} ro={}", seq, ro);

    let max = if ro {
        limit.ipc_conn_ro_n
    } else {
        limit.ipc_conn_n
    };
    if *conn_n >= max {
        error!("{}", t!("sysd.err_too_many_connections", max = max));
        // 被并发限制关闭的连接也占用连接序号
        drop(conn);
        return;
    }
    *conn_n += 1;

    handle_accept(
        conn,
        ro,
        seq,
        Conn::new(route.clone()),
        limit,
        close_tx.clone(),
    );
}

/// 独立接受连接的循环: 把接受的连接转发到主循环通道.
///
/// 主循环退出后通道接收端被丢弃, 发送失败即结束本任务.
async fn accept_loop(mut listener: SysdListener, tx: mpsc::Sender<Result<SysdConn, PaError>>) {
    loop {
        match listener.accept().await {
            Ok(conn) => {
                if tx.send(Ok(conn)).await.is_err() {
                    break;
                }
            }
            Err(e) => {
                if tx.send(Err(e)).await.is_err() {
                    break;
                }
            }
        }
    }
}
