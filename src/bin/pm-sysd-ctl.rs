//! pm-sysd-ctl 命令行入口
#![deny(unsafe_code)]

use std::process::ExitCode;

#[macro_use]
extern crate rust_i18n;

i18n!("locales", fallback = "en");

use pm_bin::{cli_arg, init_env_logger, pm_init};
pm_init!();

use pm_sysd_w::{cli::ctl, i18n::set_default_locale};

fn main() -> Result<(), ExitCode> {
    init_env_logger();
    set_default_locale();

    if let Some(a) = cli_arg(print_version) {
        ctl::main(a)
    } else {
        // pm-bin 会处理 --version 和 --版本
        Ok(())
    }
}
