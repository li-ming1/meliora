//! bin 的装配根：注册媒体 provider、启动播放线程与控制器、建窗口、挂探针。
//!
//! 只放装配与平台胶水——业务规则归 member，页面逻辑归 `src/ui/`。新增
//! 「先启动谁再启动谁」的依赖时，同步更新这里的顺序注释与
//! `GOVERNANCE.local.md` §9 的运行时拓扑表。

// Windows：打开应用时不显示控制台窗口
#![cfg_attr(
    all(not(test), not(debug_assertions), target_os = "windows"),
    windows_subsystem = "windows"
)]
#![warn(clippy::undocumented_unsafe_blocks)]

use cntp_i18n::{I18N_MANAGER, tr_load};
use gpui::set_trace_enabled;
// 只有 [frame] 探针（下面整段 #[cfg(not(test))]）用到它；import 同处门控，否则
// --tests 配置下就是一条未使用告警。
#[cfg(not(test))]
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{OnceLock, RwLock};

use meliora_core::media::{
    lofty::LoftyProvider, lookup_table::register_providers, symphonia::SymphoniaProvider,
};
use meliora_core::render_tally::{RenderedView, tally_render};
// 同上：只有 [frame] 探针段用到它。不能删（release 面靠它取每窗口的渲染计数），
// 只能把 import 与使用处同处门控——两态皆净，`clippy --tests -- -D warnings` 才跑得绿。
#[cfg(not(test))]
use meliora_core::render_tally::take_render_tally;

mod controllers;
mod logging;
mod power;
mod stats;
#[cfg(test)]
mod test_support;
// 托盘只在 Windows / macOS 存在；Linux 无托盘，调用点就地回退（见
// window_header.rs 的关闭分支与 app.rs 的 init 调用）。
#[cfg(any(windows, target_os = "macos"))]
mod tray;
pub mod ui;
#[cfg(feature = "online")]
mod updater;

const VERSION_STRING: &str = env!("MELIORA_VERSION_STRING");

/// 由 [`spawn_replacement`] 启动的替换进程会带上这个标记。旧实例当时还在拆解
/// （gpui 给 quit handler 最多 200ms，外加析构函数），否则子进程会看到单实例互斥量
/// 仍被占用、激活那个垂死的窗口然后退出——即"重启以应用"反而把应用关掉。带此标记
/// 时，子进程会等待旧实例释放互斥量。
pub(crate) const RESTART_HANDOFF_ENV: &str = "MELIORA_RESTART_HANDOFF";

// 测试期统计分配次数：播放管线的分配行为测试需要它
#[cfg(test)]
#[global_allocator]
static ALLOC_GUARD: test_support::alloc_guard::CountingAllocator =
    test_support::alloc_guard::CountingAllocator;

// 非测试构建用 mimalloc：NT 堆从不把中等大小的空闲段归还给 OS，所以即使没有泄漏，
// 交互抖动也会把 private 字节棘轮式抬上去；mimalloc 会对空闲页去提交，活动停止后
// 已提交内存能回落。测试仍使用上面的计数分配器。
#[cfg(not(test))]
#[global_allocator]
static GLOBAL_ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[cfg(not(test))]
use std::ffi::{c_int, c_long};

#[cfg(not(test))]
unsafe extern "C" {
    fn mi_option_get(option: c_int) -> c_long;
    fn mi_option_set(option: c_int, value: c_long);
}

/// 读 mimalloc v3 的进程级选项。
#[cfg(not(test))]
fn mi_option_get_value(option: c_int) -> c_long {
    // SAFETY: mimalloc v3 的选项访问器只接受表内固定整数下标，无指针/生命周期
    // 前置条件；未知下标返回表内默认值，不会越界。
    unsafe { mi_option_get(option) }
}

/// 写 mimalloc v3 的进程级选项。
#[cfg(not(test))]
fn mi_option_set_value(option: c_int, value: c_long) {
    // SAFETY: 同上；下标与值都是表内合法整数，无指针前置条件。
    unsafe { mi_option_set(option, value) }
}

/// 把 mimalloc 的 purge delay 设为程序默认 0：释放的页立即去提交，而不是等出厂
/// 延迟，从而压低交互内存峰值（重度浏览点击会话实测 468 -> 407 MB）。该选项必须
/// 经 C API 设置，因为进程启动后无法再注入环境变量。`purge_delay` 在内置 v3
/// mimalloc 树（libmimalloc-sys 0.1.49）的枚举里位于下标 15；出厂默认 10 ms 兼作
/// 合理性校验，这样未来枚举重排时会安全失败，而不是误改无关选项。
#[cfg(not(test))]
fn tune_mimalloc_purge_delay() {
    const MI_OPTION_PURGE_DELAY: c_int = 15;
    // 头注释声称默认 10 ms，但 v3 的 options.c 表实际发的是 1000 ms。
    const PURGE_DELAY_FACTORY_DEFAULT: c_long = 1000;
    if mi_option_get_value(MI_OPTION_PURGE_DELAY) != PURGE_DELAY_FACTORY_DEFAULT {
        return;
    }
    mi_option_set_value(MI_OPTION_PURGE_DELAY, 0);
    let applied = mi_option_get_value(MI_OPTION_PURGE_DELAY);
    meliora_core::MIMALLOC_PURGE_DELAY_APPLIED
        .store(applied == 0, std::sync::atomic::Ordering::Relaxed);
}

/// 让空闲页空间尽早去提交，而不是滞留在 arena 里：v3 的 `page_reset` 在每次释放时
/// 把页空间重置给 OS，`abandoned_page_purge` 在线程抛弃某页的瞬间就 purge 它。只有
/// `purge_delay = 0` 时，收集器仍只在 5 分钟一次的强制 collect 才 purge，于是两次
/// collect 之间会停着几十 MB「已提交但空闲」的 arena。内置的 v3 树不导出
/// `mi_option_get_name`，所以这两个选项只能按枚举下标寻址（v3 表里 page_reset = 10、
/// abandoned_page_purge = 11；由 `tune_mimalloc_purge_delay` 的锚点间接验证：
/// purge_delay 在下标 15、出厂默认 1000，据此钉死表布局）。故障安全：回读值不符就
/// 把旗标置 off，并由探针上报。旗标本体住 meliora-core（R35 spike 随 RUNTIME 下沉）。
#[cfg(not(test))]
fn tune_mimalloc_page_reset() {
    const MI_OPTION_PAGE_RESET: c_int = 10;
    const MI_OPTION_ABANDONED_PAGE_PURGE: c_int = 11;
    // 幂等闸：本函数设计为每进程一次（main_inner）；二次调用会把已置 1/1 的
    // 选项回读判成「未应用」而把旗标打回 false（探针误报 page_reset0=false，
    // R30 main.rs 深审）。旗标已真即幂等退出。
    if meliora_core::MIMALLOC_PAGE_RESET_APPLIED.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    // 两者出厂都是禁用；回读非零说明表布局与预期不符，改动它会误伤无关选项。
    let mut applied = mi_option_get_value(MI_OPTION_PAGE_RESET) == 0
        && mi_option_get_value(MI_OPTION_ABANDONED_PAGE_PURGE) == 0;
    if applied {
        mi_option_set_value(MI_OPTION_PAGE_RESET, 1);
        mi_option_set_value(MI_OPTION_ABANDONED_PAGE_PURGE, 1);
        applied = mi_option_get_value(MI_OPTION_PAGE_RESET) == 1
            && mi_option_get_value(MI_OPTION_ABANDONED_PAGE_PURGE) == 1;
    }
    meliora_core::MIMALLOC_PAGE_RESET_APPLIED.store(applied, std::sync::atomic::Ordering::Relaxed);
}

/// 累计 kernel+user CPU 时间（100ns 单位）。与 `[mem]` 探针配套：跨采样
/// 差分除以墙钟即进程 CPU 占用，空闲进程应稳定 ~0%——与 `[frame]` 的
/// frames 字段联手检测"空闲却忙碌"（notify 泄漏、轮询循环、重绘风暴的
/// 非 CPU 形态）。探针是 `#[cfg(not(test))]`（测试用计数分配器替身），
/// 本 helper 跟随同一门。
#[cfg(all(target_os = "windows", not(test)))]
fn process_cpu_times_100ns() -> u64 {
    use core::ffi::c_void;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        // FILETIME 是两个 u32，按 u64 槽直收（小端下组合即 64 位值）。
        fn GetProcessTimes(
            process: *mut c_void,
            creation: *mut u64,
            exit: *mut u64,
            kernel: *mut u64,
            user: *mut u64,
        ) -> i32;
    }

    // SAFETY: 伪句柄恒有效；每个输出参数都是一个普通 8 字节槽位，由调用写入。
    unsafe {
        let (mut creation, mut exit, mut kernel, mut user) = (0u64, 0u64, 0u64, 0u64);
        let ok = GetProcessTimes(
            GetCurrentProcess(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        );
        if ok != 0 {
            kernel.saturating_add(user)
        } else {
            0
        }
    }
}

#[cfg(all(not(target_os = "windows"), not(test)))]
fn process_cpu_times_100ns() -> u64 {
    // 非 Windows 未实现：探针的 `cpu_permille` 在那里恒为 0。
    0
}

// mimalloc 自己的记账，单位 MiB：`(committed, rss)`。与 `[mem]` 探针同一处采样，
// 用来把「每首歌的提交量增长」拆成两种情形："堆内持有"（mi_commit 与 private_mb
// 同步攀升——堆内部的驻留/碎片）还是"堆外在长"（private_mb 攀升而 mi_commit 持平
// —— D3D/驱动的地盘）。
// 只有 `#[cfg(not(test))]` 的内存探针调用这些函数；测试构建换成上面的计数分配器，
// 所以在测试里直接把声明关掉。
#[cfg(not(test))]
#[link(name = "mimalloc")]
unsafe extern "C" {
    fn mi_process_info(
        elapsed_msecs: *mut usize,
        user_msecs: *mut usize,
        system_msecs: *mut usize,
        current_rss: *mut usize,
        peak_rss: *mut usize,
        current_commit: *mut usize,
        peak_commit: *mut usize,
        page_faults: *mut usize,
    );

    fn mi_collect(force: bool);
}

#[cfg(not(test))]
pub fn mimalloc_memory_mb() -> (u64, u64) {
    let mut elapsed: usize = 0;
    let mut user: usize = 0;
    let mut system: usize = 0;
    let mut rss: usize = 0;
    let mut peak_rss: usize = 0;
    let mut commit: usize = 0;
    let mut peak_commit: usize = 0;
    let mut page_faults: usize = 0;
    // SAFETY: 所有指针都是有效输出参数；该调用是纯粹的统计读取。
    unsafe {
        mi_process_info(
            &mut elapsed,
            &mut user,
            &mut system,
            &mut rss,
            &mut peak_rss,
            &mut commit,
            &mut peak_commit,
            &mut page_faults,
        );
    }
    (commit as u64 / (1024 * 1024), rss as u64 / (1024 * 1024))
}

#[cfg(test)]
pub fn mimalloc_memory_mb() -> (u64, u64) {
    (0, 0)
}

/// 强制做一次完整 purge，并报告它换回多少 MiB 已提交堆。大量回收说明每首歌的棘轮
/// 式增长只是分配器尚未去提交的空闲页碎片（无害——这些页会被复用）；提交量在涨而
/// 回收量约 0，说明实时分配正在累积、泄漏是真的。
#[cfg(not(test))]
pub fn mimalloc_force_collect_reclaim_mb(before: u64) -> u64 {
    // SAFETY: 统计相邻的维护调用；按 mimalloc 文档是安全的。
    unsafe { mi_collect(true) };
    let (after, _) = mimalloc_memory_mb();
    before.saturating_sub(after)
}

#[cfg(test)]
pub fn mimalloc_force_collect_reclaim_mb(_before: u64) -> u64 {
    0
}

/// 只执行一次完整 purge，不做单位换算。硬上限分支需要的是“collect 后的进程
/// private commit”，不能用 mimalloc commit 的差值代替。
#[cfg(not(test))]
pub fn mimalloc_collect_now() {
    // SAFETY: 统计相邻的维护调用；按 mimalloc 文档是安全的。
    unsafe { mi_collect(true) };
}

/// 在一个具名的低频 UI 事件上采样并记录进程内存，好让后续 `[mem]` 的步进能归因到
/// 触发它的用户动作：单靠 30 秒探针分不清浏览和播放，而 2026-09 的日志显示浏览期
/// 出现无法归因的 +35..155 MB 步进。
pub fn log_mem_event(event: &str) {
    let (private, working) = meliora_core::process_memory_mb();
    let (img_entries, img_mb) = crate::ui::caching::image_cache_stats();
    tracing::info!(
        event,
        private_mb = private,
        working_mb = working,
        render_cache_mb = crate::ui::components::managed_image::render_cache_mb(),
        img_cache_mb = img_mb,
        img_cache_entries = img_entries,
        "[mem] ui event"
    );
}

/// 后台内存探针：每 30 秒采样一次进程内存，让长时间播放会话在日志里留下一条曲线
/// （已提交 private 字节 vs 工作集），据此区分真实泄漏与缓存/缓存容量增长。"step"
/// （滚动窗口上的净增长）会显式记录，让长期内存里每一次活动驱动的抬升都可归因，
/// 而不是静默发生。图集可观测性（与 gpui_windows 的 directx_atlas.rs 里 MELIORA
/// PERMANENT OBSERVABILITY PATCH 一节配套）：按纹理类型 [polychrome, monochrome,
/// subpixel] 各 5 个计数器——页 created、页 dropped（清空并归还给驱动）、页 live、
/// free_listed、tiles_by_key 长度。在 [mem] periodic 探针里读取，好让 glyph 页累积
/// （2026-09-27 泄漏类）在每份长会话日志中都可见。
///
/// 由 `atlas-probe` cargo feature 门控：该符号只由*本地打过补丁的* gpui-ce
/// checkout 导出。上游（因而也包括拉取原始 rev 的 CI）没有 `meliora_atlas_probe`，
/// 且 gpui_windows 在非 Windows 目标上根本不参与编译——这里的 extern 不加门控会让
/// 本机之外的所有链接失败。
#[cfg(all(target_os = "windows", feature = "atlas-probe", not(test)))]
fn atlas_probe_snapshot() -> [u64; 15] {
    // 该符号就在链接图里已有的 gpui_windows rlib 中；不加 #[link] 属性——
    // MSVC 会要求对应的 .lib 导入库。
    unsafe extern "C" {
        fn meliora_atlas_probe(out: *mut u64, len: usize) -> usize;
    }
    let mut out = [0u64; 15];
    // SAFETY: `out` 指向栈上 15 个 `u64` 的可写数组，长度与声明一致；符号由
    // gpui_windows rlib 导出（`cfg` 保证），C 侧只写 `(ptr, len)` 范围内的元素。
    unsafe {
        meliora_atlas_probe(out.as_mut_ptr(), out.len());
    }
    out
}

/// 启动期快照的可执行文件路径（[`spawn_replacement`] 用）：Linux 的
/// /proc/self/exe 解析运行中 inode 的当前 dentry，镜像被更新交换改名后会
/// 返回 `.old` 路径——见 spawn_replacement 的文档注释（第四轮 B4-1）。
#[cfg(any(feature = "online", not(test)))]
static SPAWN_EXE_SNAPSHOT: OnceLock<PathBuf> = OnceLock::new();

/// 用原始 CLI 参数启动一份当前可执行文件的新副本。spawn 失败时返回 `false`
/// （调用方降级继续跑）。由内存硬上限阀门（立即以哨兵退出码退出）和更新器的
/// "重启以应用"（走 gpui 退出，让 `on_app_quit` 的落盘仍然执行）共用；会话态存在
/// `playback_session.json`，由存储 worker 持续持久化，因此重启间隙约 2 s。
/// 门控范围就是它的两个调用方：`not(test)` 的内存探针阀门与 `online` 更新器
/// （restart-to-apply）。默认测试构建两者都没有，所以在该配置下把这个函数编掉，
/// 而不是触发 dead_code。
#[cfg(any(feature = "online", not(test)))]
pub(crate) fn spawn_replacement() -> bool {
    // 用启动期快照而非现取 current_exe：更新交换把运行中镜像改名 `.old` 后，
    // Linux 的 /proc/self/exe 解析的是运行中 inode 的**当前** dentry 路径——
    // 会返回 .old，"重启以应用"拉起旧版本（第四轮 B4-1；Windows 的
    // GetModuleFileNameW / macOS 的 _NSGetExecutablePath 返回启动时路径字符串，
    // 不受影响）。快照在 main() 顶部完成，必先于任何 swap_install。
    SPAWN_EXE_SNAPSHOT
        .get()
        .filter(|exe| !exe.as_os_str().is_empty())
        .and_then(|exe| {
            std::process::Command::new(exe)
                .args(std::env::args_os().skip(1))
                .env(RESTART_HANDOFF_ENV, "1")
                .spawn()
                .ok()
        })
        .is_some()
}

/// 硬 cap 阀门 exit(70) 路径的收听统计落盘登记。探针任务跑在 RUNTIME 上、
/// 拿不到 gpui Global，而 exit(70) 是裸进程退出、不走 gpui 退出路径——
/// app.rs on_app_quit 里那套排空（on_state(Stopped) + take_pending +
/// 落盘）不会执行，recorder 未满 60s 的半行就此丢失。app.rs 在 StatsHandle
/// 与 Pool 就绪后把两者登记进来，阀门退出分支照同一写法补落。OnceLock 的
/// 写入必然早于任何可能的触发（登记在启动装配 ~1s，阀门要求 ≥300s 存活）。
pub(crate) static EXIT_STATS_FLUSH: OnceLock<(crate::stats::StatsHandle, sqlx::SqlitePool)> =
    OnceLock::new();

/// 登记入口（app.rs 启动装配调用一次；重复调用保留首个）。
pub(crate) fn register_exit_stats_flush(stats: crate::stats::StatsHandle, pool: sqlx::SqlitePool) {
    let _ = EXIT_STATS_FLUSH.set((stats, pool));
}

/// [frame] 探针的窗口标签注册表：gpui 的 `FrameTiming` 只带 `WindowId`，
/// 按窗口归因（主窗口 / 桌面歌词悬浮窗的帧节奏差一个数量级，混在一行里
/// 无法判读）需要应用在开窗时登记人类可读标签。
///
/// 表形是**有界的 id→标签历史**，不是「标签→最新 id」：`WindowId` 是 slotmap
/// key（gpui `window.rs` 里 `slotmap::new_key_type!` 生成），`as_u64()` 高 32 位
/// 是世代、低 32 位是槽位，同一槽位重开后世代递增。只记最新 id 的话，窗口一旦
/// 重开，上一个世代的计时行就匹配不到标签、退化成匿名 `win-<数字>`——实测语料
/// 里 `win-4294967298`（槽位 2 / 世代 1）与 `win-12884901890`（槽位 2 / 世代 3）
/// 正是同一槽位的两个世代。历史表让每个世代各自归位，而匿名行还剩多少本身也就
/// 是「有窗口应用侧从未登记过」的直接证据。
///
/// 探针跑在 tokio worker 上，30s 一次只读；注册是开窗级写，量小且有界——
/// RwLock 而非 gpui Global（注册点在窗口创建路径上，拿不到 App 上下文）。
static FRAME_WINDOW_LABELS: OnceLock<RwLock<Vec<(gpui::WindowId, &'static str)>>> = OnceLock::new();

/// 历史表容量：正常会话只有三个窗（主窗 / 桌面歌词 / 设置），反复开关才推进
/// 世代。16 条封死增长，超出时丢最旧的世代（那种窗早已不再画帧）。
const FRAME_WINDOW_LABEL_HISTORY: usize = 16;

/// 开窗后登记该窗口在 `[frame]` 日志里的 `win=` 标签（同 id 重复登记覆盖，
/// 同标签的不同世代并存）。
pub fn register_frame_window_label(handle: gpui::AnyWindowHandle, label: &'static str) {
    let history = FRAME_WINDOW_LABELS.get_or_init(Default::default);
    if let Ok(mut history) = history.write() {
        let window_id = handle.window_id();
        history.retain(|(registered, _)| *registered != window_id);
        history.push((window_id, label));
        if history.len() > FRAME_WINDOW_LABEL_HISTORY {
            history.remove(0);
        }
    }
}

/// 匿名窗口的自描述形式 `win-slot<槽位>@v<世代>`：把 slotmap key 的两半拆开写，
/// 下一份语料就能判读它是我们某个窗的旧世代、还是应用侧无从登记的 gpui 自建窗
/// ——只给 `as_u64()` 的话这两种情况长得一模一样。
#[cfg(not(test))]
fn anonymous_window_tag(window_id: gpui::WindowId) -> String {
    let raw = window_id.as_u64();
    format!("win-slot{}@v{}", raw & u32::MAX as u64, raw >> 32)
}

/// 聚合并记录自上次调用以来的帧计时（`[frame] periodic`）。draw 时长是
/// gpui `Window::draw` 的 CPU 段（场景构建 + 元素绘制）；dirty→draw 含
/// 调度与合并延迟（上限为一个帧间隔属正常，持续超一个帧间隔才是问题）。
/// gpui 的帧计时环形缓冲是全窗口共享的：按 `window_id` 分组，每个有帧的
/// 窗口各输出一行（`win=` 字段）。登记过但本窗口零帧的标签也各输出一行
/// `frames=0`——隐藏/遮挡期间 gpui 不产生帧回调（省电，正确行为），但
/// "探针活着而这个窗没画"与"探针压根没数据"必须在日志里长得不一样，
/// 否则无法据此验证"扫描期根视图重绘归零"这类结论。
#[cfg(not(test))]
/// `[frame]` 延迟归因的下限：低于这个值的等待不做遮挡判断（正常一帧的重绘
/// 区间内本来就落不下别的帧，全部会被误报成遮挡）。见 log_frame_aggregate。
const SLOW_DRAW_GAP_US: u64 = 500_000;

#[cfg(not(test))]
fn log_frame_aggregate(collector: &mut gpui::profiler::FrameTimingCollector) {
    let frames = collector.collect_unseen();
    let mut by_window: HashMap<gpui::WindowId, Vec<&gpui::profiler::FrameTiming>> = HashMap::new();
    for frame in &frames {
        by_window.entry(frame.window_id).or_default().push(frame);
    }
    let drawn: Vec<gpui::WindowId> = by_window.keys().copied().collect();
    let mut windows: Vec<(gpui::WindowId, Vec<&gpui::profiler::FrameTiming>)> =
        by_window.into_iter().collect();
    windows.sort_by_key(|(id, _)| id.as_u64());
    let history = FRAME_WINDOW_LABELS.get_or_init(Default::default);
    let history = history.read().ok();
    for (window_id, frames) in windows {
        // 从最新往旧找：同 id 只会有一条（注册时先 retain 再 push），这里取的是
        // 「这个世代的 id 当初登记的标签」。
        let win = history
            .as_ref()
            .and_then(|history| {
                history
                    .iter()
                    .rev()
                    .find(|(registered, _)| *registered == window_id)
                    .map(|(_, label)| *label)
            })
            .map_or_else(
                || anonymous_window_tag(window_id),
                |label| label.to_string(),
            );
        let mut draws_us: Vec<u64> = frames
            .iter()
            .map(|frame| frame.draw_duration().as_micros() as u64)
            .collect();
        draws_us.sort_unstable();
        let n = draws_us.len();
        let over = |budget_us: u64| draws_us.iter().filter(|d| **d > budget_us).count();
        let dirty_to_draw_max_us = frames
            .iter()
            .filter_map(|frame| frame.dirty_to_draw_duration())
            .map(|d| d.as_micros() as u64)
            .max()
            .unwrap_or(0);
        let invalidations_max = frames
            .iter()
            .map(|frame| frame.invalidations)
            .max()
            .unwrap_or(0);
        // 延迟归因用直接证据，不用"dirty→draw 超过 60s 就算遮挡"的事后阈值。
        // 在最大延迟那一帧的 (dirty_at, draw_end) 区间里数本窗口还落地过几帧：
        //   0 帧   ⇒ 这段时间根本没产生帧回调（隐藏/最小化/遮挡的省电正确行为，
        //            或主线程被长时间占死）——到底是哪种，看同一时间戳的
        //            [db] slow ui-thread query / [mem] 行来分辨；
        //   ≥1 帧  ⇒ 帧循环是活的，这一帧却被压住了 = 真实的调度/卡顿问题。
        // 阈值版的实证错误就在日志里：真遮挡的 9 个样本恰好全 >60s，而 47.97s
        // 与 54.67s 两个样本被报成"非遮挡"，落在盲区里既不能证实也不能排除。
        // 下限 SLOW_DRAW_GAP_US 以下的延迟不做归因：一次正常重绘的区间里
        // 本来就落不下别的帧，会把每一帧都误报成"遮挡"。
        let late = frames
            .iter()
            .filter_map(|frame| frame.dirty_to_draw_duration().map(|d| (d, frame)))
            .max_by_key(|(d, _)| *d);
        let frames_in_gap = late
            .and_then(|(_, late)| {
                late.dirty_at.map(|dirty_at| {
                    frames
                        .iter()
                        .filter(|frame| {
                            !std::ptr::eq(*frame, late)
                                && frame.draw_end > dirty_at
                                && frame.draw_end < late.draw_end
                        })
                        .count()
                })
            })
            .unwrap_or(0);
        let occluded_gap = dirty_to_draw_max_us > SLOW_DRAW_GAP_US && frames_in_gap == 0;
        // 就绪延迟 = draw 开始 − 首次失效，与 draw 段（纯场景构建）分开报：前者大
        // 说明主线程被占（UI 线程 IO / 锁争用 / 调度排队），后者大才是绘制本身
        // 贵。两者混在 dirty_to_draw 里时无法区分成因（2026-12-03 新增）。
        let mut ready_us: Vec<u64> = frames
            .iter()
            .filter_map(|frame| {
                frame.dirty_at.map(|dirty_at| {
                    frame
                        .draw_start
                        .saturating_duration_since(dirty_at)
                        .as_micros() as u64
                })
            })
            .collect();
        ready_us.sort_unstable();
        let (ready_p50_us, ready_p99_us) = if ready_us.is_empty() {
            (0, 0)
        } else {
            let m = ready_us.len();
            (ready_us[m / 2], ready_us[((m * 99) / 100).min(m - 1)])
        };
        // 设置窗的分页归因：窗口级 draw 成本落在哪个分区，由设置窗维护的
        // 激活分区序号回答（一次只渲染一个分区，见 settings.rs 的
        // SETTINGS_ACTIVE_SECTION_INDEX）。其余窗口没有该维度，不输出字段。
        if win == "settings" {
            tracing::info!(
                win = %win,
                section = crate::ui::settings::settings_active_section_label(),
                frames = n,
                draw_p50_us = draws_us[n / 2],
                draw_p99_us = draws_us[((n * 99) / 100).min(n - 1)],
                draw_max_us = draws_us[n - 1],
                over_8ms = over(8_000),
                over_16ms = over(16_000),
                over_33ms = over(33_000),
                ready_p50_us,
                ready_p99_us,
                dirty_to_draw_max_us,
                frames_in_gap,
                invalidations_max,
                occluded_gap,
                "[frame] periodic"
            );
        } else {
            tracing::info!(
                win = %win,
                frames = n,
                draw_p50_us = draws_us[n / 2],
                draw_p99_us = draws_us[((n * 99) / 100).min(n - 1)],
                draw_max_us = draws_us[n - 1],
                over_8ms = over(8_000),
                over_16ms = over(16_000),
                over_33ms = over(33_000),
                ready_p50_us,
                ready_p99_us,
                dirty_to_draw_max_us,
                frames_in_gap,
                invalidations_max,
                occluded_gap,
                "[frame] periodic"
            );
        }
    }

    // 登记过、本窗口内零帧的标签：显式 frames=0，按标签排序保持日志可读顺序。
    // 只在"静默集合变化"时记：主窗常驻托盘/设置窗关闭后集合稳定，逐窗口重放
    // 会变成每分钟数行、每天约 1MB 的纯噪声；而进入静默的那一次仍会留下证据。
    use meliora_core::sync::RecoveredMutex;
    static LAST_SILENT: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
    if let Some(history) = history.as_ref() {
        // 每个标签只看它**最新**登记的那个世代：旧世代早已不再画帧，把旧世代也
        // 算进"静默"会让同一标签重复输出 frames=0，把"这个窗现在没画"读成
        // "有好几个这样的窗"。
        let mut latest_by_label: Vec<(&'static str, gpui::WindowId)> = Vec::new();
        for &(window_id, label) in history.iter() {
            match latest_by_label.iter_mut().find(|entry| entry.0 == label) {
                Some(entry) => entry.1 = window_id,
                None => latest_by_label.push((label, window_id)),
            }
        }
        let mut silent: Vec<&'static str> = latest_by_label
            .into_iter()
            .filter(|(_, window_id)| !drawn.contains(window_id))
            .map(|(label, _)| label)
            .collect();
        silent.sort_unstable();
        let mut last = LAST_SILENT.lock_recovered();
        if silent != *last {
            for label in &silent {
                tracing::info!(win = %label, frames = 0, "[frame] periodic");
            }
            *last = silent;
        }
    }

    // 渲染归属：这一窗口内每个视图重渲了几次。切歌/悬停/滚动三类场景的判读
    // 全靠这行——见 `RenderedView` 文档注释。
    if meliora_core::render_tally::render_tally_enabled() {
        let tally = take_render_tally();
        if !tally.is_empty() {
            tracing::info!(tally = %tally, "[frame] render tally");
        }
    }
}

/// 硬 private-commit 上限（MiB）。泄漏修复给每条已知增长路径都封了界，但
/// "无论运行多久都不可能超过"需要一套对*未知*未来 bug 强制生效的机制，而且
/// 进程内没有任何操作能回收 glyph 图集页（逐出会触发 2026-09-08 的悬空场景
/// 崩溃类）。所以最终阀门是重启进程：连续两个 30 s 采样越线（两次采样之间
/// 提交量至少持续 30 s 高于上限）即为持续越线——spawn 替换 exe（会话态存在
/// playback_session.json，设置随改随存）并退出。修复后的采样间增速是个位数 MB，
/// 因此无论何种 bug，这个界都能守住到 ~10 MB 以内。带最小存活时间守卫，防止
/// 启动瞬态造成循环重启；两个值都可用环境变量覆盖以便测试。三个常量提为模块
/// 级是为让测试断言真实值而非硬编码副本（R30 深审：cap=270 端到端是人工活测，
/// 决策逻辑零自动化覆盖）。
const MEMORY_HARD_CAP_MB: u64 = 500;
const HARD_CAP_CONSECUTIVE_SAMPLES: u32 = 2;
const HARD_CAP_MIN_UPTIME: std::time::Duration = std::time::Duration::from_secs(300);

/// 沉浸页切 OS 全屏的已知瞬态窗口（2026-12-06）。
///
/// 2026-12-03 定案实测：单次切换 = +300±40MB 瞬态（缓存命中的重复进入同样），
/// 10-25s 内分两步释放，跳过 `toggle_fullscreen` 则完全无峰——成因在 gpui/
/// Windows 表面路径，应用侧收不回来（瞬态窗口内 `mi_collect` 无油水）。
///
/// 真正致命的是 soak 形态（8s 进 / 8s 出）：每个采样都落在峰上，连续两次就
/// 够得上重启条件，而重启毁的是用户会话，换回来的只是「一个自己会消失的峰」
/// 不重复出现。所以探针对这个窗口内的越线做**归因**：清零阀门计数、不重启。
/// `HARD_CAP_CONSECUTIVE_SAMPLES` 的判据本身不动（不为某形态放宽），真泄漏在
/// 切换停下来之后的采样里照旧两次触发。
///
/// 45s = 采样间隔 30s + 瞬态寿命上限，盖住「切换发生在上一采样之后」的情形。
const HARD_CAP_TRANSIENT_WINDOW: std::time::Duration = std::time::Duration::from_secs(45);

/// 进程启动时刻，供跨模块换算「距启动多少毫秒」（首次触及时定型；探针在启动
/// 即读，误差在毫秒级）。
pub(crate) static PROCESS_START: std::sync::LazyLock<std::time::Instant> =
    std::sync::LazyLock::new(std::time::Instant::now);

/// 最近一次沉浸页切 OS 全屏的时刻（距 `PROCESS_START` 的毫秒；0 = 从未切过）。
pub(crate) static IMMERSIVE_TRANSITION_AT_MS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// 登记一次全屏切换（`ui::app::set_main_window_fullscreen` 的进/出两条路径都调）。
pub(crate) fn note_immersive_transition() {
    IMMERSIVE_TRANSITION_AT_MS.store(
        PROCESS_START.elapsed().as_millis() as u64,
        std::sync::atomic::Ordering::Relaxed,
    );
}

/// 本次越线能否归因到沉浸页全屏切换的已知瞬态（见 [`HARD_CAP_TRANSIENT_WINDOW`]）。
#[cfg_attr(test, allow(dead_code))]
fn breach_attributed_to_immersive_transient(
    private_mb: u64,
    hard_cap_mb: u64,
    transition_ms: u64,
    now_ms: u64,
) -> bool {
    private_mb >= hard_cap_mb
        && transition_ms != 0
        && now_ms.saturating_sub(transition_ms) < HARD_CAP_TRANSIENT_WINDOW.as_millis() as u64
}

/// 硬上限阀门的决策状态机（纯函数化以便测试）。
#[derive(Default)]
struct HardCapValve {
    breaches: u32,
}

impl HardCapValve {
    /// 喂入一个采样，返回是否达到重启条件：连续
    /// [`HARD_CAP_CONSECUTIVE_SAMPLES`] 次越线且存活超过 `min_uptime_secs`。
    /// 线内采样清零计数（单次越线可能是突发峰值，自回落）；存活守卫窗内的
    /// 连续越线**不清零**——守卫窗一过，已累计的计数继续生效。
    fn feed(
        &mut self,
        private_mb: u64,
        hard_cap_mb: u64,
        uptime_secs: u64,
        min_uptime_secs: u64,
    ) -> bool {
        if private_mb >= hard_cap_mb {
            self.breaches += 1;
        } else {
            self.breaches = 0;
        }
        self.breaches >= HARD_CAP_CONSECUTIVE_SAMPLES && uptime_secs >= min_uptime_secs
    }

    /// 强制回收救回后清零阀门重新监控（breach 分支的 collect 复测收回即免重启，
    /// 后续越线需要重新累计满连续次数）。
    fn reset(&mut self) {
        self.breaches = 0;
    }
}

/// 软顶 purge 的两级节流（2026-11-15 语义）：上升沿、上次实回收 > 0、或每第 4 个
/// 采样才 collect。2026-11-22 实证：上一轮 purge 干燥后挂起的降频会让「管线已释放
/// 的 churn 页正等 purge」这一步被整采样跳过，故上升沿必须无条件响应。判据本身
/// 与状态记账分开，改动前先看 `mod tests` 里钉住的真值表。
#[cfg_attr(test, allow(dead_code))]
fn watchdog_should_collect(over_cap: bool, rising: bool, dry: bool, tick: u64) -> bool {
    over_cap && (rising || !dry || tick.is_multiple_of(4))
}

#[cfg(not(test))]
fn spawn_memory_probe() {
    // 最近 10 分钟内的净提交增长被视为一次 "step"。
    const STEP_WINDOW: std::time::Duration = std::time::Duration::from_secs(600);
    const STEP_MIN_MB: i64 = 20;
    const SAMPLE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);
    /// 看门狗的软 private-commit 预算（MiB）。按 2026-09-27 浸泡实测调校
    /// （110+ 次切歌、封面浏览、歌词+队列打开）：持续平台期 ~370-385 MB，突发峰值
    /// ~440 MB 且数分钟内回落。420 上方含正常连听平台（2026-11 连听实测 ≥420 占
    /// 21.9-26.7% 采样、非单调、tiles_leaked 全库为 0）——判读异常看连续超线
    /// 长度（streak）、purge 实回收（reclaimed_mb）、tiles_leaked 与单调爬坡，
    /// 单点越线不是信号（2026-11-15 修订，取代「越线即棘轮/新泄漏」旧判据）。
    const MEMORY_SOFT_CAP_MB: u64 = 420;
    /// 压力旗标清除前相对软顶的滞回余量：shed 之后缓存会按需回填，只有降到
    /// cap − 30 MB 才清除，旗标才不会在边界反复抖动。
    const PRESSURE_CLEAR_MARGIN_MB: u64 = 30;

    let hard_cap_mb = meliora_core::env::num("MELIORA_MEMORY_HARD_CAP_MB", MEMORY_HARD_CAP_MB);
    let hard_cap_min_uptime = meliora_core::env::num(
        "MELIORA_MEMORY_HARD_CAP_MIN_UPTIME_SECS",
        HARD_CAP_MIN_UPTIME.as_secs(),
    );

    meliora_core::RUNTIME.spawn(async move {
        let started_at = std::time::Instant::now();
        let mut hard_cap_valve = HardCapValve::default();
        let mut tick = tokio::time::interval(SAMPLE_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut baseline: Option<(std::time::Instant, u64)> = None;
        let mut tick_count: u64 = 0;
        // covers_mb 阶梯值：只在低频档刷新（见循环内刷新点），两次刷新
        // 之间保持上次数值——字段语义是"低频刷新的磁盘封面缓存用量"。
        let mut covers_mb: u64 = 0;
        // 压力 shed 的记账：连续越线采样数，以及上升沿（上一个采样还在线内）。
        let mut over_cap_streak: u32 = 0;
        let mut was_over_cap = false;
        // 看门狗 purge 分级记账（2026-11-15）：连续超线采样数、平台期累计回收
        // 与 private 包络（长平台 info 汇总的字段）、「上次 collect 回收为 0」
        // 的降频旗标。更新与清零点都在探针循环内的看门狗段。
        let mut watchdog_streak: u32 = 0;
        let mut watchdog_reclaimed_total_mb: u64 = 0;
        let mut watchdog_platform_min_mb = u64::MAX;
        let mut watchdog_platform_max_mb: u64 = 0;
        let mut watchdog_collect_dry = false;
        // 启动分级：interval 首个 tick 立即完成，t=0 全量枚举 image-cache 目录
        // （数千文件的 metadata）会与首帧窗口争盘，先推迟 60s 再进入采样循环
        // （间隔 30s，对内存观测无实质损失；看门狗晚 60s 相对 300s 最小存活
        // 守卫可忽略）。
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        // [frame] 探针：gpui 内建的帧计时（profiler::FrameTiming，运行时
        // 开关、关闭时零开销）——每 30s 聚合本窗口的帧耗时分布（draw 时长
        // p50/p99/max、超 8/16/33ms 计数、合并的 invalidation 数、dirty→
        // draw 延迟），作为渲染优化的测量基线。空闲 UI 不产生帧：frames
        // 长期偏高 = notify 泄漏/无谓重绘，本探针兼任其检测器。环形缓冲
        // 有界（16MiB），无驻留风险；MELIORA_FRAME_TRACE=0 关闭。
        // 首个 [frame] 行最早出现在启动后 ~90s（60s 延迟 + 30s 首
        // 个聚合窗口），更早检查日志看到零行不是探针失效。
        let frame_trace = meliora_core::env::flag("MELIORA_FRAME_TRACE", true);
        if frame_trace {
            gpui::profiler::set_frame_trace_enabled(true);
            // 渲染归属计数与帧计时同开关（关掉时调用点仅一次 relaxed load）。
            meliora_core::render_tally::set_render_tally_enabled(true);
        }
        let mut frame_collector = gpui::profiler::FrameTimingCollector::new();
        // CPU 占用差分状态：上次采样的累计 kernel+user 时间（100ns）。
        let mut last_cpu: Option<(u64, std::time::Instant)> = None;
        loop {
            tick.tick().await;
            if frame_trace {
                log_frame_aggregate(&mut frame_collector);
            }
            let (private, working) = meliora_core::process_memory_mb();
            // 全机逻辑核归一的进程 CPU 占用（千分比）。用千分比而不是百分比：
            // 16 核 × 30 s 归一化下 1% = 480 ms 核心时间，而本应用的全部工作
            // 区间都在 1% 以下（一条背景重管线 570 ms 单线程 ≈ 0.2%；该数字是
            // 4096 档时代实测，现行取流阶梯顶为 2048），
            // 整数百分比把它们一律显示成 0——实测一整轮会话 172 个采样全为
            // 0，探针因此无法履行"检测空闲却忙碌"的本职。与 [frame] frames
            // 联手定位"空闲却忙碌"。
            let cpu_permille = {
                let now = std::time::Instant::now();
                let total = process_cpu_times_100ns();
                let permille = last_cpu
                    .and_then(|(prev, prev_at)| {
                        let wall_us = prev_at.elapsed().as_micros() as u64;
                        (wall_us > 0).then(|| {
                            let cores = std::thread::available_parallelism()
                                .map(|n| n.get() as u64)
                                .unwrap_or(1);
                            let cpu_us = total.saturating_sub(prev) / 10;
                            (cpu_us * 1000) / wall_us.saturating_mul(cores)
                        })
                    })
                    .unwrap_or(0);
                last_cpu = Some((total, now));
                permille
            };
            let render_cache = crate::ui::components::managed_image::render_cache_mb();
            let render_cache_entries = crate::ui::components::managed_image::render_cache_entries();
            // 队列元数据旁表的槽位数（relaxed 原子，由插入与 GC 两处顺手回写）：
            // 正常应贴着当前队列长度浮动，单调爬升就说明回收没跑起来。
            let queue_meta_entries = crate::ui::queue_metadata::store_entries();
            let (img_entries, img_mb) = crate::ui::caching::image_cache_stats();
            let funnel = crate::ui::components::managed_image::tile_drop_stats();
            let (funnel_pending_mb, funnel_pending_large, funnel_pushed_large) =
                crate::ui::components::managed_image::funnel_pending_detail();
            let (backdrop_cache_entries, backdrop_cache_mb) =
                crate::ui::components::managed_image::backdrop_cache_stats();
            let (mi_commit_mb, mi_rss_mb) = mimalloc_memory_mb();
            // mi_process_info 的 commit 只是镜像 OS 电荷（它由
            // GetProcessMemoryInfo 回填），所以真正的 mimalloc 记账来自 stats API：
            // heap = 分配器拥有的量，non-heap = 驱动/D3D/图集/栈的提交。
            let heap_committed_mb = meliora_core::mimalloc_stats::committed_mb().unwrap_or(mi_commit_mb);
            // 每第 10 次采样（~5 分钟）强制一次完整 purge，并记录它换回多少：
            // 大量回收 = 空闲页碎片，约 0 = 增长是实时数据、泄漏是真的。
            tick_count += 1;
            // covers_mb 低频档：磁盘封面缓存目录可达数千文件，全量
            // read_dir + metadata 枚举不为一个观测字段每 30s 付一次——与
            // mimalloc_stats 快照同频（每 10 个采样 ≈5 分钟，同款
            // is_multiple_of(10) 写法），tick 1 补一次让首个 periodic 日志
            // 就有真值（60s 启动延迟的争盘理由见循环前注释，两者共用）。
            // 两次刷新之间 covers_mb 保持上次数值（阶梯更新）。该字段只
            // 服务于 [mem] periodic / mem step 的日志观测：mem step 告警
            // 的判定只吃 private commit 增量，covers_mb 是伴随字段，阶梯
            // 值（至多 ~5 分钟陈旧）可接受；进程内 img_cache_mb 仍逐采样
            // 刷新，告警路径不受影响。
            if tick_count == 1 || tick_count.is_multiple_of(10) {
                // 封面缓存目录可达数千文件，同步枚举走阻塞池，不占 async worker。
                covers_mb = meliora_core::RUNTIME
                    .spawn_blocking(disk_cover_cache_mb)
                    .await
                    .unwrap_or(0);
            }
            let scheduled_collect = tick_count.is_multiple_of(10);
            // 内存上限看门狗（purge 两级节流，2026-11-15）：2026-11 连听实测
            // 420 已是常态线（≥420 占 21.9-26.7% 采样），且 96% 的超线 collect
            // 回收为 0——逐采样整堆扫描变纯开销。上升沿与「上次实回收 > 0」时
            // 逐采样 collect（真实棘轮形态在首次越线即响应）；连续空回收后降频
            // 为每 4 个采样（~2 分钟）重试一次。
            let watchdog_purge = private >= MEMORY_SOFT_CAP_MB;
            let watchdog_rising = watchdog_purge && !was_over_cap;
            // 连续超线采样数与平台期 private 包络：长平台 info 汇总的字段；
            // 回落到线下即清零。
            if watchdog_purge {
                watchdog_streak += 1;
                watchdog_platform_min_mb = watchdog_platform_min_mb.min(private);
                watchdog_platform_max_mb = watchdog_platform_max_mb.max(private);
            } else {
                watchdog_streak = 0;
                watchdog_reclaimed_total_mb = 0;
                watchdog_platform_min_mb = u64::MAX;
                watchdog_platform_max_mb = 0;
                watchdog_collect_dry = false;
            }
            let watchdog_collect =
                watchdog_should_collect(watchdog_purge, watchdog_rising, watchdog_collect_dry, tick_count);
            let mi_collect_reclaim_mb = if scheduled_collect || watchdog_collect {
                // mi_collect(true) 是整堆扫描（10-06 实测一次回收 206MB 的就是它）。
                // 探针跑在只有 2 个 worker 的 RUNTIME 上，同步执行等于长期占住一半
                // 异步产能数十至上百 ms，而软顶看门狗触发时正是最需要响应的时候——
                // 交阻塞池，与本探针内 covers_mb 的既有做法一致。
                let reclaimed = meliora_core::RUNTIME
                    .spawn_blocking(move || mimalloc_force_collect_reclaim_mb(mi_commit_mb))
                    .await
                    .unwrap_or(0);
                if watchdog_purge {
                    // 超线期记账：累计回收进平台期汇总；空回收即挂起降频旗标，
                    // 下一采样起退到每 4 采样重试，直到某次重试换回非 0。
                    watchdog_reclaimed_total_mb += reclaimed;
                    watchdog_collect_dry = reclaimed == 0;
                }
                Some(reclaimed)
            } else {
                None
            };
            if watchdog_rising {
                tracing::warn!(
                    private_mb = private,
                    soft_cap_mb = MEMORY_SOFT_CAP_MB,
                    reclaimed_mb = mi_collect_reclaim_mb,
                    "mem watchdog: private commit over soft cap, forced mimalloc purge"
                );
            } else if watchdog_purge && watchdog_streak.is_multiple_of(10) {
                // 长平台期汇总（每 10 采样 ≈5 分钟一行）：逐采样 warn 已实测为
                // 噪声（96% 回收 0），降为 info；判读异常看 streak 长度、累计
                // 回收与本包络的单调爬坡，单点越线不是信号。
                tracing::info!(
                    private_mb = private,
                    streak = watchdog_streak,
                    reclaimed_total_mb = watchdog_reclaimed_total_mb,
                    plateau_min_mb = watchdog_platform_min_mb,
                    plateau_max_mb = watchdog_platform_max_mb,
                    "mem watchdog: sustained over-cap plateau; purge throttled while reclaim is empty"
                );
            }
            // 压力 shed：软顶是硬阀门计数所依据的预警线（间隔 30 s 的连续两次采样）。
            // 上升沿时让出通用图像缓存——render LRU 收到窗口的一半、backdrop LRU
            // 只留当前曲目——并置起压力旗标，让沉浸页停止预取下一首（省掉一整条
            // 背景重管线）。持续越线时每第 4 次采样（~2 分钟）再 shed 一次，以覆盖
            // shed 之后的缓存回填。逐出走回收漏斗的正常年龄门（封面 5s / 大图 1s，
            // 2026-11-04 决议），因此驱动侧的提交缓解在秒量级落地——正是硬阀门要求
            // 的那种持续形态：2026-10-02 那次重启的爬坡（沉浸切歌 3 分钟内 341→521 MB）会在首次越线
            // 时 shed 约 60 MB，比真正破线早两个采样。旗标只在 cap − margin 以下
            // 才清除（滞回）。
            if watchdog_purge {
                over_cap_streak += 1;
                let rising = !was_over_cap;
                if rising || over_cap_streak.is_multiple_of(4) {
                    crate::ui::components::managed_image::render_cache_shrink(
                        crate::ui::components::managed_image::RENDER_CACHE_PRESSURE_KEEP,
                    );
                    // 背景缓存传 `None`（压力路径没有"正在显示"的键）：连当前那套一起逐出——
                    // 元素自己持 Arc，显示不受影响，而压力下唯一真能归还的是预取图。
                    crate::ui::components::managed_image::backdrop_cache_shrink(0, None);
                }
                if rising {
                    let (funnel_pending_mb, _, _) =
                        crate::ui::components::managed_image::funnel_pending_detail();
                    tracing::warn!(
                        private_mb = private,
                        soft_cap_mb = MEMORY_SOFT_CAP_MB,
                        render_cache_entries =
                            crate::ui::components::managed_image::render_cache_entries(),
                        funnel_pending_mb,
                        "mem pressure: shedding image caches (render LRU → 12, \
                         backdrop LRU → 1) and suspending next-track prefetch"
                    );
                }
                crate::ui::components::managed_image::set_memory_pressure(true);
            } else {
                over_cap_streak = 0;
                if private + PRESSURE_CLEAR_MARGIN_MB < MEMORY_SOFT_CAP_MB
                    && crate::ui::components::managed_image::memory_pressure()
                {
                    crate::ui::components::managed_image::set_memory_pressure(false);
                    tracing::info!(
                        private_mb = private,
                        "mem pressure cleared; caches refill on demand"
                    );
                }
            }
            was_over_cap = watchdog_purge;
            // 与强制 collect 同频：在完整 purge 之后立刻读 mimalloc 自己的按尺寸
            // 分档统计，此时搁浅页处于最少。那里的较大搁浅提交是收集器无法归还的
            // 碎片；较大的 live 总量则是真正驻留的数据，靠 top bins 看是哪些尺寸。
            if tick_count.is_multiple_of(10) {
                meliora_core::mimalloc_stats::log_snapshot(mi_collect_reclaim_mb);
            }

            let step_alert = match baseline {
                Some((at, from_mb)) if at.elapsed() >= STEP_WINDOW => {
                    let delta = private as i64 - from_mb as i64;
                    // 把窗口前移到当前采样，让持续爬坡始终以同一个参考点度量，
                    // 而不是归零重来。
                    baseline = Some((std::time::Instant::now(), private));
                    (delta >= STEP_MIN_MB).then_some(delta)
                }
                Some(_) => None,
                None => {
                    baseline = Some((std::time::Instant::now(), private));
                    None
                }
            };

            if let Some(delta) = step_alert {
                // 可疑增长之后立刻抓取分配器状态
                meliora_core::mimalloc_stats::dump_once();
                tracing::warn!(
                    step_mb = delta,
                    private_mb = private,
                    // 堆/非堆拆分同 periodic 行的口径：异常的步子落在哪一侧
                    // 一眼可判（heap = 分配器实活，non-heap = 驱动/图集/栈）。
                    heap_commit_mb = heap_committed_mb,
                    non_heap_mb = private.saturating_sub(heap_committed_mb),
                    render_cache_mb = render_cache,
                    img_cache_mb = img_mb,
                    // 阶梯值：低频档刷新（见上方 covers_mb 刷新点）
                    covers_mb,
                    tiles_leaked = funnel.5,
                    "mem step: committed grew in last 10 min"
                );
            }

            // 硬上限阀门：提交量持续越过硬上限就重启进程（见 MEMORY_HARD_CAP_MB）。
            // 单次采样可能是突发峰值；连续两次才说明它不会自行回落。决策状态机
            // 已抽为 HardCapValve（测试见 main.rs 底部 tests 模块）。
            // 已知瞬态归因（见 HARD_CAP_TRANSIENT_WINDOW）：沉浸页刚切过
            // OS 全屏的越线不算「不回落」，清零阀门重新监控。
            let transition_ms =
                IMMERSIVE_TRANSITION_AT_MS.load(std::sync::atomic::Ordering::Relaxed);
            let now_ms = PROCESS_START.elapsed().as_millis() as u64;
            let hard_cap_restart = if breach_attributed_to_immersive_transient(
                private, hard_cap_mb, transition_ms, now_ms,
            ) {
                hard_cap_valve.reset();
                tracing::info!(
                    private_mb = private,
                    since_transition_ms = now_ms.saturating_sub(transition_ms),
                    "memory hard cap: breach attributed to immersive fullscreen \
                     transient; restart suppressed, valve reset"
                );
                false
            } else {
                hard_cap_valve.feed(
                    private,
                    hard_cap_mb,
                    started_at.elapsed().as_secs(),
                    hard_cap_min_uptime,
                )
            };
            // 最后机会收口（R34 第 10 次重启取证）：看门狗的空回收降频节流可能
            // 恰好跳过本采样（本次 4410 上升沿干燥 reclaimed=1 → 4440 被节流跳
            // 过），而两次采样之间刚释放的管线/解码 churn 页正等待 purge 收回
            // （commit 758 vs working 315 = 未去提交的空闲页）——重启前强制
            // collect 复测：收回即免重启并清零阀门重新监控；仍越线才是真持续
            // （collect 只回收空闲页，活内存收不动，真泄漏照常重启）。代价 =
            // 重启路径上一次整堆扫描（毫秒级）。
            let hard_cap_restart = if hard_cap_restart {
                // 硬上限的判据是进程 private commit；`mimalloc_force_collect_reclaim_mb`
                // 减的是 mimalloc commit，二者不是同一个计数器。这里 collect 后
                // 重新读 `process_memory_mb()`，让 after/reclaimed 与 500MB 阈值同单位。
                let before = private;
                let _ = meliora_core::RUNTIME
                    .spawn_blocking(mimalloc_collect_now)
                    .await;
                let (after, _) = meliora_core::process_memory_mb();
                let reclaimed = before.saturating_sub(after);
                if after < hard_cap_mb {
                    tracing::warn!(
                        before_mb = private,
                        after_mb = after,
                        reclaimed_mb = reclaimed,
                        "memory hard cap: forced collect reclaimed the churn; \
                         restart cancelled, valve reset"
                    );
                    hard_cap_valve.reset();
                    false
                } else {
                    true
                }
            } else {
                false
            };
            if hard_cap_restart {
                tracing::error!(
                    private_mb = private,
                    hard_cap_mb = hard_cap_mb,
                    "memory hard cap breached for two consecutive samples; \
                     restarting to bound private commit"
                );
                if spawn_replacement() {
                    // 阀门重启依赖会话/设置随改随存：防抖窗口内的最后一笔
                    // 同步补写后再退出，替换进程才能读到完整状态。stats 在途
                    // flush 先排空（Phase B1 前在 settings::flush_pending_settings
                    // 顶部，随 settings member 拆分移回调用方）。
                    crate::stats::drain_inflight_flushes_for_exit();
                    meliora_settings::flush_pending_settings();
                    // 桌面歌词位置补写：exit(70) 不走 gpui 退出路径，
                    // view 的 on_release 与 persist_now 都不会执行——
                    // 从渲染期 static 桥读最后已知位置补写 settings.json
                    // （tmp+rename + rename 前推进写盘代纪，收口在
                    // settings::patch_desktop_lyrics_pos_on_exit），硬阀门
                    // 重启后桌面歌词不回退到旧位置。
                    if let Some(pos) = crate::ui::desktop_lyrics::last_known_position() {
                        let settings_path = meliora_core::paths::data_dir().join(meliora_settings::SETTINGS_FILE_NAME);
                        meliora_settings::patch_desktop_lyrics_pos_on_exit(&settings_path, pos);
                    }
                    // 收听统计同补：exit(70) 不走 gpui 退出路径，on_app_quit
                    // 的排空不会执行（见 EXIT_STATS_FLUSH 注释）。照它的写法
                    // 取半行（on_state(Stopped)+take_pending）后直接在本任务
                    // 内 await 落盘——探针本来就跑在 RUNTIME 上，再
                    // RUNTIME.block_on 会 panic（运行时内不能再进入运行时），
                    // await 语义等同"exit 前同步完成"，时间预算与 flush 同
                    // 量级（几行 SQLite 插入）。
                    if let Some((stats, pool)) = EXIT_STATS_FLUSH.get() {
                        use meliora_core::sync::RecoveredMutex;
                        let pending_rows = {
                            let mut recorder = stats.0.lock_recovered();
                            recorder.on_state(meliora_playback::thread::PlaybackState::Stopped);
                            recorder.take_pending()
                        };
                        if !pending_rows.is_empty() {
                            crate::stats::queries::write_rows(pool, pending_rows).await;
                        }
                        // 统计写完立即确定性释放数据库文件句柄：子进程只等
                        // 单实例互斥量，内核句柄拆解顺序不保证，SQLite 连接
                        // 可能晚于互斥量释放（见 close_pool_for_exit）。
                        meliora_library::db::close_pool_for_exit(pool).await;
                    }
                    std::process::exit(70);
                }
                tracing::error!("memory hard cap: replacement spawn failed; continuing degraded");
                hard_cap_valve.reset();
            } else {
                let purge0 =
                    meliora_core::MIMALLOC_PURGE_DELAY_APPLIED.load(std::sync::atomic::Ordering::Relaxed);
                let page_reset0 =
                    meliora_core::MIMALLOC_PAGE_RESET_APPLIED.load(std::sync::atomic::Ordering::Relaxed);
                // 只在 atlas-probe feature 打开时才会解析（本地打过补丁的 gpui
                // checkout）；其余场合用 None，既保住日志字段形状，又不碰那个缺失
                // 的 extern 符号。
                #[cfg(all(target_os = "windows", feature = "atlas-probe"))]
                let atlas_field = Some(atlas_probe_snapshot());
                #[cfg(not(all(target_os = "windows", feature = "atlas-probe")))]
                let atlas_field: Option<[u64; 15]> = None;
                // UI 线程被数据库查询停住的会话累计量。放在这里是因为它是"看不见的
                // 等待"的分母：没有它，`[db] slow` 只是零散事件，读不出总占比。
                let (ui_query_calls, ui_query_total_ms, ui_query_peak_us) =
                    crate::ui::library_access::ui_query_stats();
                tracing::info!(
                    private_mb = private,
                    working_mb = working,
                    heap_commit_mb = heap_committed_mb,
                    non_heap_mb = private.saturating_sub(heap_committed_mb),
                    cpu_permille = cpu_permille,
                    ui_query_calls,
                    ui_query_total_ms,
                    ui_query_peak_us,
                    mi_rss_mb = mi_rss_mb,
                    mi_collect_reclaim_mb = mi_collect_reclaim_mb,
                    atlas = ?atlas_field,
                    // 阶梯值：低频档刷新（每 10 个采样 ≈5 分钟，tick 1 补一次）
                    covers_mb,
                    render_cache_mb = render_cache,
                    render_cache_entries = render_cache_entries,
                    backdrop_cache_mb,
                    backdrop_cache_entries,
                    img_cache_mb = img_mb,
                    img_cache_entries = img_entries,
                    queue_meta_entries,
                    funnel_pending = funnel.0,
                    funnel_pushed = funnel.1,
                    funnel_pending_mb,
                    funnel_pending_large,
                    funnel_pushed_large,
                    tiles_reclaimed = funnel.2,
                    tiles_kept_by_cache = funnel.3,
                    tiles_kept_holders = funnel.4,
                    tiles_leaked = funnel.5,
                    purge_delay0 = purge0,
                    page_reset0 = page_reset0,
                    "[mem] periodic"
                );
            }
        }
    });
}

/// 磁盘在线封面缓存的总字节数，单位 MiB。统计本会话触碰过多少张不同封面，与进程
/// 内存无关。采样节奏由调用方决定：`[mem]` 探针在低频档刷新它（每第 10 次采样，
/// 刷新点见 `spawn_memory_probe`），所以读日志的人要把它当作阶梯值，而不是逐采样
/// 的读数。
#[cfg(all(not(test), feature = "online_sources"))]
fn disk_cover_cache_mb() -> u64 {
    let dir = meliora_core::paths::data_dir().join("image-cache");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter_map(|entry| entry.metadata().ok())
        .map(|meta| meta.len())
        .sum::<u64>()
        / (1024 * 1024)
}

#[cfg(all(not(test), not(feature = "online_sources")))]
fn disk_cover_cache_mb() -> u64 {
    0
}

#[cfg(target_os = "windows")]
fn init_windows_restart() -> anyhow::Result<()> {
    use windows::{
        Win32::System::Recovery::{RESTART_NO_REBOOT, RegisterApplicationRestart},
        core::PWSTR,
    };

    // SAFETY: 传 null 命令行与固定 flags；Win32 API 无指针前置条件（null
    // `PWSTR` 合法表示沿用当前命令行）。
    unsafe { RegisterApplicationRestart(PWSTR::null(), RESTART_NO_REBOOT)? }

    Ok(())
}

/// 单实例守卫：一个具名内核互斥量，在整个进程生命周期内持有。第二次启动会与运行中
/// 的实例争抢 settings.json、playback_session.json、音乐库数据库和音频设备——这些
/// 都不是为两个写入者设计的。进程崩溃时内核会回收该互斥量，所以残留锁永远不会挡住
/// 下次启动。
#[cfg(target_os = "windows")]
fn enforce_single_instance() -> anyhow::Result<Option<std::time::Duration>> {
    use windows::{
        Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError},
        Win32::System::Threading::CreateMutexW,
        Win32::UI::WindowsAndMessaging::{MB_ICONINFORMATION, MB_OK, MessageBoxW},
        core::w,
    };

    // restart-to-apply 的子进程会与父进程的拆解相撞：gpui 给 quit handler 最多
    // 200ms，析构函数还要再花时间，所以子进程走到这里时互斥量可能仍被持有。
    // 有界等待一会儿，而不是去激活那个垂死的父实例然后退出。
    let handoff = std::env::var_os(RESTART_HANDOFF_ENV).is_some();
    let wait_started = std::time::Instant::now();
    let deadline = wait_started + std::time::Duration::from_secs(5);
    loop {
        // SAFETY: 名称是静态 NUL 结尾宽字符串；无安全属性；返回句柄由 `?`
        // 检查后再判 `ERROR_ALREADY_EXISTS`。
        let mutex = unsafe { CreateMutexW(None, false, w!("Local\\MelioraSingleInstance"))? };
        // SAFETY: Win32 线程局部查询，无参数、无前置条件；必须在 `CreateMutexW`
        // 之后立即调用，这里正是如此。
        if unsafe { GetLastError() } != ERROR_ALREADY_EXISTS {
            // `HANDLE` 没有 Drop 实现：丢弃这个绑定会让内核句柄保持打开，于是
            // 互斥量在整个进程生命周期内一直被持有。内核会在退出时回收它
            // （崩溃也不会留下残留锁）。
            let _ = mutex;
            // 交接等待时长留给 logging 初始化后记录（见 main_inner）。
            return Ok(handoff.then(|| wait_started.elapsed()));
        }
        // SAFETY: `mutex` 来自成功的 `CreateMutexW`；这里是“已有实例”分支，
        // 句柄不被本进程持有，在此关闭一次且不交出。
        let _ = unsafe { CloseHandle(mutex) };
        if !handoff || std::time::Instant::now() >= deadline {
            // 已有实例：优先唤回它的窗口（托盘宿主窗口接收激活消息；窗口隐藏
            // 时这是用户唯一的"再点一次桌面图标"恢复路径）。唤回失败（目标实例
            // 可能还在启动中、托盘壳未建）才退回提示对话框。
            if !crate::tray::activate_existing_instance() {
                // 这里跑在 logging/i18n 初始化之前，所以提示用普通对话框配固定
                // 双语硬编码文本，而不是 tr! 查表。
                // SAFETY: 两个 `w!` 静态宽字符串均 NUL 结尾；无父窗口；flags 固定；
                // 返回值忽略。
                unsafe {
                    MessageBoxW(
                        None,
                        w!(
                            "Meliora is already running.\nMeliora \u{5df2}\u{7ecf}\u{5728}\u{8fd0}\u{884c}\u{3002}"
                        ),
                        w!("Meliora"),
                        MB_OK | MB_ICONINFORMATION,
                    );
                }
            }
            std::process::exit(0);
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

fn main() -> anyhow::Result<()> {
    // 启动期快照可执行文件路径（spawn_replacement 用）：必须在任何
    // swap_install 之前完成，见 spawn_replacement 的文档注释（第四轮 B4-1）。
    #[cfg(any(feature = "online", not(test)))]
    let _ = SPAWN_EXE_SNAPSHOT.set(std::env::current_exe().unwrap_or_default());
    let result = main_inner();
    if let Err(error) = &result {
        // 日志可能尚未初始化（例如数据目录不可写）；error! 可能只是空转，
        // 所以同时给原生对话框，避免 GUI 子系统下"点开就消失"。
        tracing::error!(?error, "fatal startup error");
        show_fatal_error(&format!("{error:#}"));
    }
    result
}

/// 启动期致命错误的原生提示。GUI 子系统没有控制台，用户只会看到进程消失；
/// 至少把错误与日志路径摆到眼前。
fn show_fatal_error(message: &str) {
    #[cfg(target_os = "windows")]
    // SAFETY: `HSTRING` 提供 NUL 结尾的 UTF-16 缓冲，`text`/`caption` 在调用
    // 期间存活；`PCWSTR` 指针只在 `MessageBoxW` 调用内使用，无父窗口、flags 固定。
    unsafe {
        use windows::{
            Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW},
            core::{HSTRING, PCWSTR},
        };
        let text = HSTRING::from(format!(
            "Meliora could not start.\n\n{message}\n\nLog: {}",
            crate::logging::active_log_path().display()
        ));
        let caption = HSTRING::from("Meliora");
        MessageBoxW(
            None,
            PCWSTR(text.as_ptr()),
            PCWSTR(caption.as_ptr()),
            MB_OK | MB_ICONERROR,
        );
    }
    #[cfg(not(target_os = "windows"))]
    eprintln!("Meliora could not start: {message}");
}

fn main_inner() -> anyhow::Result<()> {
    #[cfg(target_os = "windows")]
    let handoff_wait = enforce_single_instance()?;

    // RegisterApplicationRestart 在受策略限制/较旧的构建上可能失败；这只是一个
    // 锦上添花的 OS 集成，绝不是拒绝启动的理由。logger 还没起来，所以先把错误
    // 带在身上，等它起来再记。
    #[cfg(target_os = "windows")]
    let restart_registration_error = init_windows_restart().err();

    // 立刻关掉 GPUI mini profiler，避免不必要的分配
    set_trace_enabled(false);

    #[cfg(not(test))]
    tune_mimalloc_purge_delay();
    #[cfg(not(test))]
    tune_mimalloc_page_reset();

    // 把遗留在旧名 `li-ming1/meliora` 与 `mailliw/hummingbird` 下的数据/日志目录
    // 迁移过来，让登录态和缓存在改名后仍然存活。必须跑在 logging::init 之前，
    // 因为后续每次初始化都读这些路径；失败项先收集在这里，logger 起来后立刻记录。
    let mut migration_failures = meliora_core::paths::migrate_legacy_li_ming1_dirs();
    migration_failures.extend(meliora_core::paths::migrate_legacy_dirs());

    I18N_MANAGER.load_source(tr_load!());
    crate::logging::init()?;

    for err in migration_failures {
        tracing::warn!(%err, "failed to migrate legacy data dir");
    }

    #[cfg(target_os = "windows")]
    if let Some(error) = restart_registration_error {
        tracing::warn!(%error, "failed to register application restart; continuing");
    }

    tracing::info!("version {VERSION_STRING}");

    // 交接等待发生在 logging 初始化之前，时长带到这里记录：这段等待过去是
    // 不可见的（5s 上限命中也只表现为"没重启成功"），现在有直接读数。
    #[cfg(target_os = "windows")]
    if let Some(wait) = handoff_wait {
        tracing::info!(
            wait_ms = wait.as_millis() as u64,
            "restart handoff: single-instance mutex acquired"
        );
    }

    #[cfg(not(test))]
    spawn_memory_probe();

    register_providers(vec![Box::new(LoftyProvider), Box::new(SymphoniaProvider)]);

    // 即使本次会话还没写入过任何封面或音频，也要把在线图片与音频缓存约束到它的 30 天年龄窗口。
    #[cfg(feature = "online_sources")]
    meliora_core::media::http_source::prune_image_cache_background();
    #[cfg(feature = "online_sources")]
    meliora_core::media::audio_cache::prune_audio_cache_background();

    crate::ui::app::run()?;
    // 退出尾笔由 gpui 后台执行器承接，进程退出不会自动等它落地。
    crate::ui::app::wait_for_exit_flush();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        HARD_CAP_CONSECUTIVE_SAMPLES, HARD_CAP_MIN_UPTIME, HARD_CAP_TRANSIENT_WINDOW, HardCapValve,
        MEMORY_HARD_CAP_MB, breach_attributed_to_immersive_transient, watchdog_should_collect,
    };

    /// i18n 跨 member 运行时链路守卫：member 的 tr! 调用经 `#crate="meliora"`
    /// 上下文声明归属，bin 的共享词条源（生成源 lookup_crate 过滤器 =
    /// "meliora"）才肯服务它们。拆分前的单 crate 时代 lookup_crate 天然一致，
    /// 这个维度从未被测过——过滤器一旦把 member 键挡掉，运行时回退显示的是
    /// 裸键名（不是 tr! 的内联默认串），故断言解析结果 ≠ 键名本身。
    #[test]
    fn member_i18n_keys_resolve_through_shared_source() {
        use cntp_i18n::{I18N_MANAGER, tr_load};
        I18N_MANAGER.load_source(tr_load!());
        let resolved = meliora_core::kugou::import::render_import_default_name_for_i18n_guard();
        assert_ne!(
            resolved, "KUGOU_IMPORT_DEFAULT_NAME",
            "member 键被词条源挡掉（裸键名回退）：#crate 上下文丢失或过滤器回归"
        );
        assert!(!resolved.is_empty());
    }

    /// 阀门核心语义：单次越线不重启（突发峰值自回落），连续
    /// [`HARD_CAP_CONSECUTIVE_SAMPLES`] 次越线且存活过守卫窗才重启。
    #[test]
    fn hard_cap_valve_requires_two_consecutive_breaches() {
        let mut valve = HardCapValve::default();
        assert!(!valve.feed(
            MEMORY_HARD_CAP_MB + 30,
            MEMORY_HARD_CAP_MB,
            400,
            HARD_CAP_MIN_UPTIME.as_secs()
        ));
        assert!(valve.feed(
            MEMORY_HARD_CAP_MB + 30,
            MEMORY_HARD_CAP_MB,
            400,
            HARD_CAP_MIN_UPTIME.as_secs()
        ));
    }

    /// 线内采样清零计数：随后的单次越线不再触发（突发峰值自回落语义）。
    #[test]
    fn hard_cap_valve_resets_on_in_band_sample() {
        let mut valve = HardCapValve::default();
        assert!(!valve.feed(
            MEMORY_HARD_CAP_MB + 30,
            MEMORY_HARD_CAP_MB,
            400,
            HARD_CAP_MIN_UPTIME.as_secs()
        ));
        assert!(!valve.feed(
            MEMORY_HARD_CAP_MB - 30,
            MEMORY_HARD_CAP_MB,
            400,
            HARD_CAP_MIN_UPTIME.as_secs()
        ));
        assert!(!valve.feed(
            MEMORY_HARD_CAP_MB + 30,
            MEMORY_HARD_CAP_MB,
            400,
            HARD_CAP_MIN_UPTIME.as_secs()
        ));
    }

    /// 上界语义：恰好等于上限也算越线（>=）。
    #[test]
    fn hard_cap_valve_boundary_is_inclusive() {
        let mut valve = HardCapValve::default();
        assert!(!valve.feed(MEMORY_HARD_CAP_MB, MEMORY_HARD_CAP_MB, 400, 300));
        assert!(valve.feed(MEMORY_HARD_CAP_MB, MEMORY_HARD_CAP_MB, 400, 300));
    }

    /// 存活守卫：窗内连续越线不重启且计数不清零，窗一过继续生效；
    /// env 覆盖 0 关闭守卫（任意 uptime 都满足）。
    #[test]
    fn hard_cap_valve_min_uptime_guard_and_zero_disable() {
        let mut valve = HardCapValve::default();
        assert!(!valve.feed(
            MEMORY_HARD_CAP_MB + 30,
            MEMORY_HARD_CAP_MB,
            100,
            HARD_CAP_MIN_UPTIME.as_secs()
        ));
        assert!(valve.feed(
            MEMORY_HARD_CAP_MB + 30,
            MEMORY_HARD_CAP_MB,
            HARD_CAP_MIN_UPTIME.as_secs(),
            HARD_CAP_MIN_UPTIME.as_secs()
        ));

        let mut valve = HardCapValve::default();
        assert!(!valve.feed(MEMORY_HARD_CAP_MB + 30, MEMORY_HARD_CAP_MB, 0, 0));
        assert!(valve.feed(MEMORY_HARD_CAP_MB + 30, MEMORY_HARD_CAP_MB, 0, 0));
        // 上界语义钉住真实常量
        assert_eq!(HARD_CAP_CONSECUTIVE_SAMPLES, 2);
        assert_eq!(MEMORY_HARD_CAP_MB, 500);
    }

    /// 软顶 purge 节流的真值表：上升沿与「上次实回收 > 0」逐采样 collect，
    /// 连续空回收后降到每第 4 个采样，线内恒不 collect。
    #[test]
    fn watchdog_throttle_truth_table() {
        // 线内：任何情形都不 collect。
        for tick in [0u64, 1, 4, 10] {
            assert!(!watchdog_should_collect(false, false, false, tick));
            assert!(!watchdog_should_collect(false, true, false, tick));
            assert!(!watchdog_should_collect(false, false, true, tick));
        }
        // 上升沿：即使上一轮干燥也要立即响应（R34 的修复点）。
        assert!(watchdog_should_collect(true, true, true, 3));
        // 上次实回收 > 0：逐采样。
        assert!(watchdog_should_collect(true, false, false, 3));
        // 干燥降频：只在第 4 个采样。
        assert!(!watchdog_should_collect(true, false, true, 3));
        assert!(watchdog_should_collect(true, false, true, 4));
        assert!(!watchdog_should_collect(true, false, true, 5));
    }

    /// collect 救回后的 reset：清零阀门重新监控——重置后需要重新累计满连续
    /// 次数（单次越线不再立即重启）。
    #[test]
    fn hard_cap_valve_reset_restarts_monitoring() {
        let mut valve = HardCapValve::default();
        assert!(!valve.feed(
            MEMORY_HARD_CAP_MB + 30,
            MEMORY_HARD_CAP_MB,
            400,
            HARD_CAP_MIN_UPTIME.as_secs()
        ));
        assert!(valve.feed(
            MEMORY_HARD_CAP_MB + 30,
            MEMORY_HARD_CAP_MB,
            400,
            HARD_CAP_MIN_UPTIME.as_secs()
        ));
        valve.reset();
        assert!(!valve.feed(
            MEMORY_HARD_CAP_MB + 30,
            MEMORY_HARD_CAP_MB,
            400,
            HARD_CAP_MIN_UPTIME.as_secs()
        ));
        assert!(valve.feed(
            MEMORY_HARD_CAP_MB + 30,
            MEMORY_HARD_CAP_MB,
            400,
            HARD_CAP_MIN_UPTIME.as_secs()
        ));
    }

    /// 沉浸页全屏切换的瞬态归因：只在「切换之后、窗口长度内」的越线生效。
    /// 这是 soak（8s 进 / 8s 出）不再触发重启的结构保证，而真泄漏（无切换）
    /// 仍走原来的两次连坐判据。
    #[test]
    fn breach_attributed_only_inside_fullscreen_transient_window() {
        let cap = MEMORY_HARD_CAP_MB;
        let window_ms = HARD_CAP_TRANSIENT_WINDOW.as_millis() as u64;
        let over = cap + 150;

        // 从未切过全屏：不归因（未初始化哨兵 0 不得当成「刚切过」）。
        assert!(!breach_attributed_to_immersive_transient(
            over, cap, 0, 10_000
        ));
        // 窗口内：归因。
        assert!(breach_attributed_to_immersive_transient(
            over,
            cap,
            10_000,
            10_000 + window_ms - 1
        ));
        // 窗口边界：不归因（半开区间）。
        assert!(!breach_attributed_to_immersive_transient(
            over,
            cap,
            10_000,
            10_000 + window_ms
        ));
        // 线内采样：再近的切换也不归因（否则会盖掉真泄漏的前半段）。
        assert!(!breach_attributed_to_immersive_transient(
            cap - 1,
            cap,
            10_000,
            10_000 + window_ms - 1
        ));
        // 窗口长度必须盖住一个采样间隔（30s），否则 soak 的第二个采样漏网。
        assert!(HARD_CAP_TRANSIENT_WINDOW.as_secs() > 30);
    }
}
