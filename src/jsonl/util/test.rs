//! util 模块测试.

use super::super::req::SdReq;
use super::decode_frame;

#[test]
fn decode_frame_invalid() {
    assert!(decode_frame::<SdReq>("not json").is_err());
    assert!(decode_frame::<SdReq>("{}").is_err());
}
