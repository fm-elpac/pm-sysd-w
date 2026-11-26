//! p_w::ipc 测试.

use std::time::Duration;

use super::super::{PwError, acl::PipeAcl};
use super::{Listener, connect, exists, pipe_addr};
use crate::pa::IpcAcl;

#[test]
fn pipe_addr_format() {
    assert_eq!(pipe_addr("pm_sysd_w_m_dev"), r"\\.\pipe\pm_sysd_w_m_dev");
}

#[tokio::test]
async fn bind_unique() {
    // 同名实例 再次绑定 失败 (first_pipe_instance 唯一性检测).
    let name = "pm_sysd_w_test_unique";
    let l1 = Listener::bind(name, PipeAcl::CurrentUser).unwrap();
    assert!(Listener::bind(name, PipeAcl::CurrentUser).is_err());
    drop(l1);
}

#[tokio::test]
async fn accept_replacement_failure_keeps_listener() {
    // 创建替代实例失败时, accept 返回错误, 但原实例保留, 监听器仍可继续使用.
    let name = "pm_sysd_w_test_replace_fail";
    let mut listener = Listener::bind(name, PipeAcl::CurrentUser).unwrap();
    let good_addr = listener.addr.clone();

    // 非法地址会使创建替代实例失败, 且不影响已绑定的原实例.
    listener.addr = String::new();
    assert!(listener.accept().await.is_err());
    assert!(listener.pending.is_some());

    // 恢复地址后应能正常接受连接.
    listener.addr = good_addr;
    let client = connect(name, Duration::from_secs(5), Duration::from_millis(10));
    let (accepted, client) = tokio::join!(listener.accept(), client);
    accepted.unwrap();
    client.unwrap();
}

#[test]
fn from_ipc_acl_mapping() {
    assert_eq!(PipeAcl::from(IpcAcl::System), PipeAcl::System);
    assert_eq!(
        PipeAcl::from(IpcAcl::SystemReadOnly),
        PipeAcl::SystemReadOnly
    );
    assert_eq!(PipeAcl::from(IpcAcl::CurrentUser), PipeAcl::CurrentUser);
}

#[tokio::test]
async fn exists_reflects_bound_pipe() {
    let name = "pm_sysd_w_test_exists";
    // 未绑定时不存在.
    assert!(!exists(name));
    // 绑定后存在 (即使尚无连接).
    let listener = Listener::bind(name, PipeAcl::CurrentUser).unwrap();
    assert!(exists(name));
    drop(listener);
}

#[tokio::test]
async fn connect_not_found() {
    let name = "pm_sysd_w_test_no_such_pipe";
    let err = connect(name, Duration::from_millis(100), Duration::from_millis(10))
        .await
        .unwrap_err();
    assert!(matches!(err, PwError::NotFound(_)));
}
