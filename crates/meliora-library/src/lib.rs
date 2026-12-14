//! 库域 member：连接池、迁移与 SQL、扫描/监听管线、歌词与封面落盘，以及核心
//! 领域类型（Track/Album/Artist/Playlist）。
//!
//! 边界：不依赖 ui/playback/settings。UI 表格适配层（`Column`/`TableData`）在
//! bin 的 `src/ui/library_table.rs`，本层只提供数据与事务语义。域事件类型
//! （`PlaylistEvent` 等）在本层定义、上层 re-export（架构契约 3）。测试公共件
//! 住 `testing` 模块（普通依赖 test-support，避免与 core 的 dev 依赖成环）。
//! `migrations/` 与 `queries/` 是被宏引用的编译期红线，不随目录搬迁。

#![warn(clippy::undocumented_unsafe_blocks)]

pub mod db;
/// member 测试目标的分配计数器：paired-allocation 基准依赖它（根 bin 的
/// 同名安装只作用于 bin 自己的测试目标）。非守卫路径 COUNTING 默认关闭，
/// 对其余 member 测试零行为影响。
#[cfg(test)]
#[global_allocator]
static COUNTING_ALLOCATOR: meliora_test_support::alloc_guard::CountingAllocator =
    meliora_test_support::alloc_guard::CountingAllocator;

pub mod playlist;

pub mod scan;
/// 库域测试助手（doc-hidden，见 testing.rs 头注释）。
#[doc(hidden)]
pub mod testing;
pub mod types;

use gpui::Global;
use sqlx::SqlitePool;

/// 库 SQLite 连接池的全局句柄。放在 `library`（而非它原先所在的
/// `ui::app`），让 playback/stats/library 代码不依赖 UI 层也能拿到池。
/// 这是唯一导入路径；`ui::app` 的临时再导出已于 2026-12-14 删除。
pub struct Pool(pub SqlitePool);

impl Global for Pool {}

#[cfg(test)]
mod row_build_bench;
