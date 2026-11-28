//! ServiceD 状态机分支测试.

use crate::sysd::test_util::service_unit;

use crate::{
    conf::Unit,
    jsonl::{SdReqUnitOp, SdRes, SdResErr},
    sysd::service_s::{ServiceExitCause, ServiceStatusInfo},
    sysu::{ServiceSta, UnitSta},
};

use super::super::ServiceCmdUnit;
use super::{ServiceOp, Sm, SmInput, SmOutput};

/// 构造单个 unit 操作.
fn unit_cmd(name: &str, op: SdReqUnitOp, conf: Option<Unit>) -> ServiceCmdUnit {
    ServiceCmdUnit {
        name: name.to_string(),
        conf: conf.map(Box::new),
        op,
        from_restart: None,
    }
}

#[test]
fn sm_start_creates_new_service() {
    let mut sm = Sm::new();
    let out = sm.t(SmInput::Unit(unit_cmd(
        "t.service",
        SdReqUnitOp::Start,
        Some(service_unit("t.service")),
    )));
    assert_eq!(out.len(), 1);
    assert!(matches!(&out[0], SmOutput::StartService { name, .. } if name == "t.service"));
    assert!(sm.running_unit("t.service").is_none());
}

#[test]
fn sm_start_active_sends_command() {
    let mut sm = Sm::new();
    let out = sm.t(SmInput::ServiceStarted {
        name: "t.service".to_string(),
        conf: Box::new(service_unit("t.service")),
    });
    assert!(out.is_empty());

    let out = sm.t(SmInput::Unit(unit_cmd(
        "t.service",
        SdReqUnitOp::Start,
        Some(service_unit("t.service")),
    )));
    assert_eq!(out.len(), 1);
    assert!(
        matches!(&out[0], SmOutput::SendServiceS { name, op: ServiceOp::Start } if name == "t.service")
    );
}

#[test]
fn sm_stop_unknown_replies_not_found() {
    let out = Sm::new().t(SmInput::Unit(unit_cmd(
        "nope.service",
        SdReqUnitOp::Stop,
        None,
    )));
    assert_eq!(out.len(), 1);
    assert!(
        matches!(&out[0], SmOutput::Reply(SdRes::Err(SdResErr::UnitNotFound(name))) if name == "nope.service")
    );
}

#[test]
fn sm_start_many_mixes_active_and_new() {
    let mut sm = Sm::new();
    sm.t(SmInput::ServiceStarted {
        name: "a.service".to_string(),
        conf: Box::new(service_unit("a.service")),
    });

    let out = sm.t(SmInput::StartMany(vec![
        ("a.service".to_string(), Box::new(service_unit("a.service"))),
        ("b.service".to_string(), Box::new(service_unit("b.service"))),
    ]));
    assert_eq!(out.len(), 2);
    assert!(
        matches!(&out[0], SmOutput::SendServiceS { name, op: ServiceOp::Start } if name == "a.service")
    );
    assert!(matches!(&out[1], SmOutput::StartService { name, .. } if name == "b.service"));
}

#[test]
fn sm_start_many_done_replies_result() {
    let out = Sm::new().t(SmInput::StartManyDone(Ok(())));
    assert_eq!(out.len(), 1);
    assert!(matches!(&out[0], SmOutput::ReplyResult(Ok(()))));
}

#[test]
fn sm_stop_all_requests_stop_all() {
    let out = Sm::new().t(SmInput::StopAll);
    assert_eq!(out.len(), 1);
    assert!(matches!(&out[0], SmOutput::StopAll));
}

#[test]
fn sm_kill_all_requests_kill_all() {
    let out = Sm::new().t(SmInput::KillAll);
    assert_eq!(out.len(), 1);
    assert!(matches!(&out[0], SmOutput::KillAll));
}

#[test]
fn sm_kill_all_upgrades_stop_all() {
    let mut sm = Sm::new();
    sm.t(SmInput::StopAll);

    let out = sm.t(SmInput::KillAll);
    assert_eq!(out.len(), 1);
    assert!(matches!(&out[0], SmOutput::KillAll));
}

#[test]
fn sm_kill_all_rejects_repeat() {
    let mut sm = Sm::new();
    sm.t(SmInput::KillAll);

    let out = sm.t(SmInput::KillAll);
    assert_eq!(out.len(), 1);
    assert!(matches!(&out[0], SmOutput::ReplyResult(Err(_))));
}

#[test]
fn sm_all_stopped_replies_and_exits() {
    let mut sm = Sm::new();
    sm.t(SmInput::StopAll);

    let out = sm.t(SmInput::AllStopped);
    assert_eq!(out.len(), 2);
    assert!(matches!(&out[0], SmOutput::ReplyResult(Ok(()))));
    assert!(matches!(&out[1], SmOutput::Exit));
}

#[test]
fn sm_stopping_rejects_unit() {
    let mut sm = Sm::new();
    sm.t(SmInput::StopAll);

    let out = sm.t(SmInput::Unit(unit_cmd(
        "t.service",
        SdReqUnitOp::Start,
        Some(service_unit("t.service")),
    )));
    assert_eq!(out.len(), 1);
    let want = t!("sysd.err_exiting", name = "ServiceD");
    assert!(matches!(&out[0], SmOutput::Reply(SdRes::Err(SdResErr::M(m))) if m == &want));
}

#[test]
fn sm_stopping_rejects_start_many() {
    let mut sm = Sm::new();
    sm.t(SmInput::StopAll);

    let out = sm.t(SmInput::StartMany(vec![(
        "t.service".to_string(),
        Box::new(service_unit("t.service")),
    )]));
    assert_eq!(out.len(), 1);
    assert!(matches!(&out[0], SmOutput::ReplyResult(Err(_))));
}

#[test]
fn sm_stopping_rejects_stop_all() {
    let mut sm = Sm::new();
    sm.t(SmInput::StopAll);

    let out = sm.t(SmInput::StopAll);
    assert_eq!(out.len(), 1);
    assert!(matches!(&out[0], SmOutput::ReplyResult(Err(_))));
}

#[test]
fn sm_status_report_updates_cache() {
    let mut sm = Sm::new();
    sm.t(SmInput::ServiceStarted {
        name: "t.service".to_string(),
        conf: Box::new(service_unit("t.service")),
    });

    let status = ServiceStatusInfo {
        active: UnitSta::Active,
        sub: ServiceSta::Running,
        pid: Some(42),
        restart_count: 1,
        exit_status: None,
        since: Some(123_456),
    };
    let out = sm.t(SmInput::StatusReport {
        name: "t.service".to_string(),
        status,
    });
    assert!(out.is_empty());

    assert_eq!(
        sm.active_sub("t.service"),
        (UnitSta::Active, ServiceSta::Running)
    );
    assert_eq!(sm.pid_service(42), Some("t.service".to_string()));
    assert_eq!(sm.pid_service(43), None);
}

#[test]
fn sm_status_report_ignored_for_inactive() {
    let mut sm = Sm::new();
    let out = sm.t(SmInput::StatusReport {
        name: "nope.service".to_string(),
        status: ServiceStatusInfo {
            active: UnitSta::Active,
            sub: ServiceSta::Running,
            pid: Some(42),
            restart_count: 0,
            exit_status: None,
            since: None,
        },
    });
    assert!(out.is_empty());
    assert_eq!(
        sm.active_sub("nope.service"),
        (UnitSta::Inactive, ServiceSta::Dead)
    );
    assert_eq!(sm.pid_service(42), None);
}

#[test]
fn sm_terminated_drops_reported_status() {
    let mut sm = Sm::new();
    sm.t(SmInput::ServiceStarted {
        name: "t.service".to_string(),
        conf: Box::new(service_unit("t.service")),
    });
    sm.t(SmInput::StatusReport {
        name: "t.service".to_string(),
        status: ServiceStatusInfo {
            active: UnitSta::Active,
            sub: ServiceSta::Running,
            pid: Some(42),
            restart_count: 2,
            exit_status: None,
            since: Some(1),
        },
    });

    sm.t(SmInput::ServiceTerminated {
        name: "t.service".to_string(),
        status: ServiceStatusInfo {
            active: UnitSta::Inactive,
            sub: ServiceSta::Dead,
            pid: None,
            restart_count: 2,
            exit_status: Some(0),
            since: Some(2),
        },
        cause: ServiceExitCause::Stopped,
    });

    assert_eq!(
        sm.active_sub("t.service"),
        (UnitSta::Inactive, ServiceSta::Dead)
    );
    assert_eq!(sm.pid_service(42), None);
}

#[test]
fn sm_terminated_records_last_status() {
    let mut sm = Sm::new();
    sm.t(SmInput::ServiceStarted {
        name: "t.service".to_string(),
        conf: Box::new(service_unit("t.service")),
    });

    let status = ServiceStatusInfo {
        active: UnitSta::Failed,
        sub: ServiceSta::Failed,
        pid: None,
        restart_count: 2,
        exit_status: Some(1),
        since: Some(123_456),
    };
    let out = sm.t(SmInput::ServiceTerminated {
        name: "t.service".to_string(),
        status,
        cause: ServiceExitCause::Stopped,
    });
    assert!(out.is_empty());
    assert!(sm.running_unit("t.service").is_none());

    let last = sm.last_status("t.service").unwrap();
    assert_eq!(last.active, UnitSta::Failed);
    assert_eq!(last.sub, ServiceSta::Failed);
    // 重启次数来自 ServiceRestart 的缓存事件, 不采信 ServiceS 上报的值
    assert_eq!(last.restart_count, 0);
    assert_eq!(last.exit_status, Some(1));
    assert_eq!(last.since, Some(123_456));
}

#[test]
fn sm_set_restart_count_updates_query_cache() {
    let mut sm = Sm::new();
    sm.t(SmInput::ServiceStarted {
        name: "t.service".to_string(),
        conf: Box::new(service_unit("t.service")),
    });
    sm.t(SmInput::SetRestartCount {
        name: "t.service".to_string(),
        count: 3,
    });
    assert_eq!(sm.restart_count("t.service"), 3);

    sm.t(SmInput::ServiceTerminated {
        name: "t.service".to_string(),
        status: ServiceStatusInfo {
            active: UnitSta::Inactive,
            sub: ServiceSta::Dead,
            pid: None,
            restart_count: 0,
            exit_status: Some(0),
            since: Some(1),
        },
        cause: ServiceExitCause::Stopped,
    });
    assert_eq!(sm.last_status("t.service").unwrap().restart_count, 3);
}

#[test]
fn sm_set_last_status_updates_query_cache() {
    let mut sm = Sm::new();
    sm.t(SmInput::SetLastStatus {
        name: "t.service".to_string(),
        status: ServiceStatusInfo {
            active: UnitSta::Activating,
            sub: ServiceSta::AutoRestartQueued,
            pid: None,
            restart_count: 1,
            exit_status: Some(1),
            since: Some(2),
        },
    });
    assert_eq!(
        sm.active_sub("t.service"),
        (UnitSta::Activating, ServiceSta::AutoRestartQueued)
    );
    assert_eq!(sm.last_status("t.service").unwrap().exit_status, Some(1));
}

#[test]
fn sm_stop_clears_auto_restart_queued_status() {
    let mut sm = Sm::new();
    sm.t(SmInput::SetLastStatus {
        name: "t.service".to_string(),
        status: ServiceStatusInfo {
            active: UnitSta::Activating,
            sub: ServiceSta::AutoRestartQueued,
            pid: None,
            restart_count: 1,
            exit_status: Some(1),
            since: Some(2),
        },
    });

    let out = sm.t(SmInput::Unit(unit_cmd(
        "t.service",
        SdReqUnitOp::Stop,
        None,
    )));
    assert_eq!(out.len(), 1);
    assert!(matches!(&out[0], SmOutput::Reply(SdRes::Ok(None))));
    assert_eq!(
        sm.active_sub("t.service"),
        (UnitSta::Inactive, ServiceSta::Dead)
    );
}

#[test]
fn sm_start_many_applies_start_limit_and_continues() {
    let mut limited = service_unit("limited.service");
    limited.start_limit_interval_sec = 60;
    limited.start_limit_burst = 1;
    let normal = service_unit("normal.service");

    let mut sm = Sm::new();
    let out = sm.t(SmInput::StartMany(vec![(
        "limited.service".to_string(),
        Box::new(limited.clone()),
    )]));
    assert!(
        out.iter()
            .any(|a| matches!(a, SmOutput::StartService { name, .. } if name == "limited.service"))
    );

    // 达到启动限流的 service 返回错误, 同批次其它 service 仍然启动
    let out = sm.t(SmInput::StartMany(vec![
        ("limited.service".to_string(), Box::new(limited)),
        ("normal.service".to_string(), Box::new(normal)),
    ]));
    assert!(
        out.iter()
            .any(|a| matches!(a, SmOutput::StartService { name, .. } if name == "normal.service"))
    );
    assert!(
        !out.iter()
            .any(|a| matches!(a, SmOutput::StartService { name, .. } if name == "limited.service"))
    );
    assert!(out.iter().any(|a| matches!(a, SmOutput::StartManyError(_))));
    assert_eq!(
        sm.last_status("limited.service").unwrap().active,
        UnitSta::Failed
    );
}
