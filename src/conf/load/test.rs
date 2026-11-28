//! conf::load 模块测试.

use std::{collections::BTreeMap, time::Duration};

use pm_tc::task::CheckEnv;

use crate::conf::{
    Conf, ConfError, DEFAULT_SERVICE_REMAIN_AFTER_EXIT, DEFAULT_SERVICE_RESTART,
    DEFAULT_SERVICE_RESTART_SEC, DEFAULT_SERVICE_TIMEOUT_START_SEC,
    DEFAULT_SERVICE_TIMEOUT_STOP_SEC, DEFAULT_SERVICE_TYPE, DEFAULT_SYSD_DB, DEFAULT_SYSD_DB_LOG,
    DEFAULT_SYSD_DB_LOG_NO_INDEX, DEFAULT_SYSD_LOG_CLEAN_M, DEFAULT_SYSD_LOG_CLEAN_SIZE_S,
    DEFAULT_SYSD_LOG_FILE_BYTE, DEFAULT_SYSD_LOG_RATE_LIMIT_BURST_N,
    DEFAULT_SYSD_LOG_RATE_LIMIT_INTERVAL_S, DEFAULT_SYSD_LOG_RETENTION_M,
    DEFAULT_SYSD_LOG_RO_QUERY_TIMEOUT_MS, DEFAULT_SYSD_LOG_TOTAL_BYTE, DEFAULT_SYSD_TIMEOUT_STOP_S,
    DEFAULT_UNIT_DESCRIPTION, DEFAULT_UNIT_START_LIMIT_BURST,
    DEFAULT_UNIT_START_LIMIT_INTERVAL_SEC, DEFAULT_WIN_CREATE_NO_WINDOW, RestartPolicy, SYSD_DB,
    SYSD_DB_LOG, SYSD_DB_LOG_NO_INDEX, SYSD_LOG_CLEAN_M, SYSD_LOG_CLEAN_SIZE_S, SYSD_LOG_FILE_BYTE,
    SYSD_LOG_FILE_DIR, SYSD_LOG_RATE_LIMIT_BURST_N, SYSD_LOG_RATE_LIMIT_INTERVAL_S,
    SYSD_LOG_RETENTION_M, SYSD_LOG_RO_QUERY_TIMEOUT_MS, SYSD_LOG_TOTAL_BYTE,
    SYSD_LOG_TOTAL_BYTE_MIN, SYSD_TIMEOUT_STOP_S, ServiceType, UnitType, limit::SysdLimit,
};
use crate::test::TempDir;

use super::{FsChecker, FsReader, check_unit_size, is_supported_key};

/// 使用默认限制加载配置 (测试辅助).
fn load_conf(path: &str) -> Result<Conf, ConfError> {
    crate::conf::load_conf(path, &SysdLimit::default())
}

/// 写入 配置文本 到 临时目录, 返回 配置文件 路径.
fn write_conf(dir: &TempDir, text: &str) -> String {
    let path = dir.path().join("c.toml");
    std::fs::write(&path, text).unwrap();
    path.to_string_lossy().into_owned()
}

/// 最小 合法配置.
fn basic_conf() -> &'static str {
    r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "a.service"
"env:Service.ExecStart" = "bin"
"#
}

/// 带指定 `[env]` 配置的最小合法配置.
fn conf_with_env(entries: &[(&str, &str)]) -> String {
    let env = entries
        .iter()
        .map(|(key, value)| format!("{key} = \"{value}\""))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        r#"pm_tc = 1

[env]
{env}

[[t.sysd]]
"env:Unit" = "a.service"
"env:Service.ExecStart" = "bin"
"#
    )
}

fn conf_with_db(db: &str) -> String {
    conf_with_env(&[(SYSD_DB, db)])
}

fn conf_with_db_log_no_index(value: &str) -> String {
    conf_with_env(&[(SYSD_DB_LOG_NO_INDEX, value)])
}

fn conf_with_db_and_log(db: &str, log: &str) -> String {
    conf_with_env(&[(SYSD_DB, db), (SYSD_DB_LOG, log)])
}

fn conf_with_log_file_dir(dir: &str) -> String {
    conf_with_env(&[(SYSD_LOG_FILE_DIR, dir)])
}

fn conf_with_log_file_byte(value: &str) -> String {
    conf_with_env(&[(SYSD_LOG_FILE_BYTE, value)])
}

fn conf_with_log_total_byte(value: &str) -> String {
    conf_with_env(&[(SYSD_LOG_TOTAL_BYTE, value)])
}

fn conf_with_log_clean_interval(value: &str) -> String {
    conf_with_env(&[(SYSD_LOG_CLEAN_M, value)])
}

fn conf_with_log_clean_size(value: &str) -> String {
    conf_with_env(&[(SYSD_LOG_CLEAN_SIZE_S, value)])
}

fn conf_with_log_retention(value: &str) -> String {
    conf_with_env(&[(SYSD_LOG_RETENTION_M, value)])
}

fn conf_with_log_rate_limit_interval(value: &str) -> String {
    conf_with_env(&[(SYSD_LOG_RATE_LIMIT_INTERVAL_S, value)])
}

fn conf_with_log_rate_limit_burst(value: &str) -> String {
    conf_with_env(&[(SYSD_LOG_RATE_LIMIT_BURST_N, value)])
}

fn conf_with_timeout_stop(value: &str) -> String {
    conf_with_env(&[(SYSD_TIMEOUT_STOP_S, value)])
}

fn conf_with_log_ro_query_timeout(value: &str) -> String {
    conf_with_env(&[(SYSD_LOG_RO_QUERY_TIMEOUT_MS, value)])
}

#[test]
fn load_units() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"
pm_tc = 1

[[t.sysd]]
"env:Unit" = "test-run.service"
"env:Unit.Description" = "Run a test program"
"env:Service.ExecStart" = "path/to/bin --arg"
"env:Service.Restart" = "always"
"env:Service.RestartSec" = "10"
"env:Install.WantedBy" = "default.target"
"#,
    );

    let conf = load_conf(&path).unwrap();
    assert_eq!(conf.units.len(), 1);

    let u = &conf.units[0];
    assert_eq!(u.name, "test-run.service");
    assert_eq!(u.unit_type, UnitType::Service);
    assert_eq!(u.description, "Run a test program");
    assert_eq!(
        u.service.exec_start,
        vec![vec!["path/to/bin".to_string(), "--arg".to_string()]]
    );
    assert_eq!(u.service.restart, RestartPolicy::Always);
    assert_eq!(u.service.restart_sec, 10);
    assert_eq!(u.service.service_type, ServiceType::Simple);
    assert_eq!(u.install.wanted_by, vec!["default.target".to_string()]);
}

#[test]
fn defaults() {
    let dir = TempDir::new("conf");
    let path = write_conf(&dir, basic_conf());

    let conf = load_conf(&path).unwrap();
    let u = &conf.units[0];
    assert_eq!(u.description, DEFAULT_UNIT_DESCRIPTION);
    assert_eq!(u.service.service_type, DEFAULT_SERVICE_TYPE);
    assert_eq!(u.service.restart, DEFAULT_SERVICE_RESTART);
    assert_eq!(u.service.restart_sec, DEFAULT_SERVICE_RESTART_SEC);
    assert_eq!(
        u.start_limit_interval_sec,
        DEFAULT_UNIT_START_LIMIT_INTERVAL_SEC
    );
    assert_eq!(u.start_limit_burst, DEFAULT_UNIT_START_LIMIT_BURST);
    assert_eq!(
        u.log_rate_limit_interval_sec,
        DEFAULT_SYSD_LOG_RATE_LIMIT_INTERVAL_S
    );
    assert_eq!(u.log_rate_limit_burst, DEFAULT_SYSD_LOG_RATE_LIMIT_BURST_N);
    assert_eq!(
        u.service.timeout_start_sec,
        DEFAULT_SERVICE_TIMEOUT_START_SEC
    );
    assert_eq!(u.service.timeout_stop_sec, DEFAULT_SERVICE_TIMEOUT_STOP_SEC);
    assert!(u.service.working_directory.is_none());
    assert!(u.service.environment.is_empty());
    assert_eq!(
        u.service.remain_after_exit,
        DEFAULT_SERVICE_REMAIN_AFTER_EXIT
    );
    assert!(u.service.exec_stop.is_empty());
    assert!(u.service.exec_reload.is_empty());
    assert!(u.install.wanted_by.is_empty());
    assert_eq!(u.win.create_no_window, DEFAULT_WIN_CREATE_NO_WINDOW);
    assert!(conf.db_path.ends_with(DEFAULT_SYSD_DB));
    assert!(conf.db_log_path.ends_with(DEFAULT_SYSD_DB_LOG));
    assert_eq!(conf.db_log_no_index, DEFAULT_SYSD_DB_LOG_NO_INDEX);
    assert!(conf.log_file_dir.is_none());
    assert_eq!(conf.log_file_byte, DEFAULT_SYSD_LOG_FILE_BYTE);
    assert_eq!(conf.log_total_byte, DEFAULT_SYSD_LOG_TOTAL_BYTE);
    assert_eq!(conf.log_clean_interval, DEFAULT_SYSD_LOG_CLEAN_M);
    assert_eq!(conf.log_clean_size_interval, DEFAULT_SYSD_LOG_CLEAN_SIZE_S);
    assert_eq!(conf.log_retention, DEFAULT_SYSD_LOG_RETENTION_M);
    assert_eq!(
        conf.log_rate_limit_interval_sec,
        DEFAULT_SYSD_LOG_RATE_LIMIT_INTERVAL_S
    );
    assert_eq!(
        conf.log_rate_limit_burst,
        DEFAULT_SYSD_LOG_RATE_LIMIT_BURST_N
    );
    assert_eq!(
        conf.timeout_stop,
        Duration::from_secs(DEFAULT_SYSD_TIMEOUT_STOP_S.into())
    );
    assert_eq!(
        conf.log_ro_query_timeout,
        Duration::from_millis(DEFAULT_SYSD_LOG_RO_QUERY_TIMEOUT_MS)
    );
}

#[test]
fn start_limit_fields() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "a.service"
"env:Service.ExecStart" = "bin"
"env:Unit.StartLimitIntervalSec" = "60"
"env:Unit.StartLimitBurst" = "10"
"#,
    );

    let conf = load_conf(&path).unwrap();
    // 用户 在配置中 指定时 读取并解析.
    assert_eq!(conf.units[0].start_limit_interval_sec, 60);
    assert_eq!(conf.units[0].start_limit_burst, 10);
    // 已支持 的字段 不产生 警告.
    assert!(
        !conf
            .warnings
            .iter()
            .any(|w| w.contains("StartLimitIntervalSec"))
    );
    assert!(!conf.warnings.iter().any(|w| w.contains("StartLimitBurst")));
}

#[test]
fn bad_start_limit() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "a.service"
"env:Service.ExecStart" = "bin"
"env:Unit.StartLimitIntervalSec" = "abc"
"#,
    );
    let e = load_conf(&path).unwrap_err();
    assert!(e.to_string().contains("StartLimitIntervalSec"));
}

#[test]
fn empty_conf() {
    let dir = TempDir::new("conf");
    let path = write_conf(&dir, "pm_tc = 1\n");

    let conf = load_conf(&path).unwrap();
    assert!(conf.units.is_empty());
    assert!(conf.db_path.ends_with(DEFAULT_SYSD_DB));
    assert!(conf.db_log_path.ends_with(DEFAULT_SYSD_DB_LOG));
    assert_eq!(conf.db_log_no_index, DEFAULT_SYSD_DB_LOG_NO_INDEX);
    assert!(conf.log_file_dir.is_none());
    assert_eq!(conf.log_file_byte, DEFAULT_SYSD_LOG_FILE_BYTE);
    assert_eq!(conf.log_total_byte, DEFAULT_SYSD_LOG_TOTAL_BYTE);
    assert_eq!(conf.log_clean_interval, DEFAULT_SYSD_LOG_CLEAN_M);
    assert_eq!(conf.log_clean_size_interval, DEFAULT_SYSD_LOG_CLEAN_SIZE_S);
    assert_eq!(conf.log_retention, DEFAULT_SYSD_LOG_RETENTION_M);
    assert_eq!(
        conf.log_rate_limit_interval_sec,
        DEFAULT_SYSD_LOG_RATE_LIMIT_INTERVAL_S
    );
    assert_eq!(
        conf.log_rate_limit_burst,
        DEFAULT_SYSD_LOG_RATE_LIMIT_BURST_N
    );
    assert_eq!(
        conf.timeout_stop,
        Duration::from_secs(DEFAULT_SYSD_TIMEOUT_STOP_S.into())
    );
    assert_eq!(
        conf.log_ro_query_timeout,
        Duration::from_millis(DEFAULT_SYSD_LOG_RO_QUERY_TIMEOUT_MS)
    );
}

#[test]
fn pm_tc_error_uses_friendly_message() {
    let dir = TempDir::new("conf");
    // 缺少 `pm_tc` 版本号, 触发 pm-tc 解析错误.
    let path = write_conf(
        &dir,
        r#"[[t.sysd]]
"env:Unit" = "a.service"
"env:Service.ExecStart" = "bin"
"#,
    );

    let e = load_conf(&path).unwrap_err();
    // 使用 pm-tc 友好错误显示 (带源位置), 而不是原始 `ConfError::*`.
    assert!(e.to_string().starts_with("conf: ("));
    assert!(!e.to_string().contains("ConfError::"));
}

#[test]
fn full_fields() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"
pm_tc = 1

[[t.sysd]]
"env:Unit" = "a.service"
"env:Unit.Description" = "d"
"env:Service.Type" = "oneshot"
"env:Service.ExecStart" = "bin"
"env:Service.ExecStop" = "stop"
"env:Service.ExecReload" = "reload"
"env:Service.Restart" = "on-failure"
"env:Service.RestartSec" = "5"
"env:Service.TimeoutStartSec" = "10"
"env:Service.TimeoutStopSec" = "20"
"env:Service.WorkingDirectory" = "/tmp/wd"
"env:Service.Environment" = "A=B"
"env:Service.RemainAfterExit" = "yes"
"env:Install.WantedBy" = "default.target"
"#,
    );

    let conf = load_conf(&path).unwrap();
    let u = &conf.units[0];
    assert_eq!(u.service.service_type, ServiceType::Oneshot);
    assert_eq!(u.service.exec_stop, vec![vec!["stop".to_string()]]);
    assert_eq!(u.service.exec_reload, vec![vec!["reload".to_string()]]);
    assert_eq!(u.service.restart, RestartPolicy::OnFailure);
    assert_eq!(u.service.restart_sec, 5);
    assert_eq!(u.service.timeout_start_sec, 10);
    assert_eq!(u.service.timeout_stop_sec, 20);
    assert_eq!(u.service.working_directory.as_deref(), Some("/tmp/wd"));
    assert_eq!(
        u.service.environment,
        vec![("A".to_string(), "B".to_string())]
    );
    assert!(u.service.remain_after_exit);
    assert_eq!(u.install.wanted_by, vec!["default.target".to_string()]);
}

#[test]
fn db_path_resolution() {
    let dir = TempDir::new("conf");

    // 默认: 相对主配置目录 的 DEFAULT_SYSD_DB.
    let default = write_conf(&dir, basic_conf());
    assert!(
        load_conf(&default)
            .unwrap()
            .db_path
            .ends_with(DEFAULT_SYSD_DB)
    );

    // 相对路径: 相对主配置目录.
    let rel = write_conf(&dir, &conf_with_db("sub/x.db"));
    let rp = load_conf(&rel).unwrap().db_path;
    assert!(rp.ends_with("x.db"));
    assert!(rp.contains("sub"));

    // 绝对路径: 原样保留.
    #[cfg(target_os = "windows")]
    let abs = "C:/pm_sysd_w_test_abs.db";
    #[cfg(not(target_os = "windows"))]
    let abs = "/pm_sysd_w_test_abs.db";
    let ab = write_conf(&dir, &conf_with_db(abs));
    assert_eq!(load_conf(&ab).unwrap().db_path, abs);
}

#[test]
fn db_log_path_resolution() {
    let dir = TempDir::new("conf");

    // 默认: 相对主配置目录 的 DEFAULT_SYSD_DB_LOG.
    let default = write_conf(&dir, basic_conf());
    assert!(
        load_conf(&default)
            .unwrap()
            .db_log_path
            .ends_with(DEFAULT_SYSD_DB_LOG)
    );

    // 相对路径: 相对主配置目录.
    let rel = write_conf(&dir, &conf_with_db_and_log("a.db", "sub/log.db"));
    let rp = load_conf(&rel).unwrap().db_log_path;
    assert!(rp.ends_with("log.db"));
    assert!(rp.contains("sub"));

    // 绝对路径: 原样保留.
    #[cfg(target_os = "windows")]
    let abs = "C:/pm_sysd_w_test_abs.log.db";
    #[cfg(not(target_os = "windows"))]
    let abs = "/pm_sysd_w_test_abs.log.db";
    let ab = write_conf(&dir, &conf_with_db_and_log("/pm_sysd_w_test_abs.db", abs));
    assert_eq!(load_conf(&ab).unwrap().db_log_path, abs);
}

#[test]
fn db_and_db_log_same_file_error() {
    let dir = TempDir::new("conf");
    let path = write_conf(&dir, &conf_with_db_and_log("same.db", "same.db"));
    let e = load_conf(&path).unwrap_err();
    assert!(e.to_string().contains("must be different files"));
}

#[test]
fn db_log_no_index_default_and_values() {
    let dir = TempDir::new("conf");

    // 缺省为 false.
    let default = write_conf(&dir, basic_conf());
    assert!(!load_conf(&default).unwrap().db_log_no_index);

    // 值为 "0" 表示 false.
    let zero = write_conf(&dir, &conf_with_db_log_no_index("0"));
    assert!(!load_conf(&zero).unwrap().db_log_no_index);

    // 值为 "1" 表示 true.
    let one = write_conf(&dir, &conf_with_db_log_no_index("1"));
    assert!(load_conf(&one).unwrap().db_log_no_index);
}

#[test]
fn db_log_no_index_bad_value() {
    let dir = TempDir::new("conf");
    let path = write_conf(&dir, &conf_with_db_log_no_index("yes"));
    let e = load_conf(&path).unwrap_err();
    assert!(e.to_string().contains("SYSD_DB_LOG_NO_INDEX"));
}

#[test]
fn log_file_dir_default_and_resolution() {
    let dir = TempDir::new("conf");

    // 缺省为 None.
    let default = write_conf(&dir, basic_conf());
    assert!(load_conf(&default).unwrap().log_file_dir.is_none());

    // 相对路径: 相对主配置目录.
    let rel = write_conf(&dir, &conf_with_log_file_dir("sub/logs"));
    let rp = load_conf(&rel).unwrap().log_file_dir.unwrap();
    assert!(rp.ends_with("logs"));
    assert!(rp.contains("sub"));

    // 绝对路径: 原样保留.
    #[cfg(target_os = "windows")]
    let abs = "C:/pm_sysd_w_test_logs";
    #[cfg(not(target_os = "windows"))]
    let abs = "/pm_sysd_w_test_logs";
    let ab = write_conf(&dir, &conf_with_log_file_dir(abs));
    assert_eq!(load_conf(&ab).unwrap().log_file_dir.as_deref(), Some(abs));
}

#[test]
fn log_file_dir_empty_means_disabled() {
    let dir = TempDir::new("conf");
    let path = write_conf(&dir, &conf_with_log_file_dir(""));
    assert!(load_conf(&path).unwrap().log_file_dir.is_none());
}

#[test]
fn log_file_byte_default_and_value() {
    let dir = TempDir::new("conf");

    // 缺省为 100 MB.
    let default = write_conf(&dir, basic_conf());
    assert_eq!(
        load_conf(&default).unwrap().log_file_byte,
        DEFAULT_SYSD_LOG_FILE_BYTE
    );

    // 自定义合法值.
    let custom = write_conf(&dir, &conf_with_log_file_byte("1048576"));
    assert_eq!(load_conf(&custom).unwrap().log_file_byte, 1048576);
}

#[test]
fn log_file_byte_too_large() {
    let dir = TempDir::new("conf");
    let path = write_conf(&dir, &conf_with_log_file_byte("4294967297"));
    let e = load_conf(&path).unwrap_err();
    assert!(e.to_string().contains("SYSD_LOG_FILE_BYTE"));
}

#[test]
fn log_file_byte_max_allowed() {
    let dir = TempDir::new("conf");
    let path = write_conf(&dir, &conf_with_log_file_byte("4294967296"));
    assert_eq!(
        load_conf(&path).unwrap().log_file_byte,
        crate::logd::LOG_FILE_MAX_BYTE
    );
}

#[test]
fn log_file_byte_invalid() {
    let dir = TempDir::new("conf");
    let path = write_conf(&dir, &conf_with_log_file_byte("abc"));
    let e = load_conf(&path).unwrap_err();
    assert!(e.to_string().contains("SYSD_LOG_FILE_BYTE"));
}

#[test]
fn log_total_byte_default_and_value() {
    let dir = TempDir::new("conf");

    // 缺省为 2 GB.
    let default = write_conf(&dir, basic_conf());
    assert_eq!(
        load_conf(&default).unwrap().log_total_byte,
        DEFAULT_SYSD_LOG_TOTAL_BYTE
    );

    // 自定义合法值 (下限).
    let custom = write_conf(
        &dir,
        &conf_with_log_total_byte(&SYSD_LOG_TOTAL_BYTE_MIN.to_string()),
    );
    assert_eq!(
        load_conf(&custom).unwrap().log_total_byte,
        SYSD_LOG_TOTAL_BYTE_MIN
    );
}

#[test]
fn log_total_byte_too_small() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        &conf_with_log_total_byte(&(SYSD_LOG_TOTAL_BYTE_MIN - 1).to_string()),
    );
    let e = load_conf(&path).unwrap_err();
    assert!(e.to_string().contains("SYSD_LOG_TOTAL_BYTE"));
}

#[test]
fn log_total_byte_invalid() {
    let dir = TempDir::new("conf");
    let path = write_conf(&dir, &conf_with_log_total_byte("abc"));
    let e = load_conf(&path).unwrap_err();
    assert!(e.to_string().contains("SYSD_LOG_TOTAL_BYTE"));
}

#[test]
fn log_clean_interval_default_and_value() {
    let dir = TempDir::new("conf");

    // 缺省为 60 分钟.
    let default = write_conf(&dir, basic_conf());
    assert_eq!(
        load_conf(&default).unwrap().log_clean_interval,
        DEFAULT_SYSD_LOG_CLEAN_M
    );

    // 自定义合法值 (分钟).
    let custom = write_conf(&dir, &conf_with_log_clean_interval("2"));
    assert_eq!(
        load_conf(&custom).unwrap().log_clean_interval,
        Duration::from_secs(120)
    );
}

#[test]
fn log_clean_interval_invalid() {
    let dir = TempDir::new("conf");
    let path = write_conf(&dir, &conf_with_log_clean_interval("abc"));
    let e = load_conf(&path).unwrap_err();
    assert!(e.to_string().contains("SYSD_LOG_CLEAN_M"));
}

#[test]
fn log_clean_size_default_and_value() {
    let dir = TempDir::new("conf");

    // 缺省为 600 秒 (10 分钟).
    let default = write_conf(&dir, basic_conf());
    assert_eq!(
        load_conf(&default).unwrap().log_clean_size_interval,
        DEFAULT_SYSD_LOG_CLEAN_SIZE_S
    );

    // 自定义合法值 (秒).
    let custom = write_conf(&dir, &conf_with_log_clean_size("30"));
    assert_eq!(
        load_conf(&custom).unwrap().log_clean_size_interval,
        Duration::from_secs(30)
    );
}

#[test]
fn log_clean_size_invalid() {
    let dir = TempDir::new("conf");
    let path = write_conf(&dir, &conf_with_log_clean_size("abc"));
    let e = load_conf(&path).unwrap_err();
    assert!(e.to_string().contains("SYSD_LOG_CLEAN_SIZE_S"));
}

#[test]
fn log_retention_default_and_value() {
    let dir = TempDir::new("conf");

    // 缺省为 4320 分钟 (72 小时).
    let default = write_conf(&dir, basic_conf());
    assert_eq!(
        load_conf(&default).unwrap().log_retention,
        DEFAULT_SYSD_LOG_RETENTION_M
    );

    // 自定义合法值 (分钟).
    let custom = write_conf(&dir, &conf_with_log_retention("3"));
    assert_eq!(
        load_conf(&custom).unwrap().log_retention,
        Duration::from_secs(180)
    );
}

#[test]
fn log_retention_invalid() {
    let dir = TempDir::new("conf");
    let path = write_conf(&dir, &conf_with_log_retention("abc"));
    let e = load_conf(&path).unwrap_err();
    assert!(e.to_string().contains("SYSD_LOG_RETENTION_M"));
}

#[test]
fn log_rate_limit_default_and_value() {
    let dir = TempDir::new("conf");

    // 缺省为 30 秒 / 10000 条.
    let default = write_conf(&dir, basic_conf());
    let c = load_conf(&default).unwrap();
    assert_eq!(
        c.log_rate_limit_interval_sec,
        DEFAULT_SYSD_LOG_RATE_LIMIT_INTERVAL_S
    );
    assert_eq!(c.log_rate_limit_burst, DEFAULT_SYSD_LOG_RATE_LIMIT_BURST_N);

    // 自定义合法值.
    let i = write_conf(&dir, &conf_with_log_rate_limit_interval("60"));
    assert_eq!(load_conf(&i).unwrap().log_rate_limit_interval_sec, 60);
    let b = write_conf(&dir, &conf_with_log_rate_limit_burst("200"));
    assert_eq!(load_conf(&b).unwrap().log_rate_limit_burst, 200);
}

#[test]
fn log_rate_limit_invalid() {
    let dir = TempDir::new("conf");

    let i = write_conf(&dir, &conf_with_log_rate_limit_interval("abc"));
    let e = load_conf(&i).unwrap_err();
    assert!(e.to_string().contains("SYSD_LOG_RATE_LIMIT_INTERVAL_S"));

    let b = write_conf(&dir, &conf_with_log_rate_limit_burst("-1"));
    let e = load_conf(&b).unwrap_err();
    assert!(e.to_string().contains("SYSD_LOG_RATE_LIMIT_BURST_N"));
}

#[test]
fn timeout_stop_default_and_value() {
    let dir = TempDir::new("conf");

    // 缺省为 300 秒.
    let default = write_conf(&dir, basic_conf());
    assert_eq!(
        load_conf(&default).unwrap().timeout_stop,
        Duration::from_secs(300)
    );

    // 自定义合法值 (秒).
    let custom = write_conf(&dir, &conf_with_timeout_stop("60"));
    assert_eq!(
        load_conf(&custom).unwrap().timeout_stop,
        Duration::from_secs(60)
    );
}

#[test]
fn timeout_stop_invalid() {
    let dir = TempDir::new("conf");
    let path = write_conf(&dir, &conf_with_timeout_stop("-1"));
    let e = load_conf(&path).unwrap_err();
    assert!(e.to_string().contains("SYSD_TIMEOUT_STOP_S"));
}

#[test]
fn log_ro_query_timeout_default_and_value() {
    let dir = TempDir::new("conf");

    // 缺省为 10000 毫秒 (10 秒).
    let default = write_conf(&dir, basic_conf());
    assert_eq!(
        load_conf(&default).unwrap().log_ro_query_timeout,
        Duration::from_millis(10000)
    );

    // 自定义合法值 (毫秒).
    let custom = write_conf(&dir, &conf_with_log_ro_query_timeout("2500"));
    assert_eq!(
        load_conf(&custom).unwrap().log_ro_query_timeout,
        Duration::from_millis(2500)
    );
}

#[test]
fn log_ro_query_timeout_invalid() {
    let dir = TempDir::new("conf");
    let path = write_conf(&dir, &conf_with_log_ro_query_timeout("abc"));
    let e = load_conf(&path).unwrap_err();
    assert!(e.to_string().contains("SYSD_LOG_RO_QUERY_TIMEOUT_MS"));
}

#[test]
fn unit_log_rate_limit_defaults_from_env() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[env]
SYSD_LOG_RATE_LIMIT_INTERVAL_S = "60"
SYSD_LOG_RATE_LIMIT_BURST_N = "200"

[[t.sysd]]
"env:Unit" = "a.service"
"env:Service.ExecStart" = "bin"
"#,
    );

    // unit 未指定时, 沿用 `[env]` 中的全局默认值.
    let c = load_conf(&path).unwrap();
    assert_eq!(c.units[0].log_rate_limit_interval_sec, 60);
    assert_eq!(c.units[0].log_rate_limit_burst, 200);
}

#[test]
fn unit_log_rate_limit_values() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "a.service"
"env:Service.ExecStart" = "bin"
"env:Service.LogRateLimitIntervalSec" = "5"
"env:Service.LogRateLimitBurst" = "8"
"#,
    );

    let c = load_conf(&path).unwrap();
    assert_eq!(c.units[0].log_rate_limit_interval_sec, 5);
    assert_eq!(c.units[0].log_rate_limit_burst, 8);
    // 已支持 的字段 不产生 警告.
    assert!(
        !c.warnings
            .iter()
            .any(|w| w.contains("LogRateLimitIntervalSec") || w.contains("LogRateLimitBurst"))
    );
}

#[test]
fn unit_log_rate_limit_invalid() {
    let dir = TempDir::new("conf");

    let i = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "a.service"
"env:Service.ExecStart" = "bin"
"env:Service.LogRateLimitIntervalSec" = "abc"
"#,
    );
    let e = load_conf(&i).unwrap_err();
    assert!(e.to_string().contains("LogRateLimitIntervalSec"));

    let b = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "a.service"
"env:Service.ExecStart" = "bin"
"env:Service.LogRateLimitBurst" = "-1"
"#,
    );
    let e = load_conf(&b).unwrap_err();
    assert!(e.to_string().contains("LogRateLimitBurst"));
}

#[test]
fn unit_log_rate_limit_no_multi_line() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "a.service"
"env:Service.ExecStart" = "bin"
"env:Service.LogRateLimitIntervalSec.1" = "5"
"#,
    );

    // 不支持多行语法: 带后缀的 key 视为不支持并产生警告.
    let c = load_conf(&path).unwrap();
    assert!(
        c.warnings
            .iter()
            .any(|w| w.contains("Service.LogRateLimitIntervalSec.1"))
    );
    assert_eq!(
        c.units[0].log_rate_limit_interval_sec,
        DEFAULT_SYSD_LOG_RATE_LIMIT_INTERVAL_S
    );
}

#[test]
fn multiple_units() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "a.service"
"env:Service.ExecStart" = "bin-a"

[[t.sysd]]
"env:Unit" = "b.service"
"env:Service.ExecStart" = "bin-b"
"#,
    );

    let conf = load_conf(&path).unwrap();
    assert_eq!(conf.units.len(), 2);
    assert_eq!(conf.units[0].name, "a.service");
    assert_eq!(
        conf.units[0].service.exec_start,
        vec![vec!["bin-a".to_string()]]
    );
    assert_eq!(conf.units[1].name, "b.service");
    assert_eq!(
        conf.units[1].service.exec_start,
        vec![vec!["bin-b".to_string()]]
    );
}

#[test]
fn duplicate_unit_name() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "a.service"
"env:Service.ExecStart" = "bin-a"

[[t.sysd]]
"env:Unit" = "a.service"
"env:Service.ExecStart" = "bin-b"
"#,
    );
    let e = load_conf(&path).unwrap_err();
    assert!(e.to_string().contains("duplicate unit"));
}

#[test]
fn missing_unit_name() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Service.ExecStart" = "bin"
"#,
    );
    let e = load_conf(&path).unwrap_err();
    assert!(e.to_string().contains("Unit"));
}

#[test]
fn missing_exec_start() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "bad.service"
"#,
    );
    let e = load_conf(&path).unwrap_err();
    assert!(e.to_string().contains("ExecStart"));
}

#[test]
fn exec_start_and_stop_both_empty() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "bad.service"
"env:Service.ExecStart" = ""
"env:Service.ExecStop" = ""
"#,
    );
    let e = load_conf(&path).unwrap_err();
    assert!(e.to_string().contains("must not both be empty"));
}

#[test]
fn simple_requires_exec_start() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "bad.service"
"env:Service.Type" = "simple"
"env:Service.ExecStop" = "stop"
"#,
    );
    let e = load_conf(&path).unwrap_err();
    assert!(e.to_string().contains("Type=simple requires ExecStart"));
}

#[test]
fn missing_exec_start_requires_remain_after_exit() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "bad.service"
"env:Service.Type" = "oneshot"
"env:Service.ExecStop" = "stop"
"#,
    );
    let e = load_conf(&path).unwrap_err();
    assert!(e.to_string().contains("RemainAfterExit=yes"));
}

#[test]
fn oneshot_exec_stop_only_with_remain_after_exit() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "a.service"
"env:Service.Type" = "oneshot"
"env:Service.ExecStop" = "stop"
"env:Service.RemainAfterExit" = "yes"
"#,
    );
    let conf = load_conf(&path).unwrap();
    assert!(conf.units[0].service.exec_start.is_empty());
    assert_eq!(
        conf.units[0].service.exec_stop,
        vec![vec!["stop".to_string()]]
    );
    assert!(conf.units[0].service.remain_after_exit);
}

#[test]
fn multiple_exec_start_requires_oneshot() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "bad.service"
"env:Service.Type" = "simple"
"env:Service.ExecStart" = "bin-a"
"env:Service.ExecStart.1" = "bin-b"
"#,
    );
    let e = load_conf(&path).unwrap_err();
    assert!(e.to_string().contains("more than one ExecStart"));
}

#[test]
fn oneshot_allows_multiple_exec_start() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "a.service"
"env:Service.Type" = "oneshot"
"env:Service.RemainAfterExit" = "yes"
"env:Service.ExecStart" = "bin-a"
"env:Service.ExecStart.1" = "bin-b"
"#,
    );
    let conf = load_conf(&path).unwrap();
    assert_eq!(conf.units[0].service.exec_start.len(), 2);
}

#[test]
fn oneshot_rejects_restart_always() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "bad.service"
"env:Service.Type" = "oneshot"
"env:Service.ExecStart" = "bin"
"env:Service.Restart" = "always"
"#,
    );
    let e = load_conf(&path).unwrap_err();
    assert!(e.to_string().contains("Restart=always is not allowed"));
}

#[test]
fn oneshot_allows_restart_on_failure() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "a.service"
"env:Service.Type" = "oneshot"
"env:Service.ExecStart" = "bin"
"env:Service.Restart" = "on-failure"
"#,
    );
    let conf = load_conf(&path).unwrap();
    assert_eq!(conf.units[0].service.restart, RestartPolicy::OnFailure);
}

#[test]
fn multi_line_exec_commands() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "a.service"
"env:Service.Type" = "oneshot"
"env:Service.ExecStart" = "bin-a --x"
"env:Service.ExecStart.1" = "bin-b"
"env:Service.ExecStop.2" = "stop-b"
"env:Service.ExecStop.1" = "stop-a"
"#,
    );
    let conf = load_conf(&path).unwrap();
    let s = &conf.units[0].service;
    assert_eq!(
        s.exec_start,
        vec![
            vec!["bin-a".to_string(), "--x".to_string()],
            vec!["bin-b".to_string()],
        ]
    );
    assert_eq!(
        s.exec_stop,
        vec![vec!["stop-a".to_string()], vec!["stop-b".to_string()]]
    );
    // 多行 key 不再产生不支持警告
    assert!(
        !conf
            .warnings
            .iter()
            .any(|w| w.contains("ExecStart.1") || w.contains("ExecStop.1"))
    );
}

#[test]
fn multi_line_exec_empty_clears_previous() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1
[[t.sysd]]
"env:Unit" = "a.service"
"env:Service.ExecStart" = "bin-a"
"env:Service.ExecStart.1" = ""
"env:Service.ExecStart.2" = "bin-b"
"#,
    );
    let conf = load_conf(&path).unwrap();
    assert_eq!(
        conf.units[0].service.exec_start,
        vec![vec!["bin-b".to_string()]]
    );
}

#[test]
fn multi_line_environment() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "a.service"
"env:Service.ExecStart" = "bin"
"env:Service.Environment" = "A=B"
"env:Service.Environment.1" = "C=D"
"#,
    );
    let conf = load_conf(&path).unwrap();
    assert_eq!(
        conf.units[0].service.environment,
        vec![
            ("A".to_string(), "B".to_string()),
            ("C".to_string(), "D".to_string())
        ]
    );
}

#[test]
fn multi_line_environment_empty_clears_previous() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "a.service"
"env:Service.ExecStart" = "bin"
"env:Service.Environment" = "A=B"
"env:Service.Environment.1" = ""
"env:Service.Environment.2" = "C=D"
"#,
    );
    let conf = load_conf(&path).unwrap();
    assert_eq!(
        conf.units[0].service.environment,
        vec![("C".to_string(), "D".to_string())]
    );
}

#[test]
fn multi_line_wanted_by_dedup() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "a.service"
"env:Service.ExecStart" = "bin"
"env:Install.WantedBy" = "default.target"
"env:Install.WantedBy.1" = "x.target"
"env:Install.WantedBy.2" = "default.target"
"#,
    );
    let conf = load_conf(&path).unwrap();
    assert_eq!(
        conf.units[0].install.wanted_by,
        vec!["default.target".to_string(), "x.target".to_string()]
    );
    assert_eq!(conf.warnings.len(), 1);
    assert!(conf.warnings[0].contains("duplicate Install.WantedBy"));
    assert!(conf.warnings[0].contains("default.target"));
}

#[test]
fn multi_line_empty_suffix_error() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "a.service"
"env:Service.ExecStart" = "bin"
"env:Service.ExecStart." = "bad"
"#,
    );
    let e = load_conf(&path).unwrap_err();
    assert!(e.to_string().contains("empty suffix"));
}

#[test]
fn unit_name_must_end_with_service() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "bad"
"env:Service.ExecStart" = "bin"
"#,
    );
    let e = load_conf(&path).unwrap_err();
    assert!(e.to_string().contains(".service"));
}

#[test]
fn unit_name_check_name() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "a b.service"
"env:Service.ExecStart" = "bin"
"#,
    );
    let e = load_conf(&path).unwrap_err();
    assert!(e.to_string().contains("invalid unit name"));
}

#[test]
fn unit_name_nfkc() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "①.service"
"env:Service.ExecStart" = "bin"
"#,
    );
    let e = load_conf(&path).unwrap_err();
    assert!(e.to_string().contains("invalid unit name"));
}

#[test]
fn unit_name_too_long() {
    let dir = TempDir::new("conf");
    let name = format!("{}.service", "a".repeat(500));
    let path = write_conf(
        &dir,
        &format!(
            r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "{}"
"env:Service.ExecStart" = "bin"
"#,
            name
        ),
    );
    let e = load_conf(&path).unwrap_err();
    assert!(e.to_string().contains("exceeds 500 bytes"));
}

#[test]
fn unit_name_exact_limit_ok() {
    let dir = TempDir::new("conf");
    let name = format!("{}.service", "a".repeat(492));
    let path = write_conf(
        &dir,
        &format!(
            r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "{}"
"env:Service.ExecStart" = "bin"
"#,
            name
        ),
    );
    let conf = load_conf(&path).unwrap();
    assert_eq!(conf.units[0].name.len(), 500);
}

#[test]
fn unit_name_dot_service_empty() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = ".service"
"env:Service.ExecStart" = "bin"
"#,
    );
    let e = load_conf(&path).unwrap_err();
    assert!(e.to_string().contains("must not be empty"));
}

#[test]
fn timer_unit_not_implemented() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "a.timer"
"env:Timer.OnCalendar" = "daily"
"#,
    );
    let e = load_conf(&path).unwrap_err();
    assert!(e.to_string().contains("timer"));
}

#[test]
fn custom_target_not_supported() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "foo.target"
"env:Service.ExecStart" = "bin"
"#,
    );
    let e = load_conf(&path).unwrap_err();
    assert!(e.to_string().contains("target"));
}

#[test]
fn unknown_service_type() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "a.service"
"env:Service.Type" = "forking"
"env:Service.ExecStart" = "bin"
"#,
    );
    let e = load_conf(&path).unwrap_err();
    assert!(e.to_string().contains("Service.Type"));
}

#[test]
fn unknown_restart() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "a.service"
"env:Service.ExecStart" = "bin"
"env:Service.Restart" = "sometimes"
"#,
    );
    let e = load_conf(&path).unwrap_err();
    assert!(e.to_string().contains("Service.Restart"));
}

#[test]
fn bad_restart_sec() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "a.service"
"env:Service.ExecStart" = "bin"
"env:Service.RestartSec" = "-1"
"#,
    );
    let e = load_conf(&path).unwrap_err();
    assert!(e.to_string().contains("RestartSec"));
}

#[test]
fn bad_timeout() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "a.service"
"env:Service.ExecStart" = "bin"
"env:Service.TimeoutStartSec" = "abc"
"#,
    );
    let e = load_conf(&path).unwrap_err();
    assert!(e.to_string().contains("TimeoutStartSec"));
}

#[test]
fn bad_remain_after_exit() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "a.service"
"env:Service.ExecStart" = "bin"
"env:Service.RemainAfterExit" = "maybe"
"#,
    );
    let e = load_conf(&path).unwrap_err();
    assert!(e.to_string().contains("RemainAfterExit"));
}

#[test]
fn win_create_no_window() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "a.service"
"env:Service.ExecStart" = "bin"
"env:Win.CreateNoWindow" = "yes"
"#,
    );
    let conf = load_conf(&path).unwrap();
    assert!(conf.units[0].win.create_no_window);
}

#[test]
fn bad_win_create_no_window() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "a.service"
"env:Service.ExecStart" = "bin"
"env:Win.CreateNoWindow" = "maybe"
"#,
    );
    let e = load_conf(&path).unwrap_err();
    assert!(e.to_string().contains("Win.CreateNoWindow"));
}

#[test]
fn bad_environment() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "a.service"
"env:Service.ExecStart" = "bin"
"env:Service.Environment" = "NOEQUALS"
"#,
    );
    let e = load_conf(&path).unwrap_err();
    assert!(e.to_string().contains("environment"));
}

#[test]
fn remain_after_exit_bool_keywords() {
    for (kw, want) in [
        ("yes", true),
        ("true", true),
        ("1", true),
        ("on", true),
        ("no", false),
        ("false", false),
        ("0", false),
        ("off", false),
    ] {
        let dir = TempDir::new("conf");
        let path = write_conf(
            &dir,
            &format!(
                r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "a.service"
"env:Service.ExecStart" = "bin"
"env:Service.RemainAfterExit" = "{}"
"#,
                kw
            ),
        );
        assert_eq!(
            load_conf(&path).unwrap().units[0].service.remain_after_exit,
            want
        );
    }
}

#[test]
fn unsupported_key_warnings() {
    let dir = TempDir::new("conf");
    let path = write_conf(
        &dir,
        r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "a.service"
"env:Service.ExecStart" = "bin"
"env:Unit.After" = "x"
"env:Service.FooBar" = "x"
"env:Install.Alias" = "x"
"env:Timer.OnCalendar" = "x"
"env:Win.Other" = "x"
"env:Other.Key" = "x"
"#,
    );

    let conf = load_conf(&path).unwrap();
    assert_eq!(conf.units.len(), 1);

    let warnings = &conf.warnings;
    for key in [
        "Unit.After",
        "Service.FooBar",
        "Install.Alias",
        "Timer.OnCalendar",
        "Win.Other",
    ] {
        assert!(
            warnings.iter().any(|w| w.contains(key)),
            "missing warning for `{}`: {:?}",
            key,
            warnings
        );
    }
    // 其余前缀的 key 静默忽略, 不产生警告.
    assert!(!warnings.iter().any(|w| w.contains("Other.Key")));
}

#[test]
fn unit_value_too_large() {
    let dir = TempDir::new("conf");
    let value = "a".repeat(20 * 1024 + 1);
    let path = write_conf(
        &dir,
        &format!(
            r#"pm_tc = 1

[[t.sysd]]
"env:Unit" = "a.service"
"env:Service.ExecStart" = "{}"
"#,
            value
        ),
    );
    let e = load_conf(&path).unwrap_err();
    assert!(e.to_string().contains("exceeds 20480 bytes"));
}

#[test]
fn conf_total_size_limit() {
    use pm_tc::conf::ReadConfFile;

    let dir = TempDir::new("conf");
    let path = dir.path().join("a.toml");
    std::fs::write(&path, "12345").unwrap();
    let p = path.to_string_lossy().into_owned();

    let mut r = FsReader { total: 0, limit: 4 };
    let e = r.read(&p).unwrap_err();
    assert!(e.to_string().contains("total size"));
}

#[test]
fn conf_total_size_exact_ok() {
    use pm_tc::conf::ReadConfFile;

    let dir = TempDir::new("conf");
    let path = dir.path().join("a.toml");
    std::fs::write(&path, "1234").unwrap();
    let p = path.to_string_lossy().into_owned();

    let mut r = FsReader { total: 0, limit: 4 };
    let text = r.read(&p).unwrap();
    assert_eq!(text, "1234");
    assert_eq!(r.total, 4);
}

#[test]
fn is_supported_key_cases() {
    assert!(is_supported_key("Unit.Description"));
    assert!(is_supported_key("Service.ExecStart"));
    assert!(is_supported_key("Service.ExecStart.1"));
    assert!(is_supported_key("Service.Environment.10"));
    assert!(is_supported_key("Install.WantedBy.2"));
    assert!(is_supported_key("Service.LogRateLimitIntervalSec"));
    assert!(is_supported_key("Service.LogRateLimitBurst"));
    assert!(!is_supported_key("Service.LogRateLimitIntervalSec.1"));
    assert!(!is_supported_key("Service.LogRateLimitBurst.1"));
    assert!(!is_supported_key("Service.ExecStartX"));
    assert!(!is_supported_key("Service.ExecStopX"));
    assert!(!is_supported_key("Other.Key"));
    assert!(!is_supported_key("Service"));
}

#[test]
fn check_unit_size_key_limit() {
    let limit = SysdLimit {
        unit_key_byte: 5,
        ..SysdLimit::default()
    };
    let env = BTreeMap::from([("Service.ExecStart".to_string(), "bin".to_string())]);
    let e = check_unit_size(&env, &limit).unwrap_err();
    assert!(e.to_string().contains("exceeds 5 bytes"));
}

#[test]
fn check_unit_size_value_limit() {
    let limit = SysdLimit {
        unit_value_byte: 3,
        ..SysdLimit::default()
    };
    let env = BTreeMap::from([("Service.ExecStart".to_string(), "1234".to_string())]);
    let e = check_unit_size(&env, &limit).unwrap_err();
    assert!(e.to_string().contains("exceeds 3 bytes"));
}

#[test]
fn check_unit_size_total_limit() {
    let limit = SysdLimit {
        unit_key_byte: 100,
        unit_value_byte: 100,
        unit_total_byte: 10,
        ..SysdLimit::default()
    };
    let env = BTreeMap::from([
        ("Service.ExecStart".to_string(), "12345".to_string()),
        ("Service.ExecStop".to_string(), "6789".to_string()),
    ]);
    let e = check_unit_size(&env, &limit).unwrap_err();
    assert!(e.to_string().contains("unit config total size"));
}

#[test]
fn check_unit_size_ok() {
    let env = BTreeMap::from([("Service.ExecStart".to_string(), "bin".to_string())]);
    assert!(check_unit_size(&env, &SysdLimit::default()).is_ok());
}

#[test]
fn fs_reader_multi_file_total() {
    use pm_tc::conf::ReadConfFile;

    let dir = TempDir::new("conf");
    let p1 = dir.path().join("a.toml");
    let p2 = dir.path().join("b.toml");
    let p3 = dir.path().join("c.toml");
    std::fs::write(&p1, "abc").unwrap();
    std::fs::write(&p2, "de").unwrap();
    std::fs::write(&p3, "f").unwrap();

    let p1 = p1.to_string_lossy().into_owned();
    let p2 = p2.to_string_lossy().into_owned();
    let p3 = p3.to_string_lossy().into_owned();

    let mut r = FsReader { total: 0, limit: 5 };
    assert_eq!(r.read(&p1).unwrap(), "abc");
    assert_eq!(r.read(&p2).unwrap(), "de");
    assert_eq!(r.total, 5);

    let e = r.read(&p3).unwrap_err();
    assert!(e.to_string().contains("total size"));
}

#[test]
fn fs_reader_non_utf8() {
    use pm_tc::conf::ReadConfFile;

    let dir = TempDir::new("conf");
    let path = dir.path().join("a.toml");
    std::fs::write(&path, [0xffu8, 0xfe]).unwrap();

    let path = path.to_string_lossy().into_owned();
    let mut r = FsReader {
        total: 0,
        limit: 100,
    };
    let e = r.read(&path).unwrap_err();
    assert!(e.to_string().contains("utf-8"));
}

#[test]
fn fs_checker_file_exist() {
    let dir = TempDir::new("conf");
    let path = dir.path().join("a.toml");
    std::fs::write(&path, "x").unwrap();

    let path = path.to_string_lossy().into_owned();
    let mut c = FsChecker;
    assert!(c.file_exist(&path).unwrap());

    let missing = dir.path().join("missing.toml");
    let missing = missing.to_string_lossy().into_owned();
    assert!(!c.file_exist(&missing).unwrap());
}

#[test]
fn fs_checker_file_read_unsupported() {
    let mut c = FsChecker;
    let e = c.file_read("x").unwrap_err();
    assert!(e.to_string().contains("not supported"));
}
