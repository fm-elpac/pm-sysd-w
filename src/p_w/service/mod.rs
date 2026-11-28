//! p_w::service: Windows 服务 (SCM) 集成.
//!
//! 让 pm-sysd-init 能够作为 Windows 服务运行:
//!
//! - 由 SCM 启动时调用 `StartServiceCtrlDispatcherW`, 进入服务分发.
//!
//! - 在服务主函数中注册控制处理回调, 并向 SCM 上报状态.
//!
//! - 收到 `SERVICE_CONTROL_STOP` / `SERVICE_CONTROL_PRESHUTDOWN` /
//!   `SERVICE_CONTROL_SHUTDOWN` 时置位全局停止事件,
//!   供上层 (`pa::spawn_signal_watch`) 触发优雅退出.
//!
//! 本模块保持 safe, unsafe 的 Win32 SCM 调用集中在 [`u`] 模块.

use std::{
    ffi::OsStr,
    os::windows::ffi::OsStrExt,
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::Duration,
};

use tokio::sync::Notify;

use super::PwError;

mod u;

/// pm-sysd-init 作为 Windows 服务运行时的服务名
pub const SERVICE_NAME: &str = "pm_sysd_w_user";

/// 启动 / 初始化阶段向 SCM 上报的等待提示 (毫秒)
pub const START_WAIT_HINT_MS: u32 = 10_000;

/// 服务主体的退出方式
pub enum ServiceExit {
    /// 正常停止: 上报 `SERVICE_STOPPED`, SCM 不会重新拉起
    Stopped,
    /// 重启: 不上报 `SERVICE_STOPPED`, 直接以退出码 0 结束进程,
    /// SCM 视为异常终止, 按恢复动作重新拉起.
    Restart,
}

/// 服务主体回调: 在 SCM 服务线程中被调用, 完成实际工作.
///
/// 参数为全局停止请求事件. 返回 `Err` 表示服务启动/运行失败.
pub type ServiceBody = fn(&'static StopEvent) -> Result<ServiceExit, String>;

/// 服务主体回调 (由 [`run_dispatcher`] 设置)
static BODY: OnceLock<ServiceBody> = OnceLock::new();

/// 全局停止请求事件
static STOP: OnceLock<StopEvent> = OnceLock::new();

/// 当前进程是否运行于服务模式 (由 SCM 启动)
static IS_SERVICE: AtomicBool = AtomicBool::new(false);

/// preshutdown 超时与停止阶段等待提示 (毫秒)
static SHUTDOWN_TIMEOUT_MS: AtomicU32 = AtomicU32::new(10_000);

/// 服务停止请求事件 (跨线程共享)
pub struct StopEvent {
    notify: Notify,
    flag: AtomicBool,
}

impl StopEvent {
    fn new() -> Self {
        Self {
            notify: Notify::new(),
            flag: AtomicBool::new(false),
        }
    }

    /// 置位停止请求并唤醒所有等待者
    fn request(&self) {
        self.flag.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    /// 是否已请求停止
    pub fn is_requested(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }

    /// 等待停止请求
    pub async fn wait(&self) {
        if self.is_requested() {
            return;
        }
        loop {
            self.notify.notified().await;
            if self.is_requested() {
                return;
            }
        }
    }
}

/// 返回全局停止请求事件
pub fn stop_event() -> &'static StopEvent {
    STOP.get_or_init(StopEvent::new)
}

/// 当前进程是否运行于服务模式
pub fn is_service() -> bool {
    IS_SERVICE.load(Ordering::SeqCst)
}

/// 设置 SCM preshutdown 超时, 并保存停止阶段使用的等待提示.
pub fn set_shutdown_timeout(timeout: Duration) -> Result<(), PwError> {
    let timeout_ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX);
    SHUTDOWN_TIMEOUT_MS.store(timeout_ms, Ordering::SeqCst);

    let service_name = to_wide(SERVICE_NAME);
    u::set_shutdown_timeout(&service_name, timeout_ms)
        .map_err(|e| PwError::Msg(t!("p_w.err_set_shutdown_timeout", err = e).to_string()))
}

/// 停止阶段向 SCM 上报的等待提示 (毫秒)
fn shutdown_timeout_ms() -> u32 {
    SHUTDOWN_TIMEOUT_MS.load(Ordering::SeqCst)
}

/// 向 SCM 上报服务运行状态
pub fn report_running() {
    u::report_running();
}

/// 向 SCM 上报服务正在停止
pub fn report_stop_pending() {
    u::report_stop_pending();
}

/// 尝试作为 Windows 服务运行.
///
/// 由 pm-sysd-init 入口在解析命令参数前调用. `body` 在服务线程中被调用.
///
/// 返回:
///
/// - `Ok(true)`: 当前进程由 SCM 启动, 且服务已正常结束.
/// - `Ok(false)`: 当前进程不是由 SCM 启动 (普通命令行), 未进入服务模式.
/// - `Err(e)`: 分发失败.
pub fn run_dispatcher(service_name: &str, body: ServiceBody) -> Result<bool, PwError> {
    if BODY.set(body).is_err() {
        return Err(PwError::Msg(
            t!("p_w.err_dispatcher_initialized").to_string(),
        ));
    }
    u::dispatch(service_name)
}

/// 字符串转以 NUL 结尾的 UTF-16 缓冲区 (供 unsafe 层使用)
fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(test)]
mod test;
