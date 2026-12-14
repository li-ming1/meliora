//! 基础域 member（Phase 0 spike，见根 README 工作区拆分路线图）：路径、同步
//! 原语、会话 IO、mimalloc 统计、toast 队列、媒体解码/音频设备、酷狗协议、
//! 在线源共享逻辑。`RUNTIME` 也住这里——全仓 spawn/spawn_blocking 的公共锚点。
//!
//! 边界契约（沿用 AGENTS.md 架构契约 1/3 的方向纪律）：本 member 对上层模块
//! （bin 的 ui/library/playback/settings）零引用；上层单向依赖本层。

#![warn(clippy::undocumented_unsafe_blocks)]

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

pub mod atomic_file;
pub mod devices;
pub mod duration;
pub mod env;
pub mod media;
pub mod paths;
pub mod render_tally;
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

// Phase B3：播放线程的 [mem] 采样探针用（原在根 main.rs）。
/// 当前进程内存，单位 MiB：`(private_committed, working_set)`。
/// `private_committed` 是*提交电荷*（任务管理器显示的那个 / OS 实际保留的量），
/// 不是常驻集；常驻页波动大得多，以往日志里的长期曲线会被它低估。
pub fn process_memory_mb() -> (u64, u64) {
    #[cfg(target_os = "windows")]
    {
        use core::ffi::c_void;

        #[repr(C)]
        #[derive(Default)]
        struct ProcessMemoryCounters {
            cb: u32,
            page_fault_count: u32,
            peak_working_set_size: usize,
            working_set_size: usize,
            quota_peak_paged_pool_usage: usize,
            quota_paged_pool_usage: usize,
            quota_peak_nonpaged_pool_usage: usize,
            quota_nonpaged_pool_usage: usize,
            pagefile_usage: usize,
            peak_pagefile_usage: usize,
            private_usage: usize,
        }

        #[link(name = "psapi")]
        unsafe extern "system" {
            fn GetCurrentProcess() -> *mut c_void;
            fn GetProcessMemoryInfo(
                process: *mut c_void,
                counters: *mut ProcessMemoryCounters,
                size: u32,
            ) -> i32;
        }

        // `cb` 必须在调用前置好；每个计数器都是纯输出参数，初值为零
        let mut counters = ProcessMemoryCounters {
            cb: std::mem::size_of::<ProcessMemoryCounters>() as u32,
            ..Default::default()
        };
        // SAFETY: 缓冲区大小与类型都正确；伪句柄在查询当前进程时恒有效。
        let ok = unsafe {
            GetProcessMemoryInfo(
                GetCurrentProcess(),
                &mut counters,
                std::mem::size_of::<ProcessMemoryCounters>() as u32,
            )
        };
        if ok != 0 {
            let committed = (counters.private_usage / (1024 * 1024)) as u64;
            let working = (counters.working_set_size / (1024 * 1024)) as u64;
            (committed, working)
        } else {
            (0, 0)
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        use sysinfo::ProcessesToUpdate;

        let pid = sysinfo::Pid::from_u32(std::process::id());
        let mut sys = sysinfo::System::new_with_specifics(sysinfo::RefreshKind::default());
        sys.refresh_processes(ProcessesToUpdate::Some(&[pid]), false);
        match sys.process(pid) {
            Some(process) => (
                process.memory() / (1024 * 1024),
                process.virtual_memory() / (1024 * 1024),
            ),
            None => (0, 0),
        }
    }
}
