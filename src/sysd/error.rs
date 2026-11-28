//! sysd 模块错误.

use std::{error::Error, fmt};

use serde::Serialize;

/// sysd 模块错误.
#[derive(Debug, Clone, Serialize)]
pub enum SysdError {
    /// 操作 失败 (携带消息)
    Failed(String),
    /// 通用错误 (携带消息)
    Msg(String),
}

impl SysdError {
    /// 构造操作失败错误
    pub fn failed(msg: impl Into<String>) -> Self {
        Self::Failed(msg.into())
    }
}

impl Error for SysdError {}

impl fmt::Display for SysdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Failed(m) => write!(f, "sysd: {}", m),
            Self::Msg(m) => write!(f, "{}", m),
        }
    }
}
