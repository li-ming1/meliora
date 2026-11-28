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
