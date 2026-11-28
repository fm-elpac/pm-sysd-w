//! p_w::proc: Windows 进程创建辅助.

use std::{env, os::windows::process::CommandExt, process};

use tokio::process::Command;
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

use crate::pa::SpawnOptions;

use super::PwError;

/// 平台特定的进程创建标志
pub fn spawn_flags(cmd: &mut Command, opts: SpawnOptions) {
    if opts.create_no_window {
        cmd.creation_flags(CREATE_NO_WINDOW.0);
    }
}

/// 请求进程退出: 执行 `taskkill /PID <pid>`.
///
/// 不使用 `/F`, 因此只是请求进程自行退出 (GUI 程序收到 WM_CLOSE).
pub fn taskkill(pid: u32) -> Result<(), PwError> {
    let pid = pid.to_string();
    let status = process::Command::new("taskkill")
        .args(["/PID", &pid])
        .creation_flags(CREATE_NO_WINDOW.0)
        .status()
        .map_err(|e| PwError::Msg(t!("p_w.err_taskkill_spawn", err = e).to_string()))?;
    if !status.success() {
        return Err(PwError::Msg(
            t!("p_w.err_taskkill_status", status = status).to_string(),
        ));
    }
    Ok(())
}

/// 重启自身 (soft-reboot): 启动新进程后当前进程自行退出
pub fn soft_reboot(args: &[String]) -> Result<(), PwError> {
    let exe = env::current_exe()
        .map_err(|e| PwError::Msg(t!("pa.err_current_exe", err = e).to_string()))?;
    match process::Command::new(&exe).args(args).spawn() {
        Ok(_) => Ok(()),
        Err(e) => Err(PwError::Msg(
            t!("p_w.err_soft_reboot_spawn", err = e).to_string(),
        )),
    }
}
