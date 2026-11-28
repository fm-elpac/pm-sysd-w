//! UnitD 状态机分支测试.

use crate::{
    conf::Conf,
    jsonl::{SdReq, SdReqUnit, SdReqUnitOp, SdReqUnitd, SdReqUnitdRO, SdRes, SdResErr},
    sysd::{SysdError, TARGET_DEFAULT, reload::ReloadR, test_util::service_unit},
    sysu::DaemonSta,
};

use super::super::unit_s::{UnitS, UnitSME};
use super::{PendingWrite, Sm, SmInput, SmOutput};

fn empty_sm() -> Sm {
    Sm::new(UnitS::new(Vec::new(), UnitSME::default()), String::new())
}

/// 构造非 ServiceRestart 来源的请求
fn sd_req(req: SdReq) -> SmInput {
    SmInput::SdReq {
        req,
        from_restart: None,
    }
}

#[test]
fn self_serial_ops_wait_while_busy() {
    let mut sm = empty_sm();

    // 第一次 daemon-reload 立即开始 (进入 busy).
    let actions = sm.t(sd_req(SdReq::UnitD(SdReqUnitd::DaemonReload)));
    assert!(matches!(actions.as_slice(), [SmOutput::Reload(..)]));
    assert!(sm.is_busy());

    // busy 时, 自身串行操作返回 Wait, 不修改状态.
    let actions = sm.t(sd_req(SdReq::UnitD(SdReqUnitd::DaemonReload)));
    assert!(matches!(actions.as_slice(), [SmOutput::Wait]));

    let actions = sm.t(sd_req(SdReq::Unit(SdReqUnit {
        name: "t.service".to_string(),
        op: SdReqUnitOp::Enable { now: false },
    })));
    assert!(matches!(actions.as_slice(), [SmOutput::Wait]));

    // 转发 ServiceD 的操作不受 busy 限制, 直接转发.
    let actions = sm.t(sd_req(SdReq::Unit(SdReqUnit {
        name: "t.service".to_string(),
        op: SdReqUnitOp::Start,
    })));
    assert!(matches!(actions.as_slice(), [SmOutput::SendService(..)]));
}

#[test]
fn start_from_restart_keeps_generation() {
    let units = UnitS::new(vec![service_unit("t.service")], UnitSME::default());
    let mut sm = Sm::new(units, String::new());

    let actions = sm.t(SmInput::SdReq {
        req: SdReq::Unit(SdReqUnit {
            name: "t.service".to_string(),
            op: SdReqUnitOp::Start,
        }),
        from_restart: Some(42),
    });
    match actions.as_slice() {
        [SmOutput::SendService(cmd)] => {
            assert_eq!(cmd.name, "t.service");
            assert_eq!(cmd.from_restart, Some(42));
        }
        other => panic!("unexpected actions: {:?}", other),
    }
}

#[test]
fn write_db_failure_keeps_memory_state() {
    let mut unit = service_unit("t.service");
    unit.install.wanted_by = vec![TARGET_DEFAULT.to_string()];
    let units = UnitS::new(vec![unit], UnitSME::default());
    let mut sm = Sm::new(units, String::new());

    let out = sm.t(sd_req(SdReq::Unit(SdReqUnit {
        name: "t.service".to_string(),
        op: SdReqUnitOp::Enable { now: false },
    })));
    assert!(matches!(out.as_slice(), [SmOutput::WriteDb(..)]));
    assert!(sm.units.enabled("t.service"));

    // 写库失败只回复错误, 预期不回滚已经修改的内存状态
    let out = sm.t(SmInput::WriteDbDone(
        Err(SysdError::failed("db failed")),
        PendingWrite::Enable {
            name: "t.service".to_string(),
            now: false,
        },
    ));
    assert!(
        matches!(out.first(), Some(SmOutput::Reply(SdRes::Err(_)))),
        "unexpected actions: {:?}",
        out
    );
    assert!(sm.units.enabled("t.service"));
}

#[test]
fn immediate_self_serial_op_emits_idle() {
    let mut sm = empty_sm();

    let actions = sm.t(sd_req(SdReq::UnitD(SdReqUnitd::SetDefault {
        target: TARGET_DEFAULT.to_string(),
    })));
    assert!(
        matches!(
            actions.as_slice(),
            [SmOutput::Reply(SdRes::Ok(None)), SmOutput::Idle]
        ),
        "unexpected actions: {:?}",
        actions
    );
    assert!(!sm.is_busy());
}

#[test]
fn async_self_serial_op_completion_emits_idle() {
    let mut sm = empty_sm();

    let actions = sm.t(sd_req(SdReq::UnitD(SdReqUnitd::DaemonReload)));
    assert!(matches!(actions.as_slice(), [SmOutput::Reload(..)]));
    assert!(sm.is_busy());

    let load = ReloadR {
        conf: Conf {
            units: Vec::new(),
            db_path: String::new(),
            db_log_path: String::new(),
            db_log_no_index: false,
            log_file_dir: None,
            log_file_byte: crate::conf::DEFAULT_SYSD_LOG_FILE_BYTE,
            log_total_byte: crate::conf::DEFAULT_SYSD_LOG_TOTAL_BYTE,
            log_clean_interval: crate::conf::DEFAULT_SYSD_LOG_CLEAN_M,
            log_clean_size_interval: crate::conf::DEFAULT_SYSD_LOG_CLEAN_SIZE_S,
            log_retention: crate::conf::DEFAULT_SYSD_LOG_RETENTION_M,
            log_rate_limit_interval_sec: crate::conf::DEFAULT_SYSD_LOG_RATE_LIMIT_INTERVAL_S,
            log_rate_limit_burst: crate::conf::DEFAULT_SYSD_LOG_RATE_LIMIT_BURST_N,
            timeout_stop: std::time::Duration::from_secs(
                crate::conf::DEFAULT_SYSD_TIMEOUT_STOP_S.into(),
            ),
            log_ro_query_timeout: std::time::Duration::from_millis(
                crate::conf::DEFAULT_SYSD_LOG_RO_QUERY_TIMEOUT_MS,
            ),
            warnings: Vec::new(),
        },
        me: UnitSME::default(),
    };
    let actions = sm.t(SmInput::ReloadOk(Box::new(load)));
    assert!(!sm.is_busy());
    assert!(
        matches!(actions.last(), Some(SmOutput::Idle)),
        "expected Idle as last action: {:?}",
        actions
    );
}

#[test]
fn system_state_queries_while_running_and_stops_while_exiting() {
    let mut sm = empty_sm();

    let req = SdReq::UnitdRO(SdReqUnitdRO::SystemState);
    let actions = sm.t(sd_req(req.clone()));
    assert!(
        matches!(actions.as_slice(), [SmOutput::QueryService(..)]),
        "unexpected actions: {:?}",
        actions
    );

    let actions = sm.t(SmInput::Exit);
    assert!(matches!(actions.as_slice(), [SmOutput::ExitService]));

    let actions = sm.t(sd_req(req));
    assert!(
        matches!(
            actions.as_slice(),
            [SmOutput::Reply(SdRes::SystemState(DaemonSta::Stopping))]
        ),
        "unexpected actions: {:?}",
        actions
    );
}

#[test]
fn exiting_rejects_self_serial_ops() {
    let mut sm = empty_sm();

    let actions = sm.t(SmInput::Exit);
    assert!(matches!(actions.as_slice(), [SmOutput::ExitService]));

    let actions = sm.t(sd_req(SdReq::UnitD(SdReqUnitd::DaemonReload)));
    assert!(
        matches!(&actions[0], SmOutput::Reply(SdRes::Err(SdResErr::M(m))) if m.contains("exiting")),
        "unexpected actions: {:?}",
        actions
    );

    let actions = sm.t(sd_req(SdReq::Unit(SdReqUnit {
        name: "t.service".to_string(),
        op: SdReqUnitOp::Enable { now: false },
    })));
    assert!(
        matches!(&actions[0], SmOutput::Reply(SdRes::Err(SdResErr::M(m))) if m.contains("exiting")),
        "unexpected actions: {:?}",
        actions
    );
}
