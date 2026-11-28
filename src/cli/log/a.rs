//! 命令行参数解析

use crate::{
    cli::{complete_unit, set_instance},
    pa::Instance,
};

use super::LogError;

/// pm-sysd-log 命令行参数
pub struct Args {
    /// 实例 (未显式指定时为 `None`, 连接时再解析默认实例)
    pub instance: Option<Instance>,
    /// 按 unit 过滤 (`-u` / `--unit`)
    pub unit: Option<String>,
    /// 手动触发一次日志清理 (`--clean`)
    pub clean: bool,
    /// 作为 init 的日志查询代理进程运行 (`--query`)
    pub query: bool,
}

/// 解析命令行参数
pub fn parse_args(a: &[String]) -> Result<Args, LogError> {
    let mut instance: Option<Instance> = None;
    let mut unit: Option<String> = None;
    let mut clean = false;
    let mut query = false;

    let mut i = 0;
    while i < a.len() {
        let arg = &a[i];
        match arg.as_str() {
            "--system" => set_instance(&mut instance, Instance::System).map_err(LogError::Msg)?,
            "--user" => set_instance(&mut instance, Instance::User).map_err(LogError::Msg)?,
            "--clean" => clean = true,
            "--query" => query = true,
            // `-e` (跳到末尾) 是默认行为, 接受并忽略
            "-e" | "-x" | "-xe" | "--pager-end" | "--catalog" => {}
            // `-eu UNIT` / `-euUNIT`: `-e` + `-u` (unit 过滤).
            arg if arg.starts_with("-eu") => {
                let rest = &arg[3..];
                if !rest.is_empty() {
                    unit = Some(complete_unit(rest));
                } else {
                    i += 1;
                    let v = a
                        .get(i)
                        .ok_or_else(|| LogError::Msg(t!("cli.log.err_u_needs_unit").to_string()))?;
                    unit = Some(complete_unit(v));
                }
            }
            "-u" | "--unit" => {
                i += 1;
                let v = a
                    .get(i)
                    .ok_or_else(|| LogError::Msg(t!("cli.log.err_u_needs_unit").to_string()))?;
                unit = Some(complete_unit(v));
            }
            "-h" | "--help" => {}
            _ => {
                if let Some(v) = arg.strip_prefix("--unit=") {
                    unit = Some(complete_unit(v));
                } else if let Some(v) = arg.strip_prefix("-u=") {
                    unit = Some(complete_unit(v));
                } else if let Some(v) = arg.strip_prefix("--machine=") {
                    set_instance(&mut instance, Instance::Machine(v.to_string()))
                        .map_err(LogError::Msg)?;
                } else if let Some(v) = arg.strip_prefix("-M=") {
                    set_instance(&mut instance, Instance::Machine(v.to_string()))
                        .map_err(LogError::Msg)?;
                } else if arg == "-M" {
                    i += 1;
                    let v = a
                        .get(i)
                        .ok_or_else(|| LogError::Msg(t!("cli.err_m_needs_name").to_string()))?;
                    set_instance(&mut instance, Instance::Machine(v.clone()))
                        .map_err(LogError::Msg)?;
                } else if arg.starts_with('-') {
                    return Err(LogError::Msg(
                        t!("cli.err_unknown_option", arg = arg).to_string(),
                    ));
                } else {
                    return Err(LogError::Msg(
                        t!("cli.err_unexpected_argument", arg = arg).to_string(),
                    ));
                }
            }
        }
        i += 1;
    }

    if clean && unit.is_some() {
        return Err(LogError::Msg(t!("cli.log.err_clean_no_unit").to_string()));
    }

    if query && (instance.is_some() || unit.is_some() || clean) {
        return Err(LogError::Msg(t!("cli.log.err_query_no_args").to_string()));
    }

    Ok(Args {
        instance,
        unit,
        clean,
        query,
    })
}
