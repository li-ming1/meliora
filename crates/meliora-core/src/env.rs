//! `MELIORA_*` 环境开关的唯一解析口径。
//!
//! 布尔开关一律「`0`/`false`/`off`（大小写与首尾空白不敏感）为关，其余值为开」，
//! 数值开关一律「未设置或无法解析即回落调用方给的默认值」。此前三处各写一份
//! （`logging.rs` 的 var_os 判空、`main.rs` 的 `env_override`、dummy 设备的
//! `is_ok()`），所以 `MELIORA_LOG_LOCATION=false` 与 `=0` 语义并不一致，
//! `MELIORA_FRAME_TRACE=false` 甚至反向生效（回落默认「开」）。新增开关在
//! 调用点用 [`flag`]/[`num`] 读，不要再本地重写解析。
//!
//! 现役开关清单（新增开关先在这张表里登记）：
//!
//! | 变量 | 语义 | 未设置时 |
//! |---|---|---|
//! | `MELIORA_LOG` / `RUST_LOG` | 日志过滤器（前者优先） | `logging::DEFAULT_LOG_FILTER` |
//! | `MELIORA_LOG_LOCATION` | 每行日志附源文件:行号 | 关 |
//! | `MELIORA_LOG_DIR` | 日志目录覆盖 | 平台默认目录（`paths::log_dir`） |
//! | `MELIORA_FRAME_TRACE` | `[frame]` 探针与渲染归属计数 | 开 |
//! | `MELIORA_MEMORY_HARD_CAP_MB` | private 提交硬上限（MiB） | 500 |
//! | `MELIORA_MEMORY_HARD_CAP_MIN_UPTIME_SECS` | 硬上限阀门最小存活时间 | 300 |
//! | `MELIORA_DEVICE_PROVIDER` | 设备后端名（`cpal` / `dummy`） | `cpal` |
//! | `MELIORA_DUMMY_*` | dummy 设备的格式/容量/故障注入 knob | 见 `devices::dummy` 模块文档 |
//! | `MELIORA_THUMB_BENCH_DIR` | 缩略图基准库目录（仅 `#[ignore]` 基准用） | 无（基准自建临时库） |
//! | `MELIORA_RESTART_HANDOFF_ENV` | 替换进程交接标记（常量 `RESTART_HANDOFF_ENV`） | 无 |

use std::ffi::OsString;
use std::str::FromStr;

/// 布尔开关；`default` 只在变量未设置时生效。
pub fn flag(name: &str, default: bool) -> bool {
    parse_flag(std::env::var_os(name), default)
}

/// 数值开关；`0` 是合法值，不会被当成未设置。
pub fn num<T: FromStr>(name: &str, default: T) -> T {
    parse_num(std::env::var_os(name), default)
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

fn parse_num<T: FromStr>(raw: Option<OsString>, default: T) -> T {
    raw.and_then(|value| value.to_str().and_then(|text| text.trim().parse().ok()))
        .unwrap_or(default)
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
    fn num_keeps_zero_and_falls_back_on_garbage() {
        assert_eq!(parse_num(os("0"), 500u64), 0);
        assert_eq!(parse_num(os(" 512 "), 500u64), 512);
        assert_eq!(parse_num(os("abc"), 500u64), 500);
        assert_eq!(parse_num::<u64>(None, 500), 500);
    }
}
