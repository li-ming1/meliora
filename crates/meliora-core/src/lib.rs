//! 基础域 member（Phase 0 spike，见根 README 工作区拆分路线图）：路径、同步
//! 原语、会话 IO、mimalloc 统计、toast 队列、媒体解码/音频设备、酷狗协议、
//! 在线源共享逻辑。`RUNTIME` 也住这里——全仓 spawn/spawn_blocking 的公共锚点。
//!
//! 边界契约（沿用 AGENTS.md 架构契约 1/3 的方向纪律）：本 member 对上层模块
//! （bin 的 ui/library/playback/settings）零引用；上层单向依赖本层。

use std::sync::LazyLock;

pub static RUNTIME: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        // 所有 spawn_blocking 共用这个上限：扫描管线最多 15 个元数据读取
        // （normal_worker_count = cores-1，每个文件一次短 spawn_blocking）加最多
        // 8 个封面解码/缩放（cores/2，另有它自己的信号量守护）——本机峰值 23 个
        // 并发阻塞项。若设为 16，多出的提交会排在该池无界 FIFO 的队尾，于是同样
        // 需要这个池的交互工作（背景 sharp-fill、封面解码、行元数据、设置/会话
        // 写入、QR）要为剩余扫描等上最多一次封面缩放（~0.5s）。32 在扫描自身的
        // 并发上限之上留余量，又不抬高扫描并发（扫描自带封顶）。空闲阻塞线程只预留栈——
        // 不产生已提交页——所以这不会和内存上限互相拉扯。
        .max_blocking_threads(32)
        .build()
        .unwrap()
});

/// purge-delay 覆盖是否生效；日志起来后由内存探针上报。
#[cfg(not(test))]
pub static MIMALLOC_PURGE_DELAY_APPLIED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// page-reset 覆盖是否生效（根 main.rs 的 `tune_mimalloc_page_reset` 维护）。
#[cfg(not(test))]
pub static MIMALLOC_PAGE_RESET_APPLIED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub mod devices;
pub mod media;
pub mod paths;
pub mod sync;
pub mod toasts;

#[cfg(not(test))]
pub mod mimalloc_stats;

#[cfg(feature = "kugou")]
pub mod kugou;
#[cfg(feature = "kugou")]
pub mod session_io;

#[cfg(feature = "online_sources")]
pub mod online_sources;
