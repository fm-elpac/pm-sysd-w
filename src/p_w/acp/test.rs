//! p_w::acp 测试.

use super::get_acp;

#[test]
fn acp_has_encoding_rs_mapping() {
    let cp = get_acp();
    assert_ne!(cp, 0);
    assert!(
        codepage::to_encoding_no_replacement(cp).is_some(),
        "系统 ACP {} 应有 encoding_rs 映射",
        cp
    );
}
