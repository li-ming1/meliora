//! 播放域 member：播放器线程与设备控制、队列与 undo、DSP（EQ/重采样），以及
//! 会话持久化。
//!
//! 边界（架构契约 1）：**不依赖 gpui UI 语义**——本层不得 import `ui::models` 或
//! `Entity`；对 App 的胶水（播放线程死亡 toast、`replace_queue`）集中在
//! `interface.rs`，`queue.rs` 仅存 `SharedString` 这类 UI-neutral 字段类型。
//! 队列 UI 元数据不在本层（`meliora-ui-core` 的 `queue_metadata` 旁表）。
//! 音频管线时序契约（五站点次序、DeviceBackoff 不计跳曲、格式飘移守卫）见
//! `AGENTS.md` 「2026-10-24/25 全量审计战役新增契约」第 1 条。

/// member 测试目标的分配计数器：thread.rs collapse_bench 的 paired 基准依赖
/// 它（根 bin 的同名安装只作用 bin 测试目标；COUNTING 默认关闭，非守卫测试
/// 零行为影响）。
#[cfg(test)]
#[global_allocator]
static COUNTING_ALLOCATOR: meliora_test_support::alloc_guard::CountingAllocator =
    meliora_test_support::alloc_guard::CountingAllocator;

pub mod dsp;
pub mod events;
pub mod interface;
pub mod queue;
pub mod session_storage;
#[cfg(test)]
mod tests;
pub mod thread;
