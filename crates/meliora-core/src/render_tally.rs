//! `[frame]` 渲染归属探针（Phase B5 自 bin main.rs 迁入；契约注释逐字随迁）。

/// `[frame]` 渲染归属探针。gpui 侧只能看到窗口级 draw 聚合，`invalidations_max`
/// 不给归属；而 `Window::mark_view_dirty` 会把一次 notify 的**整条祖先链**标脏，
/// 非 `.cached()` 的视图在脏祖先下逐层重跑 `render()`（`View::cached` 的跳过
/// 判据只对"自己不脏"的视图生效）。于是"切一首先歌到底让
/// 多少层重渲"这个问题在宿主侧完全不可见——本表把每个视图的 render 次数与
/// 耗时（µs 总和/峰值）按 30s 窗口差分出来，输出成 `[frame] render tally` 行。
///
/// 顺序必须与 [`RenderedView::LABELS`] 一致，编译期由下方 const assert 钉住。
#[derive(Clone, Copy)]
pub enum RenderedView {
    MainWindow,
    Library,
    Sidebar,
    Header,
    Controls,
    PlaybackSection,
    Scrubber,
    InfoSection,
    Lyrics,
    Queue,
    QueueRow,
    TrackRow,
    TableItem,
    GridItem,
    Immersive,
    DesktopLyrics,
    Search,
    Equalizer,
    Stats,
}

impl RenderedView {
    const LABELS: [&'static str; 19] = [
        "main",
        "library",
        "sidebar",
        "header",
        "controls",
        "playback",
        "scrubber",
        "info",
        "lyrics",
        "queue",
        "queue-row",
        "track-row",
        "table-item",
        "grid-item",
        "immersive",
        "desk-lyrics",
        "search",
        "eq",
        "stats",
    ];
}

const _: () = assert!(RenderedView::Stats as usize + 1 == RenderedView::LABELS.len());

static RENDER_TALLY: [std::sync::atomic::AtomicU64; RenderedView::LABELS.len()] =
    [const { std::sync::atomic::AtomicU64::new(0) }; RenderedView::LABELS.len()];
/// 每个视图 render 的 CPU 时间（µs）：窗口内总和 / 单次峰值。次数只说明
/// "被重渲了"，耗时才回答"值不值得缓存它"。
static RENDER_MICROS: [std::sync::atomic::AtomicU64; RenderedView::LABELS.len()] =
    [const { std::sync::atomic::AtomicU64::new(0) }; RenderedView::LABELS.len()];
static RENDER_PEAK_MICROS: [std::sync::atomic::AtomicU64; RenderedView::LABELS.len()] =
    [const { std::sync::atomic::AtomicU64::new(0) }; RenderedView::LABELS.len()];
/// 与 `[frame]` 探针同开关（`MELIORA_FRAME_TRACE`）：关闭时调用点只剩一次
/// relaxed load，不分配、不写。
static RENDER_TALLY_ENABLED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// 一次 `render()` 调用的测量作用域：进入时计数，Drop 时记账。绑定到函数
/// 作用域即可覆盖整个 render 体（元素构建的成本全在返回前发生）。
#[must_use = "bind it for the whole render body (`let _render = tally_render(..)`) or the timing is meaningless"]
pub struct RenderProbe {
    view: usize,
    started: Option<std::time::Instant>,
}

/// 视图 `render()` 入口调用一次。
pub fn tally_render(view: RenderedView) -> RenderProbe {
    use std::sync::atomic::Ordering::Relaxed;
    let enabled = RENDER_TALLY_ENABLED.load(Relaxed);
    if enabled {
        RENDER_TALLY[view as usize].fetch_add(1, Relaxed);
    }
    RenderProbe {
        view: view as usize,
        started: enabled.then(std::time::Instant::now),
    }
}

impl Drop for RenderProbe {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering::Relaxed;
        let Some(started) = self.started else { return };
        let micros = started.elapsed().as_micros() as u64;
        RENDER_MICROS[self.view].fetch_add(micros, Relaxed);
        RENDER_PEAK_MICROS[self.view].fetch_max(micros, Relaxed);
    }
}

/// 取窗口内增量并清零，拼成一行 `label=次数/µs总和/µs峰值`；无重渲的视图
/// 不出现（空闲就该是空串）。每个 30s 窗口一次分配，随日志行一起释放。
/// 探针本体是 `#[cfg(not(test))]`，本函数只被它调用，同门下编译。
#[cfg(not(test))]
pub fn take_render_tally() -> String {
    use std::fmt::Write as _;
    use std::sync::atomic::Ordering::Relaxed;
    let mut out = String::new();
    let rows = RenderedView::LABELS
        .iter()
        .zip(&RENDER_TALLY)
        .zip(RENDER_MICROS.iter().zip(&RENDER_PEAK_MICROS));
    for ((label, count), (micros, peak)) in rows {
        let n = count.swap(0, Relaxed);
        let total_us = micros.swap(0, Relaxed);
        let peak_us = peak.swap(0, Relaxed);
        if n > 0 {
            if !out.is_empty() {
                out.push(' ');
            }
            let _ = write!(out, "{label}={n}/{total_us}/{peak_us}");
        }
    }
    out
}

/// bin 启动期按 `MELIORA_FRAME_TRACE` 开关置位（与 `[frame]` 探针同开关）。
/// bin 探针读取开关（同门 cfg(not(test))）。
#[cfg(not(test))]
pub fn render_tally_enabled() -> bool {
    RENDER_TALLY_ENABLED.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn set_render_tally_enabled(enabled: bool) {
    RENDER_TALLY_ENABLED.store(enabled, std::sync::atomic::Ordering::Relaxed);
}
