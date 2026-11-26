//! p_u::ipc 测试.

use std::{fs, path::Path, time::Duration};

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::test::TempDir;

use super::super::PuError;
use super::{Listener, connect, exists};

fn tmp_sock(dir: &TempDir) -> String {
    dir.path().join("a.sock").to_string_lossy().into_owned()
}

#[tokio::test]
async fn bind_unique_and_cleanup() {
    let dir = TempDir::new("pu");
    let path = tmp_sock(&dir);

    let l1 = Listener::bind(&path).unwrap();
    assert!(Path::new(&path).exists());

    // 同名实例 再次 bind 失败 (唯一性检测).
    assert!(Listener::bind(&path).is_err());

    // 释放监听器 后, socket 文件 被自动删除.
    drop(l1);
    assert!(!Path::new(&path).exists());
}

#[tokio::test]
async fn connect_roundtrip() {
    let dir = TempDir::new("pu");
    let path = tmp_sock(&dir);
    let mut listener = Listener::bind(&path).unwrap();

    let connect = connect(&path, Duration::from_secs(1), Duration::from_millis(20));
    let (accepted, client) = tokio::join!(listener.accept(), connect);
    let mut server = accepted.unwrap();
    let mut client = client.unwrap();

    // 服务端 -> 客户端.
    server.write_all(b"hi").await.unwrap();
    let mut buf = [0u8; 2];
    client.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"hi");

    // 客户端 -> 服务端.
    client.write_all(b"yo").await.unwrap();
    let mut buf = [0u8; 2];
    server.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"yo");
}

#[test]
fn exists_detects_path() {
    let dir = TempDir::new("pu");
    let path = tmp_sock(&dir);
    assert!(!exists(&path));
    fs::write(&path, b"x").unwrap();
    assert!(exists(&path));
}

#[tokio::test]
async fn connect_not_found() {
    let dir = TempDir::new("pu");
    let path = tmp_sock(&dir);
    let r = connect(&path, Duration::from_secs(1), Duration::from_millis(20)).await;
    assert!(matches!(r, Err(PuError::NotFound(_))));
}

#[tokio::test]
async fn connect_to_regular_file_is_ipc_error() {
    let dir = TempDir::new("pu");
    let path = tmp_sock(&dir);
    // 连接普通文件 (非 socket) 返回 Ipc 错误.
    fs::write(&path, b"x").unwrap();
    let r = connect(&path, Duration::from_secs(1), Duration::from_millis(20)).await;
    assert!(matches!(r, Err(PuError::Ipc(_))));
}
