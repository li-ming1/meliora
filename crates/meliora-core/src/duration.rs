//! 与领域无关的时长文本格式。
//!
//! 跨 member 共用的文本形态只在这里实现一次：`online_sources` 与 UI 都要格式化
//! 时长，而 core 不能反向依赖 ui-core，于是两边曾各写一份逐字节等价的实现
//! （改一处忘另一处就是两个界面显示不同格式）。

/// 把秒数拆成 (时, 分, 秒)；负输入钳位到零。
fn split(secs: i64) -> (i64, i64, i64) {
    let secs = secs.max(0);
    (secs / 3_600, (secs % 3_600) / 60, secs % 60)
}

/// 紧凑格式：不足 1 小时为 "m:ss"（如 "2:22"、"0:45"），达到 1 小时为
/// "h:mm:ss"（如 "1:02:03"）。等同 `format(secs, false)`。
pub fn format_compact(secs: i64) -> String {
    format(secs, false)
}

/// 时长格式：达到 1 小时为 "h:mm:ss"；不足 1 小时为 "m:ss"，`pad_minutes` 为
/// true 时分钟补零成 "mm:ss"。
pub fn format(secs: i64, pad_minutes: bool) -> String {
    let (hours, minutes, seconds) = split(secs);

    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else if pad_minutes {
        format!("{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::{format, format_compact};

    #[test]
    fn formats_minutes_with_and_without_padding() {
        assert_eq!(format(142, false), "2:22");
        assert_eq!(format(45, false), "0:45");
        assert_eq!(format(45, true), "00:45");
        assert_eq!(format(142, true), "02:22");
    }

    #[test]
    fn formats_hours_with_padded_minutes_and_seconds() {
        assert_eq!(format(3_723, false), "1:02:03");
        assert_eq!(format(3_600, true), "1:00:00");
        // 达到 1 小时时紧凑版与补零版完全相同（小时段总是 ≥2 位）。
        assert_eq!(format_compact(3_723), format(3_723, true));
    }

    #[test]
    fn clamps_negative_seconds_to_zero() {
        assert_eq!(format(-5, true), "00:00");
        assert_eq!(format_compact(-5), "0:00");
    }
}
