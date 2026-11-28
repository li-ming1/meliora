// 依赖 meliora-core/alloc-guard 的豁免钩子：feature 关闭时（生产/CI/普通测试
// 轮）symphonia 分配未被豁免，零分配断言必假失败，故测试本体一并门控。
#[cfg(feature = "alloc-guard")]
mod alloc_guard;
mod bit_transparency;
mod device_drift;
mod eof_drain;
mod error_handling;
pub(crate) mod harness;
mod round_trip;
