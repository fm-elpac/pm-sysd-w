//! res 模块测试.

use super::super::log::{SdResLog, SdResLogClean, SdResLogDataInfo, SdResLogI, SdResLogPage};
use super::{
    SdRes, SdResErr, SdResPage, SdResServiceStatus, SdResTimerInfo, SdResTimerStatus, SdResUnitS,
    SdResUnitState, SdResUnitStatus, SdResWhoami, SdResWhoamiInit,
};

use crate::conf::{Install, RestartPolicy, Service, ServiceType, Unit, UnitType, Win};
use crate::sysu::{DaemonSta, EnableSta, LoadSta, ServiceSta, TimerSta, UnitSta, UnitSubSta};

/// 构造一个最小可用的 service unit 配置 (供响应 roundtrip 使用)
fn test_unit() -> Unit {
    Unit {
        name: "a.service".into(),
        unit_type: UnitType::Service,
        description: "d".into(),
        start_limit_interval_sec: 10,
        start_limit_burst: 5,
        log_rate_limit_interval_sec: 30,
        log_rate_limit_burst: 10000,
        service: Service {
            service_type: ServiceType::Simple,
            exec_start: vec![vec!["bin".to_string()]],
            exec_stop: Vec::new(),
            exec_reload: Vec::new(),
            restart: RestartPolicy::No,
            restart_sec: 1,
            timeout_start_sec: 90,
            timeout_stop_sec: 90,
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

#[test]
fn response_roundtrip() {
    let cases = vec![
        SdRes::Ok(None),
        SdRes::Ok(Some("warning".into())),
        SdRes::Err(SdResErr::M("boom".into())),
        SdRes::Err(SdResErr::UnitNotFound("nope.service".into())),
        SdRes::UnitState(Some(SdResUnitState {
            name: "a.service".into(),
            description: "d".into(),
            unit_type: UnitType::Service,
            active: UnitSta::Active,
            sub: UnitSubSta::Service(ServiceSta::Running),
            load: LoadSta::Loaded,
            enable: EnableSta::Static,
        })),
        SdRes::UnitState(None),
        SdRes::ListUnits(SdResPage {
            total: 1,
            cursor: None,
            list: vec![SdResUnitState {
                name: "a.service".into(),
                description: "d".into(),
                unit_type: UnitType::Service,
                active: UnitSta::Active,
                sub: UnitSubSta::Service(ServiceSta::Running),
                load: LoadSta::Loaded,
                enable: EnableSta::Static,
            }],
        }),
        SdRes::Status(SdResUnitStatus {
            name: "a.service".into(),
            description: "d".into(),
            load: LoadSta::Loaded,
            enable: EnableSta::Enabled,
            active: UnitSta::Active,
            sub: UnitSubSta::Service(ServiceSta::Running),
            since: Some(1_700_000_000_000),
            s: SdResUnitS::Service(SdResServiceStatus {
                pid: Some(42),
                restart_count: 0,
                exit_status: None,
            }),
        }),
        SdRes::Status(SdResUnitStatus {
            name: "t.timer".into(),
            description: "d".into(),
            load: LoadSta::Loaded,
            enable: EnableSta::Static,
            active: UnitSta::Active,
            sub: UnitSubSta::Timer(TimerSta::Running),
            since: Some(1_700_000_000_000),
            s: SdResUnitS::Timer(SdResTimerStatus {}),
        }),
        SdRes::Config(test_unit()),
        SdRes::DefaultTarget("default.target".into()),
        SdRes::SystemState(DaemonSta::Running),
        SdRes::Dependencies(SdResPage {
            total: 1,
            cursor: None,
            list: vec!["default.target".into()],
        }),
        SdRes::Timers(SdResPage {
            total: 1,
            cursor: None,
            list: vec![SdResTimerInfo {
                name: "t.timer".into(),
            }],
        }),
        SdRes::Logs(SdResLog {
            di: SdResLogDataInfo {
                db_log_path: Some("/tmp/log.db".into()),
                log_file_dir: None,
            },
            page: SdResLogPage {
                total: 1,
                cursor: None,
                list: vec![(
                    (1, None),
                    SdResLogI {
                        ts: "2026-11-10T00:00:00.000Z".into(),
                        level: "info".into(),
                        unit: Some("a.service".into()),
                        src: "test".into(),
                        seq: 0,
                        msg: "m".into(),
                    },
                )],
            },
        }),
        SdRes::LogClean(SdResLogClean {
            cleaned_count: Some(10),
            retained_count: Some(2),
            cleaned_byte: 100,
            retained_byte: 20,
        }),
        SdRes::LogClean(SdResLogClean {
            cleaned_count: None,
            retained_count: None,
            cleaned_byte: 100,
            retained_byte: 20,
        }),
        SdRes::Whoami(SdResWhoami::Service("a.service".into())),
        SdRes::Whoami(SdResWhoami::Init(SdResWhoamiInit {
            instance_type: "user".into(),
            instance_name: "alice".into(),
            pid: 1234,
            service_name: None,
        })),
        SdRes::Whoami(SdResWhoami::Init(SdResWhoamiInit {
            instance_type: "system".into(),
            instance_name: String::new(),
            pid: 42,
            service_name: Some("pm_sysd_w_user".into()),
        })),
    ];

    for resp in cases {
        let line = super::super::util::encode_frame(&resp).unwrap();
        let r2 = super::super::util::decode_frame::<SdRes>(&line).unwrap();
        assert_eq!(format!("{:?}", resp), format!("{:?}", r2));
    }
}
