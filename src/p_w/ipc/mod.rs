//! p_w::ipc: Windows 命名管道 IPC.

use std::time::Duration;

use log::error;
use tokio::{
    net::windows::named_pipe::{ClientOptions, NamedPipeClient, NamedPipeServer},
    time::{Instant, sleep},
};
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND};

use crate::pa::IpcAcl;

use super::{
    PwError,
    acl::{PipeAcl, create_server, pipe_exists},
};

/// 客户端连接流
pub type ClientStream = NamedPipeClient;

/// 服务端连接流
pub type ServerStream = NamedPipeServer;

/// 命名管道监听器.
///
/// 使用 tokio 文档推荐的模式: 始终保有一个未连接的 server 实例, 避免客户端
/// 连接时出现 `NotFound`.
pub struct Listener {
    /// 完整管道地址
    addr: String,
    /// 管道 DACL 权限级别
    acl: PipeAcl,
    /// 当前等待连接的 server 实例
    pending: Option<NamedPipeServer>,
}

impl Listener {
    /// 创建命名管道监听器.
    ///
    /// 第一个实例使用 `first_pipe_instance(true)` 检测是否已有同名实例.
    pub fn bind(name: &str, acl: PipeAcl) -> Result<Self, PwError> {
        let addr = pipe_addr(name);
        let pending = create_server(&addr, true, acl)?;
        Ok(Self {
            addr,
            acl,
            pending: Some(pending),
        })
    }

    /// 接受下一个连接
    pub async fn accept(&mut self) -> Result<ServerStream, PwError> {
        // 先创建替代 server (非 first), 保证连接窗口不中断.
        // 创建失败时保留原有 server, 监听器仍可继续使用.
        let next = match create_server(&self.addr, false, self.acl) {
            Ok(next) => next,
            Err(e) => {
                error!(
                    "{}",
                    t!("p_w.err_create_replacement_pipe", name = self.addr, err = e)
                );
                return Err(e);
            }
        };

        // 取出等待连接的 server, 并放入新创建的替代 server.
        // 此处 pending 按设计必然存在 (bind 与每次 accept 都保持此不变量).
        let server = match self.pending.replace(next) {
            Some(s) => s,
            None => {
                // 按设计不可能发生: 到达此处表示代码 BUG.
                unreachable!("pipe listener exhausted");
            }
        };

        server
            .connect()
            .await
            .map_err(|e| PwError::Ipc(t!("p_w.err_pipe_connect", err = e).to_string()))?;
        Ok(server)
    }
}

/// 连接命名管道.
///
/// 快速失败: 总耗时最多由 `SysdClientLimit::ipc_connect_timeout` 决定.
/// 服务器可能在替换 pipe 实例, 仅在 ERROR_PIPE_BUSY 时按配置的间隔短暂重试;
/// 不存在 / 权限不足直接返回.
pub async fn connect(
    name: &str,
    connect_timeout: Duration,
    retry_interval: Duration,
) -> Result<ClientStream, PwError> {
    let pipe_name = pipe_addr(name);
    let deadline = Instant::now() + connect_timeout;
    loop {
        match ClientOptions::new().open(&pipe_name) {
            Ok(c) => return Ok(c),
            Err(e) => {
                let code = e.raw_os_error();
                if code == Some(ERROR_FILE_NOT_FOUND.0 as i32) {
                    return Err(PwError::NotFound(
                        t!("p_w.err_connect_pipe_not_found", name = pipe_name).to_string(),
                    ));
                }
                if code == Some(ERROR_ACCESS_DENIED.0 as i32) {
                    return Err(PwError::Permission(
                        t!("p_w.err_connect_pipe_denied", name = pipe_name).to_string(),
                    ));
                }
                if Instant::now() >= deadline {
                    return Err(PwError::Ipc(
                        t!("p_w.err_connect_pipe_error", name = pipe_name, code = code : {:?})
                            .to_string(),
                    ));
                }
            }
        }
        sleep(retry_interval).await;
    }
}

/// 检查命名管道是否存在
pub fn exists(name: &str) -> bool {
    pipe_exists(&pipe_addr(name))
}

/// `IpcAcl` -> `PipeAcl`
impl From<IpcAcl> for PipeAcl {
    fn from(acl: IpcAcl) -> Self {
        match acl {
            IpcAcl::System => PipeAcl::System,
            IpcAcl::SystemReadOnly => PipeAcl::SystemReadOnly,
            IpcAcl::CurrentUser => PipeAcl::CurrentUser,
        }
    }
}

/// 命名管道完整地址 (`\\.\pipe\NAME`)
pub(super) fn pipe_addr(name: &str) -> String {
    format!(r"\\.\pipe\{}", name)
}

#[cfg(test)]
mod test;
