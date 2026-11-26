//! pm-sysd-w: 胖喵稳哒.
//!
//! Systemd style on Windows.
//!
//! 模仿 systemd 的风格与使用体验, 但只实现其中的一小部分功能 (subset).
#![deny(unsafe_code)]

#[macro_use]
extern crate rust_i18n;

i18n!("locales", fallback = "en");

#[cfg(feature = "cli")]
pub mod cli;

pub mod conf;
pub mod db;
pub mod error;
pub mod i18n;
pub mod jsonl;
pub mod logd;
pub mod pa;
pub mod sysd;
pub mod sysu;

#[cfg(target_os = "linux")]
pub mod p_u;
#[cfg(target_os = "windows")]
pub mod p_w;

#[cfg(test)]
mod test;

pub use error::PmSysdWError;
