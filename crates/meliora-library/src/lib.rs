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
/// `ui::app`），让 playback/stats/library 代码不依赖 UI 层也能拿到池；
/// `ui::app` 再导出它，以保留现有 `ui::app::Pool` 引用。
pub struct Pool(pub SqlitePool);

impl Global for Pool {}

#[cfg(test)]
mod row_build_bench;
