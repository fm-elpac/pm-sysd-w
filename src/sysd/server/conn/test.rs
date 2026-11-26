//! conn 模块测试

use std::time::Duration;

use crate::{
    jsonl::{
        Hello, SdReq, SdReqUnit, SdReqUnitOp, SdRes, SdResErr, VERSION, decode_frame, decode_hello,
        encode_frame, encode_hello,
    },
    pa::{Instance, IpcAcl, SysdClient, SysdListener},
};

use super::{Conn, handle_conn};
use crate::conf::limit::{
    SYSD_LIMIT_IPC_HANDSHAKE_TIMEOUT_MS, SYSD_LIMIT_IPC_IDLE_TIMEOUT_MS, SysdClientLimit, SysdLimit,
};
use crate::sysd::server::route::Route;

/// 构造一个只用于 [`Conn`] 测试的 Route (route task 不会被实际使用).
fn dummy_route() -> Route {
    let (_server, sender) = crate::sysd::Server::new(
        Instance::Machine(format!("conn_dummy_{}", std::process::id())),
        SysdLimit::default(),
    );
    Route::spawn(SysdLimit::default().channel_capacity_n, sender)
}

#[tokio::test]
async fn readonly_connection_rejects_modifying_command() {
    // 只读拒绝路径发生在 conn, 不会真正使用 Route.
    let route = dummy_route();
    let st = Conn::new(route);

    let instance = Instance::Machine(format!("init_ro_{}", std::process::id()));
    let mut server = SysdListener::bind(
        &instance.transport(),
        IpcAcl::CurrentUser,
        SysdLimit::default().ipc(),
    )
    .unwrap();

    let conn = tokio::spawn(async move {
        let conn = server.accept().await.unwrap();
        handle_conn(conn, st, true, 1, SysdLimit::default()).await;
    });

    let mut client = SysdClient::connect(&instance, &SysdClientLimit::default())
        .await
        .unwrap();
    client
        .send(encode_hello(&Hello::new()).unwrap())
        .await
        .unwrap();
    let resp = client.recv().await.unwrap();
    assert_eq!(decode_hello(&resp).unwrap().data.version, VERSION);

    client
        .send(
            encode_frame(&SdReq::Unit(SdReqUnit {
                name: "t.service".to_string(),
                op: SdReqUnitOp::Start,
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    let resp = client.recv().await.unwrap();
    let res: SdRes = decode_frame(&resp).unwrap();
    assert!(matches!(&res, SdRes::Err(SdResErr::M(m)) if m.contains("read-only")));

    // 只读连接尝试修改命令后, 服务器关闭连接.
    assert!(matches!(client.recv().await, Err(_)));

    conn.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn handshake_timeout_closes_connection() {
    let route = dummy_route();
    let st = Conn::new(route);

    let instance = Instance::Machine(format!("init_handshake_timeout_{}", std::process::id()));
    let mut server = SysdListener::bind(
        &instance.transport(),
        IpcAcl::CurrentUser,
        SysdLimit::default().ipc(),
    )
    .unwrap();

    let conn = tokio::spawn(async move {
        let conn = server.accept().await.unwrap();
        handle_conn(conn, st, false, 1, SysdLimit::default()).await;
    });

    let mut client = SysdClient::connect(&instance, &SysdClientLimit::default())
        .await
        .unwrap();
    tokio::task::yield_now().await;
    tokio::time::advance(SYSD_LIMIT_IPC_HANDSHAKE_TIMEOUT_MS + Duration::from_millis(10)).await;

    assert!(matches!(client.recv().await, Err(_)));

    conn.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn idle_timeout_closes_connection_after_handshake() {
    let route = dummy_route();
    let st = Conn::new(route);

    let instance = Instance::Machine(format!("init_idle_timeout_{}", std::process::id()));
    let mut server = SysdListener::bind(
        &instance.transport(),
        IpcAcl::CurrentUser,
        SysdLimit::default().ipc(),
    )
    .unwrap();

    let conn = tokio::spawn(async move {
        let conn = server.accept().await.unwrap();
        handle_conn(conn, st, false, 1, SysdLimit::default()).await;
    });

    let mut client = SysdClient::connect(&instance, &SysdClientLimit::default())
        .await
        .unwrap();
    client
        .send(encode_hello(&Hello::new()).unwrap())
        .await
        .unwrap();
    let resp = client.recv().await.unwrap();
    assert_eq!(decode_hello(&resp).unwrap().data.version, VERSION);

    tokio::task::yield_now().await;
    tokio::time::advance(SYSD_LIMIT_IPC_IDLE_TIMEOUT_MS + Duration::from_millis(10)).await;

    assert!(matches!(client.recv().await, Err(_)));

    conn.await.unwrap();
}
