//! 歌手详情页：liked / standalone 两组曲目（各自独立排序态）+ 专辑网格。
//!
//! 两个列表的排序态不对称（容易误改）：liked 经 `Models.liked_tracks_sort_method` 持久化
//! （`sync_sort_with_model` 写回），standalone 不持久化（构造时固定 `ReleaseOrder`）；两者切换
//! 互不影响，合并前先要产品裁决。
//! 内联上限（`MAX_VISIBLE_TRACK_ROWS` = 12 行 / `ALBUM_GRID_MAX_INLINE_ITEMS` = 24 项、2 行可见）
//! 决定“展开全部”阈值的观感，改数字要连带看布局空档。
use std::{
    borrow::Cow,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use cntp_i18n::tr;
use gpui::*;
use prelude::FluentBuilder;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::ui::library_table::AlbumColumn;
use crate::ui::{
    caching::meliora_cache,
    components::{
        button::{ButtonSize, button},
        dropdown::dropdown,
        icons::{SORT_ASCENDING, SORT_DESCENDING, icon},
        playback_controls::playback_controls,
        scrollbar::floating_scrollbar,
        table::{
            grid_item::GridItem,
            is_uniform_list_template,
            table_data::{GridContext, capped_table_width},
        },
        tooltip::build_tooltip,
        uniform_grid::{DEFAULT_ITEM_EXTRA_HEIGHT, uniform_grid},
    },
    library::{
        context_menus::{AlbumContextMenuContext, queue_items_from_tracks},
        track_item::{ArtistNameVisibility, TrackItem, TrackItemLeftField, TrackItemOptions},
        view_header::detail_close_button,
    },
    models::{LIKED_SONGS_PLAYLIST_ID, Models, PlaybackInfo, PlaylistEvent, availability_flags},
    theme::Theme,
    util::{create_or_retrieve_view, prune_views},
};
use meliora_library::{
    Pool,
    db::{self, LikedTrackSortMethod},
    types::{Album, DBString, Track},
};
use meliora_playback::events::PlaybackState;

use crate::ui::design::{ICON_MD, SPACE_MD, SPACE_SM};
use crate::ui::navigation::{NavigationHistory, ViewSwitchMessage};

type GridHandler = dyn Fn(&mut App, &(u32, String)) + 'static;

/// 按索引按需构造单个 `TrackItem` 行，供虚拟化列表懒建复用。
fn make_track_item(
    cx: &mut App,
    tracks: &Arc<Vec<Track>>,
    idx: usize,
    artist_name: Option<&DBString>,
) -> Entity<TrackItem> {
    TrackItem::new(
        cx,
        tracks[idx].clone(),
        ArtistNameVisibility::OnlyIfDifferent(artist_name.cloned()),
        TrackItemLeftField::Art,
        None,
        None,
        Some(tracks.clone()),
        TrackItemOptions {
            is_start: false,
            vinyl_numbering: false,
            show_go_to_album: false,
            show_go_to_artist: false,
        },
    )
}

fn normalize_path(path: &Path) -> Cow<'_, Path> {
    meliora_core::paths::strip_verbatim_prefix_path(path)
}

/// 可用曲目的规范化路径集合：换曲与重绘时 O(1) 判断当前曲目是否属于该列表。
fn available_track_paths(tracks: &[Track], available: &[bool]) -> FxHashSet<PathBuf> {
    tracks
        .iter()
        .zip(available.iter())
        .filter(|(_, available)| **available)
        .map(|(track, _)| normalize_path(&track.location).into_owned())
        .collect()
}

/// 当前播放路径属于给定可用路径集合时为真（不可用曲目不在集合内）。
fn contains_current_track(paths: &FxHashSet<PathBuf>, current_path: Option<&Path>) -> bool {
    current_path.is_some_and(|path| paths.contains(path))
}

/// uniform_list 需要固定行高；40px 正是非虚拟化的包装（`div().h(px(40.0))`）
/// 原本就把每个 TrackItem 钉住的高度。
const TRACK_ROW_HEIGHT: f32 = 40.0;

/// uniform_list 只有在自身视口小于内容时才裁剪行，所以列表在这个行数以内保持自然
/// 高度，超出后内部滚动，而不是把页面滚动撑长。
const MAX_VISIBLE_TRACK_ROWS: usize = 12;

/// 专辑网格在这个条目数以内保持自然高度、随页面滚动（旧行为）；超过后改为
/// 有界高度 + 自身滚动句柄的内部滚动。auto_height 模式下 uniform_grid 每次
/// 渲染都要 layout **全部**瓦片——合辑 / Various Artists 动辄数百张专辑，
/// 页面每滚动一帧就是数百次瓦片 layout，且 prune 在 auto_height 下剪不掉
/// 任何行（`render_counter` 被最后一格顶到末尾），GridItem 实体同样全量常驻。
/// 阈值以下两种模式视觉无差，故取一个普通艺人远达不到的值，把行为变化限制
/// 在真正昂贵的合辑场景。
const ALBUM_GRID_MAX_INLINE_ITEMS: usize = 24;

/// 有界模式下的可见行数。容器高度按 `行数 × (min_item_width + 行高附加)`
/// 估算：窗口更宽时单元被拉伸、行更高，可见行数只会变少（多滚一点），不会
/// 出现空白区；窗口更窄时单元缩到 min_item_width 以下则反之。
const ALBUM_GRID_MAX_VISIBLE_ROWS: usize = 2;

pub struct ArtistDetailView {
    artist_id: i64,
    artist_name: Option<DBString>,
    album_ids: Arc<Vec<(u32, String)>>,
    liked_views: Entity<FxHashMap<usize, Entity<TrackItem>>>,
    liked_render_counter: Entity<usize>,
    standalone_views: Entity<FxHashMap<usize, Entity<TrackItem>>>,
    standalone_render_counter: Entity<usize>,
    all_tracks: Arc<Vec<Track>>,
    all_tracks_available: Arc<Vec<bool>>,
    all_available_paths: FxHashSet<PathBuf>,
    liked_tracks: Arc<Vec<Track>>,
    liked_tracks_available: Arc<Vec<bool>>,
    liked_available_paths: FxHashSet<PathBuf>,
    standalone_tracks: Arc<Vec<Track>>,
    standalone_tracks_available: Arc<Vec<bool>>,
    standalone_available_paths: FxHashSet<PathBuf>,
    scroll_handle: ScrollHandle,
    /// 两个虚拟化曲目列表的滚动状态；与视图同生命周期保留，因此重新排序时读者的
    /// 位置不丢，做法同 PlaylistView。
    liked_scroll_handle: UniformListScrollHandle,
    standalone_scroll_handle: UniformListScrollHandle,
    /// 专辑网格超过 `ALBUM_GRID_MAX_INLINE_ITEMS` 后改用内部滚动时的滚动状态。
    /// 详情页不缓存（每次导航新建实体，见 `library.rs` 的 Artist 分支），故无需
    /// 在换艺人时重置。
    album_scroll_handle: UniformListScrollHandle,
    grid_views: Entity<FxHashMap<usize, Entity<GridItem<Album, AlbumColumn>>>>,
    grid_render_counter: Entity<usize>,
    nav_model: Entity<NavigationHistory>,
    liked_sort: LikedTrackSortMethod,
    standalone_sort: LikedTrackSortMethod,
    /// 每次重载「已点赞曲目」都自增，使晚于新一轮完成的慢加载不能覆盖它
    /// （与 `Table::reload_rows` 同一个守卫）。
    liked_load_generation: u64,
    /// 每次重载「散曲目」都自增，作用同 `liked_load_generation`：排序切换异步化后
    /// 两次重载可并发在途，慢的旧查询晚落地时按世代丢弃，避免旧序覆盖新序、
    /// 列表与排序控件状态脱钩。
    standalone_load_generation: u64,
    /// 整视图加载时自增，使晚于新一轮完成的慢加载不能覆盖它
    /// （与 `Table::reload_rows` 同一个守卫）。
    load_generation: u64,
}

impl ArtistDetailView {
    pub(super) fn new(
        cx: &mut App,
        artist_id: i64,
        nav_model: Entity<NavigationHistory>,
        initial_scroll_offset: Option<f32>,
    ) -> Entity<Self> {
        let view: Entity<Self> = cx.new(|cx| {
            let liked_sort = *cx.global::<Models>().liked_tracks_sort_method.read(cx);

            let playlist_tracker = cx.global::<Models>().playlist_tracker.clone();

            cx.subscribe(&playlist_tracker, move |this: &mut Self, _, ev, cx| {
                if let PlaylistEvent::PlaylistUpdated(LIKED_SONGS_PLAYLIST_ID) = ev {
                    this.reload_liked_tracks(cx);
                }
            })
            .detach();

            // 换曲时整视图重渲：TrackItem 的 is_current 读取（track_item.rs）每
            // 渲染读一次全局但不观察——没有这里的父级单观察，自动切歌后行内高亮
            // 停更到下一次任意重渲染（release_view 与 kugou_ranks 的同一契约；
            // SongChanged 级事件频次低，虚拟化钳住重渲成本）。
            if cx.has_global::<PlaybackInfo>() {
                let current_track = cx.global::<PlaybackInfo>().current_track.clone();
                cx.observe(&current_track, |_, _, cx| cx.notify()).detach();
            }

            let grid_views = cx.new(|_| FxHashMap::default());
            let grid_render_counter = cx.new(|_| 0usize);
            let liked_views = cx.new(|_| FxHashMap::default());
            let liked_render_counter = cx.new(|_| 0usize);
            let standalone_views = cx.new(|_| FxHashMap::default());
            let standalone_render_counter = cx.new(|_| 0usize);

            let mut this = Self {
                artist_id,
                artist_name: None,
                album_ids: Arc::new(Vec::new()),
                liked_views,
                liked_render_counter,
                standalone_views,
                standalone_render_counter,
                all_tracks: Arc::new(Vec::new()),
                all_tracks_available: Arc::new(Vec::new()),
                all_available_paths: FxHashSet::default(),
                liked_tracks: Arc::new(Vec::new()),
                liked_tracks_available: Arc::new(Vec::new()),
                liked_available_paths: FxHashSet::default(),
                standalone_tracks: Arc::new(Vec::new()),
                standalone_tracks_available: Arc::new(Vec::new()),
                standalone_available_paths: FxHashSet::default(),
                scroll_handle: ScrollHandle::new(),
                liked_scroll_handle: UniformListScrollHandle::new(),
                standalone_scroll_handle: UniformListScrollHandle::new(),
                album_scroll_handle: UniformListScrollHandle::new(),
                grid_views,
                grid_render_counter,
                nav_model: nav_model.clone(),
                liked_sort,
                standalone_sort: LikedTrackSortMethod::ReleaseOrder,
                liked_load_generation: 0,
                standalone_load_generation: 0,
                load_generation: 0,
            };
            // 打开视图时在运行时上加载艺术家头部、专辑网格与三个曲目列表（见 reload）；
            // 落地前视图显示空页。
            // 恢复导航历史记忆的滚动位置（上游 e15e8ba），原始 offset 原样往返
            if let Some(y) = initial_scroll_offset {
                this.scroll_handle
                    .set_offset(gpui::point(gpui::px(0.), gpui::px(y)));
            }

            this.reload(cx);

            // 重扫完成即刷新打开中的详情（上游 bcea976），语义同 ReleaseView
            let scan_state = cx.global::<crate::ui::models::Models>().scan_state.clone();
            cx.observe(&scan_state, |this: &mut Self, e, cx| {
                if e.read(cx).is_complete_with_changes() {
                    this.reload(cx);
                }
            })
            .detach();

            this
        });

        view
    }

    /// 在后台运行时上加载艺术家头部、专辑网格与三个曲目列表：打开视图过去会连着
    /// 五条查询阻塞 UI 线程。加载落地前视图保持空白；世代守卫丢弃被更新一轮加载
    /// 取代的结果，且已点赞与散曲目列表额外受各自的重载世代把关，因此与本轮赛跑
    /// 的点赞/取消赞或排序重载，绝不会是这个更慢的整视图加载覆盖掉的。
    /// 导航历史用的滚动记忆：主内容 handle 的纵向原始偏移。
    pub(super) fn get_scroll_offset(&self) -> f32 {
        self.scroll_handle.offset().y.into()
    }

    /// 滚动历史的键（同 ReleaseView，见 library::scroll_storage_key）。
    pub(super) fn scroll_storage_key(&self) -> ViewSwitchMessage {
        ViewSwitchMessage::Artist(self.artist_id)
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        self.load_generation = self.load_generation.wrapping_add(1);
        let generation = self.load_generation;
        let liked_generation = self.liked_load_generation;
        let standalone_generation = self.standalone_load_generation;
        let artist_id = self.artist_id;
        let liked_sort = self.liked_sort;
        let standalone_sort = self.standalone_sort;
        let pool = cx.global::<Pool>().0.clone();

        cx.spawn(async move |this, cx| {
            let loaded = meliora_core::RUNTIME
                .spawn(async move {
                    // 五条读取互不依赖，并发发出（连接池 3 条连接）以缩短整页加载；
                    // 每条查询各自降级：失败保留上一份可见数据，但不静默（照
                    // sidebar/playlist_view 先例记 warn）。否则扫描完成触发的
                    // reload 遇瞬时 DB 错误会把打开中的歌手页整页清空。
                    let artist_fut = async {
                        match db::get_artist_by_id(&pool, artist_id).await {
                            Ok(artist) => Some(artist),
                            Err(err) => {
                                tracing::warn!(error = %err, "artist header query failed");
                                None
                            }
                        }
                    };
                    let album_ids_fut = async {
                        match db::list_albums_by_artist(&pool, artist_id).await {
                            Ok(ids) => Some(ids),
                            Err(err) => {
                                tracing::warn!(error = %err, "artist albums query failed");
                                None
                            }
                        }
                    };
                    let all_tracks_fut = async {
                        match db::list_all_tracks_by_artist(&pool, artist_id).await {
                            Ok(tracks) => Some(tracks),
                            Err(err) => {
                                tracing::warn!(error = %err, "artist all-tracks query failed");
                                None
                            }
                        }
                    };
                    let liked_tracks_fut = async {
                        match db::list_liked_tracks_by_artist(&pool, artist_id, liked_sort).await {
                            Ok(tracks) => Some(tracks),
                            Err(err) => {
                                tracing::warn!(error = %err, "artist liked-tracks query failed");
                                None
                            }
                        }
                    };
                    let standalone_tracks_fut = async {
                        match db::list_standalone_tracks_by_artist(
                            &pool,
                            artist_id,
                            standalone_sort,
                        )
                        .await
                        {
                            Ok(tracks) => Some(tracks),
                            Err(err) => {
                                tracing::warn!(
                                    error = %err,
                                    "artist standalone-tracks query failed"
                                );
                                None
                            }
                        }
                    };
                    let (artist, album_ids, all_tracks, liked_tracks, standalone_tracks) =
                        tokio::join!(
                            artist_fut,
                            album_ids_fut,
                            all_tracks_fut,
                            liked_tracks_fut,
                            standalone_tracks_fut,
                        );
                    (
                        artist,
                        album_ids,
                        all_tracks,
                        liked_tracks,
                        standalone_tracks,
                    )
                })
                .await
                .unwrap_or((None, None, None, None, None));

            let _ = this.update(cx, |this, cx| {
                // 更新的加载已取代这一轮：本结果陈旧。
                if this.load_generation != generation {
                    return;
                }

                let (artist, album_ids, all_tracks, liked_tracks, standalone_tracks) = loaded;
                if let Some(artist) = artist {
                    this.artist_name = artist.name.clone();
                }
                if let Some(album_ids) = album_ids {
                    // 网格瓦片实体按索引缓存、构造时绑死专辑 id：专辑集合变了还沿用
                    // 旧实体就会显示/导航到旧专辑。Table 在 reload 后 clear_row_views
                    // 是同一守卫。
                    let albums_changed = *this.album_ids != album_ids;
                    this.album_ids = Arc::new(album_ids);
                    if albums_changed {
                        this.grid_views.update(cx, |views, _| views.clear());
                        this.grid_render_counter
                            .update(cx, |counter, _| *counter = 0);
                    }
                }
                if let Some(all_tracks) = all_tracks {
                    this.all_tracks = all_tracks;
                    this.all_tracks_available = availability_flags(cx, &this.all_tracks);
                    this.all_available_paths =
                        available_track_paths(&this.all_tracks, &this.all_tracks_available);
                }
                // 在本轮整视图加载在途期间启动的散曲目排序重载才拥有散曲目列表：
                // 这里跳过陈旧快照，让它自己的世代守卫交付更新的那一份。
                if this.standalone_load_generation == standalone_generation
                    && let Some(standalone_tracks) = standalone_tracks
                {
                    this.set_standalone_tracks(standalone_tracks, cx);
                }
                // 在本轮整视图加载在途期间启动的已点赞重载才拥有已点赞列表：这里跳过
                // 陈旧快照，让它自己的世代守卫交付更新的那一份。
                if this.liked_load_generation == liked_generation
                    && let Some(liked_tracks) = liked_tracks
                {
                    this.set_liked_tracks(liked_tracks, cx);
                }

                cx.notify();
            });
        })
        .detach();
    }

    /// 在后台运行时上重载艺术家的已点赞曲目列表：每一次点赞/取消赞（`PlaylistUpdated`）
    /// 与已点赞排序变更过去都在 UI 线程上同步跑这条查询。内存里的 liked-ids 缓存这里
    /// 不够用——已点赞的顺序（发行顺序、最近添加）活在 SQL 里——所以查询本身必须移出线程。
    /// 世代守卫丢弃被更新一次重载取代的结果。
    fn reload_liked_tracks(&mut self, cx: &mut Context<Self>) {
        self.liked_load_generation = self.liked_load_generation.wrapping_add(1);
        let generation = self.liked_load_generation;
        let artist_id = self.artist_id;
        let sort = self.liked_sort;
        let pool = cx.global::<Pool>().0.clone();

        cx.spawn(async move |this, cx| {
            let liked_tracks = match meliora_core::RUNTIME
                .spawn(async move { db::list_liked_tracks_by_artist(&pool, artist_id, sort).await })
                .await
            {
                Ok(Ok(tracks)) => Some(tracks),
                Ok(Err(err)) => {
                    tracing::warn!(error = %err, "artist liked-tracks query failed");
                    None
                }
                Err(err) => {
                    tracing::warn!(error = ?err, "artist liked-tracks task failed");
                    None
                }
            };

            let _ = this.update(cx, |this, cx| {
                // 更新的一次重载已取代这一轮：本结果陈旧。
                if this.liked_load_generation != generation {
                    return;
                }
                // 查询失败保留旧列表（与 reload 的降级口径一致）。
                if let Some(liked_tracks) = liked_tracks {
                    this.set_liked_tracks(liked_tracks, cx);
                }
            });
        })
        .detach();
    }

    /// 在后台运行时上重载艺术家的散曲目列表：排序切换过去在 UI 线程上同步跑这条
    /// 查询。世代守卫丢弃被更新一次重载取代的结果（逐形照抄 `reload_liked_tracks`，
    /// 含 `reload` 内的对应防线——该竞态当前实测不可达：排序控件仅在散曲目列表
    /// 非空时渲染，而 `reload` 只在视图构造时调用一次、先于任何交互）。
    fn reload_standalone_tracks(&mut self, cx: &mut Context<Self>) {
        self.standalone_load_generation = self.standalone_load_generation.wrapping_add(1);
        let generation = self.standalone_load_generation;
        let artist_id = self.artist_id;
        let sort = self.standalone_sort;
        let pool = cx.global::<Pool>().0.clone();

        cx.spawn(async move |this, cx| {
            let standalone_tracks =
                match meliora_core::RUNTIME
                    .spawn(async move {
                        db::list_standalone_tracks_by_artist(&pool, artist_id, sort).await
                    })
                    .await
                {
                    Ok(Ok(tracks)) => Some(tracks),
                    Ok(Err(err)) => {
                        tracing::warn!(error = %err, "artist standalone-tracks query failed");
                        None
                    }
                    Err(err) => {
                        tracing::warn!(error = ?err, "artist standalone-tracks task failed");
                        None
                    }
                };

            let _ = this.update(cx, |this, cx| {
                // 更新的一次重载已取代这一轮：本结果陈旧。
                if this.standalone_load_generation != generation {
                    return;
                }
                // 查询失败保留旧列表（与 reload 的降级口径一致）。
                if let Some(standalone_tracks) = standalone_tracks {
                    this.set_standalone_tracks(standalone_tracks, cx);
                }
            });
        })
        .detach();
    }

    pub fn update_liked_sort(&mut self, sort_method: LikedTrackSortMethod, cx: &mut Context<Self>) {
        let current_descending = Self::is_descending(self.liked_sort);
        let next_sort = Self::apply_direction(Self::base_sort(sort_method), current_descending);

        if self.liked_sort == next_sort {
            return;
        }

        self.liked_sort = next_sort;
        self.sync_sort_with_model(cx);
        // 重排后的列表在运行时上加载（见 reload_liked_tracks）。
        self.reload_liked_tracks(cx);
    }

    fn set_liked_tracks(&mut self, liked_tracks: Arc<Vec<Track>>, cx: &mut Context<Self>) {
        self.liked_tracks = liked_tracks;
        self.liked_tracks_available = availability_flags(cx, &self.liked_tracks);
        self.liked_available_paths =
            available_track_paths(&self.liked_tracks, &self.liked_tracks_available);
        self.liked_views.update(cx, |views, _| views.clear());
        self.liked_render_counter
            .update(cx, |counter, _| *counter = 0);

        cx.notify();
    }

    fn toggle_liked_sort_order(&mut self, cx: &mut Context<Self>) {
        self.liked_sort = Self::toggled_sort(self.liked_sort);
        self.sync_sort_with_model(cx);
        self.reload_liked_tracks(cx);
    }

    fn update_standalone_sort(
        &mut self,
        sort_method: LikedTrackSortMethod,
        cx: &mut Context<Self>,
    ) {
        let current_descending = Self::is_descending(self.standalone_sort);
        let next_sort = Self::apply_direction(Self::base_sort(sort_method), current_descending);

        if self.standalone_sort == next_sort {
            return;
        }

        self.standalone_sort = next_sort;
        // 散曲目排序是视图局部状态（初始 ReleaseOrder，不与全局排序模型同步）；
        // 重排后的列表在运行时上加载（见 reload_standalone_tracks）。
        self.reload_standalone_tracks(cx);
    }

    fn set_standalone_tracks(
        &mut self,
        standalone_tracks: Arc<Vec<Track>>,
        cx: &mut Context<Self>,
    ) {
        self.standalone_tracks = standalone_tracks;
        self.standalone_tracks_available = availability_flags(cx, &self.standalone_tracks);
        self.standalone_available_paths =
            available_track_paths(&self.standalone_tracks, &self.standalone_tracks_available);
        self.standalone_views.update(cx, |views, _| views.clear());
        self.standalone_render_counter
            .update(cx, |counter, _| *counter = 0);

        cx.notify();
    }

    fn toggle_standalone_sort_order(&mut self, cx: &mut Context<Self>) {
        self.standalone_sort = Self::toggled_sort(self.standalone_sort);
        self.reload_standalone_tracks(cx);
    }

    fn base_sort(sort_method: LikedTrackSortMethod) -> LikedTrackSortMethod {
        match sort_method {
            LikedTrackSortMethod::TitleAsc | LikedTrackSortMethod::TitleDesc => {
                LikedTrackSortMethod::TitleAsc
            }
            LikedTrackSortMethod::ReleaseOrder | LikedTrackSortMethod::ReleaseOrderDesc => {
                LikedTrackSortMethod::ReleaseOrder
            }
            LikedTrackSortMethod::RecentlyAdded | LikedTrackSortMethod::RecentlyAddedAsc => {
                LikedTrackSortMethod::RecentlyAdded
            }
        }
    }

    fn apply_direction(
        base_sort_method: LikedTrackSortMethod,
        descending: bool,
    ) -> LikedTrackSortMethod {
        match base_sort_method {
            LikedTrackSortMethod::TitleAsc | LikedTrackSortMethod::TitleDesc => {
                if descending {
                    LikedTrackSortMethod::TitleDesc
                } else {
                    LikedTrackSortMethod::TitleAsc
                }
            }
            LikedTrackSortMethod::ReleaseOrder | LikedTrackSortMethod::ReleaseOrderDesc => {
                if descending {
                    LikedTrackSortMethod::ReleaseOrderDesc
                } else {
                    LikedTrackSortMethod::ReleaseOrder
                }
            }
            LikedTrackSortMethod::RecentlyAdded | LikedTrackSortMethod::RecentlyAddedAsc => {
                if descending {
                    LikedTrackSortMethod::RecentlyAdded
                } else {
                    LikedTrackSortMethod::RecentlyAddedAsc
                }
            }
        }
    }

    fn is_descending(sort_method: LikedTrackSortMethod) -> bool {
        matches!(
            sort_method,
            LikedTrackSortMethod::TitleDesc
                | LikedTrackSortMethod::ReleaseOrderDesc
                | LikedTrackSortMethod::RecentlyAdded
        )
    }

    fn toggled_sort(sort_method: LikedTrackSortMethod) -> LikedTrackSortMethod {
        match sort_method {
            LikedTrackSortMethod::TitleAsc => LikedTrackSortMethod::TitleDesc,
            LikedTrackSortMethod::TitleDesc => LikedTrackSortMethod::TitleAsc,
            LikedTrackSortMethod::ReleaseOrder => LikedTrackSortMethod::ReleaseOrderDesc,
            LikedTrackSortMethod::ReleaseOrderDesc => LikedTrackSortMethod::ReleaseOrder,
            LikedTrackSortMethod::RecentlyAdded => LikedTrackSortMethod::RecentlyAddedAsc,
            LikedTrackSortMethod::RecentlyAddedAsc => LikedTrackSortMethod::RecentlyAdded,
        }
    }

    fn sync_sort_with_model(&self, cx: &mut Context<Self>) {
        let liked_tracks_sort_method = cx.global::<Models>().liked_tracks_sort_method.clone();
        liked_tracks_sort_method.update(cx, |value, _| *value = self.liked_sort);
    }
}

impl Render for ArtistDetailView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<Theme>();
        let entity = cx.entity();
        let standalone_entity = entity.clone();
        let liked_list_entity = entity.clone();
        let standalone_list_entity = entity.clone();

        let scroll_handle = self.scroll_handle.clone();
        let settings = cx
            .global::<meliora_settings::SettingsGlobal>()
            .model
            .read(cx);
        let full_width = settings.interface.effective_full_width();
        let two_column = settings.interface.two_column_library;
        let grid_min_item_width = meliora_settings::interface::clamp_grid_min_item_width(
            settings.interface.grid_min_item_width,
        );

        let album_count = self.album_ids.len();
        let album_ids = self.album_ids.clone();
        // 专辑网格的两种形态（见 ALBUM_GRID_MAX_INLINE_ITEMS）：条目少时自然
        // 高度随页面滚动；超过阈值后有界高度 + 自身滚动句柄。高度估算用与
        // uniform_grid 同一套常量，避免两边漂移。
        let album_grid_bounded = album_count > ALBUM_GRID_MAX_INLINE_ITEMS;
        let album_grid_height =
            px(ALBUM_GRID_MAX_VISIBLE_ROWS as f32
                * (grid_min_item_width + DEFAULT_ITEM_EXTRA_HEIGHT));
        let album_grid_scroll_handle = self.album_scroll_handle.clone();
        let grid_views_model = self.grid_views.clone();
        let grid_render_counter = self.grid_render_counter.clone();
        // 网格逐单元回调里只在**本帧第一个单元**做 prune（`ui/components/table.rs`
        // 与 `palette/finder.rs` 的 `render` 里同一修法）：uniform_grid 的闭包按单元逐个调用，无 range 可算 center，
        // 所以用门控；逐单元 prune 是 O(可见单元×缓存键数) 的键迭代。
        let prune_gate = std::cell::Cell::new(false);
        let nav_model = self.nav_model.clone();

        let is_playing =
            cx.global::<PlaybackInfo>().playback_state.read(cx) == &PlaybackState::Playing;

        // 当前曲目的路径只借一次并规范化：下面三次归属判断都是 O(1) 集合查找，
        // 无前缀路径直接借用，避免每帧为当前曲目分配一个 PathBuf。
        let (current_track_in_artist, current_track_in_liked, current_track_in_standalone) = {
            let current_track = cx.global::<PlaybackInfo>().current_track.read(cx);
            let current_path = current_track
                .as_ref()
                .map(|current| normalize_path(current.get_path()));
            (
                contains_current_track(&self.all_available_paths, current_path.as_deref()),
                contains_current_track(&self.liked_available_paths, current_path.as_deref()),
                contains_current_track(&self.standalone_available_paths, current_path.as_deref()),
            )
        };
        let has_available_artist_tracks = self.all_tracks_available.iter().any(|&a| a);
        let has_available_liked_tracks = self.liked_tracks_available.iter().any(|&a| a);
        let has_available_standalone_tracks = self.standalone_tracks_available.iter().any(|&a| a);

        let liked_track_header =
            if !self.liked_tracks.is_empty() {
                Some(
                    div()
                        .border_t_1()
                        .border_color(theme.border_color)
                        .px(px(18.0))
                        .pt(px(10.0))
                        .pb(px(5.0))
                        .flex()
                        .flex_col()
                        .gap(px(10.0))
                        .child(
                            div()
                                .font_weight(FontWeight::BOLD)
                                .text_size(px(18.0))
                                .my_auto()
                                .child(tr!("ARTIST_LIKED_TRACKS", "Liked Tracks")),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .justify_between()
                                .pb(px(13.0))
                                .child(playback_controls(
                                    "artist-liked",
                                    has_available_liked_tracks,
                                    current_track_in_liked,
                                    is_playing,
                                    {
                                        let liked_tracks = self.liked_tracks.clone();
                                        move |_cx| queue_items_from_tracks(&liked_tracks)
                                    },
                                ))
                                .child(
                                    div()
                                        .flex()
                                        .gap(SPACE_MD)
                                        .items_stretch()
                                        .child(
                                            button()
                                                .id("artist-liked-sort-direction-button")
                                                .size(ButtonSize::Large)
                                                .on_click(cx.listener(
                                                    |this: &mut ArtistDetailView, _, _, cx| {
                                                        this.toggle_liked_sort_order(cx);
                                                    },
                                                ))
                                                .child(
                                                    icon(if Self::is_descending(self.liked_sort) {
                                                        SORT_DESCENDING
                                                    } else {
                                                        SORT_ASCENDING
                                                    })
                                                    .text_color(theme.text_secondary)
                                                    .size(ICON_MD),
                                                )
                                                .tooltip(if Self::is_descending(self.liked_sort) {
                                                    build_tooltip(tr!(
                                                        "SORT_ASCENDING",
                                                        "Sort Ascending"
                                                    ))
                                                } else {
                                                    build_tooltip(tr!(
                                                        "SORT_DESCENDING",
                                                        "Sort Descending"
                                                    ))
                                                }),
                                        )
                                        .child(
                                            dropdown::<LikedTrackSortMethod>(
                                                "artist-liked-sort-dropdown",
                                            )
                                            .option(
                                                LikedTrackSortMethod::RecentlyAdded,
                                                tr!("SORT_RECENTLY_ADDED", "Recently Added"),
                                            )
                                            .option(
                                                LikedTrackSortMethod::TitleAsc,
                                                tr!("SORT_TITLE", "Title"),
                                            )
                                            .option(
                                                LikedTrackSortMethod::ReleaseOrder,
                                                tr!("SORT_RELEASE_ORDER", "Release Order"),
                                            )
                                            .selected(Self::base_sort(self.liked_sort))
                                            .w(px(200.0))
                                            .on_change(move |sort_method, _, cx| {
                                                entity.update(cx, |this, cx| {
                                                    this.update_liked_sort(*sort_method, cx);
                                                });
                                            }),
                                        ),
                                ),
                        ),
                )
            } else {
                None
            };

        let standalone_track_header = if !self.standalone_tracks.is_empty() {
            Some(
                div()
                    .border_t_1()
                    .border_color(theme.border_color)
                    .px(px(18.0))
                    .pt(px(10.0))
                    .pb(px(5.0))
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(
                        div()
                            .font_weight(FontWeight::BOLD)
                            .text_size(px(18.0))
                            .my_auto()
                            .child(tr!("TRACKS")),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_between()
                            .pb(px(13.0))
                            .child(playback_controls(
                                "artist-standalone",
                                has_available_standalone_tracks,
                                current_track_in_standalone,
                                is_playing,
                                {
                                    let standalone_tracks = self.standalone_tracks.clone();
                                    move |_cx| queue_items_from_tracks(&standalone_tracks)
                                },
                            ))
                            .child(
                                div()
                                    .flex()
                                    .gap(SPACE_MD)
                                    .items_stretch()
                                    .child(
                                        button()
                                            .id("artist-standalone-sort-direction-button")
                                            .size(ButtonSize::Large)
                                            .on_click(cx.listener(
                                                |this: &mut ArtistDetailView, _, _, cx| {
                                                    this.toggle_standalone_sort_order(cx);
                                                },
                                            ))
                                            .child(
                                                icon(
                                                    if Self::is_descending(self.standalone_sort) {
                                                        SORT_DESCENDING
                                                    } else {
                                                        SORT_ASCENDING
                                                    },
                                                )
                                                .text_color(theme.text_secondary)
                                                .size(ICON_MD),
                                            )
                                            .tooltip(
                                                if Self::is_descending(self.standalone_sort) {
                                                    build_tooltip(tr!("SORT_ASCENDING"))
                                                } else {
                                                    build_tooltip(tr!("SORT_DESCENDING"))
                                                },
                                            ),
                                    )
                                    .child(
                                        dropdown::<LikedTrackSortMethod>(
                                            "artist-standalone-sort-dropdown",
                                        )
                                        .option(
                                            LikedTrackSortMethod::RecentlyAdded,
                                            tr!("SORT_RECENTLY_ADDED"),
                                        )
                                        .option(LikedTrackSortMethod::TitleAsc, tr!("SORT_TITLE"))
                                        .option(
                                            LikedTrackSortMethod::ReleaseOrder,
                                            tr!("SORT_RELEASE_ORDER"),
                                        )
                                        .selected(Self::base_sort(self.standalone_sort))
                                        .w(px(200.0))
                                        .on_change(
                                            move |sort_method, _, cx| {
                                                standalone_entity.update(cx, |this, cx| {
                                                    this.update_standalone_sort(*sort_method, cx);
                                                });
                                            },
                                        ),
                                    ),
                            ),
                    ),
            )
        } else {
            None
        };

        // 虚拟化的曲目列表：高度设了上限，且行视图按可见窗口懒建 + 修剪，
        // 避免合辑/高产艺人打开时一次性创建上千个 TrackItem 实体。
        let liked_row_count = self.liked_tracks.len();
        let liked_list_height =
            px(TRACK_ROW_HEIGHT * liked_row_count.min(MAX_VISIBLE_TRACK_ROWS) as f32);
        let liked_scroll_handle = self.liked_scroll_handle.clone();

        let standalone_row_count = self.standalone_tracks.len();
        let standalone_list_height =
            px(TRACK_ROW_HEIGHT * standalone_row_count.min(MAX_VISIBLE_TRACK_ROWS) as f32);
        let standalone_scroll_handle = self.standalone_scroll_handle.clone();

        div()
            .flex()
            .flex_col()
            .w_full()
            .max_h_full()
            .relative()
            .overflow_hidden()
            .when(!full_width, capped_table_width)
            .child(
                div()
                    .flex()
                    .w_full()
                    .max_h_full()
                    .relative()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("artist-detail-view")
                            .overflow_y_scroll()
                            .track_scroll(&scroll_handle)
                            .pb(px(18.0))
                            .w_full()
                            .flex_shrink(1.0)
                            .overflow_x_hidden()
                            .child(
                                div()
                                    .pt(px(48.0))
                                    .pb(px(20.0))
                                    .px(px(22.0))
                                    .w_full()
                                    .relative()
                                    .rounded_b(px(theme.radius_lg))
                                    .bg(linear_gradient(
                                        180.0,
                                        linear_color_stop(
                                            Rgba::new(
                                                theme.button_primary.red,
                                                theme.button_primary.green,
                                                theme.button_primary.blue,
                                                0.12,
                                            ),
                                            0.0,
                                        ),
                                        linear_color_stop(Rgba::new(0.0, 0.0, 0.0, 0.0), 1.0),
                                    ))
                                    .when(two_column, |this| {
                                        this.child(detail_close_button("artist_detail_close"))
                                    })
                                    .child(
                                        div()
                                            .font_weight(FontWeight::EXTRA_BOLD)
                                            .text_size(rems(2.6))
                                            .line_height(rems(2.85))
                                            .text_color(theme.text)
                                            .overflow_x_hidden()
                                            .pb(px(10.0))
                                            .w_full()
                                            .text_ellipsis()
                                            .when_some(self.artist_name.clone(), |this, name| {
                                                this.child(name)
                                            }),
                                    )
                                    .when(!self.all_tracks.is_empty(), |this| {
                                        this.child(div().pb(SPACE_SM).child(playback_controls(
                                            "artist",
                                            has_available_artist_tracks,
                                            current_track_in_artist,
                                            is_playing,
                                            {
                                                let all_tracks = self.all_tracks.clone();
                                                move |_cx| queue_items_from_tracks(&all_tracks)
                                            },
                                        )))
                                    }),
                            )
                            .when(album_count > 0, |this| {
                                let handler: Option<Rc<GridHandler>> =
                                    Some(Rc::new(move |cx, id| {
                                        nav_model.update(cx, |_, cx| {
                                            cx.emit(ViewSwitchMessage::Release(id.0 as i64, None));
                                        });
                                    }));

                                this.child(
                                    div()
                                        .border_t_1()
                                        .border_color(theme.border_color)
                                        .px(px(18.0))
                                        .pt(px(10.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_size(px(18.0))
                                        .child(tr!("ARTIST_ALBUMS", "Albums")),
                                )
                                .child({
                                    // 单元渲染闭包：自然高度与有界滚动两种形态共用一份，
                                    // 故先 hoist 成局部绑定（分支各自 move 它，互斥分支
                                    // 编译期不会构成双重 move）。
                                    let render_album_tile = move |idx: usize,
                                                                _: &mut Window,
                                                                cx: &mut App|
                                                                 -> AnyElement {
                                        if prune_gate.replace(true) {
                                            grid_render_counter.update(cx, |m, _| *m = idx);
                                        } else {
                                            prune_views(
                                                &grid_views_model,
                                                &grid_render_counter,
                                                idx,
                                                cx,
                                            );
                                        }

                                        // `create_or_retrieve_view` 的可失败等价物：
                                        // 专辑可能在 list_albums_by_artist 与本帧之间
                                        // 消失（清理轮删了它，或其查询失败），而这里的
                                        // 旧 `.unwrap` 曾在陈旧的 album_ids 快照上把
                                        // 整个 app panic 掉。
                                        let cached_view =
                                            grid_views_model.read(cx).get(&idx).cloned();

                                        match cached_view {
                                            Some(view) => div()
                                                .size_full()
                                                .child(view)
                                                .into_any_element(),
                                            None => {
                                                let item_id = album_ids[idx].clone();
                                                match GridItem::<Album, AlbumColumn>::new(
                                                    cx,
                                                    item_id,
                                                    handler.clone(),
                                                    AlbumContextMenuContext {
                                                        show_go_to_artist: false,
                                                    },
                                                    GridContext::Standalone,
                                                ) {
                                                    Some(view) => {
                                                        grid_views_model.update(cx, |m, _| {
                                                            m.insert(idx, view.clone());
                                                        });
                                                        div()
                                                            .size_full()
                                                            .child(view)
                                                            .into_any_element()
                                                    }
                                                    // 专辑已消失：本帧渲染一个空白格；
                                                    // 已在途的那次 reload 会替换掉
                                                    // 陈旧快照。
                                                    None => div().into_any_element(),
                                                }
                                            }
                                        }
                                    };

                                    let base = div().px(px(10.0)).pt(px(2.0)).pb(px(10.0)).w_full();
                                    if album_grid_bounded {
                                        // 有界形态：容器限高，网格填满容器并内部滚动
                                        // （非 auto_height 模式按 relative(1.) + flex_grow
                                        // 撑满父高，故高度由外层容器决定），滚动条与
                                        // 主库网格同一摆法（relative 容器内的浮层）。
                                        base.relative()
                                            .h(album_grid_height)
                                            .child(
                                                uniform_grid(
                                                    "artist-albums-grid",
                                                    album_count,
                                                    Some(album_grid_scroll_handle.clone()),
                                                    render_album_tile,
                                                )
                                                .min_item_width(px(grid_min_item_width))
                                                .gap(px(0.0)),
                                            )
                                            .child(
                                                floating_scrollbar(
                                                    "artist-albums-grid-scrollbar",
                                                    album_grid_scroll_handle,
                                                )
                                                .right(px(4.0)),
                                            )
                                    } else {
                                        base.child(
                                            uniform_grid(
                                                "artist-albums-grid",
                                                album_count,
                                                None::<UniformListScrollHandle>,
                                                render_album_tile,
                                            )
                                            .min_item_width(px(grid_min_item_width))
                                            .gap(px(0.0))
                                            .auto_height(),
                                        )
                                    }
                                })
                            })
                            .when_some(liked_track_header, move |this, header| {
                                this.child(header).child(
                                    div()
                                        .w_full()
                                        .border_t_1()
                                        .border_color(theme.border_color)
                                        // 用有界 LRU 而非全量保留：已点赞列表可能挂着数百张行封面，
                                        // 128×72px 缩略图（~3 MB）仍足以覆盖视口加滚动邻域且不必重解码
                                        .image_cache(meliora_cache(
                                            "artist_liked_tracks_cache",
                                            128,
                                        ))
                                        .child(
                                            uniform_list(
                                                "artist-liked-tracks",
                                                liked_row_count,
                                                move |range, _, cx| {
                                                    let (tracks, artist_name, views, counter) = {
                                                        let view = liked_list_entity.read(cx);
                                                        (
                                                            view.liked_tracks.clone(),
                                                            view.artist_name.clone(),
                                                            view.liked_views.clone(),
                                                            view.liked_render_counter.clone(),
                                                        )
                                                    };
                                                    let center = range.start + range.len() / 2;
                                                    // `0..1` 是 uniform_list 的模板测量，不是可见窗口；
                                                    // 按它 prune 会把 render_counter 钉在 0，后续下方行永不驱逐。
                                                    if !is_uniform_list_template(&range) {
                                                        prune_views(&views, &counter, center, cx);
                                                    }
                                                    range
                                                        .map(|idx| {
                                                            let item = create_or_retrieve_view(
                                                                &views,
                                                                idx,
                                                                |cx| {
                                                                    make_track_item(
                                                                        cx,
                                                                        &tracks,
                                                                        idx,
                                                                        artist_name.as_ref(),
                                                                    )
                                                                },
                                                                cx,
                                                            );
                                                            div()
                                                                .h(px(TRACK_ROW_HEIGHT))
                                                                .child(item)
                                                        })
                                                        .collect()
                                                },
                                            )
                                            .h(liked_list_height)
                                            .w_full()
                                            .track_scroll(&liked_scroll_handle),
                                        ),
                                )
                            })
                            .when_some(standalone_track_header, move |this, header| {
                                this.child(header).child(
                                    div()
                                        .w_full()
                                        .border_t_1()
                                        .border_color(theme.border_color)
                                        .image_cache(meliora_cache(
                                            "artist_standalone_tracks_cache",
                                            128,
                                        ))
                                        .child(
                                            uniform_list(
                                                "artist-standalone-tracks",
                                                standalone_row_count,
                                                move |range, _, cx| {
                                                    let (tracks, artist_name, views, counter) = {
                                                        let view = standalone_list_entity.read(cx);
                                                        (
                                                            view.standalone_tracks.clone(),
                                                            view.artist_name.clone(),
                                                            view.standalone_views.clone(),
                                                            view.standalone_render_counter.clone(),
                                                        )
                                                    };
                                                    let center = range.start + range.len() / 2;
                                                    // 同上：跳过 uniform_list 的 0..1 模板测量。
                                                    if !is_uniform_list_template(&range) {
                                                        prune_views(&views, &counter, center, cx);
                                                    }
                                                    range
                                                        .map(|idx| {
                                                            let item = create_or_retrieve_view(
                                                                &views,
                                                                idx,
                                                                |cx| {
                                                                    make_track_item(
                                                                        cx,
                                                                        &tracks,
                                                                        idx,
                                                                        artist_name.as_ref(),
                                                                    )
                                                                },
                                                                cx,
                                                            );
                                                            div()
                                                                .h(px(TRACK_ROW_HEIGHT))
                                                                .child(item)
                                                        })
                                                        .collect()
                                                },
                                            )
                                            .h(standalone_list_height)
                                            .w_full()
                                            .track_scroll(&standalone_scroll_handle),
                                        ),
                                )
                            }),
                    )
                    .child(
                        floating_scrollbar("artist_detail_scrollbar", scroll_handle).right(px(4.0)),
                    ),
            )
    }
}
