//! pm-sysd-ctl 程序 (CLI).
//!
//! 相当于 `systemctl` 的角色: 通过与 pm-sysd-init 交互完成操作. 同步执行.
//!
//! 显示/格式化输出由本模块负责; init 只返回结构化数据.
//!
//! ## 输出格式与退出码原则
//!
//! ctl 的输出格式 (内容/列对齐) 与退出码尽量模仿 `systemctl`, 参考
//! <https://www.freedesktop.org/software/systemd/man/latest/systemctl.html>.
//!
//! - 表格命令 (`list-units`) 使用动态列宽: 每列左对齐, 列宽取此列内容
//!   最长值, 列间以一个空格分隔; 首行打印大写列名, 整表左侧空两格
//!   (对应 systemctl 的状态圆点列, 本项目省略圆点/颜色).
//! - 退出码遵循 LSB 约定: 0 = 成功/active, 1 = 非 enabled / 非 failed,
//!   3 = 非 active, 4 = 未知 (unit 不存在).
//! - 与本项目当前功能集无关或无法提供的字段会被省略; 具体省略清单见
//!   `print` 模块注释.

use std::process::ExitCode;

use tokio::runtime::Runtime;

use crate::{
    cli::{connect, resolve_instance},
    conf::limit::{EnvSys, SysdClientLimit},
    jsonl::{
        SdReq, SdReqUnitList, SdReqUnitdRO, SdRes, SdResUnitState, decode_frame, encode_frame,
    },
    pa::{Instance, ipc_exists},
    sysu::ctl::print_list_units,
};

mod a;
mod error;
mod p;

pub use error::CtlError;

use a::{LIST_UNITS_LIMIT, build_command, build_whoami, parse_args};
use p::{print_help, print_response, print_whoami};

/// pm-sysd-ctl 命令行入口
pub fn main(a: Vec<String>) -> Result<(), ExitCode> {
    let limit = SysdClientLimit::from_env(&EnvSys);

    if a.is_empty() || a.iter().any(|s| s == "-h" || s == "--help") {
        print_help();
        return Ok(());
    }

    let args = match parse_args(&a) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("{}", e);
            return Err(ExitCode::FAILURE);
        }
    };

    // 在发送命令之前, 先做命令语法检查
    if args.now && !matches!(args.command.as_str(), "enable" | "disable" | "mask") {
        eprintln!("{}", t!("cli.ctl.err_now_requires"));
        return Err(ExitCode::FAILURE);
    }
    if args.json && args.command != "whoami" {
        eprintln!("{}", t!("cli.ctl.err_json_requires"));
        return Err(ExitCode::FAILURE);
    }

    let command = if args.command == "whoami" {
        match build_whoami(&args.units) {
            Ok(c) => Some(c),
            Err(e) => {
                eprintln!("{}", e);
                return Err(ExitCode::FAILURE);
            }
        }
    } else {
        match build_command(&args.command, &args.units, args.now) {
            Ok(c) => Some(c),
            Err(e) => {
                eprintln!("{}", e);
                return Err(ExitCode::FAILURE);
            }
        }
    };

    let rt = match Runtime::new() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("{}", e);
            return Err(ExitCode::FAILURE);
        }
    };

    // 解析实际连接的实例: 未显式指定时, 优先 --system, 不存在则回退 --user
    let instance = match resolve_instance(args.instance) {
        Ok(i) => i,
        Err(e) => {
            // is-system-running 在管理器未运行时输出 offline (模仿 systemctl)
            if args.command == "is-system-running" {
                println!("offline");
                return Err(ExitCode::from(1));
            }
            eprintln!("{}", e);
            return Err(ExitCode::FAILURE);
        }
    };

    // 显式指定实例时 resolve_instance 不会检查端点, 这里为 is-system-running
    // 补一次检查, 保证 --system 等显式指定时也能输出 offline.
    if args.command == "is-system-running" && !ipc_exists(&instance.transport()) {
        println!("offline");
        return Err(ExitCode::from(1));
    }

    match rt.block_on(run(
        command.expect("command is always built"),
        &args.command,
        instance,
        args.json,
        &limit,
    )) {
        Ok(code) => {
            if code == 0 {
                Ok(())
            } else {
                Err(ExitCode::from(code))
            }
        }
        Err(e) => {
            eprintln!("{}", e);
            Err(ExitCode::FAILURE)
        }
    }
}

/// 主流程
async fn run(
    command: SdReq,
    command_name: &str,
    instance: Instance,
    json: bool,
    limit: &SysdClientLimit,
) -> Result<u8, CtlError> {
    let mut stream = connect(&instance, limit).await.map_err(CtlError::Msg)?;

    // list-units 是分页接口: 循环拉取直到没有下一页, 再统一打印.
    if let SdReq::UnitdRO(SdReqUnitdRO::ListUnits(_)) = &command {
        return list_units_paged(&mut stream).await;
    }

    // 发送命令
    let line = encode_frame(&command).map_err(|e| CtlError::Msg(e.to_string()))?;
    stream
        .send(line)
        .await
        .map_err(|e| CtlError::Msg(e.to_string()))?;

    // 接收响应并格式化输出
    let line = stream
        .recv()
        .await
        .map_err(|e| CtlError::Msg(e.to_string()))?;
    let resp: SdRes = decode_frame(&line).map_err(|e| CtlError::Msg(e.to_string()))?;
    if command_name == "whoami" {
        return Ok(print_whoami(&resp, json));
    }
    Ok(print_response(command_name, &command, resp))
}

/// 分页拉取 `list-units` 并打印
async fn list_units_paged(stream: &mut crate::pa::SysdClient) -> Result<u8, CtlError> {
    let mut cursor: Option<String> = None;
    let mut all: Vec<SdResUnitState> = Vec::new();

    loop {
        let command = SdReq::UnitdRO(SdReqUnitdRO::ListUnits(SdReqUnitList {
            limit: LIST_UNITS_LIMIT,
            cursor: cursor.clone(),
        }));
        let line = encode_frame(&command).map_err(|e| CtlError::Msg(e.to_string()))?;
        stream
            .send(line)
            .await
            .map_err(|e| CtlError::Msg(e.to_string()))?;

        let line = stream
            .recv()
            .await
            .map_err(|e| CtlError::Msg(e.to_string()))?;
        let resp: SdRes = decode_frame(&line).map_err(|e| CtlError::Msg(e.to_string()))?;
        match resp {
            SdRes::ListUnits(page) => {
                let count = page.list.len();
                all.extend(page.list);
                cursor = page.cursor;
                if count == 0 || cursor.is_none() {
                    break;
                }
            }
            SdRes::Err(err) => return Err(CtlError::Msg(err.msg())),
            _ => {
                return Err(CtlError::Msg(
                    t!("cli.err_unexpected_init_response").to_string(),
                ));
            }
        }
    }

    print_list_units(&all);
    Ok(0)
}

#[cfg(test)]
mod test;
