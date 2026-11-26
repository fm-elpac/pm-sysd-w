//! logd::query::server 模块测试

use std::time::Duration;

use tokio::{sync::oneshot, time::timeout};

use crate::{
    conf::limit::SysdLimit,
    jsonl::{
        SdReqLogQuery, SdReqLogQueryFilter, SdReqLogRO, SdReqPagePos, SdRes, SdResErr, SdResLog,
        SdResLogDataInfo, SdResLogPage, encode_frame,
    },
};

use super::LogQuery;

fn cmd() -> SdReqLogRO {
    SdReqLogRO::Query(SdReqLogQuery {
        filter: SdReqLogQueryFilter { unit: None },
        pos: SdReqPagePos::Start(0),
        asc: true,
        limit: 10,
    })
}

#[tokio::test]
async fn log_query_returns_data_info_with_empty_page() {
    let di = SdResLogDataInfo {
        db_log_path: Some("/tmp/log.db".to_string()),
        log_file_dir: None,
    };

    let q = LogQuery::spawn(di, &SysdLimit::default());
    let (tx, rx) = oneshot::channel();
    q.send(cmd(), false, false, tx).await.unwrap();

    match rx.await.unwrap() {
        SdRes::Logs(log) => {
            assert_eq!(log.di.db_log_path.as_deref(), Some("/tmp/log.db"));
            assert_eq!(log.di.log_file_dir, None);
            assert_eq!(log.page.total, 0);
            assert_eq!(log.page.cursor, None);
            assert!(log.page.list.is_empty());
        }
        other => panic!("expect logs response, got {:?}", other),
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn ro_query_forwards_to_subprocess() {
    let di = SdResLogDataInfo {
        db_log_path: Some("/tmp/log.db".to_string()),
        log_file_dir: None,
    };
    let resp = SdRes::Logs(SdResLog {
        di: SdResLogDataInfo {
            db_log_path: None,
            log_file_dir: None,
        },
        page: SdResLogPage {
            total: 7,
            cursor: None,
            list: Vec::new(),
        },
    });
    let json = encode_frame(&resp).unwrap();
    let script = format!("read line; printf '%s\\n' '{}'", json);
    let fake_cmd = move || vec!["sh".to_string(), "-c".to_string(), script.clone()];

    let q = LogQuery::spawn_with(di, &SysdLimit::default(), std::sync::Arc::new(fake_cmd));
    let (tx, rx) = oneshot::channel();
    q.send(cmd(), true, false, tx).await.unwrap();

    match rx.await.unwrap() {
        SdRes::Logs(log) => {
            assert_eq!(log.page.total, 7);
            assert_eq!(log.di.db_log_path, None);
            assert!(log.page.list.is_empty());
        }
        other => panic!("expect proxy logs response, got {:?}", other),
    }

    q.exit().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn non_ro_query_not_blocked_by_busy_ro_query() {
    let di = SdResLogDataInfo {
        db_log_path: Some("/tmp/log.db".to_string()),
        log_file_dir: None,
    };
    // 假进程不读取 stdin, 让 ro 查询一直等待响应, 从而占用串行标记.
    let fake_cmd = || vec!["sh".to_string(), "-c".to_string(), "sleep 30".to_string()];

    let q = LogQuery::spawn_with(
        di.clone(),
        &SysdLimit::default(),
        std::sync::Arc::new(fake_cmd),
    );

    // 第一个 ro 查询进入代理流程, 但不应阻塞 worker 处理非 ro 查询.
    let (tx1, _rx1) = oneshot::channel();
    q.send(cmd(), true, false, tx1).await.unwrap();

    let (tx2, rx2) = oneshot::channel();
    q.send(cmd(), false, false, tx2).await.unwrap();
    let res = timeout(Duration::from_secs(2), rx2)
        .await
        .expect("non-ro query should not be blocked")
        .unwrap();
    match res {
        SdRes::Logs(log) => {
            assert_eq!(log.di.db_log_path.as_deref(), Some("/tmp/log.db"));
            assert!(log.page.list.is_empty());
        }
        other => panic!("expect data-info response, got {:?}", other),
    }

    q.exit().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn ro_query_busy_returns_error() {
    let di = SdResLogDataInfo {
        db_log_path: Some("/tmp/log.db".to_string()),
        log_file_dir: None,
    };
    // 假进程不读取 stdin, 让第一个查询一直等待响应, 从而占用串行标记.
    let fake_cmd = || vec!["sh".to_string(), "-c".to_string(), "sleep 30".to_string()];

    let q = LogQuery::spawn_with(di, &SysdLimit::default(), std::sync::Arc::new(fake_cmd));

    let (tx1, _rx1) = oneshot::channel();
    q.send(cmd(), true, false, tx1).await.unwrap();

    let (tx2, rx2) = oneshot::channel();
    q.send(cmd(), true, false, tx2).await.unwrap();
    match rx2.await.unwrap() {
        SdRes::Err(SdResErr::M(m)) => assert!(m.contains("running")),
        other => panic!("expect busy error, got {:?}", other),
    }

    q.exit().await;
}
