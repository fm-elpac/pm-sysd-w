//! batch 模块测试.

use std::{sync::mpsc, thread, time::Duration};

use super::{BatchIn, BatchOut, CleanReq, LogBatch, LogBuffer, batch_worker, log_msg_size};
use crate::{conf::limit::SysdLimit, jsonl::SdResLogI};

/// 构造一条测试日志
fn log(ts: &str, level: &str, unit: Option<&str>, msg: &str) -> SdResLogI {
    SdResLogI {
        ts: ts.to_string(),
        level: level.to_string(),
        unit: unit.map(|s| s.to_string()),
        src: "s".to_string(),
        seq: 0,
        msg: msg.to_string(),
    }
}

#[test]
fn log_msg_size_sums_fields() {
    // ts(2) + level(4) + unit(4) + src(1) + seq(1) + msg(5)
    let m = log("ts", "info", Some("unit"), "hello");
    assert_eq!(log_msg_size(&m), 17);

    // ts(2) + level(4) + src(1) + seq(1) + msg(5)
    let m = log("ts", "info", None, "hello");
    assert_eq!(log_msg_size(&m), 13);
}

#[test]
fn log_buffer_push_and_take() {
    let mut buf = LogBuffer::new(10, 1024, Duration::from_millis(1000));
    assert!(buf.is_empty());
    assert_eq!(buf.len(), 0);

    buf.push(log("t", "i", None, "a"));
    buf.push(log("t", "i", None, "b"));
    assert!(!buf.is_empty());
    assert_eq!(buf.len(), 2);

    let taken = buf.take();
    assert_eq!(taken.len(), 2);
    assert_eq!(taken[0].msg.as_str(), "a");
    assert_eq!(taken[1].msg.as_str(), "b");
    // take 清空缓冲区
    assert!(buf.is_empty());
    assert_eq!(buf.len(), 0);

    // take 后计数清零, 可继续写入
    buf.push(log("t", "i", None, "c"));
    assert_eq!(buf.len(), 1);
    assert_eq!(buf.take()[0].msg.as_str(), "c");
}

#[test]
fn log_buffer_drops_oldest_on_count_full() {
    let mut buf = LogBuffer::new(2, 1024, Duration::from_millis(1000));
    buf.push(log("t", "i", None, "a"));
    buf.push(log("t", "i", None, "b"));
    buf.push(log("t", "i", None, "c"));
    assert_eq!(buf.len(), 2);

    let taken = buf.take();
    assert_eq!(taken[0].msg.as_str(), "b");
    assert_eq!(taken[1].msg.as_str(), "c");
}

#[test]
fn log_buffer_drops_oldest_on_size_full() {
    // 每条日志大小 = ts(1) + level(1) + src(1) + seq(1) + msg(3) = 7 字节
    let mut buf = LogBuffer::new(10, 14, Duration::from_millis(1000));
    buf.push(log("t", "i", None, "aaa"));
    buf.push(log("t", "i", None, "bbb"));
    assert_eq!(buf.len(), 2);

    // 再放一条会超出 12 字节, 丢掉最旧的 aaa
    buf.push(log("t", "i", None, "ccc"));
    assert_eq!(buf.len(), 2);

    let taken = buf.take();
    assert_eq!(taken[0].msg.as_str(), "bbb");
    assert_eq!(taken[1].msg.as_str(), "ccc");
}

#[test]
fn log_buffer_drops_oversized_or_zero_limit() {
    // 单条日志超过总大小限制, 直接丢弃
    let mut buf = LogBuffer::new(10, 4, Duration::from_millis(1000));
    buf.push(log("t", "i", None, "aaa")); // 大小 7 > 4
    assert_eq!(buf.len(), 0);

    // count 限制为 0, 任何日志都无法容纳
    let mut buf = LogBuffer::new(0, 1024, Duration::from_millis(1000));
    buf.push(log("t", "i", None, "aaa"));
    assert_eq!(buf.len(), 0);
}

#[test]
fn log_buffer_pop_front_adjusts_bytes() {
    let mut buf = LogBuffer::new(10, 1024, Duration::from_millis(1000));
    buf.push(log("t", "i", None, "a"));
    buf.push(log("t", "i", None, "b"));
    assert_eq!(buf.len(), 2);

    buf.pop_front();
    assert_eq!(buf.len(), 1);
    assert_eq!(buf.take()[0].msg.as_str(), "b");
}

/// 启动批发线程并返回发送端与线程句柄
fn spawn_worker(
    count_limit: usize,
    byte_limit: usize,
) -> (mpsc::Sender<BatchIn>, thread::JoinHandle<()>) {
    let (tx, rx) = mpsc::channel::<BatchIn>();
    let handle = thread::spawn(move || {
        batch_worker(rx, count_limit, byte_limit, Duration::from_millis(1000));
    });
    (tx, handle)
}

#[test]
fn batch_worker_delivers_logs() {
    let (tx, handle) = spawn_worker(10, 1024);
    tx.send(BatchIn::Log(vec![
        log("t", "i", None, "a"),
        log("t", "i", None, "b"),
    ]))
    .unwrap();

    let (resp_tx, resp_rx) = mpsc::channel();
    tx.send(BatchIn::Get(resp_tx)).unwrap();

    let out = resp_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    assert_eq!(out.len(), 1);
    match &out[0] {
        BatchOut::Log(logs) => {
            assert_eq!(logs.len(), 2);
            assert_eq!(logs[0].msg.as_str(), "a");
            assert_eq!(logs[1].msg.as_str(), "b");
        }
        other => panic!("unexpected batch out: {:?}", other),
    }

    drop(tx);
    handle.join().unwrap();
}

#[test]
fn batch_worker_orders_log_flush_clean() {
    let (tx, handle) = spawn_worker(10, 1024);
    tx.send(BatchIn::Log(vec![log("t", "i", None, "a")]))
        .unwrap();
    let (flush_tx, _flush_rx) = tokio::sync::oneshot::channel();
    tx.send(BatchIn::Flush(flush_tx)).unwrap();
    let (clean_tx, _clean_rx) = tokio::sync::oneshot::channel();
    tx.send(BatchIn::Clean(CleanReq {
        before: "before".to_string(),
        total_byte: 1000,
        reply: clean_tx,
    }))
    .unwrap();

    let (resp_tx, resp_rx) = mpsc::channel();
    tx.send(BatchIn::Get(resp_tx)).unwrap();

    let out = resp_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    assert_eq!(out.len(), 3);
    assert!(matches!(&out[0], BatchOut::Log(_)));
    assert!(matches!(&out[1], BatchOut::Flush(_)));
    assert!(matches!(&out[2], BatchOut::Clean(c) if c.before == "before" && c.total_byte == 1000));

    drop(tx);
    handle.join().unwrap();
}

#[test]
fn batch_worker_waits_for_data_before_replying() {
    let (tx, handle) = spawn_worker(10, 1024);
    let (resp_tx, resp_rx) = mpsc::channel();
    // 先发 Get, 此时没有可发送内容
    tx.send(BatchIn::Get(resp_tx)).unwrap();
    // 再发 Log, 批发线程应合并后一起回复 (不会先回空货)
    tx.send(BatchIn::Log(vec![log("t", "i", None, "a")]))
        .unwrap();

    let out = resp_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    assert_eq!(out.len(), 1);
    assert!(matches!(&out[0], BatchOut::Log(logs) if logs.len() == 1));

    drop(tx);
    handle.join().unwrap();
}

#[test]
fn log_batch_spawn_send_and_get() {
    let limit = SysdLimit::default();
    let batch = LogBatch::spawn(&limit).unwrap();

    batch
        .send(BatchIn::Log(vec![log("t", "i", None, "a")]))
        .unwrap();

    let (resp_tx, resp_rx) = mpsc::channel();
    batch.send(BatchIn::Get(resp_tx)).unwrap();

    let out = resp_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    assert_eq!(out.len(), 1);
    assert!(matches!(&out[0], BatchOut::Log(logs) if logs.len() == 1));

    // 所有句柄 drop 后批发线程退出
    drop(batch);
}
