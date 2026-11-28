//! `logd::i::s` 模块测试 (写入拆分)

use std::time::Duration;

use tokio::sync::mpsc;

use crate::logd::{BatchIn, LogUnitSender};

use super::super::unit::M;
use super::{LEVEL_INFO, LogSrc, split_msg};

/// 构造一个可用的 [`LogUnitSender`], 同时返回内部通道接收端 (测试中丢弃).
fn sender(line_byte: usize) -> (LogUnitSender, mpsc::Receiver<M>) {
    let (tx, rx) = mpsc::channel(8);
    let s = LogUnitSender {
        unit: Some("u".to_string()),
        tx,
        line_byte,
        warn_interval_min: Duration::from_millis(1000),
        channel_capacity_n: 8,
    };
    (s, rx)
}

#[test]
fn split_msg_chunks() {
    let msg = "abcdef";
    assert_eq!(split_msg(msg, 2), vec!["ab", "cd", "ef"]);
    assert_eq!(split_msg(msg, 10), vec!["abcdef"]);

    // 在 UTF-8 字符边界拆分 (不产生 panic)
    let m = "你好世界";
    let chunks = split_msg(m, 3);
    assert_eq!(chunks.concat(), m);
}

#[test]
fn log_src_splits_and_increments_seq() {
    let (sender, _rx) = sender(2);
    let src = LogSrc::new_0(sender, "s".to_string());
    assert_eq!(src.name(), "s");

    // 超长日志按 line_byte 拆分, seq 从 0 递增
    let batch = src.log_0(LEVEL_INFO, "abcdef");
    match batch {
        BatchIn::Log(logs) => {
            assert_eq!(logs.len(), 3);
            assert_eq!(logs[0].seq, 0);
            assert_eq!(logs[0].msg, "ab");
            assert_eq!(logs[1].seq, 1);
            assert_eq!(logs[1].msg, "cd");
            assert_eq!(logs[2].seq, 2);
            assert_eq!(logs[2].msg, "ef");
            for m in &logs {
                assert_eq!(m.level, LEVEL_INFO);
                assert_eq!(m.unit.as_deref(), Some("u"));
                assert_eq!(m.src, "s");
            }
        }
        other => panic!("unexpected batch: {:?}", other),
    }

    // seq 继续递增, 不重置
    let batch = src.log_0(LEVEL_INFO, "x");
    match batch {
        BatchIn::Log(logs) => {
            assert_eq!(logs.len(), 1);
            assert_eq!(logs[0].seq, 3);
        }
        other => panic!("unexpected batch: {:?}", other),
    }
}

#[test]
fn log_src_splits_utf8_safely() {
    let (sender, _rx) = sender(3);
    let src = LogSrc::new_0(sender, "s".to_string());

    let batch = src.log_0(LEVEL_INFO, "你好世界");
    match batch {
        BatchIn::Log(logs) => {
            let msgs: Vec<&str> = logs.iter().map(|m| m.msg.as_str()).collect();
            assert_eq!(msgs, vec!["你", "好", "世", "界"]);
            let seqs: Vec<u32> = logs.iter().map(|m| m.seq).collect();
            assert_eq!(seqs, vec![0, 1, 2, 3]);
        }
        other => panic!("unexpected batch: {:?}", other),
    }
}
