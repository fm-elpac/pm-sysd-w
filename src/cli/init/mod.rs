//! pm-sysd-init 程序 (CLI).
//!
//! 相当于 "PID 1" 的角色 (虽然不是真的 PID 1): 常驻进程, 管理由自己启动的
//! service, 基于 tokio 异步.
//!
//! 本模块只处理命令行紧密相关的部分 (参数解析 / 帮助).
//! 常驻主循环见 `sysd::init`, soft-reboot 见 `pa`.

use std::process::ExitCode;

#[cfg(target_os = "windows")]
use std::env;

#[cfg(target_os = "windows")]
use std::sync::OnceLock;

use tokio::runtime::Runtime;

use crate::{
    cli::set_instance,
    conf::limit::{EnvSys, SysdLimit},
    pa::{Instance, soft_reboot},
    sysd::{
        init::{Shutdown, run},
        reload::sub::run_reload,
    },
};

#[cfg(target_os = "windows")]
use crate::p_w::{
    PwError,
    console::adjust_console,
    service::{SERVICE_NAME, ServiceExit, StopEvent, run_dispatcher},
};

#[cfg(target_os = "windows")]
static PRINT_VERSION: OnceLock<fn()> = OnceLock::new();

mod error;

#[cfg(test)]
mod test;

pub use error::InitError;

/// pm-sysd-init 启动参数
struct Args {
    /// 实例
    instance: Instance,
    /// 主配置文件路径
    conf: String,
}

/// pm-sysd-init 命令行入口.
///
/// 由 `src/bin/pm-sysd-init.rs` 调用 (参数为去掉程序名后的命令行参数).
/// `print_version` 由 bin 传入 (pm-bin 生成的版本输出函数).
pub fn main(a: Vec<String>, print_version: fn()) -> Result<(), ExitCode> {
    // Windows: 若由 SCM 启动, 进入服务模式并阻塞至服务结束
    #[cfg(target_os = "windows")]
    match run_as_service(print_version) {
        Ok(true) => return Ok(()),
        Ok(false) => {}
        Err(e) => {
            eprintln!("{}", e);
            return Err(ExitCode::FAILURE);
        }
    }

    match run_normal(&a, print_version)? {
        Shutdown::Exit => Ok(()),
        // soft-reboot 在全部清理工作完成后用相同参数重启自身
        Shutdown::SoftReboot => match soft_reboot(&a) {
            Ok(()) => Ok(()),
            Err(e) => {
                eprintln!("{}", e);
                Err(ExitCode::FAILURE)
            }
        },
    }
}

/// 常规运行流程 (命令行模式与服务模式共用).
///
/// 返回主循环结束方式 (`Shutdown`), 由调用方决定如何退出:
/// 命令行模式自行重启进程 (soft-reboot), 服务模式交由 SCM 处理.
fn run_normal(a: &[String], print_version: fn()) -> Result<Shutdown, ExitCode> {
    // 控制台自适应: 非控制台启动时断开自动分配的控制台, 避免黑窗口
    #[cfg(target_os = "windows")]
    adjust_console();

    let limit = SysdLimit::from_env(&EnvSys);

    if a.iter().any(|s| s == "-h" || s == "--help") {
        print_help();
        return Ok(Shutdown::Exit);
    }

    let args = match parse_args(a) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("{}", e);
            return Err(ExitCode::FAILURE);
        }
    };

    let rt = match Runtime::new() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("{}", e);
            return Err(ExitCode::FAILURE);
        }
    };

    match rt.block_on(run(args.instance, args.conf, print_version, limit)) {
        Ok(s) => Ok(s),
        Err(e) => {
            eprintln!("{}", e);
            Err(ExitCode::FAILURE)
        }
    }
}

/// Windows: 尝试作为服务运行.
///
/// 返回 `Ok(true)` 表示已作为服务运行并结束; `Ok(false)` 表示当前不是服务模式
/// (由 SCM 启动失败判定), 调用方应继续命令行流程.
#[cfg(target_os = "windows")]
fn run_as_service(print_version: fn()) -> Result<bool, PwError> {
    let _ = PRINT_VERSION.get_or_init(|| print_version);
    run_dispatcher(SERVICE_NAME, service_body)
}

/// Windows: 服务主体回调.
///
/// 服务模式下由 SCM 决定何时重启, 不在进程内自行 fork:
/// soft-reboot 不上报 `SERVICE_STOPPED` 直接退出, 由 SCM 重新拉起.
/// exit (含 SCM 发起的停止) 上报 `SERVICE_STOPPED`, 不会重启.
#[cfg(target_os = "windows")]
fn service_body(_stop: &'static StopEvent) -> Result<ServiceExit, String> {
    let a: Vec<String> = env::args().skip(1).collect();

    let print_version = *PRINT_VERSION
        .get()
        .expect("print_version must be initialized before service dispatch");

    match run_normal(&a, print_version) {
        Ok(Shutdown::Exit) => Ok(ServiceExit::Stopped),
        Ok(Shutdown::SoftReboot) => Ok(ServiceExit::Restart),
        Err(code) => Err(t!("cli.init.err_service_run_failed", code = code : {:?}).to_string()),
    }
}

/// pm-sysd-init --reload 命令行入口.
///
/// 只允许 `--reload` 一个参数. 从环境变量 `PM_SYSD_CONF` 读取主配置文件路径,
/// 调用 pm-tc 加载配置, 把结果 JSON 写入 stdout 后退出.
pub fn main_reload(a: &[String]) -> Result<(), ExitCode> {
    if a.len() != 1 || a[0] != "--reload" {
        eprintln!("{}", t!("cli.init.err_reload_args"));
        return Err(ExitCode::FAILURE);
    }

    let limit = SysdLimit::from_env(&EnvSys);

    match run_reload(&limit) {
        Ok(()) => Ok(()),
        Err(e) => {
            eprintln!("{}", e);
            Err(ExitCode::FAILURE)
        }
    }
}

/// 解析命令行参数
fn parse_args(a: &[String]) -> Result<Args, InitError> {
    let mut instance: Option<Instance> = None;
    let mut conf: Option<String> = None;

    for arg in a {
        if let Some(v) = arg.strip_prefix("--machine=") {
            check_machine(v)?;
            set_instance(&mut instance, Instance::Machine(v.to_string()))
                .map_err(InitError::Msg)?;
        } else if arg == "--system" {
            set_instance(&mut instance, Instance::System).map_err(InitError::Msg)?;
        } else if arg == "--user" {
            set_instance(&mut instance, Instance::User).map_err(InitError::Msg)?;
        } else if let Some(v) = arg.strip_prefix("--conf=") {
            if v.is_empty() {
                return Err(InitError::Msg(t!("cli.init.err_conf_empty").to_string()));
            }
            conf = Some(v.to_string());
        } else {
            return Err(InitError::Msg(
                t!("cli.err_unexpected_argument", arg = arg).to_string(),
            ));
        }
    }

    let instance =
        instance.ok_or_else(|| InitError::Msg(t!("cli.init.err_missing_instance").to_string()))?;
    let conf = conf.ok_or_else(|| InitError::Msg(t!("cli.init.err_missing_conf").to_string()))?;

    Ok(Args { instance, conf })
}

/// 校验自定义实例名称 (`--machine=NAME`).
///
/// 字符集: 数字, 大小写英文字母, 下划线, 减号 (`[0-9A-Za-z_-]`).
/// 长度: 1..=100.
fn check_machine(name: &str) -> Result<(), InitError> {
    if name.is_empty() {
        return Err(InitError::Msg(t!("cli.init.err_machine_empty").to_string()));
    }
    if !name
        .chars()
        .all(|c| matches!(c, '0'..='9' | 'A'..='Z' | 'a'..='z' | '_' | '-'))
    {
        return Err(InitError::Msg(t!("cli.init.err_machine_chars").to_string()));
    }
    if name.len() > 100 {
        return Err(InitError::Msg(
            t!("cli.init.err_machine_too_long").to_string(),
        ));
    }
    Ok(())
}

/// 打印帮助
fn print_help() {
    println!("{}", t!("cli.init.help"));
}
