//! 全局状态袋 `Models` 的定义处与启动装配（`build_models`）。
//!
//! `Models` 的字段按六个域归组（域清单见结构体自身的文档注释）：新增字段必须插在所属域
//! 现有字段之后，不得跨域交错。本文件还负责：启动视图解析（`resolve_startup_view` /
//! `resolve_liked_songs_startup_view`，`LIKED_SONGS_PLAYLIST_ID` 是固定 id）、持久化尺寸的
//! 默认值回退（`stored_dimension_entity`）、以及 `HasLikedState`——行视图与播放栏共用的
//! 点赞状态接口，不要另开一套。
//! 播报位置按 `POSITION_DISPLAY_QUANTUM_MS`（250ms）量化后才 notify，把“播放中主窗口 30fps
//! 持续重绘”压到 4Hz（视觉无差）。
use std::{
    collections::HashSet,
    sync::{Arc, Mutex, RwLock},
    time::Instant,
};

use gpui::{
    App, AppContext, AsyncApp, Context, Entity, EventEmitter, Global, Pixels, Point, RenderImage,
    SharedString, px,
};
use rustc_hash::{FxHashMap, FxHashSet};
use tracing::{debug, info, warn};

use crate::assets::db::clear_shrunk_thumb_cache;
use crate::availability::{compute_availability_from_tracks, is_track_available};
use crate::library_access::LibraryAccess;
use crate::navigation::{NavigationHistory, ViewSwitchMessage};
use crate::storage_data::{
    DEFAULT_CONTROLS_LEFT_WIDTH, DEFAULT_CONTROLS_RIGHT_WIDTH, DEFAULT_LYRICS_FRACTION,
    DEFAULT_QUEUE_WIDTH, DEFAULT_SIDEBAR_WIDTH, StorageData, TableSettings,
};
use meliora_core::media::metadata::Metadata;
use meliora_core::sync::RecoveredMutex;
use meliora_library::{
    Pool,
    db::{self, LikedTrackSortMethod, PlaylistTrackSortMethod},
    scan::ScanEvent,
    types::{Album, Track},
};
use meliora_playback::{
    events::{PlaybackState, RepeatState},
    queue::QueueItemData,
};
use meliora_settings::{SettingsGlobal, interface::StartupLibraryView};

// SettingsHealth 已搬到 settings 层（它描述的是 settings.json 的状态）；
// 这里再导出，供现有的 `ui::models::SettingsHealth` 使用者继续用。
pub use meliora_settings::SettingsHealth;
// CurrentTrack / WindowInformation 已搬到 ui-core storage_data（B4c，Phase 拆分）：
// 它们是 `StorageData` 的持久化字段类型，member 无法引用 bin 类型（孤儿规则），
// 故随存储数据族先行迁入；`ui::models::` 路径经此 re-export 对全部使用者保持不变。
pub use crate::storage_data::{CurrentTrack, WindowInformation};

#[derive(Debug, PartialEq, Clone)]
pub struct ImageEvent(pub Arc<[u8]>);

impl EventEmitter<ImageEvent> for Option<Arc<RenderImage>> {}

// 艺人选择浮层的点击位置与候选艺人
pub type ArtistPickerState = Option<(Point<Pixels>, Vec<(i64, SharedString)>)>;

/// 全局状态袋（2026-09-26 审计 A-5 起的演进约定）：字段按六个域归组，
/// 新增字段必须落到所属域内、插在该域现有字段的后面，六个域依次为——
/// 播放镜像（metadata/albumart）、库缓存（liked_ids/available_*/album_cache）、
/// 队列与扫描（queue/scan_state/settings_health）、导航（switcher_model/
/// artist_picker_model）、UI 布局态（sidebar/queue/lyrics/controls 宽高与
/// 开关、split_widths、window_information）、持久化镜像（table_settings/
/// 排序方法/show_about/playlist_tracker）。现有声明顺序里跨域交错的历史
/// 字段不强行重排；新字段不得造成新的跨域交错。
pub struct Models {
    pub metadata: Entity<Metadata>,
    /// 当前曲目的封面图。存进去的*值*始终是 `None`——这个实体只当作 SMTC
    /// 控制器的 `ImageEvent` 总线用（见
    /// `controllers::register_pbc_event_handlers`）；绝不要去读它的值。
    pub albumart: Entity<Option<Arc<RenderImage>>>,
    /// 「我收藏」歌单的缓存 id 集合：启动时加载一次、该歌单每次变动时重载。
    /// 让曲目行不必每行一次 DB 查询就能检查收藏状态。
    pub liked_ids: Entity<Option<Arc<HashSet<i64>>>>,
    /// 缓存的「至少还有一首曲目在盘上」的专辑 id 集合，启动时与扫描完成时
    /// 重载。让专辑行、网格瓦片与专辑右键菜单不必每行做一次 `block_on` 查询
    /// 外加每曲一次 stat 就能测可用性。
    pub available_albums: Entity<Option<Arc<FxHashSet<i64>>>>,
    /// 缓存的「至少还有一首署名曲目在盘上」的艺人 id 集合，启动时与扫描完成时
    /// 重载。让艺人行不必每行一次 `list_all_tracks_by_artist` 查询外加每曲
    /// 一次 stat 就能测可用性。
    pub available_artists: Entity<Option<Arc<FxHashSet<i64>>>>,
    /// 缓存的「文件仍在盘上」的曲目 id 集合，与专辑/艺人集合在同一次可用性
    /// 扫描里算出（启动时与扫描完成时）。让曲目行不必每个新建行在 UI 线程上
    /// 做一次 `path.exists()` stat 就能测可用性。在线（http/https）曲目在
    /// 查这个集合之前就短路为可用。
    pub available_tracks: Entity<Option<Arc<FxHashSet<i64>>>>,
    /// 供行构建使用的专辑元数据：重建一个曲目行过去要多达三次
    /// `get_album_by_id` block_on 查询（碟片编号、专辑标题、艺人覆盖）。
    /// 扫描是专辑元数据的唯一写入方，所以缓存就在扫描处与进程启动时清空。
    pub album_cache: Entity<FxHashMap<i64, Arc<Album>>>,
    pub queue: Entity<Queue>,
    pub scan_state: Entity<ScanEvent>,
    pub settings_health: Entity<SettingsHealth>,
    pub switcher_model: Entity<NavigationHistory>,
    pub artist_picker_model: Entity<ArtistPickerState>,
    pub show_about: Entity<bool>,
    pub playlist_tracker: Entity<PlaylistInfoTransfer>,
    pub sidebar_width: Entity<Pixels>,
    pub animated_sidebar_width: Entity<Pixels>,
    pub queue_width: Entity<Pixels>,
    pub show_queue: Entity<bool>,
    pub show_lyrics: Entity<bool>,
    pub split_widths: std::collections::HashMap<String, Entity<Pixels>>,
    pub table_settings: Entity<std::collections::HashMap<String, TableSettings>>,
    pub liked_tracks_sort_method: Entity<LikedTrackSortMethod>,
    pub playlist_sort_methods: Entity<std::collections::HashMap<i64, PlaylistTrackSortMethod>>,
    pub sidebar_collapsed: Entity<bool>,
    pub lyrics_height: Entity<Pixels>,
    pub controls_left_width: Entity<Pixels>,
    pub controls_right_width: Entity<Pixels>,
    pub window_information: Entity<Option<WindowInformation>>,
    /// 全屏沉浸聆听视图（`ui::immersive`）：为 `true` 时主窗口渲染沉浸页而不是
    /// 库布局，并把窗口切到全屏。
    pub immersive: Entity<bool>,
}

impl Global for Models {}

#[derive(Clone)]
pub struct PlaybackInfo {
    pub position: Entity<u64>,
    pub duration: Entity<u64>,
    pub playback_state: Entity<PlaybackState>,
    pub current_track: Entity<Option<CurrentTrack>>,
    pub shuffling: Entity<bool>,
    pub repeating: Entity<RepeatState>,
    pub stop_after_current: Entity<bool>,
    pub volume: Entity<f64>,
    pub prev_volume: Entity<f64>,
    /// 输出流的采样率，单位 Hz；首个流建立之前为 0。
    pub sample_rate: Entity<u32>,
}

impl Global for PlaybackInfo {}

/// 进度显示的重绘量化粒度。position 以 33ms/250ms 双档广播，但进度条每
/// 拍实际移动亚像素（4 分钟曲目 250ms ≈ 0.3px@300px 宽）、时间标签整秒
/// 缓存——position 观察者按此粒度守卫 cx.notify()，把"播放中主窗口
/// 30fps 持续重绘"压到 4Hz，视觉无差（2026-10-07 桌面歌词专项实测项）。
pub const POSITION_DISPLAY_QUANTUM_MS: u64 = 250;

/// 音量回声只有高于这条下限才更新 `prev_volume`：被记住的值必须在开关音量
/// 时仍然可见于 UI，即便用户把它一路拖到 `0`。playback_bridge 的运行时守卫
/// 与 build_models 的启动种子共用（第四轮 B4-2：静音状态退出后裸种 0.0 会让
/// 重启后的静音开关失灵）。
pub const MIN_REMEMBERED_VOLUME: f64 = 0.05;

#[derive(Debug, Clone)]
pub struct Queue {
    pub data: Arc<RwLock<Arc<Vec<QueueItemData>>>>,
    pub position: usize,
    /// 由 UI 侧事件桥（`ui::playback_bridge`）在每次 `QueueUpdated`——播放线程
    /// 的「队列内容变了」广播——自增的单调计数；`QueuePositionChanged` 只写
    /// `position`、不碰这里。队列面板的观察者把它用作内容变化判别器：仅位置的
    /// 移动会保留活 uid 集合与每个条目的时长状态，所以面板那次 O(n) 的视图/
    /// 摘要重扫可以整个跳过（见 `ui::queue`）。不伴随 `QueueUpdated` 的内容变动
    /// （`replace_current_path` / `replace_next_path` 那两处流 URL 刷新）过去
    /// 同样不通知 UI，也不改任何 uid 与时长，所以这个 epoch 恰好只跟踪重扫过去
    /// 会响应的那批通知。
    pub content_epoch: u64,
}

// PlaylistInfoTransfer / PlaylistEvent 已搬到 library 层（它们是歌单域的状态；
// library/scan 不再为了发出它们而反向 import ui::models）；这里再导出，供现有的
// `ui::models::{PlaylistEvent, PlaylistInfoTransfer}` 使用者继续用。
use meliora_library::playlist::announce_playlist_update;
pub use meliora_library::playlist::{PlaylistEvent, PlaylistInfoTransfer};

fn resolve_startup_view(startup_view: StartupLibraryView) -> ViewSwitchMessage {
    match startup_view {
        StartupLibraryView::Albums => ViewSwitchMessage::Albums,
        StartupLibraryView::Artists => ViewSwitchMessage::Artists,
        StartupLibraryView::Tracks => ViewSwitchMessage::Tracks,
        StartupLibraryView::Files => ViewSwitchMessage::Files,
        // 「我收藏」通过轻量歌单目标查询解析歌单 id；在结果落地前先从 Albums
        // 兜底视图起步，避免把数据库等待放进启动 UI 路径。
        StartupLibraryView::LikedSongs => ViewSwitchMessage::Albums,
    }
}

/// 存进去的宽/高为 0 表示「从未保存过」（历史存储契约）：回退到编译期默认值，
/// 而不是把面板压扁。每个从 `StorageData` 重建的尺寸实体都走这里。
fn stored_dimension(stored: Pixels, default: Pixels) -> Pixels {
    if stored > px(0.0) { stored } else { default }
}

pub fn build_models(
    cx: &mut App,
    queue: Queue,
    storage_data: &StorageData,
    initial_track: Option<CurrentTrack>,
    initial_shuffle: bool,
    initial_repeat: RepeatState,
) {
    debug!("Building models");
    let metadata: Entity<Metadata> = cx.new(|_| Metadata::default());
    let albumart: Entity<Option<Arc<RenderImage>>> = cx.new(|_| None);
    let queue: Entity<Queue> = cx.new(move |_| queue);
    let scan_state: Entity<ScanEvent> = cx.new(|_| ScanEvent::ScanCompleteIdle { changed: false });
    let initial_corrupt_path = cx.global::<SettingsGlobal>().initial_corrupt_path.clone();
    let settings_health: Entity<SettingsHealth> = cx.new(|_| match initial_corrupt_path {
        Some(path) => SettingsHealth::Corrupt { path },
        None => SettingsHealth::Ok,
    });
    let show_about: Entity<bool> = cx.new(|_| false);

    let playlist_tracker: Entity<PlaylistInfoTransfer> = cx.new(|_| PlaylistInfoTransfer);

    let liked_ids: Entity<Option<Arc<HashSet<i64>>>> = cx.new(|_| None);
    let available_albums: Entity<Option<Arc<FxHashSet<i64>>>> = cx.new(|_| None);
    let available_artists: Entity<Option<Arc<FxHashSet<i64>>>> = cx.new(|_| None);
    let available_tracks: Entity<Option<Arc<FxHashSet<i64>>>> = cx.new(|_| None);
    let album_cache: Entity<FxHashMap<i64, Arc<Album>>> = cx.new(|_| FxHashMap::default());

    let startup_setting = cx
        .global::<SettingsGlobal>()
        .model
        .read(cx)
        .interface
        .startup_library_view;
    let startup_view = resolve_startup_view(startup_setting);

    let switcher_model = cx.new(|_| NavigationHistory::new(startup_view));
    // 保留给下面的「我收藏」启动视图解析使用（该实体会移入 Models 全局）。
    let switcher_for_startup = switcher_model.clone();
    let artist_picker_model = cx.new(|_| None);

    let sidebar_width =
        stored_dimension_entity(cx, storage_data.sidebar_width(), DEFAULT_SIDEBAR_WIDTH);
    // 实际渲染出的侧栏宽度，由侧栏视图朝 `sidebar_width` 补间或在收起时压到 0。
    let animated_sidebar_width =
        stored_dimension_entity(cx, storage_data.sidebar_width(), DEFAULT_SIDEBAR_WIDTH);
    let queue_width = stored_dimension_entity(cx, storage_data.queue_width(), DEFAULT_QUEUE_WIDTH);
    let show_queue: Entity<bool> = cx.new(|_| storage_data.show_queue);
    let show_lyrics: Entity<bool> = cx.new(|_| storage_data.show_lyrics);
    let split_widths: std::collections::HashMap<String, Entity<Pixels>> = {
        use crate::storage_data::SPLIT_FRACTION_KEYS;
        SPLIT_FRACTION_KEYS
            .iter()
            .map(|key| {
                let value = cx.new(|_| storage_data.split_fraction_for(key));
                (key.to_string(), value)
            })
            .collect()
    };

    let table_settings = cx.new(|_| storage_data.table_settings.clone());
    let liked_tracks_sort_method = cx.new(|_| storage_data.liked_tracks_sort_method);
    let playlist_sort_methods = cx.new(|_| storage_data.playlist_sort_methods.clone());
    let sidebar_collapsed: Entity<bool> = cx.new(|_| storage_data.sidebar_collapsed);
    let lyrics_height =
        stored_dimension_entity(cx, storage_data.lyrics_fraction(), DEFAULT_LYRICS_FRACTION);
    let controls_left_width = stored_dimension_entity(
        cx,
        storage_data.controls_left_width(),
        DEFAULT_CONTROLS_LEFT_WIDTH,
    );
    let controls_right_width = stored_dimension_entity(
        cx,
        storage_data.controls_right_width(),
        DEFAULT_CONTROLS_RIGHT_WIDTH,
    );

    let window_information = cx.new(|_| None);
    let immersive: Entity<bool> = cx.new(|_| false);

    cx.set_global(Models {
        metadata,
        albumart,
        liked_ids,
        available_albums,
        available_artists,
        available_tracks,
        album_cache,
        queue,
        scan_state,
        settings_health,
        switcher_model,
        artist_picker_model,
        show_about,
        playlist_tracker,
        sidebar_width,
        animated_sidebar_width,
        queue_width,
        show_queue,
        show_lyrics,
        split_widths,
        table_settings,
        liked_tracks_sort_method,
        playlist_sort_methods,
        sidebar_collapsed,
        lyrics_height,
        controls_left_width,
        controls_right_width,
        window_information,
        immersive,
    });

    // 启动视图 = 「我收藏」：解析为什么要离开 UI 线程，见助手自己的文档。
    if matches!(startup_setting, StartupLibraryView::LikedSongs) {
        resolve_liked_songs_startup_view(cx, switcher_for_startup);
    }

    // 启动时填充一次收藏 id 集合（Models 已在上面注册），此后每当收藏歌单
    // 变化再填一次——所有点赞/取消点赞路径都会发出
    // PlaylistUpdated(LIKED_SONGS_PLAYLIST_ID)。
    reload_liked_ids(cx);
    let tracker = cx.global::<Models>().playlist_tracker.clone();
    cx.subscribe(&tracker, |_, ev, cx| {
        if *ev == PlaylistEvent::PlaylistUpdated(LIKED_SONGS_PLAYLIST_ID) {
            reload_liked_ids(cx);
        }
    })
    .detach();

    // 专辑/艺人/曲目的可用性快照：启动时的**首跑**已挪到
    // `ui/app.rs` 的 "main window created" 之后（见那里的注释）——这一趟要付
    // 连接池首次建连与首查准备的冷启动成本（实测本机 480ms，同数据的暖趟
    // 1.7ms），而首帧正是在 ensure_main_window 里画出来的，不能让它压在那
    // 前面。此后每次扫描完成仍在这里刷新。
    let scan_state = cx.global::<Models>().scan_state.clone();
    cx.observe(&scan_state, |scan_event, cx| {
        if scan_event.read(cx).is_complete_with_changes() {
            let album_cache = cx.global::<Models>().album_cache.clone();
            album_cache.update(cx, |cache, _| cache.clear());
            // 扫描同样是缩略图资产的唯一写入方：丢弃缩小后的缩略图缓存，让新增
            // /重扫到的封面重新进入有界 FIFO 缓存，而不是此后每次缓存未命中都要
            // 付一次 DB 加载 + 解码 + 缩小。
            clear_shrunk_thumb_cache();
            reload_availability(cx);
        }
    })
    .detach();

    let position: Entity<u64> = cx.new(|_| 0);
    let duration: Entity<u64> = cx.new(|_| 0);
    let default_playback_state = if initial_track.is_some() {
        PlaybackState::Paused
    } else {
        PlaybackState::Stopped
    };
    let playback_state: Entity<PlaybackState> = cx.new(|_| default_playback_state);
    let current_track: Entity<Option<CurrentTrack>> = cx.new(|_| initial_track);
    let shuffling: Entity<bool> = cx.new(|_| initial_shuffle);
    let repeating: Entity<RepeatState> = cx.new(|_| initial_repeat);
    let stop_after_current: Entity<bool> = cx.new(|_| false);
    let volume: Entity<f64> = cx.new(|_| storage_data.volume);
    // 回归（第四轮 B4-2）：静音状态退出时 storage 里 volume=0.0，裸种会让重
    // 启后的 prev_volume 也是 0.0——静音开关 toggle 拿不到可见旧值，点击无
    // 效。套用与运行时（playback_bridge）相同的可见性下限。
    let prev_volume: Entity<f64> = cx.new(|_| storage_data.volume.max(MIN_REMEMBERED_VOLUME));
    let sample_rate: Entity<u32> = cx.new(|_| 0);

    cx.set_global(PlaybackInfo {
        position,
        duration,
        playback_state,
        current_track,
        shuffling,
        repeating,
        stop_after_current,
        volume,
        prev_volume,
        sample_rate,
    });
}

/// `storage_data` 里的一个尺寸存成 gpui 实体（缺失/非法回落到编译期默认值）。
/// `build_models` 里六处这样的声明只差字段名与默认常量，各自还要把
/// `Entity<Pixels>` 写一遍；返回类型由本函数给出，站点不再标注。
fn stored_dimension_entity(cx: &mut App, stored: Pixels, fallback: Pixels) -> Entity<Pixels> {
    cx.new(|_| stored_dimension(stored, fallback))
}

/// 把「我收藏」这个启动视图解析成它的歌单 id 并发出导航。只查轻量歌单目标，
/// 不扫描每个歌单的曲目统计；落地时若用户已经导航到别处，就保持现状。
fn resolve_liked_songs_startup_view(cx: &mut App, switcher_model: Entity<NavigationHistory>) {
    let pool = cx.global::<Pool>().0.clone();
    cx.spawn(async move |cx| {
        let playlists = meliora_core::RUNTIME
            .spawn(async move { db::list_playlist_targets(&pool).await })
            .await
            .ok()
            .and_then(|result| result.ok());

        let Some(liked_id) = playlists.and_then(|playlists| {
            playlists
                .iter()
                .find(|playlist| playlist.is_liked_songs())
                .map(|playlist| playlist.id)
        }) else {
            warn!(
                "Liked Songs startup view selected but playlist could not be resolved, defaulting to Albums"
            );
            return;
        };

        cx.update(|cx| {
            if switcher_model.read(cx).current() == ViewSwitchMessage::Albums {
                switcher_model.update(cx, |_, cx| {
                    cx.emit(ViewSwitchMessage::Playlist(liked_id));
                });
            }
        });
    })
    .detach();
}

pub const LIKED_SONGS_PLAYLIST_ID: i64 = 1;

/// UI 行携带的收藏状态。存进去的 id 恒为*曲目 id*：`Some(track_id)` 表示这首
/// 歌在「我收藏」歌单里。它只是显示状态——取消收藏的动作会从曲目 id 解析出
/// playlist_item 行（见 `unlike_track` / `toggle_like_by_id`），所以谁都不许把
/// 这个值当成 playlist_item 的行 id 来解释。
pub trait HasLikedState {
    fn is_liked(&self) -> Option<i64>;
    fn set_liked(&mut self, item_id: Option<i64>);
}

/// 后台点赞/取消点赞 DB 任务的共用结果处理：成功返回 true；查询失败或任务
/// panic 时打出调用方给的消息并返回 false（调用方随后跳过它的后续 notify）。
fn like_task_succeeded<T, E: std::fmt::Debug>(
    result: Result<sqlx::Result<T>, E>,
    failure_log: &str,
    panic_log: &str,
) -> bool {
    match result {
        Ok(Ok(_)) => true,
        Ok(Err(err)) => {
            tracing::error!("{failure_log}: {err:?}");
            false
        }
        Err(err) => {
            tracing::error!("{panic_log}: {err:?}");
            false
        }
    }
}

pub async fn like_track<E: HasLikedState + 'static>(
    track_id: i64,
    entity: Entity<E>,
    playlist_tracker: Entity<PlaylistInfoTransfer>,
    pool: sqlx::SqlitePool,
    cx: &mut AsyncApp,
) {
    let task = meliora_core::RUNTIME.spawn(async move {
        db::add_playlist_item(&pool, LIKED_SONGS_PLAYLIST_ID, track_id).await
    });

    if !like_task_succeeded(task.await, "could not like song", "like task panicked") {
        return;
    }

    entity.update(cx, |this, cx| {
        this.set_liked(Some(track_id));
        cx.notify();
    });

    announce_playlist_update(&playlist_tracker, cx, LIKED_SONGS_PLAYLIST_ID);
}

/// 把 `track_id` 从「我收藏」歌单里移除。歌单条目行由曲目 id 解析
/// （`remove_tracks_from_playlist` 在一个事务里完成查找与删除），所以这里
/// 从不依赖调用方的那一行当初存的是哪个 id。
pub async fn unlike_track<E: HasLikedState + 'static>(
    track_id: i64,
    entity: Entity<E>,
    playlist_tracker: Entity<PlaylistInfoTransfer>,
    pool: sqlx::SqlitePool,
    cx: &mut AsyncApp,
) {
    let task = meliora_core::RUNTIME.spawn(async move {
        let track_ids = [track_id];
        db::remove_tracks_from_playlist(&pool, LIKED_SONGS_PLAYLIST_ID, &track_ids).await
    });

    if !like_task_succeeded(task.await, "could not unlike song", "unlike task panicked") {
        // 失败即回滚：查询报错或任务 panic 时事务都没落下，收藏仍在；而调用方
        // 已经把显示状态清掉了，这里恢复成已收藏，让该行与 DB 一致。
        entity.update(cx, |this, cx| {
            this.set_liked(Some(track_id));
            cx.notify();
        });
        return;
    }

    announce_playlist_update(&playlist_tracker, cx, LIKED_SONGS_PLAYLIST_ID);
}

pub fn toggle_like<E: HasLikedState + 'static>(track_id: i64, entity: Entity<E>, cx: &mut App) {
    let pool = cx.global::<Pool>().0.clone();
    let playlist_tracker = cx.global::<Models>().playlist_tracker.clone();

    // 延迟执行，好让这个函数可以安全地从监听器内部调用：那时实体已被租走，
    // 同步 read/update 会重入并 panic。
    cx.defer(move |cx| {
        // 存进去的 id 只是显示状态（见 HasLikedState）；取消收藏永远针对本函数的
        // `track_id`，绝不用存着的值。
        let is_liked = entity.read(cx).is_liked().is_some();
        if is_liked {
            entity.update(cx, |this, cx| {
                this.set_liked(None);
                cx.notify();
            });
            cx.spawn(async move |cx| {
                unlike_track(track_id, entity, playlist_tracker, pool, cx).await;
            })
            .detach();
        } else {
            cx.spawn(async move |cx| {
                like_track(track_id, entity, playlist_tracker, pool, cx).await;
            })
            .detach();
        }
    });
}

/// 不依赖行实体的点赞/取消点赞。`is_liked` 只携带「是否已收藏」这个标记——
/// `Some(_)` 从「我收藏」歌单里移除 `track_id`，`None` 则加入。`Some` 里的 id
/// 刻意忽略：调用方历史上要么传曲目 id、要么传 playlist_item 行 id，两者都表示
/// 「已收藏」。
pub fn toggle_like_by_id(track_id: i64, is_liked: Option<i64>, cx: &mut App) {
    toggle_like_by_id_with_result(track_id, is_liked, cx, |_, _| {});
}

/// 播放中的曲目可能在写库期间更换。由调用方在收到结果时校验曲目，再更新显示。
pub fn toggle_like_by_id_with_result(
    track_id: i64,
    is_liked: Option<i64>,
    cx: &mut App,
    on_result: impl FnOnce(bool, &mut App) + 'static,
) {
    let pool = cx.global::<Pool>().0.clone();
    let playlist_tracker = cx.global::<Models>().playlist_tracker.clone();

    cx.spawn(async move |cx| {
        let task = meliora_core::RUNTIME.spawn(async move {
            match is_liked {
                Some(_) => {
                    let track_ids = [track_id];
                    db::remove_tracks_from_playlist(&pool, LIKED_SONGS_PLAYLIST_ID, &track_ids)
                        .await
                }
                None => db::add_playlist_item(&pool, LIKED_SONGS_PLAYLIST_ID, track_id)
                    .await
                    .map(|_| ()),
            }
        });

        let succeeded = like_task_succeeded(
            task.await,
            "could not toggle like",
            "like/unlike task panicked",
        );
        cx.update(|cx| on_result(succeeded, cx));
        if succeeded {
            announce_playlist_update(&playlist_tracker, cx, LIKED_SONGS_PLAYLIST_ID);
        }
    })
    .detach();
}

pub fn toggle_album_like(track_ids: Vec<i64>, all_liked: bool, cx: &mut App) {
    if track_ids.is_empty() {
        return;
    }

    let pool = cx.global::<Pool>().0.clone();
    let playlist_tracker = cx.global::<Models>().playlist_tracker.clone();

    cx.spawn(async move |cx| {
        let task = meliora_core::RUNTIME.spawn(async move {
            if all_liked {
                db::remove_tracks_from_playlist(&pool, LIKED_SONGS_PLAYLIST_ID, &track_ids).await
            } else {
                db::add_tracks_to_playlist_if_missing(&pool, LIKED_SONGS_PLAYLIST_ID, &track_ids)
                    .await
            }
        });

        if !like_task_succeeded(
            task.await,
            "could not toggle album like",
            "album like task panicked",
        ) {
            return;
        }

        announce_playlist_update(&playlist_tracker, cx, LIKED_SONGS_PLAYLIST_ID);
    })
    .detach();
}

pub fn subscribe_liked_updates<E>(
    cx: &mut Context<E>,
    get_track_id: impl Fn(&E) -> Option<i64> + 'static,
) where
    E: HasLikedState + 'static,
{
    // 观察缓存的收藏 id 集合而不是歌单追踪器：追踪器触发时，反映这次变化的重载
    // 还已在途，在那里读缓存会读到过期值。集合实体恰好在新鲜数据落地时通知
    // （启动、点赞、取消点赞、批量收藏），且通知零 IO——旧的追踪器订阅在每次
    // 收藏歌单变化时都会为每条活行跑一次同步 DB 查询。
    let liked_ids = cx.global::<Models>().liked_ids.clone();
    cx.observe(&liked_ids, move |this, _, cx| {
        let new_liked = get_track_id(this).and_then(|id| is_song_liked(cx, id));
        if new_liked != this.is_liked() {
            this.set_liked(new_liked);
            cx.notify();
        }
    })
    .detach();
}

/// 在异步运行时上把收藏曲目的 id 集合（重）加载进 `Models.liked_ids`。启动时
/// 调用一次、收藏歌单每次变化时再调一次，于是曲目行可以对着缓存集合测收藏
/// 状态，而不必每行一次 DB 查询。尽力而为：加载失败时集合保持原样。
pub fn reload_liked_ids(cx: &mut App) {
    let pool = cx.global::<Pool>().0.clone();
    let liked_ids = cx.global::<Models>().liked_ids.clone();
    cx.spawn(async move |cx| {
        let result = meliora_core::RUNTIME
            .spawn(async move {
                const QUERY: &str =
                    include_str!("../../../queries/playlist/playlist_track_ids.sql");
                sqlx::query_as::<_, (i64,)>(QUERY)
                    .bind(LIKED_SONGS_PLAYLIST_ID)
                    .fetch_all(&pool)
                    .await
                    .map(|rows| rows.into_iter().map(|(id,)| id).collect::<HashSet<i64>>())
            })
            .await;
        // 真正的尽力而为：查询失败（例如 SQLITE_BUSY）或任务 panic 都必须让
        // 上一次的集合原地保留。用空集合覆盖会把 UI 里每一行都变成未收藏，
        // 并让下一次点赞插入一条重复的 playlist_item 行。
        let Ok(Ok(ids)) = result else {
            warn!("could not reload liked songs track ids, keeping previous set");
            return;
        };
        liked_ids.update(cx, |set, cx| {
            *set = Some(Arc::new(ids));
            cx.notify();
        });
    })
    .detach();
}

/// 对着缓存集合查 `track_id` 的收藏状态：曲目在「我收藏」歌单里时返回
/// `Some(track_id)`，否则 `None`——正是每行该存进 `is_liked` 字段的值
/// （见 `HasLikedState`）。首次重载落地之前返回 `None`（未知）；调用方观察
/// `Models.liked_ids`，所以答案会在下一次通知时自我纠正，全程零 DB 访问。
pub fn is_song_liked(cx: &App, track_id: i64) -> Option<i64> {
    let cached = cx.global::<Models>().liked_ids.read(cx).clone();
    cached.and_then(|set| set.contains(&track_id).then_some(track_id))
}

/// 从后台快照取的曲目可用性（启动与扫描完成时重载，与专辑/艺人集合同一次
/// 扫描）：让视图构造能回答「这首曲目的文件还在不在」，而不必在 UI 线程上
/// 每曲一次 `path.exists()` 系统调用。快照尚未加载时返回 `None` 并回退到
/// 快照机制之前的确切行为，所以启动窗口绝不会读成「不可用」——与表格行
/// （`types/table.rs`）同一份契约。
pub fn is_track_available_snapshot(cx: &App, track: &Track) -> bool {
    let available = cx.global::<Models>().available_tracks.read(cx);
    match available.as_ref() {
        Some(set) => set.contains(&track.id),
        None => is_track_available(track),
    }
}

/// 批量计算曲目可用性：一次读取快照实体，避免逐曲重复全局查找、读实体并克隆
/// 快照 `Arc`。快照尚未加载时仍逐曲回退到盘上探测（与单曲版本同一口径）。
pub fn availability_flags(cx: &App, tracks: &[Track]) -> Arc<Vec<bool>> {
    let available = cx.global::<Models>().available_tracks.read(cx);
    match available.as_ref() {
        Some(set) => Arc::new(tracks.iter().map(|track| set.contains(&track.id)).collect()),
        None => Arc::new(tracks.iter().map(is_track_available).collect()),
    }
}

/// 可用性重算的单飞状态。running 与 pending 必须在同一临界区内交接，
/// 否则请求可能刚读到运行状态就被当前趟清掉，随后留下无人消费的 pending。
#[derive(Default)]
struct AvailabilityPassState {
    running: bool,
    pending: bool,
}

impl AvailabilityPassState {
    /// 返回 true 表示调用方拿到这一趟的执行权，否则只合并一次尾沿补跑。
    fn request(&mut self) -> bool {
        if self.running {
            self.pending = true;
            false
        } else {
            self.running = true;
            true
        }
    }

    /// 有尾沿请求就直接交给同一个任务补跑，直到没有积压才释放执行权。
    fn finish(&mut self) -> bool {
        self.running = std::mem::take(&mut self.pending);
        self.running
    }
}

static AVAILABILITY_PASS_STATE: Mutex<AvailabilityPassState> = Mutex::new(AvailabilityPassState {
    running: false,
    pending: false,
});

pub fn availability_pass_in_flight() -> bool {
    AVAILABILITY_PASS_STATE.lock_recovered().running
}

/// 在途状态的守卫：async 任务被取消时同样会清掉运行和尾沿状态。
struct AvailabilityPassGuard<'a> {
    state: &'a Mutex<AvailabilityPassState>,
    finished: bool,
}

impl<'a> AvailabilityPassGuard<'a> {
    fn request(state: &'a Mutex<AvailabilityPassState>) -> Option<Self> {
        if !state.lock_recovered().request() {
            return None;
        }
        Some(Self {
            state,
            finished: false,
        })
    }

    fn finish_or_continue(&mut self) -> bool {
        let rerun = self.state.lock_recovered().finish();
        self.finished = !rerun;
        rerun
    }
}

impl Drop for AvailabilityPassGuard<'_> {
    fn drop(&mut self) {
        if !self.finished {
            *self.state.lock_recovered() = AvailabilityPassState::default();
        }
    }
}

/// 在异步运行时上（重）加载专辑、艺人与曲目三份可用性快照：一次全量
/// `(location, id, album_id)` 曲目扫描加一次纯整数的 `(track_id, artist_id)`
/// 署名扫描，随后在阻塞任务里批量检查路径，得出全部
/// 三个集合。基础行（未按专辑过滤的行）是唯一完整的来源——
/// `find_album_availability` 会把没有专辑的曲目滤掉，而那些行绝不能被置灰——
/// 且署名关联在 Rust 里对着基础行完成，所以没有任何查询需要再搬运一次路径
/// 字符串。只在启动与扫描完成时调用。与 `reload_liked_ids` 同样是全有或全无：
/// 查询或任务失败时三份旧快照原地保留，绝不发布空集合。
///
/// 启动首跑与扫描完成可能重叠。在途期间的请求合并为一次补跑，共用同一个前台任务。
pub fn reload_availability(cx: &mut App) {
    // 守卫随闭包捕获：即使任务在首次 poll 之前就被丢弃，Drop 也会放下旗标。
    let Some(mut guard) = AvailabilityPassGuard::request(&AVAILABILITY_PASS_STATE) else {
        info!("availability pass coalesced into the in-flight pass");
        return;
    };

    let pool = cx.global::<Pool>().0.clone();
    let albums = cx.global::<Models>().available_albums.clone();
    let artists = cx.global::<Models>().available_artists.clone();
    let tracks = cx.global::<Models>().available_tracks.clone();
    cx.spawn(async move |cx| {
        loop {
            run_availability_pass(cx, &pool, &albums, &artists, &tracks).await;
            if !guard.finish_or_continue() {
                break;
            }
            info!("availability pass re-running for a request coalesced while in flight");
        }
    })
    .detach();
}

async fn run_availability_pass(
    cx: &mut AsyncApp,
    pool: &sqlx::SqlitePool,
    albums: &Entity<Option<Arc<FxHashSet<i64>>>>,
    artists: &Entity<Option<Arc<FxHashSet<i64>>>>,
    tracks: &Entity<Option<Arc<FxHashSet<i64>>>>,
) {
    // 只有派生的查询完全成功时才交出这些行；每次失败都会被记录，好让调用方
    // 保留上一次的快照。每步单独计时：这一趟的冷启动成本（建连/首查准备）
    // 与真正的 stat pass 差两个数量级，不分步就永远不知道 480ms 花在哪。
    async fn query_rows<T>(
        what: &'static str,
        task: tokio::task::JoinHandle<sqlx::Result<T>>,
    ) -> Option<T> {
        let started = Instant::now();
        let rows = match task.await {
            Ok(Ok(rows)) => Some(rows),
            Ok(Err(err)) => {
                warn!("could not load {what}: {err}, keeping previous availability snapshots");
                None
            }
            Err(err) => {
                warn!("{what} task failed: {err}, keeping previous availability snapshots");
                None
            }
        };
        info!(
            step = what,
            elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
            "availability pass step"
        );
        rows
    }

    let started = Instant::now();
    let (track_rows, artist_credits) = tokio::join!(
        query_rows(
            "track rows",
            meliora_core::RUNTIME.spawn({
                let pool = pool.clone();
                async move { db::list_all_tracks(&pool).await }
            }),
        ),
        query_rows(
            "track artist credits",
            meliora_core::RUNTIME.spawn({
                let pool = pool.clone();
                async move { db::list_track_artist_credits(&pool).await }
            }),
        ),
    );
    let (Some(track_rows), Some(artist_credits)) = (track_rows, artist_credits) else {
        return;
    };
    let track_count = track_rows.len();
    let (album_set, artist_set, track_set) = match meliora_core::RUNTIME
        .spawn_blocking(move || {
            let started = Instant::now();
            let sets = compute_availability_from_tracks(track_rows, artist_credits);
            info!(
                step = "stat pass",
                elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
                "availability pass step"
            );
            sets
        })
        .await
    {
        Ok(sets) => sets,
        Err(err) => {
            warn!(
                "availability stat pass task failed: {err}, keeping previous availability snapshots"
            );
            return;
        }
    };
    albums.update(cx, |slot, cx| {
        *slot = Some(Arc::new(album_set));
        cx.notify();
    });
    artists.update(cx, |slot, cx| {
        *slot = Some(Arc::new(artist_set));
        cx.notify();
    });
    tracks.update(cx, |slot, cx| {
        *slot = Some(Arc::new(track_set));
        cx.notify();
    });
    info!(
        tracks = track_count,
        elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
        "availability pass finished"
    );
}

/// 供行构建使用的专辑元数据：缓存热的时候走缓存（只有扫描——它的唯一写入方——
/// 完成时才清空），冷未命中时一次阻塞查询——所以每张专辑第一次被见到之后，
/// 重建行就零次 DB 往返。
pub fn cached_album(cx: &mut App, album_id: i64) -> Option<Arc<Album>> {
    let cache = cx.global::<Models>().album_cache.clone();
    if let Some(album) = cache.read(cx).get(&album_id).cloned() {
        return Some(album);
    }
    let album = cx.get_album_by_id(album_id).ok()?;
    cache.update(cx, |cache, _| {
        cache.insert(album_id, album.clone());
    });
    Some(album)
}

#[cfg(test)]
mod tests {
    use super::{AvailabilityPassGuard, AvailabilityPassState, Mutex};

    #[test]
    fn availability_pass_state_coalesces_tail_run_without_releasing_ownership() {
        let mut state = AvailabilityPassState::default();

        assert!(state.request());
        assert!(!state.request());
        assert!(!state.request());
        assert!(state.finish());
        assert!(state.running);
        assert!(!state.pending);
        assert!(!state.request());
        assert!(state.finish());
        assert!(!state.finish());
        assert!(!state.running);
    }

    #[test]
    fn cancelling_an_unpolled_availability_pass_discards_the_pending_request() {
        let state = Mutex::new(AvailabilityPassState::default());
        let guard = AvailabilityPassGuard::request(&state).unwrap();
        let task = async move { drop(guard) };
        assert!(AvailabilityPassGuard::request(&state).is_none());
        drop(task);

        let mut next = AvailabilityPassGuard::request(&state).unwrap();
        assert!(!next.finish_or_continue());
    }

    #[test]
    fn availability_pass_only_releases_its_own_run() {
        let state = Mutex::new(AvailabilityPassState::default());
        let mut first = AvailabilityPassGuard::request(&state).unwrap();
        assert!(!first.finish_or_continue());
        let mut second = AvailabilityPassGuard::request(&state).unwrap();
        drop(first);
        assert!(AvailabilityPassGuard::request(&state).is_none());
        assert!(second.finish_or_continue());
        drop(second);
        assert!(AvailabilityPassGuard::request(&state).is_some());
    }
}
