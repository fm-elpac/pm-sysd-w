//! 命令行参数解析

use crate::{
    cli::{complete_unit, set_instance},
    jsonl::{SdReq, SdReqUnitList, SdReqWhoami},
    pa::Instance,
};

use super::CtlError;

/// `list-units` 分页拉取时每页最多请求条数
pub const LIST_UNITS_LIMIT: u32 = 1000;

/// pm-sysd-ctl 命令行参数 (原始, 未做命令语义检查)
pub struct Args {
    /// 实例 (未显式指定时为 `None`, 连接时再解析默认实例)
    pub instance: Option<Instance>,
    /// 命令 (字符串)
    pub command: String,
    /// unit 位置参数
    pub units: Vec<String>,
    /// `--now` (用于 `enable --now` / `disable --now`)
    pub now: bool,
    /// `--json` (用于 `whoami`, 单行 JSON 输出)
    pub json: bool,
}

/// 解析命令行参数 (不含命令语义检查)
pub fn parse_args(a: &[String]) -> Result<Args, CtlError> {
    let mut instance: Option<Instance> = None;
    let mut command: Option<String> = None;
    let mut units = Vec::new();
    let mut now = false;
    let mut json = false;

    let mut i = 0;
    while i < a.len() {
        let arg = &a[i];
        match arg.as_str() {
            "--system" => set_instance(&mut instance, Instance::System).map_err(CtlError::Msg)?,
            "--user" => set_instance(&mut instance, Instance::User).map_err(CtlError::Msg)?,
            "--now" => now = true,
            "--json" => json = true,
            "--wait" | "--no-block" => {}
            "-h" | "--help" => {}
            _ => {
                if let Some(v) = arg.strip_prefix("--machine=") {
                    set_instance(&mut instance, Instance::Machine(v.to_string()))
                        .map_err(CtlError::Msg)?;
                } else if let Some(v) = arg.strip_prefix("-M=") {
                    set_instance(&mut instance, Instance::Machine(v.to_string()))
                        .map_err(CtlError::Msg)?;
                } else if arg == "-M" {
                    i += 1;
                    let v = a
                        .get(i)
                        .ok_or_else(|| CtlError::Msg(t!("cli.err_m_needs_name").to_string()))?;
                    set_instance(&mut instance, Instance::Machine(v.clone()))
                        .map_err(CtlError::Msg)?;
                } else if arg.starts_with('-') {
                    return Err(CtlError::Msg(
                        t!("cli.err_unknown_option", arg = arg).to_string(),
                    ));
                } else if command.is_none() {
                    command = Some(arg.clone());
                } else {
                    units.push(arg.clone());
                }
            }
        }
        i += 1;
    }

    let command =
        command.ok_or_else(|| CtlError::Msg(t!("cli.ctl.err_missing_command").to_string()))?;

    Ok(Args {
        instance,
        command,
        units,
        now,
        json,
    })
}

/// 把 `whoami` 参数转换为结构化 [`SdReq`].
///
/// 支持 0 或 1 个 pid 参数 (pid 必须为 u32 十进制整数).
pub fn build_whoami(units: &[String]) -> Result<SdReq, CtlError> {
    let pid = match units.len() {
        0 => None,
        1 => match units[0].parse::<u32>() {
            Ok(p) => Some(p),
            Err(_) => {
                return Err(CtlError::Msg(
                    t!("cli.ctl.err_invalid_pid", pid = units[0]).to_string(),
                ));
            }
        },
        _ => {
            return Err(CtlError::Msg(
                t!("cli.ctl.err_whoami_pid_limit").to_string(),
            ));
        }
    };
    Ok(SdReq::Whoami(SdReqWhoami { pid }))
}

/// 把命令字符串 + 参数转换为结构化 [`SdReq`], 并做语法检查
pub fn build_command(command: &str, units: &[String], now: bool) -> Result<SdReq, CtlError> {
    use crate::jsonl::{
        SdReq as C, SdReqSysd as Sy, SdReqUnit as U, SdReqUnitOp as Op, SdReqUnitOpRO as Rop,
        SdReqUnitRO as Ur, SdReqUnitd as Ud, SdReqUnitdRO as Udr,
    };

    if now && !matches!(command, "enable" | "disable" | "mask") {
        return Err(CtlError::Msg(t!("cli.ctl.err_now_requires").to_string()));
    }

    // 读取恰好 1 个 unit 参数 (名称未写后缀时自动补 `.service`)
    let unit = |name: &str| -> Result<String, CtlError> {
        match units.len() {
            1 => Ok(complete_unit(&units[0])),
            0 => Err(CtlError::Msg(
                t!("cli.ctl.err_command_needs", command = name, kind = "unit").to_string(),
            )),
            _ => Err(CtlError::Msg(
                t!(
                    "cli.ctl.err_command_takes_one",
                    command = name,
                    kind = "unit"
                )
                .to_string(),
            )),
        }
    };

    // 读取恰好 1 个 target 参数 (set-default 原样透传, 不做补全)
    let target = |name: &str| -> Result<String, CtlError> {
        match units.len() {
            1 => Ok(units[0].clone()),
            0 => Err(CtlError::Msg(
                t!("cli.ctl.err_command_needs", command = name, kind = "target").to_string(),
            )),
            _ => Err(CtlError::Msg(
                t!(
                    "cli.ctl.err_command_takes_one",
                    command = name,
                    kind = "target"
                )
                .to_string(),
            )),
        }
    };

    // 要求 0 个参数
    let no_args = |name: &str| -> Result<(), CtlError> {
        if units.is_empty() {
            Ok(())
        } else {
            Err(CtlError::Msg(
                t!("cli.ctl.err_command_no_args", command = name).to_string(),
            ))
        }
    };

    Ok(match command {
        "list-units" => {
            no_args(command)?;
            C::UnitdRO(Udr::ListUnits(SdReqUnitList {
                limit: LIST_UNITS_LIMIT,
                cursor: None,
            }))
        }
        "list-timers" => {
            no_args(command)?;
            C::UnitdRO(Udr::ListTimers)
        }
        "is-active" | "is-failed" | "is-enabled" => C::UnitRO(Ur {
            name: unit(command)?,
            op: Rop::UnitState,
        }),
        "status" => C::UnitRO(Ur {
            name: unit(command)?,
            op: Rop::Status,
        }),
        "show" | "cat" => C::UnitRO(Ur {
            name: unit(command)?,
            op: Rop::Config,
        }),
        "list-dependencies" => C::UnitRO(Ur {
            name: unit(command)?,
            op: Rop::ListDependencies,
        }),
        "start" => C::Unit(U {
            name: unit(command)?,
            op: Op::Start,
        }),
        "stop" => C::Unit(U {
            name: unit(command)?,
            op: Op::Stop,
        }),
        "reload" => C::Unit(U {
            name: unit(command)?,
            op: Op::Reload,
        }),
        "restart" => C::Unit(U {
            name: unit(command)?,
            op: Op::Restart,
        }),
        "try-restart" => C::Unit(U {
            name: unit(command)?,
            op: Op::TryRestart,
        }),
        "reload-or-restart" => C::Unit(U {
            name: unit(command)?,
            op: Op::ReloadOrRestart,
        }),
        "try-reload-or-restart" => C::Unit(U {
            name: unit(command)?,
            op: Op::TryReloadOrRestart,
        }),
        "kill" => C::Unit(U {
            name: unit(command)?,
            op: Op::Kill,
        }),
        "clean" => C::Unit(U {
            name: unit(command)?,
            op: Op::Clean,
        }),
        "reset-failed" => C::Unit(U {
            name: match units.len() {
                0 => String::new(),
                1 => complete_unit(&units[0]),
                _ => {
                    return Err(CtlError::Msg(
                        t!(
                            "cli.ctl.err_command_takes_one",
                            command = command,
                            kind = "unit"
                        )
                        .to_string(),
                    ));
                }
            },
            op: Op::ResetFailed,
        }),
        "enable" => C::Unit(U {
            name: unit(command)?,
            op: Op::Enable { now },
        }),
        "disable" => C::Unit(U {
            name: unit(command)?,
            op: Op::Disable { now },
        }),
        "reenable" => C::Unit(U {
            name: unit(command)?,
            op: Op::Reenable,
        }),
        "preset" => C::Unit(U {
            name: unit(command)?,
            op: Op::Preset,
        }),
        "mask" => C::Unit(U {
            name: unit(command)?,
            op: Op::Mask { now },
        }),
        "unmask" => C::Unit(U {
            name: unit(command)?,
            op: Op::Unmask,
        }),
        "get-default" => {
            no_args(command)?;
            C::UnitdRO(Udr::GetDefault)
        }
        "set-default" => C::UnitD(Ud::SetDefault {
            target: target(command)?,
        }),
        "is-system-running" => {
            no_args(command)?;
            C::UnitdRO(Udr::SystemState)
        }
        "show-environment" => {
            no_args(command)?;
            C::UnitdRO(Udr::ShowEnvironment)
        }
        "set-environment" => {
            no_args(command)?;
            C::UnitD(Ud::SetEnvironment)
        }
        "unset-environment" => {
            no_args(command)?;
            C::UnitD(Ud::UnsetEnvironment)
        }
        // import-environment 是 ctl 本地功能, 不直接对应一条 init 请求.
        // 实现时: 读取 ctl 自身进程对应名称的环境变量, 用其值调用 set-environment.
        // 目前不实现.
        "import-environment" => {
            no_args(command)?;
            return Err(CtlError::Msg(
                t!("cli.ctl.err_import_environment_unimplemented").to_string(),
            ));
        }
        "daemon-reload" => {
            no_args(command)?;
            C::UnitD(Ud::DaemonReload)
        }
        "soft-reboot" => {
            no_args(command)?;
            C::SysD(Sy::SoftReboot)
        }
        "exit" => {
            no_args(command)?;
            C::SysD(Sy::Exit)
        }
        "sqlite-vacuum" => {
            no_args(command)?;
            C::SysD(Sy::SqliteVacuum)
        }
        other => {
            return Err(CtlError::Msg(
                t!("cli.ctl.err_unknown_command", command = other).to_string(),
            ));
        }
    })
}
