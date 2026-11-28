//! ServiceRestart 状态机单元测试.

use crate::sysd::test_util::service_unit;

use crate::{
    conf::RestartPolicy,
    jsonl::SdReqUnitOp,
    sysd::{
        SysdError,
        service_d::ServiceCmdUnit,
        service_s::{ServiceExitCause, ServiceStatusInfo},
    },
    sysu::{ServiceSta, UnitSta},
};

use super::{Sm, SmInput, SmOutput, StartKind};

/// 构造 restart 命令
fn restart_cmd(name: &str, op: SdReqUnitOp) -> ServiceCmdUnit {
    ServiceCmdUnit {
        name: name.to_string(),
        conf: None,
        op,
        from_restart: None,
    }
}

/// 构造终止状态
fn status() -> ServiceStatusInfo {
    ServiceStatusInfo {
        active: UnitSta::Inactive,
        sub: ServiceSta::Dead,
        pid: None,
        restart_count: 0,
        exit_status: Some(0),
        since: Some(1),
    }
}

#[test]
fn inactive_restart_starts_via_unitd() {
    let mut sm = Sm::new();
    let out = sm.t(SmInput::Restart {
        cmd: restart_cmd("t.service", SdReqUnitOp::Restart),
        active: false,
    });
    assert!(out.iter().any(|a| matches!(
        a,
        SmOutput::StartViaUnit { name, kind: StartKind::Manual, .. } if name == "t.service"
    )));
}

#[test]
fn active_restart_sends_restart_to_service_s() {
    let mut sm = Sm::new();
    sm.t(SmInput::ServiceStarted {
        name: "t.service".to_string(),
        conf: Box::new(service_unit("t.service")),
    });

    let out = sm.t(SmInput::Restart {
        cmd: restart_cmd("t.service", SdReqUnitOp::Restart),
        active: true,
    });
    assert!(out.iter().any(|a| matches!(
        a,
        SmOutput::SendRestart { name } if name == "t.service"
    )));

    let out = sm.t(SmInput::ServiceExit {
        name: "t.service".to_string(),
        status: status(),
        cause: ServiceExitCause::Restart,
    });
    assert!(out.iter().any(|a| matches!(
        a,
        SmOutput::StartViaUnit { name, kind: StartKind::Manual, .. } if name == "t.service"
    )));
}

#[test]
fn cancel_replies_pending_manual_restart() {
    let mut sm = Sm::new();
    sm.t(SmInput::ServiceStarted {
        name: "t.service".to_string(),
        conf: Box::new(service_unit("t.service")),
    });
    sm.t(SmInput::Restart {
        cmd: restart_cmd("t.service", SdReqUnitOp::Restart),
        active: true,
    });

    let out = sm.t(SmInput::Cancel {
        name: "t.service".to_string(),
        op: SdReqUnitOp::Stop,
    });
    assert_eq!(out.len(), 1);
    assert!(matches!(
        &out[0],
        SmOutput::CancelPending { name } if name == "t.service"
    ));
}

#[test]
fn cancel_cancels_auto_restart_timer() {
    let mut sm = Sm::new();
    let mut conf = service_unit("t.service");
    conf.service.restart = RestartPolicy::Always;
    sm.t(SmInput::ServiceStarted {
        name: "t.service".to_string(),
        conf: Box::new(conf),
    });
    sm.t(SmInput::ServiceExit {
        name: "t.service".to_string(),
        status: status(),
        cause: ServiceExitCause::Natural { success: false },
    });

    let out = sm.t(SmInput::Cancel {
        name: "t.service".to_string(),
        op: SdReqUnitOp::Start,
    });
    assert!(out.iter().any(|a| matches!(
        a,
        SmOutput::CancelRestartTimer { name } if name == "t.service"
    )));
    assert!(out.iter().any(|a| matches!(
        a,
        SmOutput::SetRestartCount { name, count: 0 } if name == "t.service"
    )));
}

#[test]
fn natural_exit_schedules_auto_restart() {
    let mut sm = Sm::new();
    let mut conf = service_unit("t.service");
    conf.service.restart = RestartPolicy::OnFailure;
    conf.service.restart_sec = 2;
    sm.t(SmInput::ServiceStarted {
        name: "t.service".to_string(),
        conf: Box::new(conf),
    });

    let out = sm.t(SmInput::ServiceExit {
        name: "t.service".to_string(),
        status: status(),
        cause: ServiceExitCause::Natural { success: false },
    });
    assert!(out.iter().any(|a| matches!(
        a,
        SmOutput::ScheduleRestartTimer { name, secs: 2, generation: 0 } if name == "t.service"
    )));
    assert!(out.iter().any(|a| matches!(
        a,
        SmOutput::SetRestartCount { name, count: 1 } if name == "t.service"
    )));
    assert!(out.iter().any(|a| matches!(
        a,
        SmOutput::SetLastStatus { name, status }
            if name == "t.service"
                && status.sub == ServiceSta::AutoRestartQueued
                && status.restart_count == 1
    )));
    assert_eq!(sm.restart_count("t.service"), 1);
}

#[test]
fn auto_restart_timer_starts_via_unitd() {
    let mut sm = Sm::new();
    let mut conf = service_unit("t.service");
    conf.service.restart = RestartPolicy::Always;
    sm.t(SmInput::ServiceStarted {
        name: "t.service".to_string(),
        conf: Box::new(conf),
    });
    sm.t(SmInput::ServiceExit {
        name: "t.service".to_string(),
        status: status(),
        cause: ServiceExitCause::Natural { success: true },
    });

    let out = sm.t(SmInput::RestartTimer {
        name: "t.service".to_string(),
        generation: 0,
    });
    assert_eq!(out.len(), 1);
    assert!(matches!(
        &out[0],
        SmOutput::StartViaUnit { name, kind: StartKind::Auto, .. } if name == "t.service"
    ));
}

#[test]
fn auto_restart_start_failure_reverts_count() {
    let mut sm = Sm::new();
    let mut conf = service_unit("t.service");
    conf.service.restart = RestartPolicy::Always;
    sm.t(SmInput::ServiceStarted {
        name: "t.service".to_string(),
        conf: Box::new(conf),
    });
    sm.t(SmInput::ServiceExit {
        name: "t.service".to_string(),
        status: status(),
        cause: ServiceExitCause::Natural { success: true },
    });
    sm.t(SmInput::RestartTimer {
        name: "t.service".to_string(),
        generation: 0,
    });

    let out = sm.t(SmInput::StartDone {
        name: "t.service".to_string(),
        generation: 0,
        kind: StartKind::Auto,
        result: Err(SysdError::Failed("start-limit-hit".to_string())),
    });
    assert!(out.iter().any(|a| matches!(
        a,
        SmOutput::SetRestartCount { name, count: 0 } if name == "t.service"
    )));
    assert!(out.iter().any(|a| matches!(
        a,
        SmOutput::SetLastStatus { name, status }
            if name == "t.service" && status.active == UnitSta::Failed
    )));
    assert_eq!(sm.restart_count("t.service"), 0);
}

#[test]
fn auto_restart_exit_before_start_done_settles_once() {
    let name = "t.service";
    let mut sm = Sm::new();
    let mut conf = service_unit(name);
    conf.service.restart = RestartPolicy::Always;
    sm.t(SmInput::ServiceStarted {
        name: name.to_string(),
        conf: Box::new(conf.clone()),
    });
    sm.t(SmInput::ServiceExit {
        name: name.to_string(),
        status: status(),
        cause: ServiceExitCause::Natural { success: true },
    });
    sm.t(SmInput::RestartTimer {
        name: name.to_string(),
        generation: 0,
    });

    // 新实例已经启动, 但在 StartDone 到达前再次退出
    sm.t(SmInput::ServiceStarted {
        name: name.to_string(),
        conf: Box::new(conf),
    });
    let out = sm.t(SmInput::ServiceExit {
        name: name.to_string(),
        status: status(),
        cause: ServiceExitCause::Natural { success: false },
    });
    assert!(out.iter().any(|a| matches!(
        a,
        SmOutput::SetRestartCount { name, count: 2 } if name == "t.service"
    )));
    assert!(out.iter().any(|a| matches!(
        a,
        SmOutput::ScheduleRestartTimer { name, generation: 1, .. } if name == "t.service"
    )));
    assert!(out.iter().any(|a| matches!(
        a,
        SmOutput::SetLastStatus { name, status }
            if name == "t.service"
                && status.sub == ServiceSta::AutoRestartQueued
                && status.restart_count == 2
    )));

    // 上一代启动的迟到结果不得再次回退计数或覆盖排队状态
    let out = sm.t(SmInput::StartDone {
        name: name.to_string(),
        generation: 0,
        kind: StartKind::Auto,
        result: Err(SysdError::Failed("spawn failed".to_string())),
    });
    assert!(out.is_empty(), "unexpected actions: {:?}", out);
    assert_eq!(sm.restart_count(name), 2);
}

#[test]
fn auto_restart_start_done_before_exit_settles_once() {
    let name = "t.service";
    let mut sm = Sm::new();
    let mut conf = service_unit(name);
    conf.service.restart = RestartPolicy::Always;
    sm.t(SmInput::ServiceStarted {
        name: name.to_string(),
        conf: Box::new(conf.clone()),
    });
    sm.t(SmInput::ServiceExit {
        name: name.to_string(),
        status: status(),
        cause: ServiceExitCause::Natural { success: true },
    });
    sm.t(SmInput::RestartTimer {
        name: name.to_string(),
        generation: 0,
    });
    sm.t(SmInput::ServiceStarted {
        name: name.to_string(),
        conf: Box::new(conf),
    });

    // ServiceS 已创建, 启动命令失败只代表本次运行失败,
    // 不能在这里回退计数, 后续 ServiceExit 才是唯一结算点.
    let out = sm.t(SmInput::StartDone {
        name: name.to_string(),
        generation: 0,
        kind: StartKind::Auto,
        result: Err(SysdError::Failed("spawn failed".to_string())),
    });
    assert!(matches!(out.as_slice(), [SmOutput::StartDoneMatched]));
    assert_eq!(sm.restart_count(name), 1);

    let out = sm.t(SmInput::ServiceExit {
        name: name.to_string(),
        status: status(),
        cause: ServiceExitCause::Natural { success: false },
    });
    assert!(out.iter().any(|a| matches!(
        a,
        SmOutput::SetRestartCount { name, count: 2 } if name == "t.service"
    )));
    assert!(out.iter().any(|a| matches!(
        a,
        SmOutput::ScheduleRestartTimer { name, generation: 1, .. } if name == "t.service"
    )));
    assert_eq!(sm.restart_count(name), 2);
}

#[test]
fn try_restart_inactive_is_noop() {
    let mut sm = Sm::new();
    let out = sm.t(SmInput::Restart {
        cmd: restart_cmd("t.service", SdReqUnitOp::TryRestart),
        active: false,
    });
    assert_eq!(out.len(), 1);
    assert!(matches!(&out[0], SmOutput::ReplyRestart(Ok(()))));
}

#[test]
fn reload_or_restart_with_exec_reload_passes() {
    let mut sm = Sm::new();
    let mut conf = service_unit("t.service");
    conf.service.exec_reload = vec![vec!["true".to_string()]];
    sm.t(SmInput::ServiceStarted {
        name: "t.service".to_string(),
        conf: Box::new(conf),
    });

    let out = sm.t(SmInput::Restart {
        cmd: restart_cmd("t.service", SdReqUnitOp::ReloadOrRestart),
        active: true,
    });
    assert_eq!(out.len(), 1);
    assert!(matches!(&out[0], SmOutput::Pass));
}

#[test]
fn stop_does_not_interrupt_auto_restart_cancel_reply() {
    // 取消自动重启后, 迟到的定时器事件不应再启动 service
    let mut sm = Sm::new();
    let mut conf = service_unit("t.service");
    conf.service.restart = RestartPolicy::Always;
    sm.t(SmInput::ServiceStarted {
        name: "t.service".to_string(),
        conf: Box::new(conf),
    });
    sm.t(SmInput::ServiceExit {
        name: "t.service".to_string(),
        status: status(),
        cause: ServiceExitCause::Natural { success: true },
    });
    sm.t(SmInput::Cancel {
        name: "t.service".to_string(),
        op: SdReqUnitOp::Stop,
    });

    let out = sm.t(SmInput::RestartTimer {
        name: "t.service".to_string(),
        generation: 0,
    });
    assert!(out.is_empty());
}

#[test]
fn restart_cancel_pending_is_error() {
    let mut sm = Sm::new();
    sm.t(SmInput::ServiceStarted {
        name: "t.service".to_string(),
        conf: Box::new(service_unit("t.service")),
    });
    sm.t(SmInput::Restart {
        cmd: restart_cmd("t.service", SdReqUnitOp::Restart),
        active: true,
    });
    let out = sm.t(SmInput::ServiceExit {
        name: "t.service".to_string(),
        status: status(),
        cause: ServiceExitCause::Stopped,
    });
    assert!(out.iter().any(|a| matches!(
        a,
        SmOutput::CancelPending { name } if name == "t.service"
    )));
}

#[test]
fn restart_command_done_failure_cancels_pending() {
    let mut sm = Sm::new();
    sm.t(SmInput::ServiceStarted {
        name: "t.service".to_string(),
        conf: Box::new(service_unit("t.service")),
    });
    sm.t(SmInput::Restart {
        cmd: restart_cmd("t.service", SdReqUnitOp::Restart),
        active: true,
    });
    let out = sm.t(SmInput::RestartCommandDone {
        name: "t.service".to_string(),
        result: Err(SysdError::Failed("busy".to_string())),
    });
    assert!(out.iter().any(|a| matches!(
        a,
        SmOutput::CancelPending { name } if name == "t.service"
    )));
}

#[test]
fn inactive_restart_after_daemon_reload_fails_start() {
    // start 失败 (unit 已移除) 时手动 restart 仍会回复, 不残留 pending
    let mut sm = Sm::new();
    let out = sm.t(SmInput::Restart {
        cmd: restart_cmd("gone.service", SdReqUnitOp::Restart),
        active: false,
    });
    assert!(out.iter().any(|a| matches!(
        a,
        SmOutput::StartViaUnit { name, kind: StartKind::Manual, .. } if name == "gone.service"
    )));
    let out = sm.t(SmInput::StartDone {
        name: "gone.service".to_string(),
        generation: 0,
        kind: StartKind::Manual,
        result: Err(SysdError::Failed("unit not found".to_string())),
    });
    assert!(
        matches!(out.as_slice(), [SmOutput::StartDoneMatched]),
        "unexpected actions: {:?}",
        out
    );
}

#[test]
fn cancel_all_cancels_everything() {
    let mut sm = Sm::new();
    sm.t(SmInput::ServiceStarted {
        name: "a.service".to_string(),
        conf: Box::new(service_unit("a.service")),
    });
    sm.t(SmInput::Restart {
        cmd: restart_cmd("a.service", SdReqUnitOp::Restart),
        active: true,
    });

    let out = sm.t(SmInput::CancelAll);
    assert!(out.iter().any(|a| matches!(
        a,
        SmOutput::CancelPending { name } if name == "a.service"
    )));
}

/// 构造一个正在等待自动重启的 service 状态
fn auto_restart_pending(name: &str) -> Sm {
    let mut sm = Sm::new();
    let mut conf = service_unit(name);
    conf.service.restart = RestartPolicy::Always;
    conf.service.restart_sec = 60;
    sm.t(SmInput::ServiceStarted {
        name: name.to_string(),
        conf: Box::new(conf),
    });
    sm.t(SmInput::ServiceExit {
        name: name.to_string(),
        status: status(),
        cause: ServiceExitCause::Natural { success: false },
    });
    sm
}

#[test]
fn cancelled_restart_start_is_rejected() {
    let name = "t.service";
    let mut sm = auto_restart_pending(name);
    let out = sm.t(SmInput::RestartTimer {
        name: name.to_string(),
        generation: 0,
    });
    assert!(matches!(
        out.as_slice(),
        [SmOutput::StartViaUnit { generation: 0, .. }]
    ));

    // stop 在 start 到达 ServiceD 之前取消正在投递的自动重启
    let out = sm.t(SmInput::Cancel {
        name: name.to_string(),
        op: SdReqUnitOp::Stop,
    });
    assert!(out.is_empty(), "unexpected actions: {:?}", out);

    let out = sm.t(SmInput::Start {
        name: name.to_string(),
        from_restart: Some(0),
    });
    assert!(matches!(out.as_slice(), [SmOutput::StartAck(Err(_))]));

    // 迟到的启动结果不能回退计数或重新触发失败状态
    let out = sm.t(SmInput::StartDone {
        name: name.to_string(),
        generation: 0,
        kind: StartKind::Auto,
        result: Err(SysdError::Failed("cancelled".to_string())),
    });
    assert!(out.is_empty(), "unexpected actions: {:?}", out);
    assert_eq!(sm.restart_count(name), 1);
}

#[test]
fn current_restart_start_is_accepted() {
    let name = "t.service";
    let mut sm = auto_restart_pending(name);
    sm.t(SmInput::RestartTimer {
        name: name.to_string(),
        generation: 0,
    });

    let out = sm.t(SmInput::Start {
        name: name.to_string(),
        from_restart: Some(0),
    });
    assert!(matches!(out.as_slice(), [SmOutput::StartAck(Ok(()))]));

    let out = sm.t(SmInput::StartDone {
        name: name.to_string(),
        generation: 0,
        kind: StartKind::Auto,
        result: Ok(()),
    });
    assert!(matches!(out.as_slice(), [SmOutput::StartDoneMatched]));
}

#[test]
fn manual_start_cancels_pending_auto_restart() {
    let name = "t.service";
    let mut sm = auto_restart_pending(name);

    let out = sm.t(SmInput::Start {
        name: name.to_string(),
        from_restart: None,
    });
    assert!(out.iter().any(|a| matches!(
        a,
        SmOutput::CancelRestartTimer { name } if name == "t.service"
    )));
    assert!(out.iter().any(|a| matches!(
        a,
        SmOutput::SetRestartCount { name, count: 0 } if name == "t.service"
    )));
    assert!(matches!(out.last(), Some(SmOutput::StartAck(Ok(())))));

    // 被取消的定时器即使迟到也不会再次启动
    let out = sm.t(SmInput::RestartTimer {
        name: name.to_string(),
        generation: 0,
    });
    assert!(out.is_empty(), "unexpected actions: {:?}", out);
}

#[test]
fn start_many_cancels_pending_auto_restart() {
    let name = "t.service";
    let mut sm = auto_restart_pending(name);

    let out = sm.t(SmInput::StartMany {
        names: vec![name.to_string()],
    });
    assert!(out.iter().any(|a| matches!(
        a,
        SmOutput::CancelRestartTimer { name } if name == "t.service"
    )));
    assert!(matches!(out.last(), Some(SmOutput::StartAck(Ok(())))));
}

/// 构造一个活跃 service 的手动 restart pending
fn active_restart_pending(name: &str) -> Sm {
    let mut sm = Sm::new();
    sm.t(SmInput::ServiceStarted {
        name: name.to_string(),
        conf: Box::new(service_unit(name)),
    });
    let out = sm.t(SmInput::Restart {
        cmd: restart_cmd(name, SdReqUnitOp::Restart),
        active: true,
    });
    assert!(out.iter().any(|a| matches!(
        a,
        SmOutput::SendRestart { name: n } if n == name
    )));
    sm
}

#[test]
fn duplicate_active_restart_is_rejected_without_canceling_pending() {
    let name = "t.service";
    let mut sm = active_restart_pending(name);

    let out = sm.t(SmInput::Restart {
        cmd: restart_cmd(name, SdReqUnitOp::Restart),
        active: true,
    });
    assert!(matches!(out.as_slice(), [SmOutput::ReplyRestart(Err(_))]));

    // 原 restart 仍然有效: ServiceS 退出后继续启动新实例
    let out = sm.t(SmInput::ServiceExit {
        name: name.to_string(),
        status: status(),
        cause: ServiceExitCause::Restart,
    });
    assert!(out.iter().any(|a| matches!(
        a,
        SmOutput::StartViaUnit { name: n, kind: StartKind::Manual, .. } if n == name
    )));
}

#[test]
fn start_while_active_restart_keeps_pending() {
    let name = "t.service";
    let mut sm = active_restart_pending(name);

    // 活跃 service 的 start 为幂等命令, 不取消 restart 的 pending
    let out = sm.t(SmInput::Start {
        name: name.to_string(),
        from_restart: None,
    });
    assert!(matches!(out.as_slice(), [SmOutput::StartAck(Ok(()))]));

    let out = sm.t(SmInput::ServiceExit {
        name: name.to_string(),
        status: status(),
        cause: ServiceExitCause::Restart,
    });
    assert!(out.iter().any(|a| matches!(
        a,
        SmOutput::StartViaUnit { name: n, kind: StartKind::Manual, .. } if n == name
    )));
}

#[test]
fn reload_cancel_keeps_manual_restart_pending() {
    let name = "t.service";
    let mut sm = active_restart_pending(name);

    // reload 不能抢占 ServiceS 的 restart, 因此不能取消其 pending
    let out = sm.t(SmInput::Cancel {
        name: name.to_string(),
        op: SdReqUnitOp::Reload,
    });
    assert!(out.is_empty(), "unexpected actions: {:?}", out);

    let out = sm.t(SmInput::ServiceExit {
        name: name.to_string(),
        status: status(),
        cause: ServiceExitCause::Restart,
    });
    assert!(out.iter().any(|a| matches!(
        a,
        SmOutput::StartViaUnit { name: n, kind: StartKind::Manual, .. } if n == name
    )));
}

#[test]
fn inactive_restart_cancels_previous_start_reply() {
    let name = "t.service";
    let mut sm = Sm::new();

    let out = sm.t(SmInput::Restart {
        cmd: restart_cmd(name, SdReqUnitOp::Restart),
        active: false,
    });
    let first_generation = out
        .iter()
        .find_map(|a| match a {
            SmOutput::StartViaUnit { generation, .. } => Some(*generation),
            _ => None,
        })
        .expect("first restart start");

    // 新的 restart 取代仍在投递的旧启动, 旧调用方必须收到取消回执
    let out = sm.t(SmInput::Restart {
        cmd: restart_cmd(name, SdReqUnitOp::Restart),
        active: false,
    });
    assert!(out.iter().any(|a| matches!(
        a,
        SmOutput::CancelPending { name: n } if n == name
    )));
    let second_generation = out
        .iter()
        .find_map(|a| match a {
            SmOutput::StartViaUnit { generation, .. } => Some(*generation),
            _ => None,
        })
        .expect("second restart start");
    assert_ne!(first_generation, second_generation);

    // 旧启动结果已被取消, 不能影响新的启动
    let out = sm.t(SmInput::StartDone {
        name: name.to_string(),
        generation: first_generation,
        kind: StartKind::Manual,
        result: Err(SysdError::Failed("cancelled".to_string())),
    });
    assert!(out.is_empty(), "unexpected actions: {:?}", out);
}

#[test]
fn start_many_keeps_active_manual_restart_pending() {
    let name = "t.service";
    let mut sm = active_restart_pending(name);

    let out = sm.t(SmInput::StartMany {
        names: vec![name.to_string()],
    });
    assert!(matches!(out.as_slice(), [SmOutput::StartAck(Ok(()))]));

    let out = sm.t(SmInput::ServiceExit {
        name: name.to_string(),
        status: status(),
        cause: ServiceExitCause::Restart,
    });
    assert!(out.iter().any(|a| matches!(
        a,
        SmOutput::StartViaUnit { name: n, kind: StartKind::Manual, .. } if n == name
    )));
}
