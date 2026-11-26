//! proc 模块测试.

use super::read_log_chunk;

#[tokio::test]
async fn read_log_chunk_caps_buffer() {
    use tokio::io::BufReader;

    // 完整一行: 返回整行并消费换行.
    let mut r = BufReader::new(&b"abc\nrest"[..]);
    let (buf, ended) = read_log_chunk(&mut r, 8).await.unwrap().unwrap();
    assert_eq!(buf, b"abc");
    assert!(ended);

    // 超长行: 每次最多返回 max 字节, 不无限增长.
    let mut r = BufReader::new(&b"1234567890"[..]);
    let (buf, ended) = read_log_chunk(&mut r, 4).await.unwrap().unwrap();
    assert_eq!(buf, b"1234");
    assert!(!ended);
    let (buf, ended) = read_log_chunk(&mut r, 4).await.unwrap().unwrap();
    assert_eq!(buf, b"5678");
    assert!(!ended);
    // 最后一段 (无换行).
    let (buf, ended) = read_log_chunk(&mut r, 4).await.unwrap().unwrap();
    assert_eq!(buf, b"90");
    assert!(!ended);
    assert!(read_log_chunk(&mut r, 4).await.unwrap().is_none());
}
