//! 歌词视图：LRC/KRC 解析结果的渲染、当前行跟随与取色。
//!
//! 契约（改前读 AGENTS.md「2026-09-27 泄漏定案」）：强调度到字号的映射必须量化到四档网格，
//! 行高与 padding 同档——`lerp(22, 25, emphasis)` 这类连续插值会让每帧产生新字形键，
//! 把永不逐出的 subpixel 图集页单向推高（10-15MB/曲）。滚动跟随同理走整像素 snap。
use crate::ui::design::SPACE_LG;
pub(crate) mod krc;
pub(crate) mod lrc;

use lrc::{LrcLine, LrcWord, parse_lrc};

#[cfg(feature = "kugou")]
use crate::ui::kugou::{OnlineLyric, fetch_online_lyric};

use crate::ui::design::ICON_MD;
use crate::ui::{
    components::{
        icons::{MICROPHONE, icon},
        managed_image::{ImageCacheMode, ManagedImageKey},
        scrollbar::{ScrollableHandle, floating_scrollbar},
    },
    models::{CurrentTrack, Models, PlaybackInfo},
    scroll_follow::{FollowTarget, MIN_ANIMATION_DELTA_PX, SmoothScrollFollow, ease_out_cubic},
    theme::Theme,
    util::{extract_accent, reduced_motion_enabled},
};
use meliora_core::sync::RecoveredRwLock;
use meliora_playback::{interface::PlaybackInterface, thread::PlaybackState};
// 取色的在线分支（resolve_accent）读旁表 cover_url；offline 构建无该分支。
#[cfg(feature = "online_sources")]
use crate::ui::queue_metadata;
use cntp_i18n::tr;
use gpui::prelude::FluentBuilder;
use gpui::*;
use rustc_hash::FxHashMap;
#[cfg(feature = "kugou")]
use std::path::Path;
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

const LYRICS_FOLLOW_ANIMATION_DURATION: Duration = Duration::from_millis(180);
const LYRICS_ACTIVE_LINE_ANIMATION_DURATION: Duration = Duration::from_millis(180);
const LYRICS_USER_INTERACTION_TIMEOUT: Duration = Duration::from_secs(2);
const LYRICS_BASE_TEXT_SIZE: f32 = 22.0;
const LYRICS_ACTIVE_TEXT_SIZE: f32 = 25.0;
const LYRICS_BASE_VERTICAL_PADDING: f32 = 7.0;
const LYRICS_ACTIVE_VERTICAL_PADDING: f32 = 9.0;
const LYRICS_BASE_LINE_HEIGHT: f32 = 1.5;
const LYRICS_ACTIVE_LINE_HEIGHT: f32 = 1.65;
/// 上下渐隐遮罩高度：掩盖滚动边缘的硬裁切，越靠面板边缘越透明。
const LYRICS_FADE_MASK_HEIGHT: f32 = 56.0;
/// 按曲目歌词缓存容量（LRU 逐出）：覆盖来回切歌重访的最近曲目。
const LYRIC_CACHE_CAP: usize = 16;
/// 封面取色解码尺寸：256px 对饱和度加权主色已绰绰有余（约 2.1 万个采样
/// 点）。取色图从不绘制——`use_cache=false` 解码即弃，零 RENDER_CACHE
/// 条目、零图集瓦片，像素在提取任务结束时就地释放。
const ACCENT_THUMB_PX: u32 = 256;

/// 单曲歌词加载结果：纯文本原文 + 解析后的时间行（行数据 Arc 共享）。
type CachedLyric = (Option<String>, Option<Arc<Vec<LrcLine>>>);

/// 在线"无歌词"负结果的存活期：TTL 内重访免重发 search 请求，过期后允许
/// 重拉一次——注册表晚到的误判（同 URL 稍后进注册表就能取到歌词）与厂商
/// 补录歌词都会在 TTL 边界自愈，而不是像永久负缓存那样一直给过期的
/// "无歌词"。
const LYRIC_NEGATIVE_TTL: Duration = Duration::from_secs(10 * 60);

/// 单曲歌词缓存条目。
enum LyricCacheEntry {
    /// 正结果：拿来即绘（在线正结果的原文已按 parsed 优先裁剪，见
    /// `cache_lyrics`）。
    Positive(CachedLyric),
    /// 在线负结果（确认无歌词 / 拉取失败）：键为当时的流 URL。
    Negative(Instant),
}

pub struct Lyrics {
    /// 纯文本回退分支的全文（无可解析时间行时）。SharedString（Arc<str>）
    /// 在 `apply_loaded_lyrics` 落地时一次转换，render 每帧克隆只是引用
    /// 计数 bump，滚动逐帧重绘零拷贝。
    content: Option<SharedString>,
    /// Arc 共享：面板、`lyric_cache` 与沉浸页镜像引用同一份行数据，
    /// 传递全程只付引用计数（LrcLine 含逐字 Vec，深拷贝代价可观）。
    parsed: Option<Arc<Vec<LrcLine>>>,
    /// 每次应用加载（本地、缓存命中或在线抓取）都自增：让其他消费者（沉浸视图）
    /// 能镜像 `parsed`，无关的 notify 不会重复克隆它。
    parsed_generation: u64,
    last_active_line: Option<usize>,
    /// 每次切歌自增；后台加载只有代际仍匹配才落地，所以快速切换绝不会应用
    /// 过期歌词。
    load_generation: usize,
    /// 面板与沉浸页都不可见期间发生过曲目切换：隐藏时整段加载被门控跳过
    /// （每曲 1-3 个在线请求 + KRC 解密解析，或本地 sidecar 读 + 2 次 DB
    /// 查询，全是白付），只置脏；可见性观察者（面板打开 / 沉浸页激活）
    /// 补跑完整加载路径。
    load_pending: bool,
    /// 有界 LRU 缓存，存最近加载的歌词，键为曲目路径（在线曲目是流 URL）：
    /// 来回切歌时直接从缓存取回，不再重读 sidecar 文件 + DB 查询（也不再发出
    /// 那 1-3 个在线请求）。命中即续命——大库歌词面板
    /// 往返切换时不让在屏热条目被插入顺序挤掉。库扫描完成时清空（它是 DB
    /// 歌词的唯一写入方）。在线条目以流 URL 为键，所以同一首歌换了新 URL
    /// 会再抓一次。
    lyric_cache: FxHashMap<PathBuf, LyricCacheEntry>,
    /// 由旧到新的访问序，供 LRU 逐出；键集合与 `lyric_cache` 保持一致。
    lyric_cache_order: Vec<PathBuf>,
    /// 最新的播放位置快照（ms），由位置观察者刷新；驱动逐字卡拉OK进度。
    position_ms: u64,
    scroll_handle: ScrollHandle,
    /// LRC 分支用的虚拟化变高列表状态：每帧只构建并测量「可见 + 过绘带」内的
    /// 行（准则 §10——屏幕外的歌词不许付渲染代价）。每次切歌在
    /// `apply_loaded_lyrics` 里重置。纯文本回退分支仍用 `scroll_handle`。
    list_state: ListState,
    follow_pending: bool,
    follow_frame_scheduled: bool,
    scroll_follow: SmoothScrollFollow,
    last_user_interaction_at: Option<Instant>,
    line_emphasis_start_values: Vec<f32>,
    line_emphasis_target_values: Vec<f32>,
    /// `start_line_emphasis_animation` 的复用缓冲：与 start_values 轮换，
    /// 稳态行切换不再新建 Vec。
    emphasis_scratch: Vec<f32>,
    line_emphasis_started_at: Option<Instant>,
    playback_state: Entity<PlaybackState>,
    /// 每首歌主题色（与沉浸页同一提取器，取自当前封面）：活动行高亮与逐字
    /// 扫色的终点色。提取中或无封面时为 None，回退主题文本色。
    accent: Option<Rgba>,
    /// 当前 `accent` 对应的封面键；键未变化时跳过重复提取。
    accent_for: Option<ManagedImageKey>,
}

impl Lyrics {
    pub fn new(cx: &mut App) -> Entity<Self> {
        cx.new(|cx| {
            let playback_info = cx.global::<PlaybackInfo>().clone();
            let current_track = playback_info.current_track.clone();
            let position = playback_info.position;

            let initial_track = current_track.read(cx).clone();

            // 启动时的歌词加载照搬下面的切歌路径：sidecar 文件读加上两次 DB
            // 查询绝不能在主窗口构造期间跑在主线程上。视图以空状态启动，
            // 结果经 notify 落地，并用同一个代际守卫让快速切歌丢弃迟到的
            // 过期启动加载。可见性门控：面板与沉浸页初始都关闭时整段
            // 加载白付——只置脏，打开时由可见性观察者补跑。
            let startup_visible = *cx.global::<Models>().show_lyrics.read(cx)
                || *cx.global::<Models>().immersive.read(cx)
                || crate::ui::desktop_lyrics::is_open(cx);
            if startup_visible {
                let initial_track_path = initial_track.as_ref().map(|t| t.get_path().clone());
                let pool = cx.global::<crate::ui::app::Pool>().0.clone();
                cx.spawn(async move |this, cx| {
                    let loaded = Self::load_lyrics_via_runtime(pool, initial_track_path).await;

                    this.update(cx, |this: &mut Self, cx| {
                        if this.load_generation != 0 {
                            return;
                        }
                        this.apply_loaded_lyrics(loaded.0, loaded.1, cx);
                    })
                    .ok();
                })
                .detach();
            }

            cx.observe(&current_track, |this: &mut Lyrics, ct, cx| {
                let track = ct.read(cx).clone();
                // 每首歌主题色跟随曲目切换；放在所有提前 return 的分支之前，
                // 在线歌词路径同样生效。
                this.resolve_accent(cx);

                // 可见性门控：面板与沉浸页都关闭时，每曲的在线请求（kugou
                // 1-3 个）+ KRC 解密解析、本地 sidecar 读 +
                // DB 查询全是白付——与取色门（resolve_accent 内）同一取舍，
                // 省的是网络往返与解析 CPU。只置脏，打开面板 / 进入沉浸页
                // 的可见性观察者补跑完整加载路径。
                let visible = *cx.global::<Models>().show_lyrics.read(cx)
                    || *cx.global::<Models>().immersive.read(cx)
                    || crate::ui::desktop_lyrics::is_open(cx);
                if !visible {
                    this.load_pending = true;
                    return;
                }
                this.load_lyrics_for_track(track, cx);
            })
            .detach();

            // 队列改写（在线曲目的 cover_url 晚到、position 变化）也重解析
            // 主题色；封面键未变化时 resolve_accent 直接返回，重复触发无成本。
            let queue = cx.global::<Models>().queue.clone();
            cx.observe(&queue, |this: &mut Lyrics, _, cx| {
                this.resolve_accent(cx);
            })
            .detach();

            // 面板打开瞬间补一次主题色解析与挂起的歌词加载：隐藏期间曲目
            // 可能已切换多轮（取色与加载都被可见性门控短路），这里补齐。
            // 键未变 / 无挂起时直接早退，重复开关面板无成本。
            let show_lyrics = cx.global::<Models>().show_lyrics.clone();
            cx.observe(&show_lyrics, |this: &mut Lyrics, flag, cx| {
                if *flag.read(cx) {
                    this.ensure_loaded(cx);
                }
            })
            .detach();

            // 沉浸页激活同理：右半屏就是歌词视图（镜像 parsed_lines），
            // 挂起的加载在此补跑；重复激活无成本早退。
            let immersive = cx.global::<Models>().immersive.clone();
            cx.observe(&immersive, |this: &mut Lyrics, flag, cx| {
                if *flag.read(cx) {
                    this.load_pending_lyrics(cx);
                }
            })
            .detach();

            cx.observe(&position, |this: &mut Lyrics, pos, cx| {
                let pos_ms = *pos.read(cx);
                this.position_ms = pos_ms;
                // 面板隐藏时实体仍存活（RightSidebar 持有），但 notify 只会
                // 白白调度一次整窗 draw（所有视图走缓存重放）。状态照常更新，
                // 重新显示时由下一次 render 的动画调度接管。
                let visible = *cx.global::<Models>().show_lyrics.read(cx);
                if let Some(parsed) = &this.parsed {
                    let new_line = active_line(parsed, pos_ms);
                    if new_line != this.last_active_line {
                        // 某行停用后一旦滚出过绘带，它在列表 SumTree 里会保留
                        // 最后一次测量到的高度；重新测量它，总高度（以及滚动条）
                        // 才不会漂移一个 emphasis 档位差。
                        if let Some(prev) = this.last_active_line {
                            this.list_state.remeasure_items(prev..prev + 1);
                        }
                        let reduced_motion = reduced_motion_enabled(cx);
                        this.start_line_emphasis_animation(new_line, reduced_motion);
                        this.last_active_line = new_line;
                        this.follow_pending = new_line.is_some();

                        if new_line.is_none() {
                            this.scroll_follow.cancel();
                        }

                        if visible {
                            cx.notify();
                        }
                    } else if visible
                        && this.last_active_line.is_some_and(|line| {
                            // 激活行带逐字歌词：当前存在正在活跃变色的字才按字进度重绘
                            //（position 每 ~33ms 广播一次）；词间呼吸停顿与尾音窗口后
                            // 各字形像素逐字节相同，直接停火不再 notify。
                            parsed.get(line).is_some_and(|l| {
                                !l.words.is_empty()
                                    && l.words.iter().any(|w| {
                                        pos_ms >= w.time_ms
                                            && pos_ms < w.time_ms.saturating_add(w.duration_ms)
                                    })
                            })
                        })
                    {
                        cx.notify();
                    }
                }
            })
            .detach();

            let playback_state = cx.global::<PlaybackInfo>().playback_state.clone();

            cx.observe(&playback_state, |this, state, cx| {
                if *state.read(cx) == PlaybackState::Playing {
                    this.register_user_interaction();
                }

                if *cx.global::<Models>().show_lyrics.read(cx) {
                    cx.notify();
                }
            })
            .detach();

            // 库扫描是 DB 歌词的唯一写入方：一次扫描完成时丢弃按曲目缓存的
            // 歌词，让重扫到的歌词被重新读取，而不是从缓存里取到过期内容
            // （与 `build_models` 里的专辑缓存重置同理）。
            let scan_state = cx.global::<Models>().scan_state.clone();
            cx.observe(&scan_state, |this, scan_event, cx| {
                if scan_event.read(cx).is_complete_with_changes() {
                    this.lyric_cache.clear();
                    this.lyric_cache_order.clear();
                }
            })
            .detach();

            // 内容以空状态起步（渲染同切歌已在途的状态）；歌词在上面于线程外落地。
            let mut this = Self {
                content: None,
                parsed: None,
                load_generation: 0,
                load_pending: !startup_visible,
                parsed_generation: 0,
                lyric_cache: FxHashMap::default(),
                lyric_cache_order: Vec::new(),
                last_active_line: None,
                position_ms: *position.read(cx),
                scroll_handle: ScrollHandle::new(),
                list_state: ListState::new(0, ListAlignment::Top, px(400.0)),
                follow_pending: false,
                follow_frame_scheduled: false,
                scroll_follow: SmoothScrollFollow::new(LYRICS_FOLLOW_ANIMATION_DURATION),
                last_user_interaction_at: None,
                line_emphasis_start_values: Vec::new(),
                line_emphasis_target_values: Vec::new(),
                emphasis_scratch: Vec::new(),
                line_emphasis_started_at: None,
                playback_state,
                accent: None,
                accent_for: None,
            };
            this.resolve_accent(cx);
            this
        })
    }

    /// 当前曲目已解析的歌词行，供自己渲染歌词的消费者使用（沉浸视图镜像这份
    /// 而不是二次加载——含在线抓取）。与 `self.parsed` 及按曲目缓存 Arc 共享：
    /// 克隆只是一次引用计数自增，不复制任何行数据。配合
    /// [`Self::parsed_generation`] 廉价地检测变化。
    pub(crate) fn parsed_lines(&self) -> Option<Arc<Vec<LrcLine>>> {
        self.parsed.clone()
    }

    /// 当前曲目的每首歌主题色（取自封面），桌面歌词悬浮窗与沉浸页共用。
    /// 提取中或无封面时为 None，消费方回退主题文本色。
    pub(crate) fn accent(&self) -> Option<Rgba> {
        self.accent
    }

    /// 每次应用加载都自增的代际计数；见 [`Self::parsed_lines`]。
    pub(crate) fn parsed_generation(&self) -> u64 {
        self.parsed_generation
    }

    /// 在主线程之外加载 `path` 的歌词（启动与切歌路径）：sidecar 走 tokio fs
    /// 读，DB 直接走连接池，主线程上没有 `block_on`。与沉浸视图共用。
    pub(crate) async fn load_lyrics_off_thread(
        pool: &sqlx::SqlitePool,
        path: std::path::PathBuf,
    ) -> (Option<String>, Option<Arc<Vec<LrcLine>>>) {
        if let Some(stem) = path.file_stem() {
            // 1. 优先探测同名 .krc（酷狗专用卡拉OK格式，含官方高精逐字数据）
            let sidecar_krc = path.with_file_name(format!("{}.krc", stem.to_string_lossy()));
            if let Ok(krc) = tokio::fs::read_to_string(&sidecar_krc).await
                && let Some(parsed) = krc::parse_krc(&krc)
            {
                return (Some(krc), Some(Arc::new(parsed)));
            }

            // 2. 紧接着探测同名 .lrc（全网通用外挂歌词；UTF-8 优先、GBK 回退）
            let sidecar_lrc = path.with_file_name(format!("{}.lrc", stem.to_string_lossy()));
            if let Ok(bytes) = tokio::fs::read(&sidecar_lrc).await {
                let lrc = meliora_core::media::text::decode_sidecar_text(&bytes);
                if let Some(parsed) = parse_lyrics(&lrc) {
                    return (Some(lrc), Some(Arc::new(parsed)));
                }
            }
        }

        let content = match meliora_library::db::get_track_by_path(pool, &path)
            .await
            .ok()
            .flatten()
        {
            Some(track) => meliora_library::db::lyrics_for_track(pool, track.id)
                .await
                .ok()
                .flatten(),
            None => None,
        };
        let parsed = content.as_ref().and_then(|c| parse_lyrics(c)).map(Arc::new);
        (content, parsed)
    }

    /// 在共享运行时上跑 [`Self::load_lyrics_off_thread`] 并等待结果（启动与
    /// 切歌路径共用）。`None` 路径（没有当前曲目）短路返回空对，panic 或
    /// join 失败同样如此——UI 随后保持空状态。
    async fn load_lyrics_via_runtime(
        pool: sqlx::SqlitePool,
        path: Option<PathBuf>,
    ) -> (Option<String>, Option<Arc<Vec<LrcLine>>>) {
        meliora_core::RUNTIME
            .spawn(async move {
                match path {
                    Some(path) => Self::load_lyrics_off_thread(&pool, path).await,
                    None => (None, None),
                }
            })
            .await
            .unwrap_or((None, None))
    }

    /// 为新选中的曲目重置歌词显示状态。
    #[cfg_attr(not(feature = "kugou"), allow(dead_code))]
    fn reset_track_state(&mut self) {
        self.last_active_line = None;
        self.position_ms = 0;
        // 必须同步丢掉上一首的解析结果：在线加载可能耗时数秒，否则这段时间
        // 面板/沉浸页会继续绘制并高亮上一首歌词（注释承诺的“同步清空”）。
        self.parsed = None;
        self.content = None;
        self.parsed_generation = self.parsed_generation.wrapping_add(1);
        self.follow_pending = false;
        self.scroll_follow.cancel();
        self.last_user_interaction_at = None;
        self.line_emphasis_started_at = None;
        self.line_emphasis_start_values.clear();
        self.line_emphasis_target_values.clear();
        self.scroll_handle.set_offset(gpui::Point {
            x: px(0.0),
            y: px(0.0),
        });
    }

    /// 把一份加载完成的歌词（缓存命中或后台加载结果）应用为当前曲目的歌词
    /// 状态，并通知视图。
    fn apply_loaded_lyrics(
        &mut self,
        content: Option<String>,
        parsed: Option<Arc<Vec<LrcLine>>>,
        cx: &mut Context<Self>,
    ) {
        // 解析成功即丢弃全文（与 cache_lyrics 的裁剪同判据：content 私有
        // 字段只有这里是写点，读点仅 render 的三态门控与纯文本回退分支，
        // 后者只在 parsed 为 None 时可达）——保留只会让 LRC/DB 大文本随本
        // 实体驻留整个会话。parsed 为 None 时才转 SharedString（Arc<str>）：
        // render 每帧克隆只是引用计数 bump，滚动逐帧重绘不再对全文做两份
        // memcpy。
        self.content = if parsed.is_some() {
            None
        } else {
            content.map(SharedString::from)
        };
        self.parsed = parsed;
        self.parsed_generation += 1;
        let line_count = self.parsed.as_ref().map_or(0, |parsed| parsed.len());
        self.last_active_line = None;
        self.follow_pending = false;
        self.scroll_follow.cancel();
        // clear + resize 复用容量：切歌时行数通常相近，稳态零分配。
        self.line_emphasis_start_values.clear();
        self.line_emphasis_target_values.clear();
        self.line_emphasis_start_values.resize(line_count, 0.0);
        self.line_emphasis_target_values.resize(line_count, 0.0);
        // 切歌等于一张新列表：用统一的高度提示重建，好让滚动条在首次绘制
        // 收敛它之前大致正确。`reset` 同时把视图送回顶部，这本就是原有的
        // 按曲目滚动行为。
        self.list_state
            .reset_with_uniform_height(line_count, px(60.0));
        if self.parsed.is_none() {
            // 纯文本回退分支仍然经 `scroll_handle` 滚动
            self.scroll_handle.set_offset(gpui::Point {
                x: px(0.0),
                y: px(0.0),
            });
        } else {
            // 用实时位置给活动行播种：在暂停期间应用的待加载歌词（隐藏期间
            // 切了歌之后才打开面板）等不到位置 tick，若把列表留在第 0 行
            // 就会一直显示错的歌词，直到恢复播放。
            let position_ms = *cx.global::<PlaybackInfo>().position.read(cx);
            self.position_ms = position_ms;
            let parsed = self
                .parsed
                .as_deref()
                .map(Vec::as_slice)
                .unwrap_or_default();
            let active = lrc::active_line(parsed, position_ms);
            self.last_active_line = active;
            self.follow_pending = active.is_some();
            let reduced_motion = reduced_motion_enabled(cx);
            self.start_line_emphasis_animation(active, reduced_motion);
        }
        cx.notify();
    }

    /// 缓存查询：正结果原样返回；在线负结果在 TTL 内返回空（免重发
    /// search 请求），过期视为未命中（条目保留，重拉落地后被覆盖）。命中
    /// 即 LRU 续命。
    fn cached_lyrics(&mut self, key: &std::path::Path) -> Option<CachedLyric> {
        let hit = match self.lyric_cache.get(key) {
            Some(LyricCacheEntry::Positive(loaded)) => Some(loaded.clone()),
            Some(LyricCacheEntry::Negative(at)) => {
                (at.elapsed() < LYRIC_NEGATIVE_TTL).then_some((None, None))
            }
            None => None,
        };
        if hit.is_some() {
            // 直接按 &Path 比对，命中时把原 PathBuf 从队列里摘下再挂回尾部，
            // 不再为 LRU 续命克隆一份路径。
            if let Some(idx) = self
                .lyric_cache_order
                .iter()
                .position(|k| k.as_path() == key)
            {
                let path = self.lyric_cache_order.remove(idx);
                self.lyric_cache_order.push(path);
            }
        }
        hit
    }

    /// 把加载好的歌词插入有界 LRU 缓存：命中会先把键挪到顺序表尾部（见
    /// `cached_lyrics`），超过 [`LYRIC_CACHE_CAP`] 时逐出最久未用的条目。
    fn cache_lyrics(&mut self, path: PathBuf, loaded: (Option<String>, Option<Arc<Vec<LrcLine>>>)) {
        // 在线"无歌词"不再裸跳过而是带 TTL 负缓存（见 LYRIC_NEGATIVE_TTL）；
        // 本地路径的空结果仍按正结果缓存——sidecar/DB 本来就没有，重访
        // 直接命中，行为与旧版一致。
        let entry = if loaded.0.is_none()
            && loaded.1.is_none()
            && crate::ui::availability::is_online_path(&path)
        {
            LyricCacheEntry::Negative(Instant::now())
        } else {
            // 解析成功后全文不再被任何消费方读取（渲染的纯文本回退分支仅在
            // parsed 为 None 时走）：缓存丢弃原文只留解析行，省 16 条 × 数百
            // KB 的 KRC/LRC 原文冗余驻留。命中后 apply_loaded_lyrics 收到的
            // content 即 None——渲染门控以 parsed 优先判定（见 render 的三态
            // 分支），纯文本回退仍以 content 为准，行为不变。
            let loaded = match loaded.1 {
                Some(_) => (None, loaded.1),
                None => loaded,
            };
            LyricCacheEntry::Positive(loaded)
        };
        if let Some(idx) = self.lyric_cache_order.iter().position(|k| *k == path) {
            self.lyric_cache_order.remove(idx);
        }
        self.lyric_cache_order.push(path.clone());
        self.lyric_cache.insert(path, entry);
        while self.lyric_cache_order.len() > LYRIC_CACHE_CAP {
            let oldest = self.lyric_cache_order.remove(0);
            self.lyric_cache.remove(&oldest);
        }
    }

    /// 播放镜像所指「此刻正在播放」曲目的路径字符串：在线抓取路径会拿它与
    /// 自己出发时的路径比对，于是用户已经离开的那首歌的陈旧响应会被丢弃，
    /// 而不是覆盖当前歌词。
    #[cfg_attr(not(feature = "kugou"), allow(dead_code))]
    fn current_track_path(cx: &App) -> Option<String> {
        cx.global::<PlaybackInfo>()
            .current_track
            .read(cx)
            .as_ref()
            .map(|t| t.get_path().to_string_lossy().into_owned())
    }

    /// 解析当前曲目的封面键并在封面变化时重提取每首歌主题色（与沉浸页
    /// 同一提取器）。取色图从不绘制：`use_cache=false` 解码即弃——零
    /// RENDER_CACHE 条目、零图集瓦片，256px 像素缓冲在提取任务结束时
    /// 就地释放；键未变化时直接返回，重复触发无成本。
    /// 任一消费者变为可见（侧栏面板、沉浸视图、桌面歌词窗口）：把隐藏期间
    /// 跳过的那些活补上。
    pub(crate) fn ensure_loaded(&mut self, cx: &mut Context<Self>) {
        self.resolve_accent(cx);
        self.load_pending_lyrics(cx);
    }

    fn resolve_accent(&mut self, cx: &mut Context<Self>) {
        // 可见性门控：取色结果由歌词面板与桌面歌词窗消费（沉浸页有独立
        // 的提取链）；两者都关闭时每次切歌的封面解码/提取是纯白付。与
        // 位置观察者"隐藏时状态照常更新"的取舍不同——这边省的是每曲
        // 一次的全图解码。打开任一消费者时由可见性观察者补一次解析。
        if !*cx.global::<Models>().show_lyrics.read(cx) && !crate::ui::desktop_lyrics::is_open(cx) {
            return;
        }
        let queue = cx.global::<Models>().queue.clone();
        let item = {
            let queue = queue.read(cx);
            // queue.position 的 0 是双义值（停止哨兵 vs 队头在播）：停止态取队头
            // 封面取色会把「没在播」错当首曲，按契约加播放态守卫。
            if *self.playback_state.read(cx) == PlaybackState::Stopped {
                None
            } else {
                queue.data.read_recovered().get(queue.position).cloned()
            }
        };
        let mut cover_key = None;
        if let Some(item) = &item {
            // 取色只需要小图：在线曲目用缩略图变体（而非沉浸页背景的
            // 大图变体），本地曲目读内嵌/sidecar 封面。句柄取自旁表
            // （P2-B step 4）：这里只一次性读 cover_url，不驻留句柄。
            #[cfg(feature = "online_sources")]
            if let Some(url) = queue_metadata::queue_ui_data(cx, item)
                .read(cx)
                .clone()
                .and_then(|data| data.cover_url)
                .filter(|url| !url.is_empty())
            {
                cover_key = Some(ManagedImageKey::HttpCover(url));
            }
            if cover_key.is_none() {
                cover_key = Some(ManagedImageKey::track_file(item.get_path()));
            }
        }
        if self.accent_for.as_ref() == cover_key.as_ref() {
            return;
        }
        // 换封面的瞬间先回到主题回退色，新主题色异步落地。
        self.accent = None;
        self.accent_for = cover_key.clone();
        let Some(key) = cover_key else {
            return;
        };

        let pool = cx.global::<crate::ui::app::Pool>().0.clone();
        let key_for_guard = key.clone();
        cx.spawn(async move |this, cx| {
            let accent = meliora_core::RUNTIME
                .spawn(async move {
                    key.retrieve(pool, ACCENT_THUMB_PX, ImageCacheMode::None)
                        .await
                        .ok()
                        .flatten()
                        .and_then(|image| extract_accent(&image))
                })
                .await
                .unwrap_or_else(|error| {
                    tracing::warn!(%error, "lyrics: accent task failed");
                    None
                });
            this.update(cx, |this, cx| {
                if this.accent_for.as_ref() == Some(&key_for_guard) {
                    this.accent = accent;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// 把抓取到的在线歌词应用为当前曲目的歌词并存进按曲目缓存。调用方已经用
    /// [`Self::current_track_path`] 确认用户没切歌；`expected` 是发起这次抓取时
    /// 的路径。
    #[cfg_attr(not(feature = "kugou"), allow(dead_code))]
    fn apply_online_lyrics(
        &mut self,
        expected: Option<&str>,
        loaded: (Option<String>, Option<Arc<Vec<LrcLine>>>),
        cx: &mut Context<Self>,
    ) {
        self.reset_track_state();
        // 主流（解析成功）不再克隆全文传给 apply——apply 端同判据丢弃，全文
        // memcpy 白付；parsed 为 None 时仍克隆，缓存拿到的是原始 loaded
        // （负缓存判定与"解析成功裁原文"由 cache_lyrics 自行处理）。
        let content = if loaded.1.is_some() {
            None
        } else {
            loaded.0.clone()
        };
        self.apply_loaded_lyrics(content, loaded.1.clone(), cx);
        if let Some(key) = expected.map(PathBuf::from) {
            self.cache_lyrics(key, loaded);
        }
    }

    /// 可见性恢复（面板打开 / 沉浸页激活）时补跑被门控跳过的加载。
    /// 无挂起时零成本早退；有挂起则对当前曲目走 [`Self::load_lyrics_for_track`]
    /// ——reset_track_state 在其中同步清态，打开瞬间不回放上一首的行。
    fn load_pending_lyrics(&mut self, cx: &mut Context<Self>) {
        if !self.load_pending {
            return;
        }
        self.load_pending = false;
        let track = cx.global::<PlaybackInfo>().current_track.read(cx).clone();
        self.load_lyrics_for_track(track, cx);
    }

    /// 当前曲目的完整歌词加载路径：在线分发（kugou 注册表）+
    /// 本地 sidecar/DB + 每曲缓存命中。切歌观察者与可见性补跑共用；调用方
    /// 保证面板或沉浸页可见。
    fn load_lyrics_for_track(&mut self, track: Option<CurrentTrack>, cx: &mut Context<Self>) {
        #[cfg(feature = "kugou")]
        if track
            .as_ref()
            .is_some_and(|t| crate::ui::availability::is_online_path(t.get_path()))
        {
            // 让已在途的本地（sidecar/DB）加载失效：下面的在线抓取由「当前路径」
            // 检查守护，而本地加载由这个代际守护。
            self.load_generation += 1;

            // 在线流：派给持有它的那个音源。没匹配上任何注册表的在线路径会
            // 落到下面的本地歌词处理。
            let path = track.as_ref().map(|t| t.get_path().as_path());
            if path
                .and_then(crate::ui::kugou::online_track_matching_path)
                .is_some()
            {
                self.reset_track_state();
                cx.notify();
                self.fetch_online_lyrics(path, cx);
                return;
            }
        }

        // 同步清空，好让快速切换绝不会露出上一首的行；随后在主线程之外解析
        // sidecar/DB——原来的同步路径每次切歌都要在 UI 线程上做一趟文件读加
        // 两次 DB 查询。
        self.reset_track_state();
        cx.notify();
        self.last_user_interaction_at = None;
        self.load_generation += 1;
        let generation = self.load_generation;

        // 有界的按曲目缓存：切回最近播过的歌时直接从缓存取回已加载的歌词，
        // 不再重读 sidecar 文件 + DB 查询。
        if let Some(loaded) = track
            .as_ref()
            .and_then(|t| self.cached_lyrics(t.get_path()))
        {
            self.apply_loaded_lyrics(loaded.0, loaded.1, cx);
            return;
        }

        let pool = cx.global::<crate::ui::app::Pool>().0.clone();
        let track_path = track.as_ref().map(|t| t.get_path().clone());
        let cache_key = track_path.clone();

        cx.spawn(async move |this, cx| {
            let loaded = Self::load_lyrics_via_runtime(pool, track_path).await;

            this.update(cx, |this, cx| {
                if this.load_generation != generation {
                    return;
                }
                if let Some(path) = cache_key {
                    this.cache_lyrics(path, loaded.clone());
                }
                this.apply_loaded_lyrics(loaded.0, loaded.1, cx);
            })
            .ok();
        })
        .detach();
    }

    /// 抓取 `path` 处正在播放的在线（酷狗）曲目歌词并换上。带守卫，上一首
    /// 的陈旧响应不会覆盖当前曲目。
    #[cfg(feature = "kugou")]
    fn fetch_online_lyrics(&mut self, path: Option<&Path>, cx: &mut Context<Self>) {
        // 有界的按曲目缓存：切回最近播过的歌时跳过搜索 + 抓取的网络往返
        // （下面的流映射查询只为这次抓取服务）。已确认无歌词的新负条目同样跳过。
        if let Some(loaded) = path.and_then(|key| self.cached_lyrics(key)) {
            self.apply_loaded_lyrics(loaded.0, loaded.1, cx);
            return;
        }

        let Some(track) = path.and_then(crate::ui::kugou::online_track_matching_path) else {
            return;
        };
        let expected = path.map(|p| p.to_string_lossy().into_owned());

        cx.spawn(async move |this, cx| {
            let lyric = fetch_online_lyric(&track).await;

            // 在 UI 线程之外解析：KRC 是两趟全文扫描加 JSON 块反序列化，而
            // 上面的抓取本就跑在运行时上，所以这里继续留在那里，不必为了
            // 解析回到主线程。
            let (parsed, content) = meliora_core::RUNTIME
                .spawn(async move {
                    let parsed = match &lyric {
                        // 在线 LRC 与本地走同一入口：绕过 parse_lyrics 会跳过
                        // interpolate_missing_words，同一首歌在线有词无扫色。
                        Some(OnlineLyric::Lrc(lrc)) => parse_lyrics(lrc),
                        Some(OnlineLyric::Krc(krc)) => krc::parse_krc(krc),
                        None => None,
                    }
                    .map(Arc::new);
                    let content = lyric.as_ref().map(|lyric| lyric.describe());
                    (parsed, content)
                })
                .await
                .unwrap_or_default();

            this.update(cx, |this, cx| {
                // 用户已经切歌就忽略这次结果
                if Self::current_track_path(cx) != expected {
                    return;
                }

                this.apply_online_lyrics(expected.as_deref(), (content, parsed), cx);
            })
            .ok();
        })
        .detach();
    }
}

impl Render for Lyrics {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _render = crate::tally_render(crate::RenderedView::Lyrics);
        let theme = cx.global::<Theme>();
        let queue = cx.global::<Models>().queue_width.read(cx).as_f32();
        let playback_state = *self.playback_state.read(cx);
        let reduced_motion = reduced_motion_enabled(cx);

        let muted = theme.text_secondary;
        let normal = theme.text;

        // 遮罩必须与面板底色（window_chrome 根背景）一致才能无缝渐隐。
        let panel_bg = theme.background_primary;
        let panel_bg_transparent = Rgba {
            alpha: 0.0,
            ..panel_bg
        };
        let fade_masks = || {
            (
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .w_full()
                    .h(px(LYRICS_FADE_MASK_HEIGHT))
                    .bg(linear_gradient(
                        180.0,
                        linear_color_stop(panel_bg, 0.0),
                        linear_color_stop(panel_bg_transparent, 1.0),
                    )),
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .w_full()
                    .h(px(LYRICS_FADE_MASK_HEIGHT))
                    .bg(linear_gradient(
                        0.0,
                        linear_color_stop(panel_bg, 0.0),
                        linear_color_stop(panel_bg_transparent, 1.0),
                    )),
            )
        };

        if reduced_motion {
            if self.follow_pending || self.scroll_follow.is_active() || self.needs_animation_frame()
            {
                self.advance_animations(window, cx, true);
            }
        } else if self.needs_animation_frame() {
            self.schedule_follow_frame(window, cx);
        }

        // 三态渲染门控：parsed 与 content 至少有一个非空才进入歌词分支，
        // 判定以 parsed 优先。缓存命中路径的 content 为 None（缓存丢弃了
        // 解析后的原文，见 cache_lyrics），不能拿 content 当"有无歌词"
        // 的判据，否则 LRC 曲目会掉进"无歌词"占位。
        let inner: AnyElement = if self.content.is_none() && self.parsed.is_none() {
            div()
                .h_full()
                .w_full()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .items_center()
                        .text_color(muted)
                        .child(icon(MICROPHONE).size(ICON_MD))
                        .child(tr!("NO_LYRICS", "No lyrics")),
                )
                .into_any_element()
        // LRC
        } else if self.parsed.is_some() {
            let lyrics = cx.entity().downgrade();
            let this_entity = cx.entity();
            let (fade_top, fade_bottom) = fade_masks();

            // 虚拟化变高列表：`render_item` 只对「可见 + 过绘」的行运行，于是
            // 整首歌词不再按卡拉OK重绘频率重建每一行的元素（准则 §10）。
            // 视图状态经实体句柄读取——等到列表给条目排版时（paint 阶段），
            // 本视图的 render lease 早已释放。
            let lyrics_list = list(self.list_state.clone(), move |idx, _window, cx| {
                let this = this_entity.read(cx);
                let Some(line) = this.parsed.as_ref().and_then(|parsed| parsed.get(idx)) else {
                    return div().into_any_element();
                };
                let time_ms = line.time_ms;
                if line.text.is_empty() {
                    // 空白的间奏行同样可点击，这样跳到纯器乐段开头也能生效
                    div()
                        .id(("lyric", idx))
                        .on_click(move |_, _, cx| {
                            let interface = cx.global::<PlaybackInterface>();
                            interface.seek(time_ms as f64 / 1000_f64 + 0.1);
                        })
                        .cursor_pointer()
                        .h(px(16.0))
                        .w_full()
                        .into_any_element()
                } else {
                    let emphasis = this.line_emphasis_for(idx);
                    let is_active = emphasis > 0.0 || Some(idx) == this.last_active_line;
                    let highlight = this.accent.unwrap_or(normal);
                    let text_color = lerp_color(muted, highlight, emphasis);
                    // 几何（字号、行高、内边距）必须走离散网格：字形图集瓦片以
                    // 精确 f32 字号「加上」字形原点的亚像素小数相位
                    // （RenderGlyphParams）为键，而字形瓦片永不逐出。连续的
                    // emphasis 插值过去会把每条可见行的每个中间字号重光栅化到
                    // 全新的 4 MB subpixel 页上并永久驻留——即 2026-09-27 那次
                    // 6.5 h 会话泄漏（歌词面板活动期 non_heap +2.5 MB/min，
                    // 全是字形页；同日探针：几分钟内 sub 瓦片 510 → 12 213）。
                    // 量化后的几何重复用同样的字形原点，于是瓦片集合被
                    // 「字符集 × 网格档位」封住上界。颜色、滚动时序与不透明度
                    // 照旧连续动画。
                    let snapped_emphasis = (emphasis * 3.0).round() / 3.0;
                    let font_size = lerp(
                        LYRICS_BASE_TEXT_SIZE,
                        LYRICS_ACTIVE_TEXT_SIZE,
                        snapped_emphasis,
                    )
                    .round();
                    let width = (font_size / LYRICS_ACTIVE_TEXT_SIZE) * queue;

                    div()
                        .id(("lyric", idx))
                        .on_click(move |_, _, cx| {
                            let interface = cx.global::<PlaybackInterface>();
                            // 加一点偏移，确保它落到下一帧
                            interface.seek(time_ms as f64 / 1000_f64 + 0.1);
                        })
                        .cursor_pointer()
                        .max_w(px(width))
                        .overflow_x_hidden()
                        .px(px(20.0))
                        .py(px(lerp(
                            LYRICS_BASE_VERTICAL_PADDING,
                            LYRICS_ACTIVE_VERTICAL_PADDING,
                            snapped_emphasis,
                        )))
                        .text_size(px(font_size))
                        .line_height(rems(lerp(
                            LYRICS_BASE_LINE_HEIGHT,
                            LYRICS_ACTIVE_LINE_HEIGHT,
                            snapped_emphasis,
                        )))
                        .font_weight(if is_active {
                            FontWeight::EXTRA_BOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(text_color)
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .child(if is_active && !line.words.is_empty() {
                                    // KRC 逐字卡拉OK：当前播放位置对应的字按
                                    // 完成进度从暗淡渐变到高亮，完成字全亮。
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .children(line.words.iter().map(|word| {
                                            let color = lerp_color(
                                                muted,
                                                highlight,
                                                word_progress(word, this.position_ms),
                                            );
                                            div().text_color(color).child(word.text.clone())
                                        }))
                                        .into_any_element()
                                } else {
                                    line.text.clone().into_any_element()
                                })
                                .when_some(line.translation.as_ref(), |d, translation| {
                                    d.child(
                                        div()
                                            .mt(px(2.0))
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(muted)
                                            .child(translation.clone()),
                                    )
                                }),
                        )
                        .into_any_element()
                }
            });

            div()
                .h_full()
                .w_full()
                .id("lyrics-scroll-container")
                .relative()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        if playback_state == PlaybackState::Playing {
                            this.register_user_interaction();
                        }
                        cx.notify();
                    }),
                )
                .on_scroll_wheel(cx.listener(move |this, _, _, cx| {
                    if playback_state == PlaybackState::Playing {
                        this.register_user_interaction();
                    }
                    cx.notify();
                }))
                .child(lyrics_list.flex().flex_col().w_full().h_full().py(px(9.0)))
                .child(fade_top)
                .child(fade_bottom)
                .child(
                    floating_scrollbar(
                        "lyrics-scrollbar",
                        ScrollableHandle::List {
                            state: self.list_state.clone(),
                        },
                    )
                    .right(px(4.0))
                    .on_interaction(move |_, cx| {
                        if let Some(lyrics) = lyrics.upgrade() {
                            lyrics.update(cx, |this, cx| {
                                this.register_user_interaction();
                                cx.notify();
                            });
                        }
                    }),
                )
                .into_any_element()
        } else {
            let text = self.content.clone().unwrap();
            let scroll_handle = self.scroll_handle.clone();
            let (fade_top, fade_bottom) = fade_masks();

            div()
                .h_full()
                .w_full()
                .relative()
                .child(
                    div()
                        .id("lyrics-plain-text")
                        .h_full()
                        .w_full()
                        .overflow_y_scroll()
                        .track_scroll(&scroll_handle)
                        .px(SPACE_LG)
                        .py(px(14.0))
                        .text_size(px(20.0))
                        .line_height(rems(1.6))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(normal)
                        .child(text),
                )
                .child(fade_top)
                .child(fade_bottom)
                .child(
                    floating_scrollbar(
                        "lyrics-plain-scrollbar",
                        ScrollableHandle::Regular(scroll_handle),
                    )
                    .right(px(4.0)),
                )
                .into_any_element()
        };

        div().h_full().w_full().flex().flex_col().child(inner)
    }
}

impl Lyrics {
    fn schedule_follow_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.follow_frame_scheduled {
            return;
        }

        self.follow_frame_scheduled = true;
        cx.on_next_frame(window, |this, window, cx| {
            this.follow_frame_scheduled = false;
            let reduced_motion = reduced_motion_enabled(cx);
            this.advance_animations(window, cx, reduced_motion);
        });
    }

    fn advance_animations(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        reduced_motion: bool,
    ) {
        let mut changed = false;

        if self.has_recent_user_interaction() {
            self.scroll_follow.cancel();
        } else {
            changed |= self.advance_follow_animation(window, cx, reduced_motion);
        }

        changed |= self.advance_line_emphasis_animation(reduced_motion);

        if !reduced_motion && self.needs_animation_frame() {
            self.schedule_follow_frame(window, cx);
        }

        if changed {
            cx.notify();
        }
    }

    fn advance_follow_animation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        reduced_motion: bool,
    ) -> bool {
        if self.follow_pending {
            match self.compute_follow_target() {
                FollowTarget::PendingLayout => {
                    self.schedule_follow_frame(window, cx);
                    return false;
                }
                FollowTarget::NoScrollNeeded => {
                    self.follow_pending = false;
                    return false;
                }
                FollowTarget::Target(target_scroll_top) => {
                    let scroll_handle: ScrollableHandle = self.list_state.clone().into();
                    self.scroll_follow
                        .follow_to(&scroll_handle, target_scroll_top, reduced_motion);
                    self.follow_pending = false;
                }
            }
        }

        let scroll_handle: ScrollableHandle = self.list_state.clone().into();
        self.scroll_follow
            .advance_or_snap(&scroll_handle, reduced_motion)
    }

    fn compute_follow_target(&self) -> FollowTarget {
        let Some(active_line) = self.last_active_line else {
            return FollowTarget::NoScrollNeeded;
        };

        let viewport = self.list_state.viewport_bounds();
        if viewport.size.height <= px(0.0) {
            return FollowTarget::PendingLayout;
        }

        // 滚动顶部之上的行 `bounds_for_item` 返回 None，所以用户已经滚过去的
        // 新活动行会一直挂着不办：直接 reveal 它，而不是从屏幕外动画进来。
        let (Some(above), Some(below)) = (
            self.list_state.item_is_above_viewport(active_line),
            self.list_state.item_is_below_viewport(active_line),
        ) else {
            return FollowTarget::PendingLayout;
        };
        if above || below {
            // 先跳过大半距离（reveal 把该行对齐到视口边缘），随后继续跟随：
            // 一旦这行进入视口并被测量，下一帧就走下面的平滑路径把它精确落到
            // 中心。在这里因为 `NoScrollNeeded` 就收手会让活动行永远钉在边缘——
            // 下一行于是又完全在视口之外，又被 reveal 拉回来。
            self.list_state.scroll_to_reveal_item(active_line);
            return FollowTarget::PendingLayout;
        }

        let Some(item_bounds) = self.list_state.bounds_for_item(active_line) else {
            return FollowTarget::PendingLayout;
        };

        let max_scroll_top = self.list_state.max_offset_for_scrollbar().y.max(px(0.0));
        let current_scroll_top = -self.list_state.scroll_px_offset_for_scrollbar().y;
        // ListState 报的是窗口坐标，所以条目的屏幕位置已被当前滚动偏移过：
        // 瞄准视口中心前先把它换算回内容坐标。（旧的 ScrollHandle 布局报的是
        // 未滚动的内容坐标，这正是虚拟化前的公式里没有当前滚动项的原因。）
        let item_content_y = current_scroll_top + (item_bounds.origin.y - viewport.origin.y);
        let target_scroll_top = (item_content_y + item_bounds.size.height / 2.0
            - viewport.size.height / 2.0)
            .max(px(0.0))
            .min(max_scroll_top);

        if (target_scroll_top - current_scroll_top).abs() <= px(MIN_ANIMATION_DELTA_PX) {
            FollowTarget::NoScrollNeeded
        } else {
            FollowTarget::Target(target_scroll_top)
        }
    }

    fn start_line_emphasis_animation(&mut self, active_line: Option<usize>, reduced_motion: bool) {
        let line_count = self.parsed.as_ref().map_or(0, |parsed| parsed.len());
        // 长度变化等价于旧版的 `vec![0.0; line_count]`（全零），但复用容量。
        if self.line_emphasis_target_values.len() != line_count {
            self.line_emphasis_target_values.clear();
            self.line_emphasis_target_values.resize(line_count, 0.0);
        }

        // 当前插值写进复用缓冲，再与 start_values 轮换：旧缓冲的容量留给
        // 下一次行切换，整条路径不再新建 Vec。
        let mut scratch = std::mem::take(&mut self.emphasis_scratch);
        scratch.clear();
        scratch.resize(line_count, 0.0);
        for (idx, slot) in scratch.iter_mut().enumerate() {
            *slot = self.line_emphasis_for(idx);
        }
        std::mem::swap(&mut scratch, &mut self.line_emphasis_start_values);
        self.emphasis_scratch = scratch;

        self.line_emphasis_target_values.fill(0.0);
        if let Some(active_line) = active_line
            && active_line < self.line_emphasis_target_values.len()
        {
            self.line_emphasis_target_values[active_line] = 1.0;
        }

        let has_change = self.line_emphasis_has_change();

        if reduced_motion {
            self.line_emphasis_start_values
                .clone_from(&self.line_emphasis_target_values);
            self.line_emphasis_started_at = None;
        } else {
            self.line_emphasis_started_at = has_change.then(Instant::now);
        }
    }

    fn advance_line_emphasis_animation(&mut self, reduced_motion: bool) -> bool {
        if reduced_motion {
            let changed =
                self.line_emphasis_has_change() || self.line_emphasis_started_at.is_some();
            self.line_emphasis_start_values
                .clone_from(&self.line_emphasis_target_values);
            self.line_emphasis_started_at = None;
            return changed;
        }

        let Some(started_at) = self.line_emphasis_started_at else {
            return false;
        };

        if started_at.elapsed() < LYRICS_ACTIVE_LINE_ANIMATION_DURATION {
            return true;
        }

        self.line_emphasis_start_values
            .clone_from(&self.line_emphasis_target_values);
        self.line_emphasis_started_at = None;
        true
    }

    /// 是否还有某一行的 emphasis 起始值与目标值不同：决定帧循环要不要继续重绘。
    fn line_emphasis_has_change(&self) -> bool {
        self.line_emphasis_start_values
            .iter()
            .zip(self.line_emphasis_target_values.iter())
            .any(|(start, target)| (start - target).abs() > f32::EPSILON)
    }

    fn line_emphasis_for(&self, idx: usize) -> f32 {
        let target = self
            .line_emphasis_target_values
            .get(idx)
            .copied()
            .unwrap_or(0.0);
        let start = self
            .line_emphasis_start_values
            .get(idx)
            .copied()
            .unwrap_or(target);

        let Some(started_at) = self.line_emphasis_started_at else {
            return target;
        };

        let progress = (started_at.elapsed().as_secs_f32()
            / LYRICS_ACTIVE_LINE_ANIMATION_DURATION.as_secs_f32())
        .clamp(0.0, 1.0);
        let eased_progress = ease_out_cubic(progress);
        lerp(start, target, eased_progress)
    }

    fn register_user_interaction(&mut self) {
        self.last_user_interaction_at = Some(Instant::now());
        self.scroll_follow.cancel();
        self.follow_pending = self.last_active_line.is_some();
    }

    fn has_recent_user_interaction(&self) -> bool {
        self.last_user_interaction_at
            .is_some_and(|at| at.elapsed() < LYRICS_USER_INTERACTION_TIMEOUT)
    }

    // 交互窗口期间由滚轮/点击事件自己驱动重绘，且 `scroll_follow` 已取消，
    // 所以待处理的重新跟随绝不能让帧循环空转：它由窗口过期后的第一帧消费
    // （下一次行变化或卡拉OK位置 tick），无条件把它计入会让每次交互之后
    // 整个 2s 窗口都在空转。
    fn needs_animation_frame(&self) -> bool {
        self.line_emphasis_started_at.is_some()
            || (self.follow_pending && !self.has_recent_user_interaction())
            || self.scroll_follow.is_active()
    }
}

/// 统一歌词解析：先按 LRC，再按 KRC 明文；无时间行返回 `None`。
pub(crate) fn parse_lyrics(content: &str) -> Option<Vec<LrcLine>> {
    let mut lines = parse_lrc(content).or_else(|| krc::parse_krc(content))?;
    lrc::interpolate_missing_words(&mut lines);
    Some(lines)
}

/// 当前活动行（跳过 LRC 空行占位）。见 `lrc::active_line`。
pub(crate) fn active_line(lines: &[LrcLine], pos_ms: u64) -> Option<usize> {
    lrc::active_line(lines, pos_ms)
}

fn lerp(start: f32, end: f32, progress: f32) -> f32 {
    start + (end - start) * progress
}

/// 单个字的卡拉OK 完成进度 0..1（按播放位置与字时间窗求交）。
pub(crate) fn word_progress(word: &LrcWord, pos_ms: u64) -> f32 {
    if pos_ms <= word.time_ms {
        0.0
    } else if pos_ms >= word.time_ms.saturating_add(word.duration_ms) {
        1.0
    } else {
        (pos_ms - word.time_ms) as f32 / word.duration_ms.max(1) as f32
    }
}

pub(crate) fn lerp_color(start: Rgba, end: Rgba, progress: f32) -> Rgba {
    Rgba::new(
        lerp(start.red, end.red, progress),
        lerp(start.green, end.green, progress),
        lerp(start.blue, end.blue, progress),
        lerp(start.alpha, end.alpha, progress),
    )
}

#[cfg(test)]
mod allocation_bench {
    use std::path::{Path, PathBuf};

    use meliora_test_support::alloc_guard::count_allocations;

    /// 生产路径的形状：clone_from + 轮换缓冲。
    fn reused_step(start: &mut Vec<f32>, scratch: &mut Vec<f32>, target: &Vec<f32>, n: usize) {
        start.clone_from(target);
        scratch.clear();
        scratch.resize(n, 0.0);
        for slot in scratch.iter_mut() {
            *slot = 1.0;
        }
        std::mem::swap(scratch, start);
    }

    /// 优化前的形状：每轮 collect 一个新 Vec，再 clone 一次 target。
    fn legacy_step(start: &mut Vec<f32>, target: &[f32], n: usize) {
        *start = (0..n).map(|_| 1.0).collect();
        *start = target.to_owned();
    }

    fn lru_reused(order: &mut Vec<PathBuf>, key: &Path) {
        if let Some(idx) = order.iter().position(|k| k.as_path() == key) {
            let path = order.remove(idx);
            order.push(path);
        }
    }

    fn lru_legacy(order: &mut Vec<PathBuf>, key: &Path) {
        let owned = key.to_path_buf();
        if let Some(idx) = order.iter().position(|k| *k == owned) {
            order.remove(idx);
            order.push(owned);
        }
    }

    #[test]
    fn emphasis_buffer_reuse_paired_allocation_bench() {
        const N: usize = 64;
        const ROUNDS: usize = 100;
        let target: Vec<f32> = vec![0.0; N];
        let mut start = Vec::with_capacity(N);
        let mut scratch = Vec::with_capacity(N);
        let mut legacy_start = Vec::with_capacity(N);

        let mut new_counts = Vec::new();
        let mut old_counts = Vec::new();
        for _ in 0..2 {
            let (_, allocations) = count_allocations(|| {
                for _ in 0..ROUNDS {
                    reused_step(&mut start, &mut scratch, &target, N);
                }
            });
            new_counts.push(allocations);
            let (_, allocations) = count_allocations(|| {
                for _ in 0..ROUNDS {
                    legacy_step(&mut legacy_start, &target, N);
                }
            });
            old_counts.push(allocations);
        }
        eprintln!(
            "emphasis buffer allocations/{ROUNDS} rounds: reuse={new_counts:?} legacy={old_counts:?}"
        );
        assert!(new_counts.iter().all(|&n| n == 0));
        assert!(old_counts.iter().all(|&n| n >= ROUNDS as u64));
    }

    #[test]
    fn lru_touch_paired_allocation_bench() {
        const ROUNDS: usize = 1000;
        let key = PathBuf::from("song.flac");
        let mut order: Vec<PathBuf> = (0..16)
            .map(|i| PathBuf::from(format!("s{i}.flac")))
            .collect();
        order.push(key.clone());

        let (_, legacy_allocations) = count_allocations(|| {
            for _ in 0..ROUNDS {
                lru_legacy(&mut order, &key);
            }
        });
        let (_, reuse_allocations) = count_allocations(|| {
            for _ in 0..ROUNDS {
                lru_reused(&mut order, &key);
            }
        });
        eprintln!(
            "LRU touch allocations/{ROUNDS}: legacy={legacy_allocations} reuse={reuse_allocations}"
        );
        assert!(legacy_allocations >= ROUNDS as u64);
        assert_eq!(reuse_allocations, 0);
    }
}
