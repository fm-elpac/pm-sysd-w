//! 时间数据的格式化输出

use chrono::{DateTime, Local, Utc};

/// 把 Unix 毫秒时间戳格式化为 `status` 的 `Active:` 行 `since` 部分.
///
/// 绝对时间模仿 systemd 的默认格式 (`%a %Y-%m-%d %H:%M:%S`, 本地时区),
/// 相对时间见 [`format_relative`].
pub fn format_status_since(ms: i64) -> String {
    let Some(dt) = DateTime::<Utc>::from_timestamp_millis(ms) else {
        return String::new();
    };
    let abs = dt.with_timezone(&Local).format("%a %Y-%m-%d %H:%M:%S");
    format!(" since {}; {}", abs, format_relative(ms))
}

const USEC_PER_MSEC: u64 = 1_000;
const USEC_PER_SEC: u64 = 1_000_000;
const USEC_PER_MINUTE: u64 = 60 * USEC_PER_SEC;
const USEC_PER_HOUR: u64 = 60 * USEC_PER_MINUTE;
const USEC_PER_DAY: u64 = 24 * USEC_PER_HOUR;
const USEC_PER_WEEK: u64 = 7 * USEC_PER_DAY;
const USEC_PER_YEAR: u64 = USEC_PER_DAY * 3652425 / 10000;
const USEC_PER_MONTH: u64 = USEC_PER_YEAR / 12;

/// 把 Unix 毫秒时间戳格式化为 `... ago` 形式 (模仿 systemd 的
/// `format_timestamp_relative`).
pub fn format_relative(ms: i64) -> String {
    let now_ms = Utc::now().timestamp_millis();
    let d = ((now_ms - ms).max(0) as u64) * USEC_PER_MSEC;

    let unit = |n: u64, one: &str, many: &str| -> String {
        format!("{} {}", n, if n == 1 { one } else { many })
    };

    if d >= USEC_PER_YEAR {
        return format!(
            "{} {} ago",
            unit(d / USEC_PER_YEAR, "year", "years"),
            unit((d % USEC_PER_YEAR) / USEC_PER_MONTH, "month", "months"),
        );
    }
    if d >= USEC_PER_MONTH {
        return format!(
            "{} {} ago",
            unit(d / USEC_PER_MONTH, "month", "months"),
            unit((d % USEC_PER_MONTH) / USEC_PER_DAY, "day", "days"),
        );
    }
    if d >= USEC_PER_WEEK {
        return format!(
            "{} {} ago",
            unit(d / USEC_PER_WEEK, "week", "weeks"),
            unit((d % USEC_PER_WEEK) / USEC_PER_DAY, "day", "days"),
        );
    }
    if d >= 2 * USEC_PER_DAY {
        return format!("{} ago", unit(d / USEC_PER_DAY, "day", "days"));
    }
    if d >= 25 * USEC_PER_HOUR {
        return format!("1 day {}h ago", (d - USEC_PER_DAY) / USEC_PER_HOUR);
    }
    if d >= 6 * USEC_PER_HOUR {
        return format!("{}h ago", d / USEC_PER_HOUR);
    }
    if d >= USEC_PER_HOUR {
        return format!(
            "{}h {}min ago",
            d / USEC_PER_HOUR,
            (d % USEC_PER_HOUR) / USEC_PER_MINUTE,
        );
    }
    if d >= 5 * USEC_PER_MINUTE {
        return format!("{}min ago", d / USEC_PER_MINUTE);
    }
    if d >= USEC_PER_MINUTE {
        return format!(
            "{}min {}s ago",
            d / USEC_PER_MINUTE,
            (d % USEC_PER_MINUTE) / USEC_PER_SEC,
        );
    }
    if d >= USEC_PER_SEC {
        return format!("{}s ago", d / USEC_PER_SEC);
    }
    if d >= USEC_PER_MSEC {
        return format!("{}ms ago", d / USEC_PER_MSEC);
    }
    if d > 0 {
        return format!("{}us ago", d);
    }
    "now".to_string()
}
