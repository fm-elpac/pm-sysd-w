//! p_w::service 的 unsafe 实现 (Win32 SCM API 边界).
//!
//! 本模块集中所有 unsafe 的 SCM 调用与 FFI 回调. 能 safe 的代码不放进来.
#![allow(unsafe_code)]

use std::{
    ffi::c_void,
    process,
    sync::{
        OnceLock,
        atomic::{AtomicU32, Ordering},
    },
};

use windows::{
    Win32::{
        Foundation::ERROR_FAILED_SERVICE_CONTROLLER_CONNECT,
        System::Services::{
            ChangeServiceConfig2A, CloseServiceHandle, OpenSCManagerW, OpenServiceW,
            RegisterServiceCtrlHandlerW, SC_HANDLE, SC_MANAGER_CONNECT, SERVICE_ACCEPT_PRESHUTDOWN,
            SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_CHANGE_CONFIG,
            SERVICE_CONFIG_PRESHUTDOWN_INFO, SERVICE_CONTROL_INTERROGATE,
            SERVICE_CONTROL_PRESHUTDOWN, SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP,
            SERVICE_PRESHUTDOWN_INFO, SERVICE_RUNNING, SERVICE_START_PENDING, SERVICE_STATUS,
            SERVICE_STATUS_CURRENT_STATE, SERVICE_STATUS_HANDLE, SERVICE_STOP_PENDING,
            SERVICE_STOPPED, SERVICE_TABLE_ENTRYW, SERVICE_USER_OWN_PROCESS, SetServiceStatus,
            StartServiceCtrlDispatcherW,
        },
    },
    core::{HRESULT, PCWSTR, PWSTR},
};

use super::{PwError, ServiceExit, stop_event, to_wide};

/// SCM 登记用的服务名 (UTF-16, 以 NUL 结尾).
///
/// own-process 服务下 SCM 不校验此名称, 但仍要求非空.
static SERVICE_NAME: OnceLock<Vec<u16>> = OnceLock::new();

/// SCM 启动服务时传入的实际服务名 (UTF-16, 以 NUL 结尾).
///
/// per-user 服务实例与测试服务的名称可能不同于分发时的固定名称.
static CONFIG_SERVICE_NAME: OnceLock<Vec<u16>> = OnceLock::new();

/// 服务状态句柄 (非 Sync, 只能使用 `static mut`)
static mut STATUS_HANDLE: SERVICE_STATUS_HANDLE = SERVICE_STATUS_HANDLE(std::ptr::null_mut());

/// 最近一次上报的服务状态码 (`SERVICE_STATUS_CURRENT_STATE` 的 `.0`)
static CURRENT_STATE: AtomicU32 = AtomicU32::new(SERVICE_START_PENDING.0);

/// 自动关闭 SCM / 服务配置句柄
struct ServiceHandle(SC_HANDLE);

impl Drop for ServiceHandle {
    fn drop(&mut self) {
        // `Drop` 无法返回错误, 关闭句柄失败只能忽略
        let _ = unsafe { CloseServiceHandle(self.0) };
    }
}

/// 设置 SCM preshutdown 超时 (毫秒)
pub(super) fn set_shutdown_timeout(
    service_name: &[u16],
    timeout_ms: u32,
) -> windows::core::Result<()> {
    let manager = ServiceHandle(unsafe {
        OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT)
    }?);
    let service_name = CONFIG_SERVICE_NAME
        .get()
        .map(Vec::as_slice)
        .unwrap_or(service_name);
    let service = ServiceHandle(unsafe {
        OpenServiceW(
            manager.0,
            PCWSTR(service_name.as_ptr()),
            SERVICE_CHANGE_CONFIG,
        )
    }?);
    let info = SERVICE_PRESHUTDOWN_INFO {
        dwPreshutdownTimeout: timeout_ms,
    };
    unsafe {
        ChangeServiceConfig2A(
            service.0,
            SERVICE_CONFIG_PRESHUTDOWN_INFO,
            Some(&info as *const SERVICE_PRESHUTDOWN_INFO as *const c_void),
        )
    }
}

/// 执行 SCM 服务分发 (由 safe 层的 `run_dispatcher` 调用).
///
/// 返回 `Ok(true)` 表示已作为服务运行并结束; `Ok(false)` 表示非服务模式.
pub(super) fn dispatch(service_name: &str) -> Result<bool, PwError> {
    if SERVICE_NAME.set(to_wide(service_name)).is_err() {
        return Err(PwError::Msg(
            t!("p_w.err_dispatcher_initialized").to_string(),
        ));
    }

    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: PWSTR(service_name_ptr() as *mut u16),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW {
            lpServiceName: PWSTR(std::ptr::null_mut()),
            lpServiceProc: None,
        },
    ];

    match unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } {
        Ok(()) => Ok(true),
        Err(e) if e.code() == HRESULT::from_win32(ERROR_FAILED_SERVICE_CONTROLLER_CONNECT.0) => {
            Ok(false)
        }
        Err(e) => Err(PwError::Msg(
            t!("p_w.err_start_dispatcher", err = e).to_string(),
        )),
    }
}

/// 从 SCM 服务主函数参数复制实际服务名.
///
/// SCM 保证回调期间 `argv` 是以 NUL 结尾的 UTF-16 字符串数组.
unsafe fn service_name_from_args(argc: u32, argv: *mut PWSTR) -> Vec<u16> {
    if argc == 0 || argv.is_null() {
        return to_wide(super::SERVICE_NAME);
    }
    let name = unsafe { *argv }.0;
    if name.is_null() {
        return to_wide(super::SERVICE_NAME);
    }

    let mut len = 0;
    while unsafe { name.add(len).read() } != 0 {
        len += 1;
    }
    let mut result = unsafe { std::slice::from_raw_parts(name, len) }.to_vec();
    result.push(0);
    result
}

/// SCM 服务主函数 (在 SCM 新建的线程中执行)
unsafe extern "system" fn service_main(argc: u32, argv: *mut PWSTR) {
    CONFIG_SERVICE_NAME
        .set(unsafe { service_name_from_args(argc, argv) })
        .expect("actual service name initialized");
    super::IS_SERVICE.store(true, Ordering::SeqCst);

    let handle = match unsafe {
        RegisterServiceCtrlHandlerW(PCWSTR(service_name_ptr()), Some(control_handler))
    } {
        Ok(h) => h,
        Err(e) => {
            log::error!("{}", t!("p_w.err_register_handler", err = e));
            return;
        }
    };
    unsafe { STATUS_HANDLE = handle };

    // 启动中: 此时不接受控制请求 (dwControlsAccepted = 0)
    report_state(SERVICE_START_PENDING, 0, 0);

    let body = super::BODY
        .get()
        .copied()
        .expect("service body must be initialized");

    match body(stop_event()) {
        Ok(ServiceExit::Stopped) => report_state(SERVICE_STOPPED, 0, 0),

        // 不上报 SERVICE_STOPPED: SCM 视为服务异常终止, 按恢复动作重新拉起.
        // 必须直接结束进程: 仅从 service_main 返回时, StartServiceCtrlDispatcherW
        // 会继续等待, 进程不会退出.
        Ok(ServiceExit::Restart) => process::exit(0),

        Err(msg) => {
            log::error!("{}", t!("p_w.err_service_body_failed", msg = msg));

            // 非零 Win32 退出码表示服务启动/运行失败
            report_state(SERVICE_STOPPED, 0, 1);
        }
    }
}

/// 服务控制处理回调
unsafe extern "system" fn control_handler(control: u32) {
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_PRESHUTDOWN | SERVICE_CONTROL_SHUTDOWN => {
            stop_event().request();
        }
        SERVICE_CONTROL_INTERROGATE => {
            // 查询: 上报当前状态, 运行中才接受停止/关机控制
            let state = current_state();
            let controls = if state == SERVICE_RUNNING {
                SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_PRESHUTDOWN | SERVICE_ACCEPT_SHUTDOWN
            } else {
                0
            };
            report_state(state, controls, 0);
        }
        _ => {}
    }
}

/// 核心初始化完成后上报运行状态, 开始接受停止与关机控制
pub(super) fn report_running() {
    report_state(
        SERVICE_RUNNING,
        SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_PRESHUTDOWN | SERVICE_ACCEPT_SHUTDOWN,
        0,
    );
}

/// Route 请求 UnitD 退出后上报正在停止
pub(super) fn report_stop_pending() {
    report_state(SERVICE_STOP_PENDING, 0, 0);
}

/// 向 SCM 上报服务状态, 并记录当前状态.
///
/// 上报失败无恢复手段 (且此模块允许静默忽略错误),
/// 因此忽略 `SetServiceStatus` 的返回值.
fn report_state(state: SERVICE_STATUS_CURRENT_STATE, controls: u32, exit_code: u32) {
    let handle = unsafe { STATUS_HANDLE };
    if handle.is_invalid() {
        return;
    }

    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_USER_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: controls,
        dwWin32ExitCode: exit_code,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: wait_hint(state),
    };
    // 见函数注释: 上报失败不可恢复, 忽略
    unsafe {
        let _ = SetServiceStatus(handle, &status);
    }

    CURRENT_STATE.store(state.0, Ordering::SeqCst);
}

/// 根据服务阶段生成等待提示 (毫秒)
fn wait_hint(state: SERVICE_STATUS_CURRENT_STATE) -> u32 {
    if state == SERVICE_START_PENDING {
        super::START_WAIT_HINT_MS
    } else if state == SERVICE_STOP_PENDING {
        super::shutdown_timeout_ms()
    } else {
        0
    }
}

/// 读取最近一次上报的服务状态
fn current_state() -> SERVICE_STATUS_CURRENT_STATE {
    SERVICE_STATUS_CURRENT_STATE(CURRENT_STATE.load(Ordering::SeqCst))
}

/// 返回 SCM 登记服务名的 UTF-16 缓冲区首地址
fn service_name_ptr() -> *const u16 {
    SERVICE_NAME
        .get()
        .expect("service name initialized")
        .as_ptr()
}
