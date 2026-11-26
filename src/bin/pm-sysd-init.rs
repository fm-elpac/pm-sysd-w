//! pm-sysd-init 命令行入口
#![deny(unsafe_code)]

use std::process::ExitCode;

#[macro_use]
extern crate rust_i18n;

i18n!("locales", fallback = "en");

use pm_bin::{cli_arg, init_env_logger, pm_init};
pm_init!();

use pm_sysd_w::{cli::init, i18n::set_default_locale};

fn main() -> Result<(), ExitCode> {
    init_env_logger();
    set_default_locale();

    if let Some(a) = cli_arg(print_version) {
        if a.first().map(String::as_str) == Some("--reload") {
            init::main_reload(&a)
        } else {
            init::main(a, print_version)
        }
    } else {
        // pm-bin 会处理 --version 和 --版本
        Ok(())
    }
}
