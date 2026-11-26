//! p_w::error 测试.

use super::PwError;

#[test]
fn display_variants() {
    assert_eq!(PwError::Ipc("x".to_string()).to_string(), "p_w: x");
    assert_eq!(PwError::NotFound("x".to_string()).to_string(), "p_w: x");
    assert_eq!(PwError::Permission("x".to_string()).to_string(), "p_w: x");
    assert_eq!(PwError::Msg("x".to_string()).to_string(), "x");
}
