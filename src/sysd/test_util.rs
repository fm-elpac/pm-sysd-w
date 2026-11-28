//! sysd 集成测试公共工具 (通过 UnitD 公开句柄驱动, 供各下级模块测试复用).

use std::{future::Future, pin::Pin};

use tokio::sync::oneshot;

use crate::{
    conf::{self, limit::SysdLimit},
    db::{DbLogQuery, LogPos},
    jsonl::{
        SdReq, SdReqLogQuery, SdReqLogQueryFilter, SdReqLogRO, SdReqPagePos, SdReqUnit,
        SdReqUnitList, SdReqUnitOp, SdReqUnitOpRO, SdReqUnitRO, SdReqUnitd, SdReqUnitdRO, SdRes,
        SdResServiceStatus, SdResUnitS, SdResUnitState, SdResUnitStatus,
    },
    logd::{LogD, LogdConf, LogdConf0},
    sysu::{EnableSta, LoadSta, UnitSta},
    test::TempDir,
};

use super::{
    SysdError, UnitD, UnitDM,
    reload::{ReloadR, Reloader, assemble},
};

/// 测试用 Reloader: 直接解析配置文件, 不启动 `pm-sysd-init --reload` 进程
pub struct TestReloader;

impl Reloader for TestReloader {
    fn reload<'a>(
        &'a self,
        db: Option<crate::db::DbClient>,
        conf_path: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<(ReloadR, crate::db::DbClient), SysdError>> + Send + 'a>>
    {
        Box::pin(async move {
            let limit = SysdLimit::default();
            let conf = crate::conf::load_conf(conf_path, &limit)
                .map_err(|e| SysdError::Failed(e.to_string()))?;
            assemble(db, conf, &limit).await
        })
    }
}

/// 构造一个最小 service 配置 (用于纯状态机测试)
pub fn service_unit(name: &str) -> crate::conf::Unit {
    use crate::conf::{Install, RestartPolicy, Service, ServiceType, Unit, UnitType, Win};

    Unit {
        name: name.to_string(),
        unit_type: UnitType::Service,
        description: String::new(),
        start_limit_interval_sec: 0,
        start_limit_burst: 0,
        log_rate_limit_interval_sec: 30,
        log_rate_limit_burst: 10000,
        service: Service {
            service_type: ServiceType::Simple,
            exec_start: vec![vec!["true".to_string()]],
            exec_stop: Vec::new(),
            exec_reload: Vec::new(),
            restart: RestartPolicy::No,
            restart_sec: 0,
            timeout_start_sec: 0,
            timeout_stop_sec: 0,
            working_directory: None,
            environment: Vec::new(),
            remain_after_exit: false,
        },
        install: Install {
            wanted_by: Vec::new(),
        },
        win: Win {
            create_no_window: false,
        },
    }
}

/// 一个立即成功退出 (退出码 0) 的命令 (跨平台)
pub fn ok_cmd() -> String {
    if cfg!(target_os = "windows") {
        "cmd /c exit 0".to_string()
    } else {
        "true".to_string()
    }
}

/// 一个立即失败退出 (退出码 1) 的命令 (跨平台)
pub fn fail_cmd() -> String {
    if cfg!(target_os = "windows") {
        "cmd /c exit 1".to_string()
    } else {
        "false".to_string()
    }
}

/// 一个持续运行的命令 (跨平台, 用于保持 service active).
///
/// Windows 上 `term` 执行 `taskkill /PID` (不带 `/F`), 通常无法让 console
/// 进程退出, 停止 service 需要等待进程自然退出. 因此这里默认使用约 1 秒的
/// 短命令, 避免每次 stop 都等待 60 秒.
/// 需要长时间保持运行的测试请使用 [`run_cmd_long`].
pub fn run_cmd() -> String {
    if cfg!(target_os = "windows") {
        "ping -n 2 127.0.0.1".to_string()
    } else {
        "sleep 60".to_string()
    }
}

/// 一个长期运行的命令 (跨平台).
///
/// 仅用于不会等待 `stop` 的场景: 测试结束由 drop 终止进程, 或者进程会被
/// `kill` 立即中断 (例如 `ExecStop`).
pub fn run_cmd_long() -> String {
    if cfg!(target_os = "windows") {
        "ping -n 60 127.0.0.1".to_string()
    } else {
        "sleep 60".to_string()
    }
}

/// 一个短时间运行后成功退出的命令 (跨平台, 用于 oneshot 启动后短暂 active)
pub fn slow_ok_cmd() -> String {
    if cfg!(target_os = "windows") {
        "cmd /c ping -n 2 127.0.0.1".to_string()
    } else {
        "sleep 1".to_string()
    }
}

/// 一条同时向 stdout / stderr 各输出一行的命令 (跨平台)
pub fn out_err_cmd() -> String {
    if cfg!(target_os = "windows") {
        "cmd /c echo hello & echo oops 1>&2".to_string()
    } else {
        "sh -c printf${IFS}hello;printf${IFS}oops${IFS}>&2".to_string()
    }
}

/// 带 `ExecReload` 的额外配置 (跨平台)
pub fn reload_extra() -> String {
    format!(r#""env:Service.ExecReload" = "{}""#, ok_cmd())
}

/// 把字符串转义为 TOML 基本字符串 (转义 `\` 与 `"`)
pub fn toml_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            _ => out.push(c),
        }
    }
    out
}

/// 单个 unit 的配置文本 (`ExecStart` 可指定, `extra` 追加其它 `env:` 字段)
pub fn unit_conf(exec_start: &str, extra: &str) -> String {
    format!(
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "t.service"
"env:Unit.Description" = "test service"
"env:Service.ExecStart" = "{}"
{}"#,
        toml_str(exec_start),
        extra
    )
}

/// 多个 unit 的配置文本 (每个 unit 指定名称与 `Install.WantedBy`)
pub fn multi_units(units: &[(&str, &str)]) -> String {
    let mut s = String::from("pm_tc = 1\n\n");
    for (name, wanted_by) in units {
        s.push_str(&format!(
            "[[t.sysd]]\n\"env:Unit\" = \"{}\"\n\"env:Service.ExecStart\" = \"{}\"\n\"env:Install.WantedBy\" = \"{}\"\n\n",
            name,
            run_cmd(),
            wanted_by
        ));
    }
    s
}

/// 写入配置并构造 [`UnitD`], 返回 (unitd, logd, 临时目录)
pub fn make_sysd(text: &str) -> (UnitD, LogD, TempDir) {
    let dir = TempDir::new("sysd");
    let conf_path = dir.path().join("c.toml");
    std::fs::write(&conf_path, text).unwrap();
    let conf_path = conf_path.to_string_lossy().into_owned();

    // 在独立线程的 runtime 中执行异步加载 (测试辅助, 不经过生产 subprocess 路径)
    let load_path = conf_path.clone();
    let (load, db) = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move { TestReloader.reload(None, &load_path).await })
    })
    .join()
    .unwrap()
    .unwrap();

    let limit = SysdLimit::default();
    let logd_conf0 = LogdConf0::from(&load.conf);
    let logd_conf = LogdConf::from(&load.conf);
    let logd = LogD::spawn(&limit, &logd_conf0, &logd_conf).unwrap();

    let timeout_stop = load.conf.timeout_stop;
    let unitd = UnitD::spawn(
        db,
        logd.clone(),
        conf_path,
        load,
        Box::new(TestReloader),
        timeout_stop,
        &limit,
    );
    (unitd, logd, dir)
}

/// 执行一条 ctl 命令, 返回响应
pub async fn handle(unitd: &UnitD, cmd: &SdReq) -> SdRes {
    let (tx, rx) = oneshot::channel();
    unitd
        .send(UnitDM::SdReq {
            req: cmd.clone(),
            from_restart: None,
            reply: tx,
        })
        .await
        .unwrap();
    rx.await
        .unwrap_or_else(|_| SdRes::err("unitd stopped".to_string()))
}

/// 启动默认 target, 返回命令结果
pub async fn start_default_target(unitd: &UnitD) -> Result<(), SysdError> {
    let (tx, rx) = oneshot::channel();
    if unitd.send(UnitDM::StartDefaultTarget(tx)).await.is_err() {
        return Err(SysdError::Failed("unitd stopped".to_string()));
    }
    rx.await
        .unwrap_or_else(|_| Err(SysdError::Failed("unitd stopped".to_string())))
}

/// 把 `SdRes` 转换为 `Result<(), SysdError>`
pub fn ok(resp: SdRes) -> Result<(), SysdError> {
    match resp {
        SdRes::Ok(_) => Ok(()),
        SdRes::Err(e) => Err(SysdError::Failed(e.msg())),
        other => panic!("unexpected response: {:?}", other),
    }
}

/// 构造针对单个 unit 的修改请求
pub fn unit(name: &str, op: SdReqUnitOp) -> SdReqUnit {
    SdReqUnit {
        name: name.to_string(),
        op,
    }
}

/// 构造针对单个 unit 的只读查询请求
pub fn unit_ro(name: &str, op: SdReqUnitOpRO) -> SdReqUnitRO {
    SdReqUnitRO {
        name: name.to_string(),
        op,
    }
}

pub async fn svc_start(unitd: &UnitD, name: &str) -> Result<(), SysdError> {
    ok(handle(unitd, &SdReq::Unit(unit(name, SdReqUnitOp::Start))).await)
}

pub async fn svc_stop(unitd: &UnitD, name: &str) -> Result<(), SysdError> {
    ok(handle(unitd, &SdReq::Unit(unit(name, SdReqUnitOp::Stop))).await)
}

pub async fn svc_restart(unitd: &UnitD, name: &str) -> Result<(), SysdError> {
    ok(handle(unitd, &SdReq::Unit(unit(name, SdReqUnitOp::Restart))).await)
}

pub async fn svc_try_restart(unitd: &UnitD, name: &str) -> Result<(), SysdError> {
    ok(handle(unitd, &SdReq::Unit(unit(name, SdReqUnitOp::TryRestart))).await)
}

pub async fn svc_reload(unitd: &UnitD, name: &str) -> Result<(), SysdError> {
    ok(handle(unitd, &SdReq::Unit(unit(name, SdReqUnitOp::Reload))).await)
}

pub async fn svc_reload_or_restart(unitd: &UnitD, name: &str) -> Result<(), SysdError> {
    ok(handle(
        unitd,
        &SdReq::Unit(unit(name, SdReqUnitOp::ReloadOrRestart)),
    )
    .await)
}

pub async fn svc_try_reload_or_restart(unitd: &UnitD, name: &str) -> Result<(), SysdError> {
    ok(handle(
        unitd,
        &SdReq::Unit(unit(name, SdReqUnitOp::TryReloadOrRestart)),
    )
    .await)
}

pub async fn svc_kill(unitd: &UnitD, name: &str) -> Result<(), SysdError> {
    ok(handle(unitd, &SdReq::Unit(unit(name, SdReqUnitOp::Kill))).await)
}

pub async fn svc_reset_failed(unitd: &UnitD, name: Option<&str>) -> Result<(), SysdError> {
    ok(handle(
        unitd,
        &SdReq::Unit(unit(name.unwrap_or(""), SdReqUnitOp::ResetFailed)),
    )
    .await)
}

pub async fn unit_enable(unitd: &UnitD, name: &str, now: bool) -> Result<(), SysdError> {
    ok(handle(unitd, &SdReq::Unit(unit(name, SdReqUnitOp::Enable { now }))).await)
}

pub async fn unit_disable(unitd: &UnitD, name: &str, now: bool) -> Result<(), SysdError> {
    ok(handle(
        unitd,
        &SdReq::Unit(unit(name, SdReqUnitOp::Disable { now })),
    )
    .await)
}

pub async fn unit_reenable(unitd: &UnitD, name: &str) -> Result<(), SysdError> {
    ok(handle(unitd, &SdReq::Unit(unit(name, SdReqUnitOp::Reenable))).await)
}

pub async fn unit_mask(unitd: &UnitD, name: &str, now: bool) -> Result<(), SysdError> {
    ok(handle(unitd, &SdReq::Unit(unit(name, SdReqUnitOp::Mask { now }))).await)
}

pub async fn unit_unmask(unitd: &UnitD, name: &str) -> Result<(), SysdError> {
    ok(handle(unitd, &SdReq::Unit(unit(name, SdReqUnitOp::Unmask))).await)
}

pub async fn unit_preset(unitd: &UnitD, name: &str) -> Result<(), SysdError> {
    ok(handle(unitd, &SdReq::Unit(unit(name, SdReqUnitOp::Preset))).await)
}

pub async fn daemon_reload(unitd: &UnitD) -> Result<(), SysdError> {
    ok(handle(unitd, &SdReq::UnitD(SdReqUnitd::DaemonReload)).await)
}

pub async fn status(unitd: &UnitD, name: &str) -> Result<SdResUnitStatus, SysdError> {
    match handle(unitd, &SdReq::UnitRO(unit_ro(name, SdReqUnitOpRO::Status))).await {
        SdRes::Status(status) => Ok(status),
        SdRes::Err(e) => Err(SysdError::Failed(e.msg())),
        other => panic!("unexpected response: {:?}", other),
    }
}

pub async fn unit_state(unitd: &UnitD, name: &str) -> Option<SdResUnitState> {
    match handle(
        unitd,
        &SdReq::UnitRO(unit_ro(name, SdReqUnitOpRO::UnitState)),
    )
    .await
    {
        SdRes::UnitState(state) => state,
        other => panic!("unexpected response: {:?}", other),
    }
}

pub async fn list_units(unitd: &UnitD) -> Vec<SdResUnitState> {
    let mut cursor: Option<String> = None;
    let mut all = Vec::new();
    loop {
        let resp = handle(
            unitd,
            &SdReq::UnitdRO(SdReqUnitdRO::ListUnits(SdReqUnitList {
                limit: u32::MAX,
                cursor: cursor.clone(),
            })),
        )
        .await;
        match resp {
            SdRes::ListUnits(page) => {
                let count = page.list.len();
                all.extend(page.list);
                cursor = page.cursor;
                if count == 0 || cursor.is_none() {
                    return all;
                }
            }
            other => panic!("unexpected response: {:?}", other),
        }
    }
}

pub async fn config(unitd: &UnitD, name: &str) -> Result<conf::Unit, SysdError> {
    match handle(unitd, &SdReq::UnitRO(unit_ro(name, SdReqUnitOpRO::Config))).await {
        SdRes::Config(config) => Ok(config),
        SdRes::Err(e) => Err(SysdError::Failed(e.msg())),
        other => panic!("unexpected response: {:?}", other),
    }
}

/// 从 `status` 结果中取出 service 特有状态 (当前版本 status 只可能是 service)
pub fn service_status(st: &SdResUnitStatus) -> &SdResServiceStatus {
    match &st.s {
        SdResUnitS::Service(s) => s,
        SdResUnitS::Timer(_) => panic!("unexpected timer status"),
    }
}

pub async fn list_dependencies(unitd: &UnitD, name: &str) -> Result<Vec<String>, SysdError> {
    match handle(
        unitd,
        &SdReq::UnitRO(unit_ro(name, SdReqUnitOpRO::ListDependencies)),
    )
    .await
    {
        SdRes::Dependencies(page) => Ok(page.list),
        SdRes::Err(e) => Err(SysdError::Failed(e.msg())),
        other => panic!("unexpected response: {:?}", other),
    }
}

pub async fn get_default(unitd: &UnitD) -> String {
    match handle(unitd, &SdReq::UnitdRO(SdReqUnitdRO::GetDefault)).await {
        SdRes::DefaultTarget(target) => target,
        other => panic!("unexpected response: {:?}", other),
    }
}

pub async fn set_default(unitd: &UnitD, name: &str) -> Result<(), SysdError> {
    ok(handle(
        unitd,
        &SdReq::UnitD(SdReqUnitd::SetDefault {
            target: name.into(),
        }),
    )
    .await)
}

pub async fn is_active(unitd: &UnitD, name: &str) -> bool {
    status(unitd, name).await.unwrap().active == UnitSta::Active
}

pub async fn is_failed(unitd: &UnitD, name: &str) -> bool {
    status(unitd, name).await.unwrap().active == UnitSta::Failed
}

pub async fn unit_enabled(unitd: &UnitD, name: &str) -> bool {
    unit_state(unitd, name).await.unwrap().enable == EnableSta::Enabled
}

pub async fn unit_masked(unitd: &UnitD, name: &str) -> bool {
    unit_state(unitd, name).await.unwrap().load == LoadSta::Masked
}

/// 反复执行谓词直到满足 (超时则 panic)
pub async fn pump_until<F>(unitd: &UnitD, mut pred: F)
where
    F: FnMut(&UnitD) -> Pin<Box<dyn Future<Output = bool> + '_>>,
{
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if pred(unitd).await {
            return;
        }
        if std::time::Instant::now() > deadline {
            panic!("monitor condition not reached");
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// 反复读取 unit 日志, 直到同时出现指定 stdout / stderr 记录 (超时则 panic)
pub async fn wait_stdout_stderr(logd: &LogD, unit: &str, out: &str, err: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let (tx, rx) = oneshot::channel();
        logd.send(
            SdReq::LogRO(SdReqLogRO::Query(SdReqLogQuery {
                filter: SdReqLogQueryFilter {
                    unit: Some(unit.to_string()),
                },
                pos: SdReqPagePos::End(0),
                asc: false,
                limit: 200,
            })),
            false,
            false,
            tx,
        )
        .await
        .unwrap();
        let resp = rx
            .await
            .unwrap_or_else(|_| SdRes::err("logd stopped".to_string()));
        let path = match resp {
            SdRes::Logs(res) => res
                .di
                .db_log_path
                .expect("log query response missing db_log_path"),
            other => panic!("unexpected response: {:?}", other),
        };

        // 普通连接下 init 不查询日志, 由客户端 (pm-sysd-log) 自行打开数据库查询.
        // 测试同样直接查询日志数据库.
        let q = DbLogQuery::open(&path);
        let entries = q
            .page(Some(unit), false, LogPos::End(0), 200, usize::MAX)
            .unwrap()
            .entries;

        let has_out = entries
            .iter()
            .any(|e| e.1.level == "stdout" && e.1.msg.contains(out));
        let has_err = entries
            .iter()
            .any(|e| e.1.level == "stderr" && e.1.msg.contains(err));
        if has_out && has_err {
            return;
        }
        if std::time::Instant::now() > deadline {
            panic!("stdout/stderr not captured: {:?}", entries);
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}
