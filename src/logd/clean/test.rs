//! logd::clean 模块测试 (手动清理并发拒绝 与 辅助函数).

use std::{
    fs,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

use tokio::sync::oneshot;

use crate::{
    conf::limit::SysdLimit,
    jsonl::{SdRes, SdResLogClean},
    logd::{BatchIn, BatchOut, LogBatch, LogClean, LogDataLoc},
    test::TempDir,
};

use super::{data_total_size, retention_before, try_acquire};

/// 启动清理调度, 自动清理间隔设为很大的值, 测试期间不触发.
fn spawn_clean(batch: LogBatch) -> LogClean {
    LogClean::spawn(
        batch,
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_secs(0),
        u64::MAX,
        None,
    )
}

#[tokio::test]
async fn clean_rejects_when_cleanup_running() {
    let limit = SysdLimit::default();
    let batch = LogBatch::spawn(&limit).unwrap();
    let clean = spawn_clean(batch.clone());

    // 第 1 个手动清理: 没有写入线程取货, 清理会一直处于运行中
    let (reply1, reply1_rx) = oneshot::channel();
    clean.clean(reply1).await.unwrap();

    // 第 2 个手动清理: 应立即回复错误, 不阻塞等待第 1 个清理完成
    let (reply2, reply2_rx) = oneshot::channel();
    clean.clean(reply2).await.unwrap();
    match reply2_rx.await.unwrap() {
        SdRes::Err(_) => {}
        other => panic!("expected error when cleanup running, got {:?}", other),
    }

    // 模拟日志写入线程取货, 并完成第 1 个手动清理
    let (out_tx, out_rx) = mpsc::channel::<Vec<BatchOut>>();
    batch.send(BatchIn::Get(out_tx)).unwrap();
    let out = tokio::task::spawn_blocking(move || out_rx.recv_timeout(Duration::from_secs(1)))
        .await
        .unwrap()
        .unwrap();

    let mut cleaned = false;
    for cmd in out {
        if let BatchOut::Clean(cmd) = cmd {
            cmd.reply
                .send(Ok(SdResLogClean {
                    cleaned_count: Some(0),
                    retained_count: Some(0),
                    cleaned_byte: 0,
                    retained_byte: 0,
                }))
                .unwrap();
            cleaned = true;
        }
    }
    assert!(cleaned);

    assert!(matches!(reply1_rx.await.unwrap(), SdRes::LogClean(_)));

    clean.exit().await;
}

#[test]
fn try_acquire_claims_once() {
    let running = Arc::new(AtomicBool::new(false));
    assert!(try_acquire(&running));
    assert!(!try_acquire(&running));
    running.store(false, Ordering::Release);
    assert!(try_acquire(&running));
}

#[test]
fn retention_before_is_iso8601_in_past() {
    let before = retention_before(Duration::from_secs(60));
    let parsed = chrono::DateTime::parse_from_rfc3339(&before).unwrap();
    let delta = (chrono::Utc::now() - parsed.with_timezone(&chrono::Utc)).num_seconds();
    // 允许小误差
    assert!((delta - 60).abs() <= 5, "delta = {}", delta);
}

#[test]
fn data_total_size_db_returns_file_len() {
    let dir = TempDir::new("logd-clean");
    let path = dir.path().join("log.db");
    fs::write(&path, b"0123456789").unwrap();

    let size = data_total_size(&LogDataLoc::Db(path.to_string_lossy().into_owned())).unwrap();
    assert_eq!(size, 10);
}
