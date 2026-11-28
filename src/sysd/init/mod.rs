//! init 主流程 (pm-sysd-init 的常驻逻辑).
//!
//! 承接 cli::init 解析后的实例与配置路径: 创建 Server 并绑定 IPC (实例唯一检测),
//! 异步执行初始化, 然后进入 Server 主循环.
//!
//! 退出与 soft-reboot 由 server::route 决定, 通过 [`ServerSender`] 通知 Server,
//! 再从 [`Server::loop_accept`] 返回.

use std::{process, time::Duration};

use log::{error, trace, warn};
use tokio::{
    sync::{mpsc, oneshot},
    time::timeout,
};

use crate::{
    conf::limit::SysdLimit,
    db::DbClient,
    jsonl::SdResWhoamiInit,
    logd::{LogD, LogSrc, LogdConf, LogdConf0},
    pa::{InitReport, Instance, init_report, self_service_name, set_shutdown_timeout},
    sysu::reached_target,
};

pub use super::server::Shutdown;

use super::{
    Server, ServerSender, SysdError, TARGET_DEFAULT, UnitD, UnitDM,
    reload::{
        Reloader,
        proc::{SelfReloader, self_cmd},
    },
};

#[cfg(test)]
mod test;

/// 启动任务返回给主循环的句柄
struct StartupR {
    /// 数据库句柄 (退出前 vacuum)
    db: DbClient,
    /// logd 模块句柄 (退出前 flush / 停止写入线程与清理调度)
    logd: LogD,
    /// pm-sysd-init 自身日志写入句柄 (unit = None)
    log_src: LogSrc,
}

/// init 主流程.
///
/// `print_version` 由 bin 传入 (pm-bin 生成的版本输出函数),
/// 在完成实例唯一性检测后调用, 向控制台输出版本信息.
pub async fn run(
    instance: Instance,
    conf_path: String,
    print_version: fn(),
    limit: SysdLimit,
) -> Result<Shutdown, SysdError> {
    run_with_reloader(
        instance,
        conf_path,
        print_version,
        Box::new(SelfReloader::new(self_cmd, &limit)),
        limit,
    )
    .await
}

/// 供测试注入自定义 [`Reloader`] 的版本 (生产路径由 [`run`] 使用 SelfReloader)
pub async fn run_with_reloader(
    instance: Instance,
    conf_path: String,
    print_version: fn(),
    reloader: Box<dyn Reloader>,
    limit: SysdLimit,
) -> Result<Shutdown, SysdError> {
    trace!("start");

    // (1) 创建 Server 并绑定 IPC (同时完成实例唯一性检测)
    let (mut server, sender) = Server::new(instance.clone(), limit.clone());
    server.bind().await?;
    // 实例唯一性检测已完成, 继续启动前输出版本信息
    print_version();

    // 启动任务不再阻塞主循环: 主循环立即开始接受连接.
    // 启动任务完成后把 db/logd 句柄回报给主流程 (用于退出清理).
    let (startup_tx, mut startup_rx) = mpsc::channel::<Result<StartupR, SysdError>>(1);
    tokio::spawn(startup(
        conf_path.clone(),
        reloader,
        sender,
        startup_tx,
        instance,
        limit.clone(),
    ));

    // (2) 进入 Server 主循环; 退出/错误从这里返回
    let shutdown = server.loop_accept().await?;

    // (3) 退出清理: 等待启动结果 (db/logd) 后 flush 与 vacuum
    match wait_startup(&mut startup_rx, limit.startup_wait_timeout).await {
        Some(r) => {
            r.log_src.info(&t!("sysd.exit_log")).await;
            if let Err(e) = r.logd.exit().await {
                error!("{}", t!("sysd.err_exit_log_writer", err = e));
            }
            // 退出前 (soft-reboot 重启自身前) 对数据库执行 vacuum
            if let Err(e) = r.db.vacuum().await {
                error!("{}", t!("sysd.err_vacuum_database", err = e));
            }
        }
        None => error!("{}", t!("sysd.err_startup_unavailable")),
    }
    trace!("exit {:?}", shutdown);
    Ok(shutdown)
}

/// 启动任务: 加载配置, 创建 LogD 与 UnitD, 触发 default.target 启动 (不等待完成)
async fn startup(
    conf_path: String,
    reloader: Box<dyn Reloader>,
    server: ServerSender,
    result_tx: mpsc::Sender<Result<StartupR, SysdError>>,
    instance: Instance,
    limit: SysdLimit,
) {
    let exit_server = server.clone();
    let result = startup_inner(&conf_path, reloader, server, instance, &limit).await;
    // 启动任务中的任何错误都必须让 Server 主循环退出. 只把错误发给
    // startup_rx 时, 主循环仍在 loop_accept 中等待, 会留下永远不会就绪的进程.
    if let Err(e) = &result {
        if let Err(e2) = exit_server.exit(Err(e.clone())).await {
            error!("{}", t!("sysd.err_send_startup_error", err = e2));
        }
    }
    if result_tx.send(result).await.is_err() {
        error!("{}", t!("sysd.err_send_startup_failed"));
    }
}

/// 启动任务内部逻辑
async fn startup_inner(
    conf_path: &str,
    reloader: Box<dyn Reloader>,
    server: ServerSender,
    instance: Instance,
    limit: &SysdLimit,
) -> Result<StartupR, SysdError> {
    // 加载配置与 mask/enable 状态 (首次调用, 数据库由加载线程打开并返回)
    // 启动失败由 startup 统一通知 Server 主循环退出
    let (loaded, db) = reloader.reload(None, conf_path).await?;

    let timeout_stop = loaded.conf.timeout_stop;
    // SCM preshutdown 超时取 2 倍, 给 pm-sysd-init 自身退出留出充足时间
    set_shutdown_timeout(timeout_stop * 2);

    // 配置加载完成, 更新 Server 的限制配置
    if let Err(e) = server.set_limit(limit.clone()).await {
        error!("{}", t!("sysd.err_send_limit_failed", err = e));
    }

    let logd_conf0 = LogdConf0::from(&loaded.conf);
    let logd_conf = LogdConf::from(&loaded.conf);
    let logd = LogD::spawn(limit, &logd_conf0, &logd_conf)
        .map_err(|e| SysdError::Failed(e.to_string()))?;
    // pm-sysd-init 自身日志 (unit = None)
    let log_src = logd.src("init").await;

    for w in &loaded.conf.warnings {
        warn!("{}", w);
        log_src.warn(w).await;
    }

    let whoami = SdResWhoamiInit {
        instance_type: instance.type_name().to_string(),
        instance_name: instance.display_name(),
        pid: process::id(),
        service_name: self_service_name().map(str::to_string),
    };

    let unitd = UnitD::spawn(
        db.clone(),
        logd.clone(),
        conf_path.to_string(),
        loaded,
        reloader,
        timeout_stop,
        limit,
    );

    // 从此处开始 LogD / UnitD / ServiceD 均已创建, 但 default.target 尚未完成.
    // 组件交给 server 后由 route 负责转发. 之后启动 default.target 直接发给 UnitD.
    if let Err(e) = server
        .set_d(logd.clone(), unitd.clone(), db.clone(), whoami)
        .await
    {
        error!("{}", t!("sysd.err_send_d_failed", err = e));
    }

    // 启动 default.target 可能耗时较长, 不能阻塞启动任务
    tokio::spawn(start_default_target(unitd));

    log_src.info(&t!("sysd.start_log")).await;

    Ok(StartupR { db, logd, log_src })
}

/// 启动 default.target 并输出结果 (不阻塞启动任务).
///
/// 启动失败, UnitD 停止等错误只记录日志, 不影响已经回报的启动结果.
async fn start_default_target(unitd: UnitD) {
    let (tx, rx) = oneshot::channel();
    if unitd.send(UnitDM::StartDefaultTarget(tx)).await.is_err() {
        error!(
            "{}",
            t!(
                "sysd.err_send_stopped",
                what = "start-default-target",
                dest = "UnitD"
            )
        );
        return;
    }

    init_report(InitReport::Running);

    match rx.await {
        // 全链路等待完成后, 才输出到达 default.target
        Ok(Ok(())) => println!("{}", reached_target(TARGET_DEFAULT)),
        Ok(Err(e)) => error!("{}", t!("sysd.err_start_target", err = e)),
        Err(_) => error!("{}", t!("sysd.err_start_target_stopped")),
    }
}

/// 等待启动结果 (退出清理用), 超时或启动任务异常时返回 None
async fn wait_startup(
    rx: &mut mpsc::Receiver<Result<StartupR, SysdError>>,
    startup_wait_timeout: Duration,
) -> Option<StartupR> {
    match timeout(startup_wait_timeout, rx.recv()).await {
        Ok(Some(Ok(r))) => Some(r),
        Ok(Some(Err(e))) => {
            error!("{}", t!("sysd.err_startup_failed_exit", err = e));
            None
        }
        Ok(None) => {
            error!("{}", t!("sysd.err_startup_stopped"));
            None
        }
        Err(_) => {
            error!("{}", t!("sysd.err_startup_timeout"));
            None
        }
    }
}
