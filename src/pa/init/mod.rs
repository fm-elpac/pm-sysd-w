//! 启动 / 退出相关封装

use std::time::Duration;

use log::debug;
#[cfg(windows)]
use log::error;
use tokio::sync::mpsc;

#[cfg(target_os = "linux")]
use log::warn;
#[cfg(target_os = "linux")]
use tokio::signal::unix::{SignalKind, signal};

#[cfg(target_os = "windows")]
use tokio::signal::ctrl_c;

use super::{PaError, p};
#[cfg(target_os = "windows")]
use crate::p_w::service;

/// 重启自身 (soft-reboot): 使用相同命令行参数重新运行当前程序
pub fn soft_reboot(args: &[String]) -> Result<(), PaError> {
    p::soft_reboot(args).map_err(PaError::from)
}

/// 当前进程作为 Windows 服务运行时的服务名 (非服务模式为 `None`).
///
/// 非 Windows 平台恒为 `None`.
pub fn self_service_name() -> Option<&'static str> {
    #[cfg(target_os = "windows")]
    {
        if crate::p_w::service::is_service() {
            Some(crate::p_w::service::SERVICE_NAME)
        } else {
            None
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        None
    }
}

/// 设置 SCM preshutdown 超时.
///
/// Linux 仅输出 debug 日志. Windows 设置失败时记录错误, 不影响继续启动.
pub fn set_shutdown_timeout(timeout: Duration) {
    debug!("SCM shutdown timeout: {} ms", timeout.as_millis());

    #[cfg(windows)]
    if let Err(e) = service::set_shutdown_timeout(timeout) {
        error!("{}", t!("pa.err_set_shutdown_timeout", err = e));
    }
}

/// init 需要上报的具体状态
pub enum InitReport {
    /// 核心初始化完成, 服务正在运行
    Running,
    /// 已开始优雅退出, 服务正在停止
    StopPending,
}

/// 报告 init 服务状态.
///
/// Linux 仅输出 debug 日志. Windows 仅在 SCM 服务模式下实际上报.
pub fn init_report(report: InitReport) {
    match report {
        InitReport::Running => {
            debug!("SCM report: SERVICE_RUNNING");

            #[cfg(windows)]
            if service::is_service() {
                service::report_running();
            }
        }
        InitReport::StopPending => {
            debug!("SCM report: SERVICE_STOP_PENDING");

            #[cfg(windows)]
            if service::is_service() {
                service::report_stop_pending();
            }
        }
    }
}

/// 启动外部优雅退出信号监听任务.
///
/// Linux: SIGTERM.
/// Windows: Ctrl-C (命令行) 或 (服务模式) 服务停止请求.
///
/// 收到信号后向 `tx` 发送一次 `()`.
pub fn spawn_signal_watch(tx: mpsc::Sender<()>) {
    #[cfg(unix)]
    {
        tokio::spawn(async move {
            match signal(SignalKind::terminate()) {
                Ok(mut sig) => {
                    sig.recv().await;
                    tx.send(()).await.expect("signal watch receiver dropped");
                }
                Err(e) => {
                    warn!("{}", t!("pa.install_sigterm", err = e));
                }
            }
        });
    }

    #[cfg(windows)]
    {
        let service = service::is_service();
        let stop = service::stop_event();

        tokio::spawn(async move {
            if service {
                // Windows 服务模式: 等待 SCM 停止请求 (无控制台, 不监听 Ctrl+C)
                stop.wait().await;
            } else if ctrl_c().await.is_err() {
                // Ctrl+C 监听失败 (例如无控制台): 保持等待, 不发送退出信号
                return;
            }
            tx.send(()).await.expect("signal watch receiver dropped");
        });
    }
}

#[cfg(test)]
mod test;
