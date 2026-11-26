//! logd::error 模块测试.

use super::LogdError;

#[test]
fn display_formats_variants() {
    assert_eq!(LogdError::Db("x".to_string()).to_string(), "logd: x");
    assert_eq!(LogdError::Io("x".to_string()).to_string(), "logd: x");
    assert_eq!(LogdError::Busy("x".to_string()).to_string(), "logd: x");
    assert_eq!(LogdError::Msg("x".to_string()).to_string(), "x");
}
