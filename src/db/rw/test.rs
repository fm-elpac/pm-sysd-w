//! db::rw 模块测试 (主数据库读写线程相关操作).

use std::sync::mpsc;

use tokio::sync::oneshot;

use crate::{conf::limit::SysdLimit, test::TempDir};

use super::super::{DbError, UnitState, init::Db};
use super::{DbClient, DbRequest, DbRw, recv_resp, send_req};

fn tmp_db(dir: &TempDir, name: &str) -> String {
    dir.path().join(name).to_string_lossy().into_owned()
}

fn open_rw(dir: &TempDir, name: &str) -> DbRw {
    let db = Db::open_main(&tmp_db(dir, name)).unwrap();
    DbRw::new(db)
}

#[test]
fn open_and_persist() {
    let dir = TempDir::new("db");
    let mut rw = open_rw(&dir, "a.db");

    let enabled = UnitState {
        name: "a.service".into(),
        enabled: true,
        masked: false,
    };
    rw.unit_write(&enabled).unwrap();
    assert_eq!(rw.unit_list_all().unwrap(), vec![enabled]);

    let masked = UnitState {
        name: "a.service".into(),
        enabled: true,
        masked: true,
    };
    rw.unit_write(&masked).unwrap();
    assert_eq!(rw.unit_list_all().unwrap(), vec![masked]);
}

#[test]
fn reopen_keeps_state() {
    let dir = TempDir::new("db");

    let state = UnitState {
        name: "a.service".into(),
        enabled: true,
        masked: false,
    };
    {
        let mut rw = open_rw(&dir, "a.db");
        rw.unit_write(&state).unwrap();
    }
    {
        let mut rw = open_rw(&dir, "a.db");
        assert_eq!(rw.unit_list_all().unwrap(), vec![state]);
    }
}

#[test]
fn unit_write_default_deletes_row() {
    let dir = TempDir::new("db");
    let mut rw = open_rw(&dir, "a.db");

    // 全默认值: 不保留行.
    let default = UnitState {
        name: "a.service".into(),
        enabled: false,
        masked: false,
    };
    rw.unit_write(&default).unwrap();
    assert!(rw.unit_list_all().unwrap().is_empty());

    // 先写非默认, 再写默认, 行被删除 (自动清理).
    rw.unit_write(&UnitState {
        name: "a.service".into(),
        enabled: true,
        masked: false,
    })
    .unwrap();
    assert_eq!(rw.unit_list_all().unwrap().len(), 1);

    rw.unit_write(&default).unwrap();
    assert!(rw.unit_list_all().unwrap().is_empty());
}

#[test]
fn vacuum_ok() {
    let dir = TempDir::new("db");
    let mut rw = open_rw(&dir, "a.db");

    rw.unit_write(&UnitState {
        name: "a.service".into(),
        enabled: true,
        masked: false,
    })
    .unwrap();
    rw.vacuum().unwrap();
}

#[tokio::test]
async fn client_roundtrip() {
    let dir = TempDir::new("db");
    let path = tmp_db(&dir, "a.db");
    let client = DbClient::open(&path, &SysdLimit::default()).unwrap();

    let state = UnitState {
        name: "a.service".into(),
        enabled: true,
        masked: false,
    };
    client.unit_write(&state).await.unwrap();
    assert_eq!(client.unit_list_all().await.unwrap(), vec![state]);

    client.vacuum().await.unwrap();
}

#[tokio::test]
async fn client_reopen_keeps_state() {
    let dir = TempDir::new("db");
    let path = tmp_db(&dir, "a.db");

    let state = UnitState {
        name: "a.service".into(),
        enabled: true,
        masked: false,
    };
    {
        let client = DbClient::open(&path, &SysdLimit::default()).unwrap();
        client.unit_write(&state).await.unwrap();
    }
    {
        let client = DbClient::open(&path, &SysdLimit::default()).unwrap();
        assert_eq!(client.unit_list_all().await.unwrap(), vec![state]);
    }
}

#[test]
fn send_req_busy_when_full() {
    let (tx, _rx) = mpsc::sync_channel::<DbRequest>(0);
    let (resp, _drop) = oneshot::channel();
    let e = send_req(&tx, DbRequest::UnitListAll { resp }).unwrap_err();
    assert!(matches!(e, DbError::Busy(_)));
}

#[test]
fn send_req_disconnected() {
    let (tx, rx) = mpsc::sync_channel::<DbRequest>(0);
    drop(rx);
    let (resp, _drop) = oneshot::channel();
    let e = send_req(&tx, DbRequest::UnitListAll { resp }).unwrap_err();
    assert!(matches!(e, DbError::Msg(_)));
}

#[tokio::test]
async fn recv_resp_on_cancel() {
    let (tx, rx) = oneshot::channel::<Result<Vec<UnitState>, DbError>>();
    drop(tx);
    let e = recv_resp(rx).await.unwrap_err();
    assert!(matches!(e, DbError::Msg(_)));
}
