//! pm-sysd-log 程序 (CLI).
//!
//! 相当于 `journalctl` 的角色: 通过与 pm-sysd-init 交互读取日志. 同步执行.
//!
//! 初版主要实现 `-eu UNIT` 的功能: 跳到日志末尾 (`-e`) 并按 unit 过滤 (`-u`),
//! 输出格式模仿 journalctl 的 short 格式.

use std::process::ExitCode;

use tokio::{
    io::{BufReader, stdin, stdout},
    runtime::Runtime,
};

use crate::{
    cli::{connect, resolve_instance},
    conf::limit::{EnvSys, SysdClientLimit, SysdLimit},
    jsonl::{
        SdLogCursor, SdReq, SdReqLog, SdReqLogQuery, SdReqLogQueryFilter, SdReqLogRO, SdReqPagePos,
        SdReqSysd, SdRes, SdResErr, decode_frame, encode_frame,
    },
    logd::query::{
        DEFAULT_LIMIT, ENV_LOG_DB_PATH, ENV_LOG_FILE_DIR, LogData, query_response, read_latest,
    },
    pa::{Instance, PaError, SysdClient, recv_line, send_line},
    sysu::log::print_logs,
};

mod a;
mod error;
mod p;

pub use error::LogError;

use a::parse_args;
use p::{print_help, print_log_clean};

/// pm-sysd-log 命令行入口.
///
/// 由 `src/bin/pm-sysd-log.rs` 调用.
pub fn main(a: Vec<String>) -> Result<(), ExitCode> {
    if a.iter().any(|s| s == "-h" || s == "--help") {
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

    let rt = match Runtime::new() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("{}", e);
            return Err(ExitCode::FAILURE);
        }
    };

    // `--query` 是 init 的日志查询代理进程, 只通过 stdin/stdout 通信, 不连接实例
    if args.query {
        let limit = SysdLimit::from_env(&EnvSys);
        let result = rt.block_on(run_query(&limit));
        return match result {
            Ok(()) => Ok(()),
            Err(e) => {
                eprintln!("{}", e);
                Err(ExitCode::FAILURE)
            }
        };
    }

    let limit = SysdClientLimit::from_env(&EnvSys);

    // 解析实际连接的实例: 与 pm-sysd-ctl 一致, 未显式指定时优先 --system,
    // 不存在则回退 --user.
    let instance = match resolve_instance(args.instance) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("{}", e);
            return Err(ExitCode::FAILURE);
        }
    };

    let result = if args.clean {
        rt.block_on(clean_log(instance, &limit))
    } else {
        rt.block_on(run(args.unit, instance, &limit))
    };
    match result {
        Ok(()) => Ok(()),
        Err(e) => {
            eprintln!("{}", e);
            Err(ExitCode::FAILURE)
        }
    }
}

/// 主流程
async fn run(
    unit: Option<String>,
    instance: Instance,
    limit: &SysdClientLimit,
) -> Result<(), LogError> {
    let mut stream = connect(&instance, limit).await.map_err(LogError::Msg)?;

    // 只读管道下由 init 代理查询并直接返回日志页, 普通连接仍只返回日志数据位置
    if stream.is_readonly() {
        run_ro(&mut stream, unit.as_deref()).await
    } else {
        let q = query_log_data(&mut stream).await?;
        let all = read_latest(&q, unit.as_deref()).map_err(|e| LogError::Msg(e.to_string()))?;
        print_logs(&all);
        Ok(())
    }
}

/// 只读管道下的日志查询: 逐页拉取最新 [`DEFAULT_LIMIT`] 条日志 (升序), 并直接打印.
///
/// 只读管道由 init 代理查询, 响应中直接携带日志数据. 单页可能因 IPC 大小限制被截断,
/// 通过 `cursor` 继续拉取下一页.
async fn run_ro(stream: &mut SysdClient, unit: Option<&str>) -> Result<(), LogError> {
    let mut cursor: Option<SdLogCursor> = None;
    let mut all: Vec<crate::jsonl::SdResLogI> = Vec::new();
    let mut first = true;

    while (all.len() as u32) < DEFAULT_LIMIT {
        let want = DEFAULT_LIMIT - all.len() as u32;
        let pos = if first {
            // 从最新数据向前跳过 (DEFAULT_LIMIT - 1) 条, 升序返回最新 DEFAULT_LIMIT 条.
            SdReqPagePos::End((DEFAULT_LIMIT - 1) as usize)
        } else {
            SdReqPagePos::Cursor(cursor.expect("continue page needs cursor"))
        };
        first = false;

        let command = SdReq::LogRO(SdReqLogRO::Query(SdReqLogQuery {
            filter: SdReqLogQueryFilter {
                unit: unit.map(str::to_string),
            },
            pos,
            asc: true,
            limit: want,
        }));
        let line = encode_frame(&command).map_err(|e| LogError::Msg(e.to_string()))?;
        stream
            .send(line)
            .await
            .map_err(|e| LogError::Msg(e.to_string()))?;
        let line = stream
            .recv()
            .await
            .map_err(|e| LogError::Msg(e.to_string()))?;
        let resp: SdRes = decode_frame(&line).map_err(|e| LogError::Msg(e.to_string()))?;

        match resp {
            SdRes::Logs(log) => {
                let entries = log.page.list;
                if entries.is_empty() {
                    break;
                }
                let next_cursor = log.page.cursor;
                let count = entries.len();
                for (_id, e) in entries {
                    all.push(e);
                }
                cursor = next_cursor;
                if count == 0 || cursor.is_none() {
                    break;
                }
            }
            SdRes::Err(err) => return Err(LogError::Msg(err.msg())),
            _ => {
                return Err(LogError::Msg(
                    t!("cli.err_unexpected_init_response").to_string(),
                ));
            }
        }
    }

    print_logs(&all);
    Ok(())
}

/// `--clean` 主流程: 向 init 发送手动日志清理请求
async fn clean_log(instance: Instance, limit: &SysdClientLimit) -> Result<(), LogError> {
    let mut stream = connect(&instance, limit).await.map_err(LogError::Msg)?;

    let command = SdReq::Log(SdReqLog::Clean);
    let line = encode_frame(&command).map_err(|e| LogError::Msg(e.to_string()))?;
    stream
        .send(line)
        .await
        .map_err(|e| LogError::Msg(e.to_string()))?;

    let line = stream
        .recv()
        .await
        .map_err(|e| LogError::Msg(e.to_string()))?;
    let resp: SdRes = decode_frame(&line).map_err(|e| LogError::Msg(e.to_string()))?;
    match resp {
        SdRes::Ok(msg) => {
            if let Some(m) = msg {
                println!("{}", m);
            }
            Ok(())
        }
        SdRes::LogClean(r) => {
            print_log_clean(&r);
            Ok(())
        }
        SdRes::Err(err) => Err(LogError::Msg(err.msg())),
        _ => Err(LogError::Msg(
            t!("cli.err_unexpected_init_response").to_string(),
        )),
    }
}

/// 向 init 查询日志数据位置 (数据库路径或日志文件目录)
async fn query_log_data(stream: &mut SysdClient) -> Result<LogData, LogError> {
    let command = SdReq::LogRO(SdReqLogRO::Query(SdReqLogQuery {
        filter: SdReqLogQueryFilter { unit: None },
        pos: SdReqPagePos::End(0),
        asc: false,
        limit: 1,
    }));
    let line = encode_frame(&command).map_err(|e| LogError::Msg(e.to_string()))?;
    stream
        .send(line)
        .await
        .map_err(|e| LogError::Msg(e.to_string()))?;

    let line = stream
        .recv()
        .await
        .map_err(|e| LogError::Msg(e.to_string()))?;
    let resp: SdRes = decode_frame(&line).map_err(|e| LogError::Msg(e.to_string()))?;
    match resp {
        SdRes::Logs(res) => {
            LogData::from_data_info(&res.di).map_err(|e| LogError::Msg(e.to_string()))
        }
        SdRes::Err(err) => Err(LogError::Msg(err.msg())),
        _ => Err(LogError::Msg(
            t!("cli.err_unexpected_init_response").to_string(),
        )),
    }
}

/// `--query` 进程主流程: 从 stdin 逐条读取 [`SdReq`], 把查询结果 [`SdRes`]
/// 写入 stdout. 收到 [`SdReqSysd::Exit`] 或 stdin 关闭时退出.
async fn run_query(limit: &SysdLimit) -> Result<(), LogError> {
    let ipc = limit.ipc();
    let q = open_query_data()?;
    let mut reader = BufReader::new(stdin());
    let mut writer = stdout();

    loop {
        let line = match recv_line(&mut reader, ipc.recv_timeout, ipc.m_byte).await {
            Ok(line) => line,
            Err(PaError::Eof) => return Ok(()),
            Err(e) => return Err(LogError::Msg(e.to_string())),
        };

        let req: SdReq = decode_frame(&line).map_err(|e| LogError::Msg(e.to_string()))?;
        let resp = match req {
            SdReq::SysD(SdReqSysd::Exit) => return Ok(()),
            SdReq::LogRO(cmd) => query_response(&q, &cmd, ipc.m_byte, limit.log_page_n).await,
            _ => SdRes::Err(SdResErr::M(t!("sysd.err_unsupported_request").to_string())),
        };

        let out = encode_frame(&resp).map_err(|e| LogError::Msg(e.to_string()))?;
        send_line(&mut writer, &out, ipc.send_timeout)
            .await
            .map_err(|e| LogError::Msg(e.to_string()))?;
    }
}

/// 根据 init 通过环境变量传入的日志数据位置打开查询句柄
fn open_query_data() -> Result<LogData, LogError> {
    if let Some(dir) = env_nonempty(ENV_LOG_FILE_DIR) {
        return Ok(LogData::open_file(&dir));
    }
    if let Some(path) = env_nonempty(ENV_LOG_DB_PATH) {
        return Ok(LogData::open_db(&path));
    }
    Err(LogError::Msg(
        t!("logd.err_db_path_unavailable").to_string(),
    ))
}

/// 读取非空环境变量
fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

#[cfg(test)]
mod test;
