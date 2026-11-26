//! pm-sysd-log 的 pm-sysd-w 专属输出.
//!
//! 这里存放 `pm-sysd-log --clean` 的清理结果打印. 模仿 journalctl 的渲染函数
//! (`print_logs`) 在 `sysu::log`.

use crate::jsonl::SdResLogClean;

/// 打印帮助
pub fn print_help() {
    println!("{}", t!("cli.log.help"));
}

/// 打印 `pm-sysd-log --clean` 的清理结果
pub fn print_log_clean(r: &SdResLogClean) {
    match (r.cleaned_count, r.retained_count) {
        (Some(cleaned_count), Some(retained_count)) => println!(
            "{}",
            t!(
                "cli.log.clean_result_count",
                cleaned_count = cleaned_count,
                retained_count = retained_count,
                cleaned_byte = r.cleaned_byte,
                retained_byte = r.retained_byte
            )
        ),
        _ => println!(
            "{}",
            t!(
                "cli.log.clean_result_byte",
                cleaned_byte = r.cleaned_byte,
                retained_byte = r.retained_byte
            )
        ),
    }
}
