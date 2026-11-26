//! ServiceS 状态机单元测试.

use crate::{
    conf::{Install, RestartPolicy, Service, ServiceType, Unit, UnitType, Win},
    sysd::{SysdError, service_d::ServiceOp},
    sysu::{ServiceSta, UnitSta},
};

use super::super::proc::{SpawnSpec, SubProcInfo, SubProcKind, SubProcMI, SubProcMO, SubProcName};
use super::{Sm, SmInput, SmOutput, TimerKind};

/// 按 `类别.序号` 文本构造 SubProc 名称 (仅测试使用)
fn sub(name: &str) -> SubProcName {
    let (kind, index) = name.split_once('.').expect("subproc name");
    let kind = match kind {
        "start" => SubProcKind::Start,
        "stop" => SubProcKind::Stop,
        "reload" => SubProcKind::Reload,
        other => panic!("unknown subproc kind: {}", other),
    };
    SubProcName::new(kind, index.parse().expect("subproc index"))
}

/// 构造一个最小可用的 service unit 配置
fn test_unit(restart: RestartPolicy) -> Unit {
    Unit {
        name: "t.service".to_string(),
        unit_type: UnitType::Service,
        description: "test".to_string(),
        start_limit_interval_sec: 10,
        start_limit_burst: 5,
        log_rate_limit_interval_sec: 30,
        log_rate_limit_burst: 10000,
        service: Service {
            service_type: ServiceType::Simple,
            exec_start: vec![vec!["true".to_string()]],
            exec_stop: Vec::new(),
            exec_reload: Vec::new(),
            restart,
            restart_sec: 1,
            timeout_start_sec: 90,
            timeout_stop_sec: 90,
            working_directory: None,
            environment: vec![],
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

/// 构造一个已启动的 SubProcInfo
fn started(name: &str) -> SubProcInfo {
    SubProcInfo {
        name: sub(name),
        cmdline: vec!["true".to_string()],
        pid: Some(123),
        start_at: Some(0),
        end_at: None,
        exit_code: None,
        success: false,
    }
}

/// 构造一个已退出的 SubProcInfo
fn exited(name: &str, success: bool, code: Option<i32>) -> SubProcInfo {
    let mut i = started(name);
    i.end_at = Some(1);
    i.exit_code = code;
    i.success = success;
    i
}

#[test]
fn start_and_child_exit_no_restart() {
    let mut a = Sm::new(test_unit(RestartPolicy::No));

    let actions = a.t(SmInput::Cmd(ServiceOp::Start));
    assert!(matches!(
        actions.as_slice(),
        [
            SmOutput::SpawnSubProc(SpawnSpec { name, .. }),
            SmOutput::DeferCmd
        ] if name == &sub("start.0")
    ));

    // simple 服务: spawn 成功即命令完成 (异步完成, 回复挂起的命令).
    let actions = a.t(SmInput::SubProc(SubProcMO::Started(started("start.0"))));
    assert!(matches!(actions.as_slice(), [SmOutput::ReplyOp(Ok(()))]));

    let actions = a.t(SmInput::SubProc(SubProcMO::Exited(exited(
        "start.0",
        true,
        Some(0),
    ))));
    assert!(matches!(actions.as_slice(), [SmOutput::RequestExit { .. }]));
}

#[test]
fn child_exit_failure_schedules_restart() {
    let mut a = Sm::new(test_unit(RestartPolicy::OnFailure));
    a.t(SmInput::Cmd(ServiceOp::Start));
    a.t(SmInput::SubProc(SubProcMO::Started(started("start.0"))));

    let actions = a.t(SmInput::SubProc(SubProcMO::Exited(exited(
        "start.0",
        false,
        Some(1),
    ))));
    assert!(matches!(
        actions.as_slice(),
        [SmOutput::ScheduleTimer {
            kind: TimerKind::Restart,
            ..
        }]
    ));
}

#[test]
fn stop_terminates_main() {
    let mut a = Sm::new(test_unit(RestartPolicy::No));
    a.t(SmInput::Cmd(ServiceOp::Start));
    a.t(SmInput::SubProc(SubProcMO::Started(started("start.0"))));

    let actions = a.t(SmInput::Cmd(ServiceOp::Stop));
    assert!(matches!(
        actions.as_slice(),
        [
            SmOutput::ScheduleTimer { kind: TimerKind::Stop, .. },
            SmOutput::SubProc {
                name,
                cmd: SubProcMI::Term
            },
            SmOutput::DeferCmd
        ] if name == &sub("start.0")
    ));

    let actions = a.t(SmInput::SubProc(SubProcMO::Exited(exited(
        "start.0", false, None,
    ))));
    assert!(matches!(
        actions.as_slice(),
        [
            SmOutput::CancelTimer(TimerKind::Stop),
            SmOutput::ReplyOp(Ok(())),
            SmOutput::RequestExit { .. }
        ]
    ));
}

#[test]
fn stop_runs_exec_stop_before_terminate() {
    let mut conf = test_unit(RestartPolicy::No);
    conf.service.exec_stop = vec![vec!["true".to_string()]];
    let mut a = Sm::new(conf);
    a.t(SmInput::Cmd(ServiceOp::Start));
    a.t(SmInput::SubProc(SubProcMO::Started(started("start.0"))));

    let actions = a.t(SmInput::Cmd(ServiceOp::Stop));
    assert!(matches!(
        actions.as_slice(),
        [
            SmOutput::ScheduleTimer { kind: TimerKind::Stop, .. },
            SmOutput::SpawnSubProc(SpawnSpec { name, .. }),
            SmOutput::DeferCmd
        ] if name == &sub("stop.0")
    ));

    let actions = a.t(SmInput::SubProc(SubProcMO::Exited(exited(
        "stop.0",
        true,
        Some(0),
    ))));
    assert!(matches!(
        actions.as_slice(),
        [SmOutput::SubProc {
            name,
            cmd: SubProcMI::Term
        }] if name == &sub("start.0")
    ));

    let actions = a.t(SmInput::SubProc(SubProcMO::Exited(exited(
        "start.0", false, None,
    ))));
    assert!(matches!(
        actions.as_slice(),
        [
            SmOutput::CancelTimer(TimerKind::Stop),
            SmOutput::ReplyOp(Ok(())),
            SmOutput::RequestExit { .. }
        ]
    ));
}

#[test]
fn oneshot_runs_multiple_exec_start() {
    let mut conf = test_unit(RestartPolicy::No);
    conf.service.service_type = ServiceType::Oneshot;
    conf.service.exec_start = vec![vec!["true".to_string()], vec!["true".to_string()]];
    let mut a = Sm::new(conf);

    let actions = a.t(SmInput::Cmd(ServiceOp::Start));
    assert!(matches!(
        actions.as_slice(),
        [
            SmOutput::ScheduleTimer { kind: TimerKind::Start, .. },
            SmOutput::SpawnSubProc(SpawnSpec { name, .. }),
            SmOutput::DeferCmd
        ] if name == &sub("start.0")
    ));

    let actions = a.t(SmInput::SubProc(SubProcMO::Started(started("start.0"))));
    assert!(actions.is_empty());

    let actions = a.t(SmInput::SubProc(SubProcMO::Exited(exited(
        "start.0",
        true,
        Some(0),
    ))));
    assert!(matches!(
        actions.as_slice(),
        [SmOutput::SpawnSubProc(SpawnSpec { name, .. })] if name == &sub("start.1")
    ));

    a.t(SmInput::SubProc(SubProcMO::Started(started("start.1"))));

    let actions = a.t(SmInput::SubProc(SubProcMO::Exited(exited(
        "start.1",
        true,
        Some(0),
    ))));
    assert!(matches!(
        actions.as_slice(),
        [
            SmOutput::CancelTimer(TimerKind::Start),
            SmOutput::ReplyOp(Ok(())),
            SmOutput::RequestExit { .. }
        ]
    ));
}

#[test]
fn reload_runs_multiple_exec_reload() {
    let mut conf = test_unit(RestartPolicy::No);
    conf.service.exec_reload = vec![vec!["true".to_string()], vec!["true".to_string()]];
    let mut a = Sm::new(conf);
    a.t(SmInput::Cmd(ServiceOp::Start));
    a.t(SmInput::SubProc(SubProcMO::Started(started("start.0"))));

    let actions = a.t(SmInput::Cmd(ServiceOp::Reload));
    assert!(matches!(
        actions.as_slice(),
        [
            SmOutput::ScheduleTimer { kind: TimerKind::Start, .. },
            SmOutput::SpawnSubProc(SpawnSpec { name, .. }),
            SmOutput::DeferCmd
        ] if name == &sub("reload.0")
    ));

    let actions = a.t(SmInput::SubProc(SubProcMO::Exited(exited(
        "reload.0",
        true,
        Some(0),
    ))));
    assert!(matches!(
        actions.as_slice(),
        [SmOutput::SpawnSubProc(SpawnSpec { name, .. })] if name == &sub("reload.1")
    ));

    let actions = a.t(SmInput::SubProc(SubProcMO::Exited(exited(
        "reload.1",
        true,
        Some(0),
    ))));
    assert!(matches!(
        actions.as_slice(),
        [
            SmOutput::CancelTimer(TimerKind::Start),
            SmOutput::ReplyOp(Ok(()))
        ]
    ));
}

#[test]
fn duplicate_start_is_rejected() {
    let mut a = Sm::new(test_unit(RestartPolicy::No));
    let actions = a.t(SmInput::Cmd(ServiceOp::Start));
    assert!(matches!(
        actions.as_slice(),
        [
            SmOutput::SpawnSubProc(SpawnSpec { name, .. }),
            SmOutput::DeferCmd
        ] if name == &sub("start.0")
    ));

    // 正在 start 时再次 start: 立即返回错误
    let actions = a.t(SmInput::Cmd(ServiceOp::Start));
    assert!(matches!(actions.as_slice(), [SmOutput::ReplyCmd(Err(_))]));

    // 首次 start 仍然完成
    let actions = a.t(SmInput::SubProc(SubProcMO::Started(started("start.0"))));
    assert!(matches!(actions.as_slice(), [SmOutput::ReplyOp(Ok(()))]));
}

#[test]
fn stop_preempts_start() {
    let mut a = Sm::new(test_unit(RestartPolicy::No));
    a.t(SmInput::Cmd(ServiceOp::Start));

    // start.0 尚未回报 Started, stop 直接中断启动
    let actions = a.t(SmInput::Cmd(ServiceOp::Stop));
    assert!(matches!(
        actions.as_slice(),
        [
            SmOutput::ReplyPending(Err(_)),
            SmOutput::ScheduleTimer { kind: TimerKind::Stop, .. },
            SmOutput::SubProc {
                name,
                cmd: SubProcMI::Term
            },
            SmOutput::DeferCmd
        ] if name == &sub("start.0")
    ));

    // 迟到的 Started 仍然被终止
    let actions = a.t(SmInput::SubProc(SubProcMO::Started(started("start.0"))));
    assert!(matches!(
        actions.as_slice(),
        [SmOutput::SubProc {
            name,
            cmd: SubProcMI::Term
        }] if name == &sub("start.0")
    ));

    let actions = a.t(SmInput::SubProc(SubProcMO::Exited(exited(
        "start.0", false, None,
    ))));
    assert!(matches!(
        actions.as_slice(),
        [
            SmOutput::CancelTimer(TimerKind::Stop),
            SmOutput::ReplyOp(Ok(())),
            SmOutput::RequestExit { .. }
        ]
    ));
}

#[test]
fn restart_preempts_start() {
    let mut a = Sm::new(test_unit(RestartPolicy::No));
    a.t(SmInput::Cmd(ServiceOp::Start));

    let actions = a.t(SmInput::Cmd(ServiceOp::Restart));
    assert!(matches!(
        actions.as_slice(),
        [
            SmOutput::ReplyPending(Err(_)),
            SmOutput::ScheduleTimer { kind: TimerKind::Stop, .. },
            SmOutput::SubProc {
                name,
                cmd: SubProcMI::Term
            },
            SmOutput::DeferCmd
        ] if name == &sub("start.0")
    ));

    // 停止完成后自动重新启动, restart 命令继续等待启动完成
    let actions = a.t(SmInput::SubProc(SubProcMO::Started(started("start.0"))));
    assert!(matches!(
        actions.as_slice(),
        [SmOutput::SubProc {
            name,
            cmd: SubProcMI::Term
        }] if name == &sub("start.0")
    ));

    let actions = a.t(SmInput::SubProc(SubProcMO::Exited(exited(
        "start.0", false, None,
    ))));
    assert!(matches!(
        actions.as_slice(),
        [
            SmOutput::CancelTimer(TimerKind::Stop),
            SmOutput::SpawnSubProc(SpawnSpec { name, .. })
        ] if name == &sub("start.0")
    ));

    let actions = a.t(SmInput::SubProc(SubProcMO::Started(started("start.0"))));
    assert!(matches!(actions.as_slice(), [SmOutput::ReplyOp(Ok(()))]));
}

#[test]
fn kill_preempts_stop() {
    let mut a = Sm::new(test_unit(RestartPolicy::No));
    a.t(SmInput::Cmd(ServiceOp::Start));
    a.t(SmInput::SubProc(SubProcMO::Started(started("start.0"))));
    a.t(SmInput::Cmd(ServiceOp::Stop));

    let actions = a.t(SmInput::Cmd(ServiceOp::Kill));
    assert!(matches!(
        actions.as_slice(),
        [
            SmOutput::ReplyPending(Err(_)),
            SmOutput::SubProc {
                name,
                cmd: SubProcMI::Kill
            },
            SmOutput::DeferCmd
        ] if name == &sub("start.0")
    ));

    let actions = a.t(SmInput::SubProc(SubProcMO::Exited(exited(
        "start.0", false, None,
    ))));
    assert!(matches!(
        actions.as_slice(),
        [
            SmOutput::CancelTimer(TimerKind::Stop),
            SmOutput::ReplyOp(Ok(())),
            SmOutput::RequestExit { .. }
        ]
    ));
}

#[test]
fn low_priority_is_rejected_while_stopping() {
    let mut a = Sm::new(test_unit(RestartPolicy::No));
    a.t(SmInput::Cmd(ServiceOp::Start));
    a.t(SmInput::SubProc(SubProcMO::Started(started("start.0"))));
    a.t(SmInput::Cmd(ServiceOp::Stop));

    let actions = a.t(SmInput::Cmd(ServiceOp::Start));
    assert!(matches!(actions.as_slice(), [SmOutput::ReplyCmd(Err(_))]));
}

#[test]
fn reload_rejected_during_start() {
    let mut conf = test_unit(RestartPolicy::No);
    conf.service.service_type = ServiceType::Oneshot;
    conf.service.exec_reload = vec![vec!["true".to_string()]];
    let mut a = Sm::new(conf);
    a.t(SmInput::Cmd(ServiceOp::Start));
    a.t(SmInput::SubProc(SubProcMO::Started(started("start.0"))));

    let actions = a.t(SmInput::Cmd(ServiceOp::Reload));
    assert!(matches!(actions.as_slice(), [SmOutput::ReplyCmd(Err(_))]));
}

#[test]
fn stop_preempts_reload() {
    let mut conf = test_unit(RestartPolicy::No);
    conf.service.exec_reload = vec![vec!["true".to_string()]];
    let mut a = Sm::new(conf);
    a.t(SmInput::Cmd(ServiceOp::Start));
    a.t(SmInput::SubProc(SubProcMO::Started(started("start.0"))));
    a.t(SmInput::Cmd(ServiceOp::Reload));

    // reload.0 尚未回报 Started, stop 中断 reload 并进入停止流程
    let actions = a.t(SmInput::Cmd(ServiceOp::Stop));
    assert!(matches!(
        actions.as_slice(),
        [
            SmOutput::ReplyPending(Err(_)),
            SmOutput::CancelTimer(TimerKind::Start),
            SmOutput::SubProc {
                name,
                cmd: SubProcMI::Kill
            },
            SmOutput::ScheduleTimer { kind: TimerKind::Stop, .. },
            SmOutput::SubProc {
                name: main,
                cmd: SubProcMI::Term
            },
            SmOutput::DeferCmd
        ] if name == &sub("reload.0") && main == &sub("start.0")
    ));

    // 迟到的 reload Started 被忽略并强制终止
    let actions = a.t(SmInput::SubProc(SubProcMO::Started(started("reload.0"))));
    assert!(matches!(
        actions.as_slice(),
        [SmOutput::SubProc {
            name,
            cmd: SubProcMI::Kill
        }] if name == &sub("reload.0")
    ));

    // reload 进程退出不会影响停止流程
    let actions = a.t(SmInput::SubProc(SubProcMO::Exited(exited(
        "reload.0", false, None,
    ))));
    assert!(actions.is_empty());

    let actions = a.t(SmInput::SubProc(SubProcMO::Exited(exited(
        "start.0", false, None,
    ))));
    assert!(matches!(
        actions.as_slice(),
        [
            SmOutput::CancelTimer(TimerKind::Stop),
            SmOutput::ReplyOp(Ok(())),
            SmOutput::RequestExit { .. }
        ]
    ));
}

#[test]
fn stop_timeout_kills_main() {
    let mut a = Sm::new(test_unit(RestartPolicy::No));
    a.t(SmInput::Cmd(ServiceOp::Start));
    a.t(SmInput::SubProc(SubProcMO::Started(started("start.0"))));
    a.t(SmInput::Cmd(ServiceOp::Stop));

    let actions = a.t(SmInput::Timer(TimerKind::Stop));
    assert!(matches!(
        actions.as_slice(),
        [SmOutput::SubProc {
            name,
            cmd: SubProcMI::Kill
        }] if name == &sub("start.0")
    ));

    let actions = a.t(SmInput::SubProc(SubProcMO::Exited(exited(
        "start.0", false, None,
    ))));
    assert!(matches!(
        actions.as_slice(),
        [SmOutput::ReplyOp(Ok(())), SmOutput::RequestExit { .. }]
    ));
}

/// 用 `QueryStatus` 读取当前 active / sub 状态
fn query(a: &Sm) -> (UnitSta, ServiceSta) {
    let mut a = a.clone();
    let actions = a.t(SmInput::QueryStatus);
    match actions.as_slice() {
        [SmOutput::ReplyStatus(info)] => (info.active, info.sub),
        other => panic!("unexpected query actions: {:?}", other),
    }
}

#[test]
fn natural_exit_runs_exec_stop() {
    let mut conf = test_unit(RestartPolicy::No);
    conf.service.exec_stop = vec![vec!["true".to_string()]];
    let mut a = Sm::new(conf);
    a.t(SmInput::Cmd(ServiceOp::Start));
    a.t(SmInput::SubProc(SubProcMO::Started(started("start.0"))));

    // 主进程正常退出: 与 systemd 一致, 先进入停止阶段执行 ExecStop
    let actions = a.t(SmInput::SubProc(SubProcMO::Exited(exited(
        "start.0",
        true,
        Some(0),
    ))));
    assert!(matches!(
        actions.as_slice(),
        [
            SmOutput::ScheduleTimer { kind: TimerKind::Stop, .. },
            SmOutput::SpawnSubProc(SpawnSpec { name, .. })
        ] if name == &sub("stop.0")
    ));
    assert_eq!(
        query(&a),
        (
            crate::sysu::UnitSta::Deactivating,
            crate::sysu::ServiceSta::Stop
        )
    );

    // ExecStop 结束 -> dead, 不自动重启
    let actions = a.t(SmInput::SubProc(SubProcMO::Exited(exited(
        "stop.0",
        true,
        Some(0),
    ))));
    assert!(matches!(
        actions.as_slice(),
        [
            SmOutput::CancelTimer(TimerKind::Stop),
            SmOutput::RequestExit { status }
        ] if !status.failed
    ));
}

#[test]
fn oneshot_success_runs_exec_stop() {
    let mut conf = test_unit(RestartPolicy::No);
    conf.service.service_type = ServiceType::Oneshot;
    conf.service.exec_stop = vec![vec!["true".to_string()]];
    let mut a = Sm::new(conf);
    a.t(SmInput::Cmd(ServiceOp::Start));
    a.t(SmInput::SubProc(SubProcMO::Started(started("start.0"))));

    // ExecStart 成功结束: 先执行 ExecStop, start 命令继续等待
    let actions = a.t(SmInput::SubProc(SubProcMO::Exited(exited(
        "start.0",
        true,
        Some(0),
    ))));
    assert!(matches!(
        actions.as_slice(),
        [
            SmOutput::CancelTimer(TimerKind::Start),
            SmOutput::ScheduleTimer { kind: TimerKind::Stop, .. },
            SmOutput::SpawnSubProc(SpawnSpec { name, .. })
        ] if name == &sub("stop.0")
    ));

    let actions = a.t(SmInput::SubProc(SubProcMO::Exited(exited(
        "stop.0",
        true,
        Some(0),
    ))));
    assert!(matches!(
        actions.as_slice(),
        [
            SmOutput::CancelTimer(TimerKind::Stop),
            SmOutput::ReplyOp(Ok(())),
            SmOutput::RequestExit { status }
        ] if !status.failed
    ));
}

#[test]
fn natural_exit_failure_skips_exec_stop() {
    let mut conf = test_unit(RestartPolicy::No);
    conf.service.exec_stop = vec![vec!["true".to_string()]];
    let mut a = Sm::new(conf);
    a.t(SmInput::Cmd(ServiceOp::Start));
    a.t(SmInput::SubProc(SubProcMO::Started(started("start.0"))));

    // 异常退出: systemd 不执行 ExecStop, 直接 failed
    let actions = a.t(SmInput::SubProc(SubProcMO::Exited(exited(
        "start.0",
        false,
        Some(1),
    ))));
    assert!(matches!(
        actions.as_slice(),
        [SmOutput::RequestExit { status }] if status.failed
    ));
}

#[test]
fn remain_after_exit_not_restarted() {
    let mut conf = test_unit(RestartPolicy::Always);
    conf.service.remain_after_exit = true;
    let mut a = Sm::new(conf);
    a.t(SmInput::Cmd(ServiceOp::Start));
    a.t(SmInput::SubProc(SubProcMO::Started(started("start.0"))));

    // 保持 active (exited): 与 systemd 一致, 不因 Restart=always 自动重启
    let actions = a.t(SmInput::SubProc(SubProcMO::Exited(exited(
        "start.0",
        true,
        Some(0),
    ))));
    assert!(actions.is_empty());
    assert_eq!(
        query(&a),
        (
            crate::sysu::UnitSta::Active,
            crate::sysu::ServiceSta::Exited
        )
    );
}

#[test]
fn stop_during_start_skips_exec_stop() {
    let mut conf = test_unit(RestartPolicy::No);
    conf.service.service_type = ServiceType::Oneshot;
    conf.service.exec_stop = vec![vec!["true".to_string()]];
    let mut a = Sm::new(conf);
    a.t(SmInput::Cmd(ServiceOp::Start));
    a.t(SmInput::SubProc(SubProcMO::Started(started("start.0"))));

    // 启动未完成: systemd 直接进入 kill 模式, 不执行 ExecStop
    let actions = a.t(SmInput::Cmd(ServiceOp::Stop));
    assert!(matches!(
        actions.as_slice(),
        [
            SmOutput::ReplyPending(Err(_)),
            SmOutput::CancelTimer(TimerKind::Start),
            SmOutput::ScheduleTimer { kind: TimerKind::Stop, .. },
            SmOutput::SubProc {
                name,
                cmd: SubProcMI::Term
            },
            SmOutput::DeferCmd
        ] if name == &sub("start.0")
    ));

    let actions = a.t(SmInput::SubProc(SubProcMO::Exited(exited(
        "start.0", false, None,
    ))));
    assert!(matches!(
        actions.as_slice(),
        [
            SmOutput::CancelTimer(TimerKind::Stop),
            SmOutput::ReplyOp(Ok(())),
            SmOutput::RequestExit { .. }
        ]
    ));
}

#[test]
fn exec_stop_failure_marks_failed() {
    let mut conf = test_unit(RestartPolicy::No);
    conf.service.exec_stop = vec![vec!["true".to_string()], vec!["true".to_string()]];
    let mut a = Sm::new(conf);
    a.t(SmInput::Cmd(ServiceOp::Start));
    a.t(SmInput::SubProc(SubProcMO::Started(started("start.0"))));
    let actions = a.t(SmInput::Cmd(ServiceOp::Stop));
    assert!(matches!(
        actions.as_slice(),
        [
            SmOutput::ScheduleTimer { kind: TimerKind::Stop, .. },
            SmOutput::SpawnSubProc(SpawnSpec { name, .. }),
            SmOutput::DeferCmd
        ] if name == &sub("stop.0")
    ));

    // ExecStop 失败: 跳过剩余 ExecStop, 直接终止主进程
    let actions = a.t(SmInput::SubProc(SubProcMO::Exited(exited(
        "stop.0",
        false,
        Some(1),
    ))));
    assert!(matches!(
        actions.as_slice(),
        [SmOutput::SubProc {
            name,
            cmd: SubProcMI::Term
        }] if name == &sub("start.0")
    ));

    // 停止结果记为 failed
    let actions = a.t(SmInput::SubProc(SubProcMO::Exited(exited(
        "start.0", false, None,
    ))));
    assert!(matches!(
        actions.as_slice(),
        [
            SmOutput::CancelTimer(TimerKind::Stop),
            SmOutput::ReplyOp(Ok(())),
            SmOutput::RequestExit { status }
        ] if status.failed
    ));
}

#[test]
fn stop_timeout_marks_failed() {
    let mut a = Sm::new(test_unit(RestartPolicy::No));
    a.t(SmInput::Cmd(ServiceOp::Start));
    a.t(SmInput::SubProc(SubProcMO::Started(started("start.0"))));
    a.t(SmInput::Cmd(ServiceOp::Stop));
    a.t(SmInput::Timer(TimerKind::Stop));

    let actions = a.t(SmInput::SubProc(SubProcMO::Exited(exited(
        "start.0", false, None,
    ))));
    assert!(matches!(
        actions.as_slice(),
        [
            SmOutput::ReplyOp(Ok(())),
            SmOutput::RequestExit { status }
        ] if status.failed
    ));
}

#[test]
fn start_limit_hit_sets_failed() {
    let mut conf = test_unit(RestartPolicy::Always);
    conf.start_limit_interval_sec = 60;
    conf.start_limit_burst = 2;
    let mut a = Sm::new(conf);
    a.t(SmInput::Cmd(ServiceOp::Start));
    a.t(SmInput::SubProc(SubProcMO::Started(started("start.0"))));

    // 正常退出 -> 自动重启排队 (记第 2 次启动尝试)
    let actions = a.t(SmInput::SubProc(SubProcMO::Exited(exited(
        "start.0",
        true,
        Some(0),
    ))));
    assert!(matches!(
        actions.as_slice(),
        [SmOutput::ScheduleTimer {
            kind: TimerKind::Restart,
            ..
        }]
    ));

    // 排队期间手动 start: 命中限流, 单元进入 failed
    let actions = a.t(SmInput::Cmd(ServiceOp::Start));
    assert!(matches!(
        actions.as_slice(),
        [
            SmOutput::ReplyCmd(Err(_)),
            SmOutput::CancelTimer(TimerKind::Restart),
            SmOutput::RequestExit { status }
        ] if status.failed
    ));
}

#[test]
fn spawn_failure_follows_restart_policy() {
    let mut a = Sm::new(test_unit(RestartPolicy::OnFailure));
    a.t(SmInput::Cmd(ServiceOp::Start));

    // 进程无法启动: 与 systemd 一致, 按失败处理并遵守 Restart
    let actions = a.t(SmInput::SubProcSpawnFailed {
        name: sub("start.0"),
        err: SysdError::Failed("boom".to_string()),
    });
    assert!(matches!(
        actions.as_slice(),
        [
            SmOutput::ReplyOp(Err(_)),
            SmOutput::ScheduleTimer {
                kind: TimerKind::Restart,
                ..
            }
        ]
    ));
}

#[test]
fn reload_preempted_by_stop_runs_exec_stop() {
    let mut conf = test_unit(RestartPolicy::No);
    conf.service.remain_after_exit = true;
    conf.service.exec_stop = vec![vec!["true".to_string()]];
    conf.service.exec_reload = vec![vec!["true".to_string()]];
    let mut a = Sm::new(conf);
    a.t(SmInput::Cmd(ServiceOp::Start));
    a.t(SmInput::SubProc(SubProcMO::Started(started("start.0"))));
    a.t(SmInput::SubProc(SubProcMO::Exited(exited(
        "start.0",
        true,
        Some(0),
    ))));

    let actions = a.t(SmInput::Cmd(ServiceOp::Reload));
    assert!(matches!(
        actions.as_slice(),
        [
            SmOutput::ScheduleTimer { kind: TimerKind::Start, .. },
            SmOutput::SpawnSubProc(SpawnSpec { name, .. }),
            SmOutput::DeferCmd
        ] if name == &sub("reload.0")
    ));
    a.t(SmInput::SubProc(SubProcMO::Started(started("reload.0"))));

    // reload 被 stop 中断: 终止 reload 进程, 恢复 reload 前的状态 (exited), 并执行 ExecStop
    let actions = a.t(SmInput::Cmd(ServiceOp::Stop));
    assert!(matches!(
        actions.as_slice(),
        [
            SmOutput::ReplyPending(Err(_)),
            SmOutput::CancelTimer(TimerKind::Start),
            SmOutput::SubProc {
                name,
                cmd: SubProcMI::Kill
            },
            SmOutput::ScheduleTimer { kind: TimerKind::Stop, .. },
            SmOutput::SpawnSubProc(SpawnSpec { name: stop, .. }),
            SmOutput::DeferCmd
        ] if name == &sub("reload.0") && stop == &sub("stop.0")
    ));
}

#[test]
fn try_restart_during_reload() {
    let mut conf = test_unit(RestartPolicy::No);
    conf.service.exec_reload = vec![vec!["true".to_string()]];
    let mut a = Sm::new(conf);
    a.t(SmInput::Cmd(ServiceOp::Start));
    a.t(SmInput::SubProc(SubProcMO::Started(started("start.0"))));
    a.t(SmInput::Cmd(ServiceOp::Reload));
    a.t(SmInput::SubProc(SubProcMO::Started(started("reload.0"))));

    // reload 期间单元仍算 active: try-restart 会真的重启
    let actions = a.t(SmInput::Cmd(ServiceOp::TryRestart));
    assert!(matches!(
        actions.as_slice(),
        [
            SmOutput::ReplyPending(Err(_)),
            SmOutput::CancelTimer(TimerKind::Start),
            SmOutput::SubProc {
                name,
                cmd: SubProcMI::Kill
            },
            SmOutput::ScheduleTimer { kind: TimerKind::Stop, .. },
            SmOutput::SubProc {
                name: main,
                cmd: SubProcMI::Term
            },
            SmOutput::DeferCmd
        ] if name == &sub("reload.0") && main == &sub("start.0")
    ));
}

#[test]
fn command_after_exit_is_rejected() {
    let mut a = Sm::new(test_unit(RestartPolicy::No));
    a.t(SmInput::Cmd(ServiceOp::Start));
    a.t(SmInput::SubProc(SubProcMO::Started(started("start.0"))));
    let actions = a.t(SmInput::SubProc(SubProcMO::Exited(exited(
        "start.0",
        true,
        Some(0),
    ))));
    assert!(matches!(actions.as_slice(), [SmOutput::RequestExit { .. }]));

    // 已请求退出: 有副作用的命令被拒绝, 不再 spawn 进程
    let actions = a.t(SmInput::Cmd(ServiceOp::Start));
    assert!(matches!(actions.as_slice(), [SmOutput::ReplyCmd(Err(_))]));
    let actions = a.t(SmInput::Cmd(ServiceOp::Stop));
    assert!(matches!(actions.as_slice(), [SmOutput::ReplyCmd(Ok(()))]));
}

#[test]
fn stop_during_natural_exit_is_adopted() {
    let mut conf = test_unit(RestartPolicy::Always);
    conf.service.exec_stop = vec![vec!["true".to_string()]];
    let mut a = Sm::new(conf);
    a.t(SmInput::Cmd(ServiceOp::Start));
    a.t(SmInput::SubProc(SubProcMO::Started(started("start.0"))));
    a.t(SmInput::SubProc(SubProcMO::Exited(exited(
        "start.0",
        true,
        Some(0),
    ))));

    // 自然退出的停止阶段中, start 被拒绝
    let actions = a.t(SmInput::Cmd(ServiceOp::Start));
    assert!(matches!(actions.as_slice(), [SmOutput::ReplyCmd(Err(_))]));

    // stop 接管当前停止流程, 不再自动重启
    let actions = a.t(SmInput::Cmd(ServiceOp::Stop));
    assert!(matches!(actions.as_slice(), [SmOutput::DeferCmd]));
    let actions = a.t(SmInput::SubProc(SubProcMO::Exited(exited(
        "stop.0",
        true,
        Some(0),
    ))));
    assert!(matches!(
        actions.as_slice(),
        [
            SmOutput::CancelTimer(TimerKind::Stop),
            SmOutput::ReplyOp(Ok(())),
            SmOutput::RequestExit { status }
        ] if !status.failed
    ));
}

#[test]
fn natural_exit_with_restart_runs_exec_stop_first() {
    let mut conf = test_unit(RestartPolicy::Always);
    conf.service.exec_stop = vec![vec!["true".to_string()]];
    let mut a = Sm::new(conf);
    a.t(SmInput::Cmd(ServiceOp::Start));
    a.t(SmInput::SubProc(SubProcMO::Started(started("start.0"))));

    // 与 systemd 一致: 自动重启前先执行 ExecStop
    let actions = a.t(SmInput::SubProc(SubProcMO::Exited(exited(
        "start.0",
        true,
        Some(0),
    ))));
    assert!(matches!(
        actions.as_slice(),
        [
            SmOutput::ScheduleTimer { kind: TimerKind::Stop, .. },
            SmOutput::SpawnSubProc(SpawnSpec { name, .. })
        ] if name == &sub("stop.0")
    ));

    // ExecStop 完成 -> 排队自动重启
    let actions = a.t(SmInput::SubProc(SubProcMO::Exited(exited(
        "stop.0",
        true,
        Some(0),
    ))));
    assert!(matches!(
        actions.as_slice(),
        [
            SmOutput::CancelTimer(TimerKind::Stop),
            SmOutput::ScheduleTimer {
                kind: TimerKind::Restart,
                ..
            }
        ]
    ));
}

#[test]
fn spawn_spec_contains_process_options() {
    let mut conf = test_unit(RestartPolicy::No);
    conf.service.working_directory = Some("/tmp".to_string());
    conf.service.environment = vec![("K".to_string(), "V".to_string())];
    conf.win.create_no_window = true;
    let mut a = Sm::new(conf);

    let actions = a.t(SmInput::Cmd(ServiceOp::Start));
    match actions.as_slice() {
        [SmOutput::SpawnSubProc(spec), SmOutput::DeferCmd] => {
            assert_eq!(spec.name, sub("start.0"));
            assert_eq!(spec.cwd.as_deref(), Some(std::path::Path::new("/tmp")));
            assert_eq!(spec.env, [("K".to_string(), "V".to_string())]);
            assert!(spec.create_no_window);
        }
        other => panic!("unexpected start actions: {:?}", other),
    }
}

#[test]
fn wait_failed_marks_service_failed() {
    let mut a = Sm::new(test_unit(RestartPolicy::No));
    a.t(SmInput::Cmd(ServiceOp::Start));
    a.t(SmInput::SubProc(SubProcMO::Started(started("start.0"))));

    let mut info = started("start.0");
    info.end_at = Some(1);
    let actions = a.t(SmInput::SubProc(SubProcMO::WaitFailed {
        info,
        err: SysdError::Failed("wait failed".to_string()),
    }));
    assert!(matches!(
        actions.as_slice(),
        [SmOutput::RequestExit { status }]
            if status.failed && status.exit_status.is_none()
    ));
}
