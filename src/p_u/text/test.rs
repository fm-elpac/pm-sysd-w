//! p_u::text 测试.

use super::TextDecoder;

#[test]
fn decode_complete_utf8() {
    let mut d = TextDecoder::new();
    assert_eq!(d.decode("你好abc".as_bytes()).unwrap(), "你好abc");
    assert_eq!(d.finish().unwrap(), "");
}

#[test]
fn decode_empty_returns_empty() {
    let mut d = TextDecoder::new();
    assert_eq!(d.decode(b"").unwrap(), "");
    assert_eq!(d.finish().unwrap(), "");
}

#[test]
fn decode_split_char_across_buffers() {
    let mut d = TextDecoder::new();
    let b = "你".as_bytes();
    assert_eq!(b.len(), 3);

    // 前 2 字节不构成完整字符, 留到下次.
    assert_eq!(d.decode(&b[..2]).unwrap(), "");
    assert_eq!(d.decode(&b[2..]).unwrap(), "你");
    assert_eq!(d.finish().unwrap(), "");
}

#[test]
fn decode_empty_input_keeps_pending() {
    let mut d = TextDecoder::new();
    let b = "你".as_bytes();

    assert_eq!(d.decode(&b[..2]).unwrap(), "");
    // 空输入 不应丢弃 已保留的 不完整字符.
    assert_eq!(d.decode(b"").unwrap(), "");
    assert_eq!(d.decode(&b[2..]).unwrap(), "你");
    assert_eq!(d.finish().unwrap(), "");
}

#[test]
fn decode_valid_prefix_with_incomplete_tail() {
    let mut d = TextDecoder::new();
    // "hi" + "你" 前 2 字节.
    let b = "hi你".as_bytes();
    assert_eq!(d.decode(&b[..4]).unwrap(), "hi");
    assert_eq!(d.decode(&b[4..]).unwrap(), "你");
    assert_eq!(d.finish().unwrap(), "");
}

#[test]
fn decode_invalid_alone_errors_and_clears() {
    let mut d = TextDecoder::new();
    assert!(d.decode(b"\xff").is_err());
    // 出错后 内部缓冲区 被清空.
    assert_eq!(d.finish().unwrap(), "");
}

#[test]
fn decode_valid_prefix_with_invalid_tail_keeps_tail() {
    let mut d = TextDecoder::new();
    // 前 1 字节合法, 后 1 字节非法: 返回合法前缀, 非法尾留到 finish 报错.
    assert_eq!(d.decode(b"a\xff").unwrap(), "a");
    assert!(d.finish().is_err());
}

#[test]
fn finish_empty_returns_empty() {
    let mut d = TextDecoder::new();
    assert_eq!(d.finish().unwrap(), "");
}

#[test]
fn finish_incomplete_prefix_errors() {
    let mut d = TextDecoder::new();
    let b = "你".as_bytes();
    assert_eq!(d.decode(&b[..2]).unwrap(), "");
    assert!(d.finish().is_err());
}
