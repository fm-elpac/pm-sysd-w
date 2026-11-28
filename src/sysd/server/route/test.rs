//! route 集成测试 (顶层路由, 退出/重启, 自身逻辑与关闭阶段转发).

use tokio::sync::{mpsc, oneshot};

use crate::{
    conf::limit::SysdLimit,
    db::{DbClient, DbLogQuery, LogPos},
    jsonl::{
        SdReq, SdReqLog, SdReqLogQuery, SdReqLogQueryFilter, SdReqLogRO, SdReqPagePos, SdReqSysd,
        SdReqUnitList, SdReqUnitOp, SdReqUnitOpRO, SdReqUnitdRO, SdReqWhoami, SdRes, SdResErr,
        SdResWhoami, SdResWhoamiInit,
    },
    logd::{LogD, LogdConf, LogdConf0},
    pa::Instance,
    sysd::{
        Server, Shutdown, SysdError, UnitD,
        reload::Reloader,
        test_util::{
            TestReloader, multi_units, ok_cmd, run_cmd, run_cmd_long, unit, unit_conf, unit_ro,
        },
    },
    sysu::{DaemonSta, EnableSta, LoadSta, UnitSta},
    test::TempDir,
};

use super::{Actor, Route};

/// 一个已就绪的路由测试环境
struct Harness {
    route: Route,
    shutdown_rx: oneshot::Receiver<Result<Shutdown, SysdError>>,
    logd: LogD,
    _unitd: UnitD,
    _dir: TempDir,
}

/// 加载配置并创建 LogD / UnitD / DbClient / whoami
async fn load_components(text: &str) -> (LogD, UnitD, DbClient, SdResWhoamiInit, TempDir) {
    let dir = TempDir::new("sysd");
    let conf_path = dir.path().join("c.toml");
    std::fs::write(&conf_path, text).unwrap();
    let conf_path = conf_path.to_string_lossy().into_owned();

    let (load, db) = TestReloader.reload(None, &conf_path).await.unwrap();

    let limit = SysdLimit::default();
    let logd_conf0 = LogdConf0::from(&load.conf);
    let logd_conf = LogdConf::from(&load.conf);
    let logd = LogD::spawn(&limit, &logd_conf0, &logd_conf).unwrap();
    let timeout_stop = load.conf.timeout_stop;
    let unitd = UnitD::spawn(
        db.clone(),
        logd.clone(),
        conf_path,
        load,
        Box::new(TestReloader),
        timeout_stop,
        &limit,
    );

    let whoami = SdResWhoamiInit {
        instance_type: "machine".to_string(),
        instance_name: "sysd_route".to_string(),
        pid: std::process::id(),
        service_name: None,
    };
    (logd, unitd, db, whoami, dir)
}

/// 写入配置并构造已就绪的 [`Route`]
async fn make_harness(text: &str) -> Harness {
    let (logd, unitd, db, whoami, dir) = load_components(text).await;

    let limit = SysdLimit::default();
    let instance = Instance::Machine(format!("sysd_route_{}", std::process::id()));
    let (server, sender) = Server::new(instance, limit.clone());
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<Result<Shutdown, SysdError>>();
    tokio::spawn(async move {
        let r = server.loop_accept().await;
        let _ = shutdown_tx.send(r);
    });

    let route = Route::spawn(limit.channel_capacity_n, sender);
    route
        .set_d(logd.clone(), unitd.clone(), db, whoami)
        .await
        .unwrap();

    Harness {
        route,
        shutdown_rx,
        logd,
        _unitd: unitd,
        _dir: dir,
    }
}

/// 构造一个直接驱动的 [`Actor`] (不启动主循环), 用于测试 route_cmd 分支.
async fn make_loop(exiting: bool) -> Actor {
    let (logd, unitd, db, whoami, _dir) = load_components(&unit_conf(&run_cmd(), "")).await;

    let limit = SysdLimit::default();
    let (_server, sender) = Server::new(
        Instance::Machine(format!("sysd_route_loop_{}", std::process::id())),
        limit.clone(),
    );
    let (self_tx, rx) = mpsc::channel(limit.channel_capacity_n);

    let mut l = Actor::new(rx, self_tx, sender);
    l.log_src = Some(logd.src("sysd").await);
    l.logd = Some(logd);
    l.unitd = Some(unitd);
    l.db = Some(db);
    l.whoami = Some(whoami);
    l.exiting = exiting;
    l
}

/// 通过 route 发送一条命令并等待响应
async fn send(route: &Route, cmd: SdReq) -> SdRes {
    let (tx, rx) = oneshot::channel();
    route.send(cmd, false, tx).await.unwrap();
    rx.await
        .unwrap_or_else(|_| SdRes::err("route stopped".to_string()))
}

/// 通过 route 启动一个 service
async fn start(route: &Route, name: &str) {
    let resp = send(route, SdReq::Unit(unit(name, SdReqUnitOp::Start))).await;
    assert!(matches!(resp, SdRes::Ok(_)), "unexpected: {:?}", resp);
}

/// 通过 route 查询 service 状态
async fn status(route: &Route, name: &str) -> crate::jsonl::SdResUnitStatus {
    match send(route, SdReq::UnitRO(unit_ro(name, SdReqUnitOpRO::Status))).await {
        SdRes::Status(status) => status,
        other => panic!("unexpected response: {:?}", other),
    }
}

#[tokio::test]
async fn exit_notifies_shutdown() {
    let text = multi_units(&[
        ("a.service", "default.target"),
        ("b.service", "default.target"),
    ]);
    let h = make_harness(&text).await;

    start(&h.route, "a.service").await;
    start(&h.route, "b.service").await;
    let resp = send(&h.route, SdReq::SysD(SdReqSysd::Exit)).await;
    assert!(matches!(resp, SdRes::Ok(_)));
    assert!(matches!(h.shutdown_rx.await, Ok(Ok(Shutdown::Exit))));
}

#[tokio::test]
async fn soft_reboot_notifies_shutdown() {
    let text = multi_units(&[
        ("a.service", "default.target"),
        ("b.service", "default.target"),
    ]);
    let h = make_harness(&text).await;

    start(&h.route, "a.service").await;
    start(&h.route, "b.service").await;
    let resp = send(&h.route, SdReq::SysD(SdReqSysd::SoftReboot)).await;
    assert!(matches!(resp, SdRes::Ok(_)));
    assert!(matches!(h.shutdown_rx.await, Ok(Ok(Shutdown::SoftReboot))));
}

#[tokio::test]
async fn sqlite_vacuum_ok() {
    let h = make_harness(&unit_conf(&ok_cmd(), "")).await;

    let resp = send(&h.route, SdReq::SysD(SdReqSysd::SqliteVacuum)).await;
    assert!(matches!(resp, SdRes::Ok(_)));
}

#[tokio::test]
async fn log_clean_ok() {
    let h = make_harness(&unit_conf(&run_cmd(), "")).await;

    let resp = send(&h.route, SdReq::Log(SdReqLog::Clean)).await;
    assert!(matches!(resp, SdRes::LogClean(_)));
}

#[tokio::test]
async fn whoami_self_info() {
    let h = make_harness(&unit_conf(&run_cmd(), "")).await;

    let resp = send(&h.route, SdReq::Whoami(SdReqWhoami { pid: None })).await;
    match resp {
        SdRes::Whoami(SdResWhoami::Init(init)) => {
            assert_eq!(init.instance_type, "machine");
            assert_eq!(init.pid, std::process::id());
            assert_eq!(init.service_name, None);
        }
        other => panic!("unexpected response: {:?}", other),
    }
}

#[tokio::test]
async fn whoami_pid_matches_running_service() {
    let h = make_harness(&unit_conf(&run_cmd_long(), "")).await;
    start(&h.route, "t.service").await;

    let st = status(&h.route, "t.service").await;
    let pid = crate::sysd::test_util::service_status(&st)
        .pid
        .expect("running service has pid");

    let resp = send(&h.route, SdReq::Whoami(SdReqWhoami { pid: Some(pid) })).await;
    match resp {
        SdRes::Whoami(SdResWhoami::Service(service)) => assert_eq!(service, "t.service"),
        other => panic!("unexpected response: {:?}", other),
    }
}

#[tokio::test]
async fn whoami_pid_not_found() {
    let h = make_harness(&unit_conf(&run_cmd(), "")).await;

    let resp = send(
        &h.route,
        SdReq::Whoami(SdReqWhoami {
            pid: Some(99_999_999),
        }),
    )
    .await;
    match resp {
        SdRes::Err(SdResErr::M(msg)) => assert!(msg.contains("does not belong")),
        other => panic!("unexpected response: {:?}", other),
    }
}

#[tokio::test]
async fn log_ro_returns_data_info() {
    let h = make_harness(&unit_conf(&run_cmd(), "")).await;

    let unit = h.logd.spawn_unit("t.service", std::time::Duration::ZERO, 0);
    let src = unit.sender().src("test").await;
    src.info("hello").await;
    // 先等待日志投递到日志批发线程, 再由 logd.flush 等待写入线程落盘
    src.flush().await;
    h.logd.flush().await.unwrap();

    let resp = send(
        &h.route,
        SdReq::LogRO(SdReqLogRO::Query(SdReqLogQuery {
            filter: SdReqLogQueryFilter {
                unit: Some("t.service".to_string()),
            },
            pos: SdReqPagePos::End(0),
            asc: false,
            limit: 10,
        })),
    )
    .await;
    let path = match resp {
        SdRes::Logs(res) => {
            assert!(res.page.list.is_empty());
            res.di.db_log_path.expect("log data info has db_log_path")
        }
        other => panic!("unexpected response: {:?}", other),
    };

    // 普通连接下日志数据由客户端自行打开数据库查询.
    let q = DbLogQuery::open(&path);
    let entries = q
        .page(Some("t.service"), false, LogPos::End(0), 10, usize::MAX)
        .unwrap()
        .entries;
    assert!(entries.iter().any(|e| e.1.msg == "hello"));
}

#[tokio::test]
async fn handle_dispatch() {
    let text = unit_conf(&ok_cmd(), r#""env:Install.WantedBy" = "default.target""#);
    let h = make_harness(&text).await;
    crate::sysd::test_util::unit_enable(&h._unitd, "t.service", false)
        .await
        .unwrap();

    match send(
        &h.route,
        SdReq::UnitdRO(SdReqUnitdRO::ListUnits(SdReqUnitList {
            limit: 1000,
            cursor: None,
        })),
    )
    .await
    {
        SdRes::ListUnits(page) => assert_eq!(page.list.len(), 2),
        other => panic!("unexpected response: {:?}", other),
    }
    match send(&h.route, SdReq::UnitdRO(SdReqUnitdRO::ListTimers)).await {
        SdRes::Timers(page) => assert!(page.list.is_empty()),
        other => panic!("unexpected response: {:?}", other),
    }
    match send(
        &h.route,
        SdReq::UnitRO(unit_ro("t.service", SdReqUnitOpRO::UnitState)),
    )
    .await
    {
        SdRes::UnitState(state) => {
            assert_eq!(state.as_ref().unwrap().active, UnitSta::Inactive)
        }
        other => panic!("unexpected response: {:?}", other),
    }
    match send(
        &h.route,
        SdReq::UnitRO(unit_ro("t.service", SdReqUnitOpRO::Config)),
    )
    .await
    {
        SdRes::Config(config) => assert_eq!(config.name, "t.service"),
        other => panic!("unexpected response: {:?}", other),
    }
    match send(
        &h.route,
        SdReq::UnitRO(unit_ro("t.service", SdReqUnitOpRO::UnitState)),
    )
    .await
    {
        SdRes::UnitState(state) => {
            let s = state.unwrap();
            assert_eq!(s.enable, EnableSta::Enabled);
            assert_eq!(s.load, LoadSta::Loaded);
        }
        other => panic!("unexpected response: {:?}", other),
    }
}

#[tokio::test]
async fn system_state_initializing_before_ready() {
    // 未设置组件前, is-system-running 直接返回 initializing.
    let (_server, sender) = Server::new(
        Instance::Machine(format!("sysd_route_init_{}", std::process::id())),
        SysdLimit::default(),
    );
    let route = Route::spawn(SysdLimit::default().channel_capacity_n, sender);
    let (reply, reply_rx) = oneshot::channel();
    route
        .send(
            SdReq::UnitdRO(crate::jsonl::SdReqUnitdRO::SystemState),
            false,
            reply,
        )
        .await
        .unwrap();
    let resp = reply_rx.await.unwrap();
    assert!(matches!(resp, SdRes::SystemState(DaemonSta::Initializing)));
}

#[tokio::test]
async fn signal_before_components_ready_exits_after_set() {
    let (logd, unitd, db, whoami, _dir) = load_components(&unit_conf(&run_cmd(), "")).await;
    let limit = SysdLimit::default();
    let instance = Instance::Machine(format!("sysd_sig_{}", std::process::id()));
    let (server, sender) = Server::new(instance, limit.clone());
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<Result<Shutdown, SysdError>>();
    tokio::spawn(async move {
        let r = server.loop_accept().await;
        if shutdown_tx.send(r).is_err() {
            // 测试任务已结束, 无需处理
        }
    });

    let route = Route::spawn(limit.channel_capacity_n, sender);
    // 组件尚未设置时收到退出信号, 应暂存而不是丢弃
    route.signal_exit().await.unwrap();
    route.set_d(logd, unitd, db, whoami).await.unwrap();

    let r = tokio::time::timeout(std::time::Duration::from_secs(5), shutdown_rx)
        .await
        .expect("shutdown timed out")
        .expect("server stopped without reply");
    assert!(matches!(r, Ok(Shutdown::Exit)));
}

#[tokio::test]
async fn shutdown_rejects_modify_and_forwards_query() {
    let mut l = make_loop(true).await;

    // UnitD 修改请求返回错误.
    let (reply, rx) = oneshot::channel();
    l.route_cmd(
        SdReq::Unit(unit("t.service", SdReqUnitOp::Start)),
        false,
        reply,
    )
    .await;
    let resp = rx.await.unwrap();
    assert!(
        matches!(&resp, SdRes::Err(SdResErr::M(m)) if m.contains("exiting")),
        "unexpected: {:?}",
        resp
    );

    // LogD 修改请求返回错误.
    let (reply, rx) = oneshot::channel();
    l.route_cmd(SdReq::Log(SdReqLog::Clean), false, reply).await;
    let resp = rx.await.unwrap();
    assert!(
        matches!(&resp, SdRes::Err(SdResErr::M(m)) if m.contains("exiting")),
        "unexpected: {:?}",
        resp
    );

    // UnitD 查询请求原样转发.
    let (reply, rx) = oneshot::channel();
    l.route_cmd(
        SdReq::UnitdRO(SdReqUnitdRO::ListUnits(SdReqUnitList {
            limit: 1000,
            cursor: None,
        })),
        false,
        reply,
    )
    .await;
    let resp = rx.await.unwrap();
    assert!(
        matches!(resp, SdRes::ListUnits(_)),
        "unexpected: {:?}",
        resp
    );

    // 退出阶段 is-system-running 直接返回 stopping (不转发 UnitD).
    let (reply, rx) = oneshot::channel();
    l.route_cmd(SdReq::UnitdRO(SdReqUnitdRO::SystemState), false, reply)
        .await;
    let resp = rx.await.unwrap();
    assert!(
        matches!(resp, SdRes::SystemState(DaemonSta::Stopping)),
        "unexpected: {:?}",
        resp
    );

    // LogD 查询请求原样转发.
    let (reply, rx) = oneshot::channel();
    l.route_cmd(
        SdReq::LogRO(SdReqLogRO::Query(SdReqLogQuery {
            filter: SdReqLogQueryFilter { unit: None },
            pos: SdReqPagePos::End(0),
            asc: false,
            limit: 10,
        })),
        false,
        reply,
    )
    .await;
    let resp = rx.await.unwrap();
    assert!(matches!(resp, SdRes::Logs(_)), "unexpected: {:?}", resp);
}
