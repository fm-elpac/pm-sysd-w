//! `logd::i::unit` 模块测试 (lost 汇总格式化 与 unit 汇集 task)

use std::{collections::BTreeMap, time::Duration};

use tokio::sync::{mpsc, oneshot};

use crate::{
    conf::limit::SysdLimit,
    jsonl::SdResLogI,
    logd::{BatchIn, BatchOut, LEVEL_INFO, LEVEL_LOST, LogBatch, LogUnitSender},
};

use super::{format_lost, unit_worker};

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

    feed.send(BatchIn::Log(vec![
        log(LEVEL_INFO, "a"),
        log(LEVEL_INFO, "b"),
    ]))
    .await
    .unwrap();

    // Flush 屏障: 之前的日志已投递到日志批发线程
    let (ack_tx, ack_rx) = oneshot::channel();
    feed.send(BatchIn::Flush(ack_tx)).await.unwrap();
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

    feed.send(BatchIn::Log(vec![
        log(LEVEL_INFO, "a"),
        log(LEVEL_INFO, "b"),
        log(LEVEL_INFO, "c"),
        log(LEVEL_INFO, "d"),
    ]))
    .await
    .unwrap();

    let (ack_tx, ack_rx) = oneshot::channel();
    feed.send(BatchIn::Flush(ack_tx)).await.unwrap();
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
