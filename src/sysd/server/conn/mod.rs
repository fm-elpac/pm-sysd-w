//! 单个 IPC 连接处理.

use log::{debug, error, trace};
use tokio::sync::{mpsc, oneshot};

use crate::{
    conf::limit::SysdLimit,
    jsonl::{
        Hello, SdReq, SdRes, check_version, decode_frame, decode_hello, encode_frame, encode_hello,
    },
    pa::{PaError, SysdConn},
};

use super::route::Route;

/// 连接关闭通知 (供 Server 主循环恢复并发计数)
pub(super) struct ConnClose {
    pub(super) ro: bool,
}

/// 连接处理 task 使用的共享状态
#[derive(Clone)]
pub(super) struct Conn {
    route: Route,
}

impl Conn {
    pub(super) fn new(route: Route) -> Self {
        Self { route }
    }
}

/// 处理一个被接受的连接: 启动连接处理 task, 关闭后发回 [`ConnClose`].
///
/// `seq` 由 Server 主循环分配.
pub(super) fn handle_accept(
    conn: SysdConn,
    ro: bool,
    seq: u64,
    st: Conn,
    limit: &SysdLimit,
    close_tx: mpsc::Sender<ConnClose>,
) {
    let limit = limit.clone();
    tokio::spawn(async move {
        handle_conn(conn, st, ro, seq, limit).await;

        // 连接已关闭, 通知主循环恢复并发计数
        if close_tx.send(ConnClose { ro }).await.is_err() {
            error!(
                "{}",
                t!(
                    "sysd.err_send_stopped",
                    what = "conn close",
                    dest = "server"
                )
            );
        }
    });
}

/// 连接关闭时的调试跟踪 guard (在 `handle_conn` 返回时触发)
struct ConnGuard {
    seq: u64,
    ro: bool,
}

impl Drop for ConnGuard {
    fn drop(&mut self) {
        trace!("conn #{} close ro={}", self.seq, self.ro);
    }
}

/// 处理单个 IPC 连接
pub(super) async fn handle_conn(
    mut conn: SysdConn,
    st: Conn,
    ro: bool,
    seq: u64,
    limit: SysdLimit,
) {
    let _close = ConnGuard { seq, ro };

    // 握手: 连接建立后 1 秒内未收到握手消息, 报错并关闭连接
    match conn.wait_message(limit.ipc_handshake_timeout).await {
        Ok(()) => {}
        Err(PaError::Eof) => return,
        Err(PaError::Timeout(_)) => {
            error!("{}", t!("sysd.err_handshake_timeout"));
            return;
        }
        Err(e) => {
            error!("{}", t!("sysd.err_handshake_recv", err = e));
            return;
        }
    }

    // 握手: 无法解析则报错并关闭连接
    let hello = match conn.recv().await {
        Ok(line) => match decode_hello(&line) {
            Ok(h) => h,
            Err(e) => {
                error!("{}", t!("sysd.err_handshake_decode", err = e));
                return;
            }
        },
        Err(PaError::Eof) => return,
        Err(e) => {
            error!("{}", t!("sysd.err_handshake_recv", err = e));
            return;
        }
    };

    // 版本不一致: 向对方发送自己的版本, 然后关闭连接
    if let Err(e) = check_version(&hello) {
        error!("{}", t!("sysd.err_handshake_version", err = e));
        send_hello(&mut conn).await;
        return;
    }

    if !send_hello(&mut conn).await {
        return;
    }

    loop {
        // 空闲超时: 未在等待 SdReq 响应时, 1 秒内没有新请求则关闭连接
        match conn.wait_message(limit.ipc_idle_timeout).await {
            Ok(()) => {}
            Err(PaError::Eof) => return,
            Err(PaError::Timeout(_)) => {
                debug!("idle timeout, closing connection");
                return;
            }
            Err(e) => {
                error!("{}", t!("sysd.err_recv", err = e));
                return;
            }
        }

        let cmd = match conn.recv().await {
            Ok(line) => match decode_frame::<SdReq>(&line) {
                Ok(c) => c,
                Err(e) => {
                    error!("{}", t!("sysd.err_decode_command", err = e));
                    return;
                }
            },
            Err(PaError::Eof) => {
                // 客户端正常关闭连接
                return;
            }
            Err(e) => {
                error!("{}", t!("sysd.err_recv", err = e));
                return;
            }
        };

        // 只读连接只能只读查询, 不能修改
        if ro && !cmd.is_readonly() {
            error!("{}", t!("sysd.err_readonly_modify"));
            send_conn_resp(
                &mut conn,
                &SdRes::err(t!("sysd.err_readonly_connection").to_string()),
            )
            .await;
            return;
        }

        let (tx, rx) = oneshot::channel();
        if let Err(e) = st.route.send(cmd, ro, tx).await {
            error!("{}", t!("sysd.err_route_send_failed", err = e));
            send_conn_resp(
                &mut conn,
                &SdRes::err(t!("sysd.err_stopped", name = "server").to_string()),
            )
            .await;
            return;
        }

        let resp = rx
            .await
            .unwrap_or_else(|_| SdRes::err(t!("sysd.err_stopped", name = "sysd").to_string()));
        // 发送响应失败, 关闭连接
        if !send_conn_resp(&mut conn, &resp).await {
            return;
        }
    }
}

/// 编码并发送握手消息 (携带自身版本), 返回是否成功
async fn send_hello(conn: &mut SysdConn) -> bool {
    let line = match encode_hello(&Hello::new()) {
        Ok(line) => line,
        Err(e) => {
            error!("{}", t!("sysd.err_handshake_encode", err = e));
            return false;
        }
    };
    match conn.send(line).await {
        Ok(()) => true,
        Err(e) => {
            error!("{}", t!("sysd.err_handshake_send", err = e));
            false
        }
    }
}

/// 编码并发送一条响应.
///
/// 返回 `true` 表示发送成功, `false` 表示编码或发送失败.
async fn send_conn_resp(conn: &mut SysdConn, resp: &SdRes) -> bool {
    match encode_frame(resp) {
        Ok(line) => match conn.send(line).await {
            Ok(()) => true,
            Err(e) => {
                error!("{}", t!("sysd.err_send_response", err = e));
                false
            }
        },
        Err(e) => {
            error!("{}", t!("sysd.err_encode_response", err = e));
            false
        }
    }
}

#[cfg(test)]
mod test;
