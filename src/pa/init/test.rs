//! init 模块测试 (启动 / 退出 相关封装).

use tokio::sync::mpsc;

use super::{self_service_name, spawn_signal_watch};

#[cfg(not(windows))]
#[test]
fn self_service_name_none() {
    assert_eq!(self_service_name(), None);
}

#[cfg(windows)]
#[test]
fn self_service_name_none_when_not_service() {
    assert_eq!(self_service_name(), None);
}

#[tokio::test]
async fn spawn_signal_watch_smoke() {
    let (tx, mut rx) = mpsc::channel(1);
    spawn_signal_watch(tx);
    // 未收到退出信号, 不发送任何消息.
    assert!(rx.try_recv().is_err());
}
