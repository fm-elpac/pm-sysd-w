//! `logd::i::unit` 模块测试 (lost 汇总格式化 与 unit 汇集 task)

use std::{collections::BTreeMap, time::Duration};

use tokio::sync::{mpsc, oneshot};

use crate::{
    conf::limit::SysdLimit,
    jsonl::SdResLogI,
    logd::{BatchIn, BatchOut, LEVEL_INFO, LEVEL_LOST, LogBatch, LogUnitSender},
};

use super::{M, format_lost, unit_worker};

#[test]
fn format_lost_with_levels() {
    let mut levels = BTreeMap::new();
    levels.insert("info".to_string(), 3);
    levels.insert("error".to_string(), 2);
    assert_eq!(format_lost(5, &levels), "lost 5 (error 2, info 3)");
}

#[test]
fn format_lost_without_levels() {
    assert_eq!(format_lost(0, &BTreeMap::new()), "lost 0");
}

/// 构造一条测试日志
fn log(level: &str, msg: &str) -> SdResLogI {
    SdResLogI {
        ts: "ts".to_string(),
        level: level.to_string(),
        unit: None,
        src: "s".to_string(),
        seq: 0,
        msg: msg.to_string(),
    }
}

/// 从日志批发线程取一批货
fn batch_get(batch: &LogBatch) -> Vec<BatchOut> {
    let (resp_tx, resp_rx) = std::sync::mpsc::channel();
    batch.send(BatchIn::Get(resp_tx)).unwrap();
    resp_rx.recv_timeout(Duration::from_secs(1)).unwrap()
}

#[tokio::test]
async fn unit_worker_forwards_without_rate_limit() {
    let limit = SysdLimit::default();
    let batch = LogBatch::spawn(&limit).unwrap();

    let (tx, rx) = mpsc::channel(8);
    let feed = tx.clone();
    let sender = LogUnitSender {
        unit: Some("u".to_string()),
        tx,
        line_byte: 1024,
        warn_interval_min: Duration::from_millis(1000),
        channel_capacity_n: 8,
    };
    tokio::spawn(unit_worker(
        rx,
        batch.clone(),
        sender,
        Duration::from_millis(1000),
        Duration::ZERO,
        0,
    ));

    feed.send(M::Batch(BatchIn::Log(vec![
        log(LEVEL_INFO, "a"),
        log(LEVEL_INFO, "b"),
    ])))
    .await
    .unwrap();

    // Flush 屏障: 之前的日志已投递到日志批发线程
    let (ack_tx, ack_rx) = oneshot::channel();
    feed.send(M::Batch(BatchIn::Flush(ack_tx))).await.unwrap();
    ack_rx.await.unwrap();

    let out = batch_get(&batch);
    assert_eq!(out.len(), 1);
    match &out[0] {
        BatchOut::Log(logs) => {
            assert_eq!(logs.len(), 2);
            assert_eq!(logs[0].msg, "a");
            assert_eq!(logs[1].msg, "b");
        }
        other => panic!("unexpected batch out: {:?}", other),
    }

    drop(feed);
}

#[tokio::test]
async fn unit_worker_exits_on_command() {
    let limit = SysdLimit::default();
    let batch = LogBatch::spawn(&limit).unwrap();

    let (tx, rx) = mpsc::channel(8);
    let feed = tx.clone();
    let sender = LogUnitSender {
        unit: Some("u".to_string()),
        tx,
        line_byte: 1024,
        warn_interval_min: Duration::from_millis(1000),
        channel_capacity_n: 8,
    };
    let task = tokio::spawn(unit_worker(
        rx,
        batch,
        sender,
        Duration::from_millis(1000),
        Duration::ZERO,
        0,
    ));

    // 收到 Exit 后 task 返回, 通道随之关闭
    feed.send(M::Exit).await.unwrap();
    task.await.unwrap();
    assert!(feed.send(M::Exit).await.is_err());
}

#[tokio::test(start_paused = true)]
async fn unit_worker_set_limit_updates_rate_limit() {
    let limit = SysdLimit::default();
    let batch = LogBatch::spawn(&limit).unwrap();

    let (tx, rx) = mpsc::channel(8);
    let feed = tx.clone();
    let sender = LogUnitSender {
        unit: Some("u".to_string()),
        tx,
        line_byte: 1024,
        warn_interval_min: Duration::from_millis(1000),
        channel_capacity_n: 8,
    };
    let task = tokio::spawn(unit_worker(
        rx,
        batch.clone(),
        sender,
        Duration::from_millis(1000),
        Duration::ZERO,
        0,
    ));

    // 初始不限速: 4 条全部转发
    feed.send(M::Batch(BatchIn::Log(vec![
        log(LEVEL_INFO, "a"),
        log(LEVEL_INFO, "b"),
        log(LEVEL_INFO, "c"),
        log(LEVEL_INFO, "d"),
    ])))
    .await
    .unwrap();

    let (ack_tx, ack_rx) = oneshot::channel();
    feed.send(M::Batch(BatchIn::Flush(ack_tx))).await.unwrap();
    ack_rx.await.unwrap();

    let out = batch_get(&batch);
    assert_eq!(out.len(), 1);
    match &out[0] {
        BatchOut::Log(logs) => assert_eq!(logs.len(), 4),
        other => panic!("unexpected batch out: {:?}", other),
    }

    // 运行时开启限速: 下一窗口只接受 burst=2 条
    feed.send(M::SetLimit {
        interval: Duration::from_secs(1),
        burst: 2,
    })
    .await
    .unwrap();
    feed.send(M::Batch(BatchIn::Log(vec![
        log(LEVEL_INFO, "e"),
        log(LEVEL_INFO, "f"),
        log(LEVEL_INFO, "g"),
        log(LEVEL_INFO, "h"),
    ])))
    .await
    .unwrap();

    let (ack_tx, ack_rx) = oneshot::channel();
    feed.send(M::Batch(BatchIn::Flush(ack_tx))).await.unwrap();
    ack_rx.await.unwrap();

    let out = batch_get(&batch);
    assert_eq!(out.len(), 1);
    match &out[0] {
        BatchOut::Log(logs) => {
            assert_eq!(logs.len(), 2);
            assert_eq!(logs[0].msg, "e");
            assert_eq!(logs[1].msg, "f");
        }
        other => panic!("unexpected batch out: {:?}", other),
    }

    // 推进到窗口结束, 触发 lost 汇总
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_secs(1)).await;
    tokio::task::yield_now().await;

    let out = batch_get(&batch);
    assert_eq!(out.len(), 1);
    match &out[0] {
        BatchOut::Log(logs) => {
            assert_eq!(logs.len(), 1);
            assert_eq!(logs[0].level, LEVEL_LOST);
            assert_eq!(logs[0].msg, "lost 2 (info 2)");
        }
        other => panic!("unexpected batch out: {:?}", other),
    }

    feed.send(M::Exit).await.unwrap();
    task.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn unit_worker_rate_limits_and_reports_lost() {
    let limit = SysdLimit::default();
    let batch = LogBatch::spawn(&limit).unwrap();

    let (tx, rx) = mpsc::channel(8);
    let feed = tx.clone();
    let sender = LogUnitSender {
        unit: Some("u".to_string()),
        tx,
        line_byte: 1024,
        warn_interval_min: Duration::from_millis(1000),
        channel_capacity_n: 8,
    };
    tokio::spawn(unit_worker(
        rx,
        batch.clone(),
        sender,
        Duration::from_millis(1000),
        Duration::from_secs(1),
        2,
    ));

    feed.send(M::Batch(BatchIn::Log(vec![
        log(LEVEL_INFO, "a"),
        log(LEVEL_INFO, "b"),
        log(LEVEL_INFO, "c"),
        log(LEVEL_INFO, "d"),
    ])))
    .await
    .unwrap();

    let (ack_tx, ack_rx) = oneshot::channel();
    feed.send(M::Batch(BatchIn::Flush(ack_tx))).await.unwrap();
    ack_rx.await.unwrap();

    // 第一个窗口只接受 burst=2 条
    let out = batch_get(&batch);
    assert_eq!(out.len(), 1);
    match &out[0] {
        BatchOut::Log(logs) => {
            assert_eq!(logs.len(), 2);
            assert_eq!(logs[0].msg, "a");
            assert_eq!(logs[1].msg, "b");
        }
        other => panic!("unexpected batch out: {:?}", other),
    }

    // 推进到窗口结束, 触发 lost 汇总
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_secs(1)).await;
    tokio::task::yield_now().await;

    let out = batch_get(&batch);
    assert_eq!(out.len(), 1);
    match &out[0] {
        BatchOut::Log(logs) => {
            assert_eq!(logs.len(), 1);
            assert_eq!(logs[0].level, LEVEL_LOST);
            assert_eq!(logs[0].msg, "lost 2 (info 2)");
        }
        other => panic!("unexpected batch out: {:?}", other),
    }

    drop(feed);
}

/// 相同限速参数的 `SetLimit` 应为 no-op: 不结束当前窗口, 不清空已丢弃计数.
#[tokio::test(start_paused = true)]
async fn unit_worker_set_limit_same_is_noop() {
    let limit = SysdLimit::default();
    let batch = LogBatch::spawn(&limit).unwrap();

    let (tx, rx) = mpsc::channel(8);
    let feed = tx.clone();
    let sender = LogUnitSender {
        unit: Some("u".to_string()),
        tx,
        line_byte: 1024,
        warn_interval_min: Duration::from_millis(1000),
        channel_capacity_n: 8,
    };
    let task = tokio::spawn(unit_worker(
        rx,
        batch.clone(),
        sender,
        Duration::from_millis(1000),
        Duration::from_secs(1),
        1,
    ));

    // burst=1: 转发第一条, 丢弃后两条
    feed.send(M::Batch(BatchIn::Log(vec![
        log(LEVEL_INFO, "a"),
        log(LEVEL_INFO, "b"),
        log(LEVEL_INFO, "c"),
    ])))
    .await
    .unwrap();
    let (ack_tx, ack_rx) = oneshot::channel();
    feed.send(M::Batch(BatchIn::Flush(ack_tx))).await.unwrap();
    ack_rx.await.unwrap();
    let out = batch_get(&batch);
    assert_eq!(out.len(), 1);

    // 相同参数: 窗口继续, 之后两条仍被丢弃 (总丢弃 4)
    feed.send(M::SetLimit {
        interval: Duration::from_secs(1),
        burst: 1,
    })
    .await
    .unwrap();
    feed.send(M::Batch(BatchIn::Log(vec![
        log(LEVEL_INFO, "d"),
        log(LEVEL_INFO, "e"),
    ])))
    .await
    .unwrap();

    // 推进到窗口结束, 只应有 lost 汇总
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_secs(1)).await;
    tokio::task::yield_now().await;

    let out = batch_get(&batch);
    assert_eq!(out.len(), 1);
    match &out[0] {
        BatchOut::Log(logs) => {
            assert_eq!(logs.len(), 1);
            assert_eq!(logs[0].level, LEVEL_LOST);
            assert_eq!(logs[0].msg, "lost 4 (info 4)");
        }
        other => panic!("unexpected batch out: {:?}", other),
    }

    feed.send(M::Exit).await.unwrap();
    task.await.unwrap();
}
