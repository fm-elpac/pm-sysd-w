//! init 模块测试

use crate::{
    conf::limit::{SysdClientLimit, SysdLimit},
    jsonl::{
        Hello, SdReq, SdReqLogQuery, SdReqLogQueryFilter, SdReqLogRO, SdReqPagePos, SdReqSysd,
        SdReqUnit, SdReqUnitOp, SdReqUnitOpRO, SdReqUnitRO, SdReqUnitd, SdReqUnitdRO, SdRes,
        VERSION, decode_frame, decode_hello, encode_frame, encode_hello,
    },
    pa::{Instance, SysdClient, ipc_exists},
    sysd::test_util,
    sysu::DaemonSta,
    test::TempDir,
};

use super::Shutdown;

/// 测试用的版本输出函数 (不输出).
fn noop_print_version() {}

#[test]
fn is_readonly_accepts_read_queries() {
    assert!(SdReq::is_readonly(&SdReq::LogRO(SdReqLogRO::Query(
        SdReqLogQuery {
            filter: SdReqLogQueryFilter { unit: None },
            pos: SdReqPagePos::Start(0),
            asc: true,
            limit: 0,
        }
    ))));
    assert!(SdReq::is_readonly(&SdReq::UnitdRO(
        SdReqUnitdRO::ListUnits(crate::jsonl::SdReqUnitList {
            limit: 0,
            cursor: None,
        })
    )));
    assert!(SdReq::is_readonly(&SdReq::UnitRO(SdReqUnitRO {
        name: "t.service".to_string(),
        op: SdReqUnitOpRO::Status,
    })));
}

#[test]
fn is_readonly_rejects_modifying_commands() {
    assert!(!SdReq::is_readonly(&SdReq::SysD(SdReqSysd::Exit)));
    assert!(!SdReq::is_readonly(&SdReq::UnitD(SdReqUnitd::DaemonReload)));
    assert!(!SdReq::is_readonly(&SdReq::Unit(SdReqUnit {
        name: "t.service".to_string(),
        op: SdReqUnitOp::Start,
    })));
}

/// 等待 route 就绪 (通过 is-system-running 轮询, 直到不再返回 initializing).
async fn wait_sysd_ready(client: &mut SysdClient) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        client
            .send(encode_frame(&SdReq::UnitdRO(SdReqUnitdRO::SystemState)).unwrap())
            .await
            .unwrap();
        let resp = client.recv().await.unwrap();
        let res: SdRes = decode_frame(&resp).unwrap();
        match res {
            SdRes::SystemState(DaemonSta::Initializing) => {
                assert!(std::time::Instant::now() < deadline, "sysd not ready");
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            _ => return,
        }
    }
}

/// 等待实例 IPC 端点出现 并 完成握手, 返回 客户端连接.
async fn connect_client(instance: &Instance) -> SysdClient {
    let transport = instance.transport();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !ipc_exists(&transport) {
        assert!(std::time::Instant::now() < deadline, "IPC not bound");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }

    let mut client = SysdClient::connect(instance, &SysdClientLimit::default())
        .await
        .unwrap();
    client
        .send(encode_hello(&Hello::new()).unwrap())
        .await
        .unwrap();
    let resp = client.recv().await.unwrap();
    assert_eq!(decode_hello(&resp).unwrap().data.version, VERSION);
    client
}

#[tokio::test]
async fn run_exit_via_client() {
    let dir = TempDir::new("init");
    let conf_path = dir.path().join("c.toml");
    std::fs::write(&conf_path, "pm_tc = 1\n").unwrap();
    let conf_path = conf_path.to_string_lossy().into_owned();

    let instance = Instance::Machine(format!("init_exit_{}", std::process::id()));
    let task = tokio::spawn(super::run_with_reloader(
        instance.clone(),
        conf_path,
        noop_print_version,
        Box::new(test_util::TestReloader),
        SysdLimit::default(),
    ));

    let mut client = connect_client(&instance).await;
    wait_sysd_ready(&mut client).await;
    client
        .send(encode_frame(&SdReq::SysD(SdReqSysd::Exit)).unwrap())
        .await
        .unwrap();
    let resp = client.recv().await.unwrap();
    let res: SdRes = decode_frame(&resp).unwrap();
    assert!(matches!(res, SdRes::Ok(_)));

    let shutdown = task.await.unwrap().unwrap();
    assert_eq!(shutdown, Shutdown::Exit);
}

#[tokio::test]
async fn run_soft_reboot_via_client() {
    let dir = TempDir::new("init");
    let conf_path = dir.path().join("c.toml");
    std::fs::write(&conf_path, "pm_tc = 1\n").unwrap();
    let conf_path = conf_path.to_string_lossy().into_owned();

    let instance = Instance::Machine(format!("init_reboot_{}", std::process::id()));
    let task = tokio::spawn(super::run_with_reloader(
        instance.clone(),
        conf_path,
        noop_print_version,
        Box::new(test_util::TestReloader),
        SysdLimit::default(),
    ));

    let mut client = connect_client(&instance).await;
    wait_sysd_ready(&mut client).await;
    client
        .send(encode_frame(&SdReq::SysD(SdReqSysd::SoftReboot)).unwrap())
        .await
        .unwrap();
    let resp = client.recv().await.unwrap();
    let res: SdRes = decode_frame(&resp).unwrap();
    assert!(matches!(res, SdRes::Ok(_)));

    let shutdown = task.await.unwrap().unwrap();
    assert_eq!(shutdown, Shutdown::SoftReboot);
}

#[tokio::test]
async fn run_bad_conf_returns_error() {
    let dir = TempDir::new("init");
    let conf_path = dir
        .path()
        .join("missing.toml")
        .to_string_lossy()
        .into_owned();

    let instance = Instance::Machine(format!("init_bad_{}", std::process::id()));
    let r = super::run_with_reloader(
        instance,
        conf_path,
        noop_print_version,
        Box::new(test_util::TestReloader),
        SysdLimit::default(),
    )
    .await;
    assert!(r.is_err());
}

#[tokio::test]
async fn run_logd_startup_failure_returns_error() {
    let dir = TempDir::new("init");
    let db = dir.path().join("main.db");
    let log_path = dir.path().join("log-as-dir.db");
    // 日志数据库路径为目录, LogD 启动必然失败
    std::fs::create_dir(&log_path).unwrap();

    let text = format!(
        r#"pm_tc = 1

[env]
SYSD_DB = "{}"
SYSD_DB_LOG = "{}"
"#,
        test_util::toml_str(&db.to_string_lossy()),
        test_util::toml_str(&log_path.to_string_lossy()),
    );
    let conf_path = dir.path().join("c.toml");
    std::fs::write(&conf_path, text).unwrap();
    let conf_path = conf_path.to_string_lossy().into_owned();

    let instance = Instance::Machine(format!("init_logd_fail_{}", std::process::id()));
    // 修复前启动错误只发给 startup_rx, Server 主循环不会退出, 此超时会触发
    let r = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        super::run_with_reloader(
            instance,
            conf_path,
            noop_print_version,
            Box::new(test_util::TestReloader),
            SysdLimit::default(),
        ),
    )
    .await
    .expect("init did not exit after LogD startup failure");
    assert!(r.is_err());
}
