//! UI 基础设施 member（Phase B4 安全集）。
//! models/util/queue_metadata 等待后续增量迁入。

pub mod assets;
pub mod availability;
pub mod constants;
pub mod design;
pub mod keymap;
pub mod library_access;
pub mod models;
pub mod navigation;
pub mod queue_metadata;
pub mod storage_data;

#[cfg(test)]
#[global_allocator]
static COUNTING_ALLOCATOR: meliora_test_support::alloc_guard::CountingAllocator =
    meliora_test_support::alloc_guard::CountingAllocator;
