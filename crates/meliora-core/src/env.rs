//! `MELIORA_*` 环境开关的唯一解析口径（开关清单在 `GOVERNANCE.local.md` §4，不在这里
//! 重列一遍）。
//!
//! 布尔开关一律「`0`/`false`/`off`（大小写与首尾空白不敏感）为关，其余值为开」，
//! 数值开关一律「未设置或无法解析即回落调用方给的默认值」（[`num_opt`] 把这两种
//! 情况都表达为 `None`）。此前三处各写一份
//! （`logging.rs` 的 var_os 判空、`main.rs` 的 `env_override`、dummy 设备的
//! `is_ok()`），所以 `MELIORA_LOG_LOCATION=false` 与 `=0` 语义并不一致，
//! `MELIORA_FRAME_TRACE=false` 甚至反向生效（回落默认「开」）。新增开关在
//! 调用点用 [`flag`]/[`num`] 读，不要再本地重写解析。
//!
//! 名字是任意字符串（不是开关的诊断项如设备提供者名、目录覆盖）直读
//! `std::env::var` 即可，不进这里。

use std::ffi::OsString;
use std::str::FromStr;

/// 布尔开关；`default` 只在变量未设置时生效。
pub fn flag(name: &str, default: bool) -> bool {
    parse_flag(std::env::var_os(name), default)
}

/// 数值开关；`0` 是合法值，不会被当成未设置。
pub fn num<T: FromStr>(name: &str, default: T) -> T {
    num_opt(name).unwrap_or(default)
}

/// [`num`] 的 `Option` 形态：调用点要区分「未设置」与「默认值」时用它
/// （dummy 设备的容量类 knob 靠这个语义：未设 = 无界）。无法解析与未设置
/// 同样返回 `None`——两者对调用方不可区分，和 [`num`] 回落默认值的口径一致。
pub fn num_opt<T: FromStr>(name: &str) -> Option<T> {
    parse_num_opt(std::env::var_os(name))
}

/// 纯解析体：测试直接喂 [`OsString`]，避免 `set_var` 的进程级污染（并行测试互踩）。
fn parse_flag(raw: Option<OsString>, default: bool) -> bool {
    match raw {
        Some(raw) => match raw.to_str() {
            Some(text) => !matches!(
                text.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "off"
            ),
            // 非 UTF-8 值视同已设置（沿用 logging 侧旧口径）。
            None => true,
        },
        None => default,
    }
}

fn parse_num_opt<T: FromStr>(raw: Option<OsString>) -> Option<T> {
    raw.and_then(|value| value.to_str().and_then(|text| text.trim().parse().ok()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(text: &str) -> Option<OsString> {
        Some(OsString::from(text))
    }

    #[test]
    fn falsy_spellings_turn_flag_off() {
        for raw in ["0", "false", "FALSE", " off ", "Off"] {
            assert!(!parse_flag(os(raw), true), "{raw}");
        }
    }

    #[test]
    fn other_values_turn_flag_on() {
        for raw in ["1", "true", "on", "", "yes"] {
            assert!(parse_flag(os(raw), false), "{raw:?}");
        }
    }

    #[test]
    fn unset_flag_takes_default() {
        assert!(!parse_flag(None, false));
        assert!(parse_flag(None, true));
    }

    #[test]
    fn num_keeps_zero_and_returns_none_on_garbage() {
        assert_eq!(parse_num_opt(os("0")), Some(0u64));
        assert_eq!(parse_num_opt(os(" 512 ")), Some(512u64));
        // 空白串解析失败 → 未设
        assert_eq!(parse_num_opt(os("   ")), Option::<u64>::None);
        assert_eq!(parse_num_opt(os("abc")), Option::<u64>::None);
        assert_eq!(parse_num_opt::<u64>(None), None);
    }

    /// 非 UTF-8 值：布尔按「已设置即开」（旧 `var_os` 口径），数值不可解析。
    #[cfg(windows)]
    #[test]
    fn non_utf8_value_is_set_but_unparseable() {
        use std::os::windows::ffi::OsStringExt;

        // 孤立代理项 0xD800：合法 OsString，但不是合法 UTF-16 文本
        let raw = Some(OsString::from_wide(&[0xD800]));
        assert!(parse_flag(raw.clone(), false));
        assert_eq!(parse_num_opt::<u64>(raw), None);
    }
}
