//! 运行时 locale 检测与设置.

/// 检测环境 locale, 并设置为 `rust-i18n` 的当前 locale.
///
/// 本项目只提供 `en` 与 `zh-CN` 两种 locale, 默认 (回退) 为 `en`.
/// 检测到以 `zh` 开头的 locale (例如 `zh-CN`, `zh`, `zh_CN`) 时使用
/// `zh-CN`, 其余一律回退 `en`.
pub fn set_default_locale() {
    let locale = sys_locale::get_locale()
        .map(|l| match_locale(&l))
        .unwrap_or_else(|| "en".to_string());
    rust_i18n::set_locale(&locale);
}

/// 把系统 locale 映射为本项目支持的 locale
fn match_locale(locale: &str) -> String {
    let primary = locale.split(['-', '_']).next().unwrap_or("");
    if primary.eq_ignore_ascii_case("zh") {
        "zh-CN".to_string()
    } else {
        "en".to_string()
    }
}
