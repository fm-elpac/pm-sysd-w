//! hello 模块测试.

use super::{Hello, PROTOCOL_VERSION, VERSION, check_version, decode_hello, encode_hello};

#[test]
fn new() {
    let h = Hello::new();
    assert_eq!(h.protocol, PROTOCOL_VERSION);
    assert_eq!(h.data.version, VERSION);
}

#[test]
fn roundtrip() {
    let h = Hello::new();
    let line = encode_hello(&h).unwrap();
    let h2 = decode_hello(&line).unwrap();
    assert_eq!(h2.protocol, h.protocol);
    assert_eq!(h2.data.version, h.data.version);
    check_version(&h2).unwrap();
}

#[test]
fn json_shape() {
    let line = encode_hello(&Hello::new()).unwrap();
    assert!(line.contains("\"pm-sysd-w\":1"));
    assert!(line.contains("\"data\":{"));
}

#[test]
fn check_version_protocol_mismatch() {
    let mut h = Hello::new();
    h.protocol = 2;
    let e = check_version(&h).unwrap_err();
    assert_eq!(
        e.to_string(),
        "protocol version mismatch: local `1`, remote `2`"
    );
}

#[test]
fn check_version_software_mismatch() {
    let mut h = Hello::new();
    h.data.version = "0.0.0".into();
    let e = check_version(&h).unwrap_err();
    assert_eq!(
        e.to_string(),
        format!(
            "software version mismatch: local `{}`, remote `0.0.0`",
            VERSION
        )
    );
}

#[test]
fn decode_hello_invalid() {
    assert!(decode_hello("not json").is_err());
}
