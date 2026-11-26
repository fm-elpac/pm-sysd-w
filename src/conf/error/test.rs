//! conf::error 模块测试.

use super::ConfError;

#[test]
fn display_variants() {
    assert_eq!(ConfError::Pm("x".to_string()).to_string(), "conf: x");
    assert_eq!(ConfError::BadUnit("x".to_string()).to_string(), "conf: x");
    assert_eq!(ConfError::BadEnv("x".to_string()).to_string(), "conf: x");
    assert_eq!(ConfError::Msg("x".to_string()).to_string(), "x");
}
