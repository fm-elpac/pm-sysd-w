//! req 模块测试.

use super::super::log::{SdReqLog, SdReqLogQuery, SdReqLogQueryFilter, SdReqLogRO};
use super::{
    SdReq, SdReqPagePos, SdReqSysd, SdReqUnit, SdReqUnitList, SdReqUnitOp, SdReqUnitOpRO,
    SdReqUnitRO, SdReqUnitd, SdReqUnitdRO, SdReqWhoami,
};

/// 构造针对单个 unit 的修改请求
fn unit(name: &str, op: SdReqUnitOp) -> SdReqUnit {
    SdReqUnit {
        name: name.to_string(),
        op,
    }
}

/// 构造针对单个 unit 的只读查询请求
fn unit_ro(name: &str, op: SdReqUnitOpRO) -> SdReqUnitRO {
    SdReqUnitRO {
        name: name.to_string(),
        op,
    }
}

#[test]
fn command_roundtrip() {
    let cases = vec![
        SdReq::UnitdRO(SdReqUnitdRO::ListUnits(SdReqUnitList {
            limit: 100,
            cursor: None,
        })),
        SdReq::UnitdRO(SdReqUnitdRO::ListUnits(SdReqUnitList {
            limit: 10,
            cursor: Some("a.service".into()),
        })),
        SdReq::UnitdRO(SdReqUnitdRO::ListTimers),
        SdReq::LogRO(SdReqLogRO::Query(SdReqLogQuery {
            filter: SdReqLogQueryFilter {
                unit: Some("a.service".into()),
            },
            pos: SdReqPagePos::End(100),
            asc: true,
            limit: 100,
        })),
        SdReq::LogRO(SdReqLogRO::Query(SdReqLogQuery {
            filter: SdReqLogQueryFilter {
                unit: Some("a.service".into()),
            },
            pos: SdReqPagePos::Cursor((7, None)),
            asc: false,
            limit: 10,
        })),
        SdReq::LogRO(SdReqLogRO::Query(SdReqLogQuery {
            filter: SdReqLogQueryFilter { unit: None },
            // 日志文件模式的游标: 数值 + 基准日志文件名
            pos: SdReqPagePos::Cursor((1 << 32 | 100, Some("01ARZ3NDEKTSV4RRFFQ69G5FAV".into()))),
            asc: true,
            limit: 10,
        })),
        SdReq::LogRO(SdReqLogRO::Query(SdReqLogQuery {
            filter: SdReqLogQueryFilter { unit: None },
            pos: SdReqPagePos::Start(3),
            asc: true,
            limit: 10,
        })),
        SdReq::UnitRO(unit_ro("a.service", SdReqUnitOpRO::UnitState)),
        SdReq::UnitRO(unit_ro("a.service", SdReqUnitOpRO::Status)),
        SdReq::UnitRO(unit_ro("a.service", SdReqUnitOpRO::Config)),
        SdReq::UnitRO(unit_ro("a.service", SdReqUnitOpRO::ListDependencies)),
        SdReq::Unit(unit("a.service", SdReqUnitOp::Start)),
        SdReq::Unit(unit("a.service", SdReqUnitOp::Stop)),
        SdReq::Unit(unit("a.service", SdReqUnitOp::Reload)),
        SdReq::Unit(unit("a.service", SdReqUnitOp::Restart)),
        SdReq::Unit(unit("a.service", SdReqUnitOp::TryRestart)),
        SdReq::Unit(unit("a.service", SdReqUnitOp::ReloadOrRestart)),
        SdReq::Unit(unit("a.service", SdReqUnitOp::TryReloadOrRestart)),
        SdReq::Unit(unit("a.service", SdReqUnitOp::Kill)),
        SdReq::Unit(unit("a.service", SdReqUnitOp::Clean)),
        SdReq::Unit(unit("a.service", SdReqUnitOp::ResetFailed)),
        SdReq::Unit(unit("", SdReqUnitOp::ResetFailed)),
        SdReq::Unit(unit("a.service", SdReqUnitOp::Enable { now: true })),
        SdReq::Unit(unit("a.service", SdReqUnitOp::Disable { now: false })),
        SdReq::Unit(unit("a.service", SdReqUnitOp::Reenable)),
        SdReq::Unit(unit("a.service", SdReqUnitOp::Preset)),
        SdReq::Unit(unit("a.service", SdReqUnitOp::Mask { now: false })),
        SdReq::Unit(unit("a.service", SdReqUnitOp::Mask { now: true })),
        SdReq::Unit(unit("a.service", SdReqUnitOp::Unmask)),
        SdReq::UnitdRO(SdReqUnitdRO::GetDefault),
        SdReq::UnitD(SdReqUnitd::SetDefault {
            target: "default.target".into(),
        }),
        SdReq::UnitdRO(SdReqUnitdRO::ShowEnvironment),
        SdReq::UnitdRO(SdReqUnitdRO::SystemState),
        SdReq::UnitD(SdReqUnitd::SetEnvironment),
        SdReq::UnitD(SdReqUnitd::UnsetEnvironment),
        SdReq::UnitD(SdReqUnitd::DaemonReload),
        SdReq::SysD(SdReqSysd::SoftReboot),
        SdReq::SysD(SdReqSysd::Exit),
        SdReq::SysD(SdReqSysd::SqliteVacuum),
        SdReq::Log(SdReqLog::Clean),
        SdReq::Whoami(SdReqWhoami { pid: None }),
        SdReq::Whoami(SdReqWhoami { pid: Some(42) }),
    ];

    for cmd in cases {
        let line = super::super::util::encode_frame(&cmd).unwrap();
        let c2 = super::super::util::decode_frame::<SdReq>(&line).unwrap();
        assert_eq!(format!("{:?}", cmd), format!("{:?}", c2));
    }
}

#[test]
fn command_json_shape() {
    let line =
        super::super::util::encode_frame(&SdReq::Unit(unit("a.service", SdReqUnitOp::Start)))
            .unwrap();
    assert!(line.contains("\"t\":\"unit\""));
    assert!(line.contains("\"op\":\"start\""));
    assert!(line.contains("\"name\":\"a.service\""));
}
