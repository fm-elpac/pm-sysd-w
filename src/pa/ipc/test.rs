//! ipc 模块测试.

use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

use tokio::io::{AsyncWrite, AsyncWriteExt, BufReader, duplex};

#[cfg(target_os = "linux")]
use super::SysdConn;
use super::{
    Instance, IpcAcl, PaError, SysdClient, SysdListener, choose_transport, ipc_exists, recv_line,
    send_line,
};
use crate::conf::limit::{
    SYSD_LIMIT_IPC_M_BYTE, SYSD_LIMIT_IPC_RECV_TIMEOUT_MS, SysdClientLimit, SysdLimit,
};

#[test]
fn instance_machine_name() {
    let i = Instance::Machine("dev".to_string());
    assert_eq!(i.name(), "pm_sysd_w_m_dev");
}

#[test]
fn instance_system_name() {
    assert_eq!(Instance::System.name(), "pm_sysd_w_system_default");
}

#[test]
fn instance_user_name_prefix() {
    assert!(Instance::User.name().starts_with("pm_sysd_w_user_"));
}

#[test]
fn instance_type_name() {
    assert_eq!(Instance::System.type_name(), "system");
    assert_eq!(Instance::User.type_name(), "user");
    assert_eq!(Instance::Machine("dev".to_string()).type_name(), "machine");
}

#[test]
fn instance_display_name() {
    assert_eq!(Instance::System.display_name(), "");
    assert_eq!(Instance::Machine("dev".to_string()).display_name(), "dev");
    assert_eq!(Instance::User.display_name(), expected_current_user());
}

#[cfg(not(windows))]
#[test]
fn instance_ro_transport_none() {
    assert_eq!(Instance::System.ro_transport(), None);
    assert_eq!(Instance::User.ro_transport(), None);
    assert_eq!(Instance::Machine("dev".to_string()).ro_transport(), None);
}

#[cfg(windows)]
#[test]
fn instance_ro_transport_system_only() {
    assert_eq!(
        Instance::System.ro_transport(),
        Some("pm_sysd_w_system_default_ro".to_string())
    );
    assert_eq!(Instance::User.ro_transport(), None);
    assert_eq!(Instance::Machine("dev".to_string()).ro_transport(), None);
}

#[test]
fn instance_transport() {
    let i = Instance::Machine("dev".to_string());
    #[cfg(target_os = "linux")]
    assert_eq!(i.transport(), "./pm_sysd_w_m_dev.sock");
    #[cfg(windows)]
    assert_eq!(i.transport(), "pm_sysd_w_m_dev");
}

#[test]
fn choose_transport_not_found() {
    let instance = Instance::Machine("nope".to_string());
    let r = choose_transport(&instance, |_| false, None);
    assert!(matches!(r, Err(PaError::IpcNotFound(_))));
}

#[test]
fn choose_transport_success() {
    let instance = Instance::Machine("dev".to_string());
    let transport = instance.transport();
    let r = choose_transport(&instance, |p| p == transport.as_str(), None);
    assert_eq!(r.unwrap(), transport);
}

#[test]
fn choose_transport_other_error_forwarded() {
    let instance = Instance::Machine("dev".to_string());
    let transport = instance.transport();
    let e = PaError::Ipc("boom".into());
    let r = choose_transport(&instance, |p| p == transport.as_str(), Some(e));
    assert!(matches!(r, Err(PaError::Ipc(_))));
}

#[cfg(not(windows))]
#[test]
fn choose_transport_permission_without_ro_is_error() {
    // 非 Windows 无只读管道, 权限错误应直接返回.
    let instance = Instance::System;
    let transport = instance.transport();
    let e = PaError::IpcPermission("denied".into());
    let r = choose_transport(&instance, |p| p == transport.as_str(), Some(e));
    assert!(matches!(r, Err(PaError::IpcPermission(_))));
}

#[cfg(windows)]
#[test]
fn choose_transport_system_permission_fallback() {
    let instance = Instance::System;
    let main = instance.transport();
    let ro = instance.ro_transport().unwrap();

    let r = choose_transport(&instance, |p| p == main.as_str() || p == ro.as_str(), None);
    assert_eq!(r.unwrap(), main);

    let r = choose_transport(
        &instance,
        |p| p == main.as_str() || p == ro.as_str(),
        Some(PaError::IpcPermission("denied".into())),
    );
    assert_eq!(r.unwrap(), ro);
}

#[cfg(target_os = "linux")]
#[test]
fn ipc_exists_detects_path() {
    let dir = crate::test::TempDir::new("pa_ipc");
    let p = dir.path().join("x.sock");
    let p = p.to_string_lossy().into_owned();
    assert!(!ipc_exists(&p));
    std::fs::write(&p, b"x").unwrap();
    assert!(ipc_exists(&p));
}

#[cfg(windows)]
#[tokio::test]
async fn ipc_exists_reflects_bound_pipe() {
    let name = format!("pm_sysd_w_pa_test_exists_{}", std::process::id());
    assert!(!ipc_exists(&name));
    let _l = SysdListener::bind(&name, IpcAcl::CurrentUser, SysdLimit::default().ipc()).unwrap();
    assert!(ipc_exists(&name));
}

#[tokio::test]
async fn client_connect_not_found() {
    let instance = Instance::Machine(format!("pa_test_nope_{}", std::process::id()));
    let r = SysdClient::connect(&instance, &SysdClientLimit::default()).await;
    assert!(matches!(r, Err(PaError::IpcNotFound(_))));
}

#[tokio::test]
async fn sysd_server_client_roundtrip() {
    let name = format!("pm_sysd_w_pa_test_{}", std::process::id());
    let mut server =
        SysdListener::bind(&name, IpcAcl::CurrentUser, SysdLimit::default().ipc()).unwrap();
    let client_limit = SysdClientLimit::default();
    let client = SysdClient::connect_transport_ro(&name, &client_limit, false);
    let (conn, client) = tokio::join!(server.accept(), client);
    let mut conn = conn.unwrap();
    let mut client = client.unwrap();

    client.send("hi".to_string()).await.unwrap();
    assert_eq!(conn.recv().await.unwrap(), "hi");

    conn.send("yo".to_string()).await.unwrap();
    assert_eq!(client.recv().await.unwrap(), "yo");
}

#[tokio::test]
async fn sysd_client_connect_public_roundtrip() {
    let instance = Instance::Machine(format!("pa_test_{}", std::process::id()));
    let transport = instance.transport();
    let mut server =
        SysdListener::bind(&transport, IpcAcl::CurrentUser, SysdLimit::default().ipc()).unwrap();
    let limit = SysdClientLimit::default();
    let client = SysdClient::connect(&instance, &limit);
    let (conn, client) = tokio::join!(server.accept(), client);
    let mut conn = conn.unwrap();
    let mut client = client.unwrap();

    client.send("hi".to_string()).await.unwrap();
    assert_eq!(conn.recv().await.unwrap(), "hi");
}

#[tokio::test]
async fn wait_message_data_arrives() {
    let name = format!("pm_sysd_w_pa_test_wait_{}", std::process::id());
    let mut server =
        SysdListener::bind(&name, IpcAcl::CurrentUser, SysdLimit::default().ipc()).unwrap();
    let limit = SysdClientLimit::default();
    let client = SysdClient::connect_transport_ro(&name, &limit, false);
    let (conn, client) = tokio::join!(server.accept(), client);
    let mut conn = conn.unwrap();
    let mut client = client.unwrap();

    client.send("hi".to_string()).await.unwrap();
    conn.wait_message(Duration::from_secs(5)).await.unwrap();
    assert_eq!(conn.recv().await.unwrap(), "hi");
}

#[cfg(target_os = "linux")]
#[tokio::test(start_paused = true)]
async fn wait_message_times_out() {
    let (a, _b) = tokio::net::UnixStream::pair().unwrap();
    let mut conn = SysdConn {
        inner: BufReader::new(a),
        ipc: SysdLimit::default().ipc(),
    };

    let handle = tokio::spawn(async move { conn.wait_message(Duration::from_secs(1)).await });
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_millis(1100)).await;

    let r = handle.await.unwrap();
    assert!(matches!(r, Err(PaError::Timeout(_))));
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn wait_message_eof_when_peer_closed() {
    let (a, b) = tokio::net::UnixStream::pair().unwrap();
    drop(b);
    let mut conn = SysdConn {
        inner: BufReader::new(a),
        ipc: SysdLimit::default().ipc(),
    };

    let r = conn.wait_message(Duration::from_secs(1)).await;
    assert!(matches!(r, Err(PaError::Eof)));
}

/// 对方完全没发消息时, `recv_line` 不应因 SYSD_LIMIT_IPC_RECV_TIMEOUT_MS 超时, 而是一直等待.
#[tokio::test(start_paused = true)]
async fn recv_line_waits_without_message() {
    let (local, _remote) = duplex(64);
    let mut reader = BufReader::new(local);
    let handle = tokio::spawn(async move {
        recv_line(
            &mut reader,
            SYSD_LIMIT_IPC_RECV_TIMEOUT_MS,
            SYSD_LIMIT_IPC_M_BYTE,
        )
        .await
    });

    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_secs(10)).await;

    assert!(!handle.is_finished());
    handle.abort();
}

/// 收到消息第一个字节后, 剩余部分若迟迟不到, 应在 SYSD_LIMIT_IPC_RECV_TIMEOUT_MS 内超时.
#[tokio::test(start_paused = true)]
async fn recv_line_times_out_after_first_byte() {
    let (mut local, remote) = duplex(64);
    local.write_all(b"partial").await.unwrap();
    let mut reader = BufReader::new(remote);

    let handle = tokio::spawn(async move {
        recv_line(
            &mut reader,
            SYSD_LIMIT_IPC_RECV_TIMEOUT_MS,
            SYSD_LIMIT_IPC_M_BYTE,
        )
        .await
    });

    tokio::task::yield_now().await;
    tokio::time::advance(SYSD_LIMIT_IPC_RECV_TIMEOUT_MS + Duration::from_millis(10)).await;

    let r = handle.await.unwrap();
    assert!(matches!(r, Err(PaError::Timeout(_))));
}

#[tokio::test]
async fn recv_line_eof_when_peer_closed() {
    let (local, remote) = duplex(64);
    drop(remote);
    let mut reader = BufReader::new(local);
    let r = recv_line(
        &mut reader,
        SYSD_LIMIT_IPC_RECV_TIMEOUT_MS,
        SYSD_LIMIT_IPC_M_BYTE,
    )
    .await;
    assert!(matches!(r, Err(PaError::Eof)));
}

#[tokio::test]
async fn recv_line_too_long() {
    let (mut local, remote) = duplex(64);
    local.write_all(b"hello\n").await.unwrap();
    let mut reader = BufReader::new(remote);
    let r = recv_line(&mut reader, SYSD_LIMIT_IPC_RECV_TIMEOUT_MS, 4).await;
    assert!(matches!(r, Err(PaError::TooLong(_))));
}

#[tokio::test]
async fn recv_line_strips_crlf() {
    let (mut local, remote) = duplex(64);
    local.write_all(b"hi\r\n").await.unwrap();
    let mut reader = BufReader::new(remote);
    assert_eq!(
        recv_line(
            &mut reader,
            SYSD_LIMIT_IPC_RECV_TIMEOUT_MS,
            SYSD_LIMIT_IPC_M_BYTE
        )
        .await
        .unwrap(),
        "hi"
    );
}

#[tokio::test]
async fn recv_line_invalid_utf8() {
    let (mut local, remote) = duplex(64);
    local.write_all(b"\xff\n").await.unwrap();
    let mut reader = BufReader::new(remote);
    let r = recv_line(
        &mut reader,
        SYSD_LIMIT_IPC_RECV_TIMEOUT_MS,
        SYSD_LIMIT_IPC_M_BYTE,
    )
    .await;
    assert!(matches!(r, Err(PaError::Msg(_))));
}

struct NeverReady;

impl AsyncWrite for NeverReady {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _buf: &[u8],
    ) -> Poll<Result<usize, io::Error>> {
        Poll::Pending
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<(), io::Error>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<(), io::Error>> {
        Poll::Ready(Ok(()))
    }
}

struct WriteOkFlushPending;

impl AsyncWrite for WriteOkFlushPending {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<Result<usize, io::Error>> {
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<(), io::Error>> {
        Poll::Pending
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<(), io::Error>> {
        Poll::Ready(Ok(()))
    }
}

#[tokio::test(start_paused = true)]
async fn send_line_write_timeout() {
    let mut w = NeverReady;
    let handle = tokio::spawn(async move { send_line(&mut w, "hi", Duration::from_secs(1)).await });
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_millis(1100)).await;

    let r = handle.await.unwrap();
    assert!(matches!(r, Err(PaError::Timeout(_))));
}

#[tokio::test(start_paused = true)]
async fn send_line_flush_timeout() {
    let mut w = WriteOkFlushPending;
    let handle = tokio::spawn(async move { send_line(&mut w, "hi", Duration::from_secs(1)).await });
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_millis(1100)).await;

    let r = handle.await.unwrap();
    assert!(matches!(r, Err(PaError::Timeout(_))));
}

fn expected_current_user() -> String {
    #[cfg(target_os = "linux")]
    {
        std::env::var("USER").unwrap_or_else(|_| "unknown".to_string())
    }
    #[cfg(windows)]
    {
        std::env::var("USERNAME").unwrap_or_else(|_| "unknown".to_string())
    }
}
