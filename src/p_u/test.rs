//! p_u 模块测试 (顶层通用项).

use super::PuError;

#[test]
fn display_variants() {
    assert_eq!(PuError::Ipc("x".to_string()).to_string(), "p_u: x");
    assert_eq!(PuError::NotFound("x".to_string()).to_string(), "p_u: x");
    assert_eq!(PuError::Permission("x".to_string()).to_string(), "p_u: x");
    assert_eq!(PuError::Msg("x".to_string()).to_string(), "x");
}
