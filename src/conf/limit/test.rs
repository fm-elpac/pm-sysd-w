//! conf::limit 模块测试.

use std::{collections::HashMap, time::Duration};

use super::{
    Env, EnvSys, SYSD_CONF_LIMIT_TOTAL_BYTE, SYSD_LIMIT_CHANNEL_CAPACITY_N,
    SYSD_LIMIT_DB_CHANNEL_CAPACITY_N, SYSD_LIMIT_IPC_CONN_N, SYSD_LIMIT_IPC_CONN_RO_N,
    SYSD_LIMIT_IPC_CONNECT_RETRY_INTERVAL_MS, SYSD_LIMIT_IPC_CONNECT_TIMEOUT_MS,
    SYSD_LIMIT_IPC_HANDSHAKE_TIMEOUT_MS, SYSD_LIMIT_IPC_IDLE_TIMEOUT_MS, SYSD_LIMIT_IPC_M_BYTE,
    SYSD_LIMIT_IPC_RECV_TIMEOUT_MS, SYSD_LIMIT_IPC_SEND_TIMEOUT_MS,
    SYSD_LIMIT_LOG_CHANNEL_CAPACITY_N, SYSD_LIMIT_LOG_LINE_BYTE, SYSD_LIMIT_LOG_PAGE_N,
    SYSD_LIMIT_LOG_PENDING_BYTE, SYSD_LIMIT_LOG_PENDING_N, SYSD_LIMIT_RELOAD_HARD_TIMEOUT_MS,
    SYSD_LIMIT_RELOAD_SOFT_TIMEOUT_MS, SYSD_LIMIT_STARTUP_WAIT_TIMEOUT_MS,
    SYSD_LIMIT_UNIT_KEY_BYTE, SYSD_LIMIT_UNIT_NAME_BYTE, SYSD_LIMIT_UNIT_TOTAL_BYTE,
    SYSD_LIMIT_UNIT_VALUE_BYTE, SYSD_LIMIT_WARN_INTERVAL_MIN_MS, SysdClientLimit, SysdLimit,
};

/// 测试用环境变量实现: 变量来自内存 map.
struct MapEnv {
    vars: HashMap<String, String>,
}

impl MapEnv {
    fn new(vars: &[(&str, &str)]) -> Self {
        Self {
            vars: vars
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        }
    }
}

impl Env for MapEnv {
    fn var(&self, name: &str) -> Result<String, std::env::VarError> {
        match self.vars.get(name) {
            Some(v) => Ok(v.clone()),
            None => Err(std::env::VarError::NotPresent),
        }
    }
}

#[test]
fn sysd_limit_default_matches_constants() {
    let l = SysdLimit::default();
    assert_eq!(l.conf_total_byte, SYSD_CONF_LIMIT_TOTAL_BYTE);
    assert_eq!(l.unit_name_byte, SYSD_LIMIT_UNIT_NAME_BYTE);
    assert_eq!(l.unit_key_byte, SYSD_LIMIT_UNIT_KEY_BYTE);
    assert_eq!(l.unit_value_byte, SYSD_LIMIT_UNIT_VALUE_BYTE);
    assert_eq!(l.unit_total_byte, SYSD_LIMIT_UNIT_TOTAL_BYTE);
    assert_eq!(l.ipc_m_byte, SYSD_LIMIT_IPC_M_BYTE);
    assert_eq!(l.ipc_send_timeout, SYSD_LIMIT_IPC_SEND_TIMEOUT_MS);
    assert_eq!(l.ipc_recv_timeout, SYSD_LIMIT_IPC_RECV_TIMEOUT_MS);
    assert_eq!(l.ipc_conn_n, SYSD_LIMIT_IPC_CONN_N);
    assert_eq!(l.ipc_conn_ro_n, SYSD_LIMIT_IPC_CONN_RO_N);
    assert_eq!(l.ipc_handshake_timeout, SYSD_LIMIT_IPC_HANDSHAKE_TIMEOUT_MS);
    assert_eq!(l.ipc_idle_timeout, SYSD_LIMIT_IPC_IDLE_TIMEOUT_MS);
    assert_eq!(l.reload_soft_timeout, SYSD_LIMIT_RELOAD_SOFT_TIMEOUT_MS);
    assert_eq!(l.reload_hard_timeout, SYSD_LIMIT_RELOAD_HARD_TIMEOUT_MS);
    assert_eq!(l.log_line_byte, SYSD_LIMIT_LOG_LINE_BYTE);
    assert_eq!(l.log_page_n, SYSD_LIMIT_LOG_PAGE_N);
    assert_eq!(l.warn_interval_min, SYSD_LIMIT_WARN_INTERVAL_MIN_MS);
    assert_eq!(l.log_pending_byte, SYSD_LIMIT_LOG_PENDING_BYTE);
    assert_eq!(l.log_pending_n, SYSD_LIMIT_LOG_PENDING_N);
    assert_eq!(l.log_channel_capacity_n, SYSD_LIMIT_LOG_CHANNEL_CAPACITY_N);
    assert_eq!(l.db_channel_capacity_n, SYSD_LIMIT_DB_CHANNEL_CAPACITY_N);
    assert_eq!(l.channel_capacity_n, SYSD_LIMIT_CHANNEL_CAPACITY_N);
    assert_eq!(l.startup_wait_timeout, SYSD_LIMIT_STARTUP_WAIT_TIMEOUT_MS);
}

#[test]
fn sysd_client_limit_default_matches_constants() {
    let l = SysdClientLimit::default();
    assert_eq!(l.ipc_m_byte, SYSD_LIMIT_IPC_M_BYTE);
    assert_eq!(l.ipc_send_timeout, SYSD_LIMIT_IPC_SEND_TIMEOUT_MS);
    assert_eq!(l.ipc_recv_timeout, SYSD_LIMIT_IPC_RECV_TIMEOUT_MS);
    assert_eq!(l.ipc_connect_timeout, SYSD_LIMIT_IPC_CONNECT_TIMEOUT_MS);
    assert_eq!(
        l.ipc_connect_retry_interval,
        SYSD_LIMIT_IPC_CONNECT_RETRY_INTERVAL_MS
    );
}

#[test]
fn ipc_helpers() {
    let l = SysdLimit::default().ipc();
    assert_eq!(l.m_byte, SYSD_LIMIT_IPC_M_BYTE);
    assert_eq!(l.send_timeout, SYSD_LIMIT_IPC_SEND_TIMEOUT_MS);
    assert_eq!(l.recv_timeout, SYSD_LIMIT_IPC_RECV_TIMEOUT_MS);

    let l = SysdClientLimit::default().ipc();
    assert_eq!(l.m_byte, SYSD_LIMIT_IPC_M_BYTE);
    assert_eq!(l.send_timeout, SYSD_LIMIT_IPC_SEND_TIMEOUT_MS);
    assert_eq!(l.recv_timeout, SYSD_LIMIT_IPC_RECV_TIMEOUT_MS);
}

#[test]
fn from_env_overrides_values() {
    let env = MapEnv::new(&[
        ("SYSD_CONF_LIMIT_TOTAL_BYTE", "123"),
        ("SYSD_LIMIT_UNIT_NAME_BYTE", "456"),
        ("SYSD_LIMIT_IPC_SEND_TIMEOUT_MS", "2000"),
        ("SYSD_LIMIT_IPC_RECV_TIMEOUT_MS", "3000"),
    ]);

    let l = SysdLimit::from_env(&env);
    assert_eq!(l.conf_total_byte, 123);
    assert_eq!(l.unit_name_byte, 456);
    assert_eq!(l.ipc_send_timeout, Duration::from_millis(2000));
    assert_eq!(l.ipc_recv_timeout, Duration::from_millis(3000));
}

#[test]
fn from_env_defaults_when_missing() {
    let l = SysdLimit::from_env(&MapEnv::new(&[]));
    assert_eq!(l.conf_total_byte, SYSD_CONF_LIMIT_TOTAL_BYTE);
    assert_eq!(l.ipc_send_timeout, SYSD_LIMIT_IPC_SEND_TIMEOUT_MS);
    assert_eq!(l.startup_wait_timeout, SYSD_LIMIT_STARTUP_WAIT_TIMEOUT_MS);
}

#[test]
fn from_env_invalid_value_uses_default() {
    let env = MapEnv::new(&[("SYSD_CONF_LIMIT_TOTAL_BYTE", "abc")]);
    let l = SysdLimit::from_env(&env);
    assert_eq!(l.conf_total_byte, SYSD_CONF_LIMIT_TOTAL_BYTE);
}

#[test]
fn from_env_client_limit() {
    let env = MapEnv::new(&[
        ("SYSD_LIMIT_IPC_M_BYTE", "42"),
        ("SYSD_LIMIT_IPC_CONNECT_TIMEOUT_MS", "250"),
        ("SYSD_LIMIT_IPC_CONNECT_RETRY_INTERVAL_MS", "30"),
    ]);

    let l = SysdClientLimit::from_env(&env);
    assert_eq!(l.ipc_m_byte, 42);
    assert_eq!(l.ipc_connect_timeout, Duration::from_millis(250));
    assert_eq!(l.ipc_connect_retry_interval, Duration::from_millis(30));
    assert_eq!(l.ipc_send_timeout, SYSD_LIMIT_IPC_SEND_TIMEOUT_MS);
    assert_eq!(l.ipc_recv_timeout, SYSD_LIMIT_IPC_RECV_TIMEOUT_MS);
}

#[test]
fn env_sys_var_missing() {
    assert!(EnvSys.var("__PM_SYSD_W_LIMIT_TEST_NOT_SET__").is_err());
}
