//! 库页壳：左侧 `Resizable` 分区（宽度持久化，`DEFAULT_SPLIT_FRACTION`）+ 右侧按
//! `NavigationHistory` 切视图；`LibraryView` 枚举是全部可导航视图的闭合集合。
//!
//! 导航判等与分区分派分两处（`navigation_view_matches` / `library_section_from_history`），
//! 新增视图两处都要加——漏一处会表现为“点了没反应”或“侧栏高亮错”。每个视图的滚动位置在
//! `ScrollStateStorage` 里按视图键保存，切走再回来能复位；切换时 `save_scroll_state` 先快照
//! 再换实体。在线账号代纪 `KugouAccountEpoch` 就定义在本文件（登录/登出/换号递增），
//! kugou 视图 observe 它重载——定义放这里的缘由是它同时要能清本仓的缓存与主窗视图。
use rustc_hash::FxHashMap;
use std::{path::PathBuf, time::Duration};

use album_view::AlbumView;
use artist_detail_view::ArtistDetailView;
use artist_view::ArtistView;
use cntp_i18n::tr;
use files_view::FilesView;
use gpui::{prelude::FluentBuilder, *};
use release_view::ReleaseView;
use tracing::debug;
use track_view::TrackView;

use super::models::Models;
use crate::ui::storage::DEFAULT_SPLIT_FRACTION;
use crate::ui::{
    command_palette::{CommandCategory, CommandManager, CommandSpec},
    components::{
        resizable::{ResizeEdge, resizable},
        table::table_data::capped_table_width,
    },
    library::{
        playlist_view::{Import, PlaylistView},
        update_playlist::UpdatePlaylist,
    },
    library_access::LibraryAccess,
    util::two_column_enabled,
};
use meliora_library::scan::ScanEvent;

#[derive(Clone, Default)]
struct ScrollStateStorage {
    /// 滚动记忆按导航消息键存（上游 e15e8ba 的 FxHashMap 方案）：详情页是
    /// 「页面实例」粒度，四个固定字段装不下，哈希键天然覆盖任意多的专辑/
    /// 歌手/歌单。存取两侧都是原始 offset 值的原样往返（不做符号归一）。
    scroll_offsets: FxHashMap<ViewSwitchMessage, f32>,
    files_expanded: Vec<PathBuf>,
}

/// 滚动记忆的键：详情页把「跳转到曲目」的 target 分量抹掉，让同一详情页的
/// 不同入口（点封面进、点曲目跳进）共享一份滚动位置。
fn scroll_storage_key(message: &ViewSwitchMessage) -> ViewSwitchMessage {
    match message {
        ViewSwitchMessage::Release(id, _) => ViewSwitchMessage::Release(*id, None),
        other => *other,
    }
}

pub mod add_to_playlist;
mod album_view;
mod artist_detail_view;
mod artist_view;
pub mod collection_summary;
pub mod context_menus;
pub mod files_view;
#[cfg(feature = "kugou")]
mod kugou_playlists;
#[cfg(feature = "kugou")]
mod kugou_ranks;

/// 账号身份变了（登录/登出或换了一个账号）：丢掉所有以登录用户为键的会话缓存。
#[cfg(feature = "kugou")]
pub(crate) fn invalidate_online_account_caches(cx: &mut App) {
    kugou_playlists::invalidate_cached_playlists();
    kugou_ranks::invalidate_cached_recommend();
    // 喜欢缓存（星标 + unlike 用的 fileid）同属账号键：登录成功（on_login）与登出
    // 都经本函数，换号后旧账号的喜欢状态不再点亮星标、不再误删旧账号列表。
    meliora_core::online_sources::kugou::invalidate_liked_cache();
    // 直链缓存同理：条目是旧账号会话签发的签名 URL，换号后若命中会 403/无声。
    // 清空后新账号的首次播放会重新取自己的 URL（30min TTL 内也不会复用旧凭据）。
    meliora_core::online_sources::kugou::invalidate_stream_url_cache();
    // 代际信号递增：挂载中的在线歌单/榜单/发现页视图 observe 它按新登录态
    // 重建展示数据——设置是独立窗口，主窗的 kugou 页在换号期间仍挂载，
    // 只清缓存不发事件会让它滞留旧账号的歌单、榜单与星标。
    let next = if cx.has_global::<KugouAccountEpoch>() {
        cx.global::<KugouAccountEpoch>().0 + 1
    } else {
        1
    };
    cx.set_global(KugouAccountEpoch(next));
}

/// 在线账号代际：登录/登出/换号递增。kugou 视图 observe 它触发重载。
#[cfg(feature = "kugou")]
#[derive(Clone, Copy, Default)]
pub(crate) struct KugouAccountEpoch(pub(crate) u64);

#[cfg(feature = "kugou")]
impl gpui::Global for KugouAccountEpoch {}
#[cfg(feature = "kugou")]
mod kugou_view_common;
pub mod missing_folder_dialog;
pub mod playlist_view;
mod release_view;
pub mod sidebar;
mod table_shell;
mod table_view_header;
pub mod track_item;
mod track_view;
mod update_playlist;
pub mod view_header;

actions!(library, [NavigateBack, NavigateForward, EscapeBack]);

pub use meliora_ui_core::navigation::{NavigationHistory, ViewSwitchMessage};

/// 钉在详情视图宿主（专辑/发行版）上的绝对定位关闭按钮。
pub fn detail_close_button(id: impl Into<ElementId>) -> impl IntoElement {
    crate::ui::components::nav_button::nav_button(id, crate::ui::components::icons::CROSS)
        .absolute()
        .top(px(12.0))
        .right(px(18.0))
        .on_click(|_, window, cx| {
            window.dispatch_action(Box::new(EscapeBack), cx);
        })
        .tooltip(crate::ui::components::tooltip::build_tooltip(tr!(
            "CLOSE_RELEASE_DETAIL",
            "Close"
        )))
}

/// 跟踪用户当前所处的顶层分区，好让依赖上下文的动作（比如「向上」）行为正确。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LibrarySection {
    Albums,
    Artists,
    Tracks,
    Files,
    Playlists,
}

impl LibrarySection {
    /// 从导航消息推出所属分区。对有歧义的消息（例如 `Release`）返回 `None`，
    /// 让它们保持当前分区。
    fn from_message(msg: &ViewSwitchMessage) -> Option<Self> {
        match msg {
            ViewSwitchMessage::Albums => Some(Self::Albums),
            ViewSwitchMessage::Tracks => Some(Self::Tracks),
            ViewSwitchMessage::Artists | ViewSwitchMessage::Artist(_) => Some(Self::Artists),
            ViewSwitchMessage::Files => Some(Self::Files),
            ViewSwitchMessage::Playlist(_) => Some(Self::Playlists),
            // Release 可能出现在 Albums 或 Artists 下——保持当前分区。
            ViewSwitchMessage::Release(_, _) => None,
            // 酷狗页面不属于本地库分区——保持当前分区。
            #[cfg(feature = "kugou")]
            ViewSwitchMessage::KugouPlaylists | ViewSwitchMessage::KugouRanks => None,
            ViewSwitchMessage::Back | ViewSwitchMessage::Forward | ViewSwitchMessage::Refresh => {
                None
            }
        }
    }
}

#[derive(Clone)]
enum LibraryView {
    Album(Entity<AlbumView>),
    Tracks(Entity<TrackView>),
    Release(Entity<ReleaseView>),
    Playlist(Entity<PlaylistView>),
    Artists(Entity<ArtistView>),
    ArtistDetail(Entity<ArtistDetailView>),
    Files(Entity<FilesView>),
    #[cfg(feature = "kugou")]
    KugouPlaylists(Entity<kugou_playlists::KugouPlaylistsView>),
    #[cfg(feature = "kugou")]
    KugouRanks(Entity<kugou_ranks::KugouRanksView>),
}

impl LibraryView {
    fn split_key(&self) -> &'static str {
        match self {
            LibraryView::Album(_) => "albums",
            LibraryView::Tracks(_) => "tracks",
            LibraryView::Artists(_) => "artists",
            LibraryView::Playlist(_) => "playlist",
            LibraryView::Release(_) => "albums",
            LibraryView::ArtistDetail(_) => "artists",
            LibraryView::Files(_) => "files",
            #[cfg(feature = "kugou")]
            LibraryView::KugouPlaylists(_) => "albums",
            #[cfg(feature = "kugou")]
            LibraryView::KugouRanks(_) => "albums",
        }
    }
}

pub struct Library {
    view: LibraryView,
    left_view: Option<LibraryView>,
    right_view: Option<LibraryView>,
    section: LibrarySection,
    update_playlist: Entity<UpdatePlaylist>,
    focus_handle: FocusHandle,
    scroll_state: ScrollStateStorage,
    reclaim_focus: bool,
    _focus_lost_sub: Option<Subscription>,
}

/// 视图切换消息是否与当前库视图同页——导航历史"同页不记"判据的另一半。
/// B4d 起 NavigationHistory 迁 ui-core，但 `LibraryView` 是 bin 类型（孤儿规则），
/// 此判据留在 bin 作为自由函数（原 ViewSwitchMessage 固有方法）。
fn navigation_view_matches(msg: &ViewSwitchMessage, lv: &LibraryView, cx: &App) -> bool {
    if matches!(
        (lv, msg),
        (LibraryView::Album(_), ViewSwitchMessage::Albums)
            | (LibraryView::Tracks(_), ViewSwitchMessage::Tracks)
            // ArtistDetail：不缓存——不加额外存储就无法验证 id 是否仍然匹配
            | (LibraryView::Artists(_), ViewSwitchMessage::Artists)
            | (LibraryView::Files(_), ViewSwitchMessage::Files)
    ) {
        return true;
    }

    #[cfg(feature = "kugou")]
    if matches!(
        (lv, msg),
        (
            LibraryView::KugouPlaylists(_),
            ViewSwitchMessage::KugouPlaylists
        ) | (LibraryView::KugouRanks(_), ViewSwitchMessage::KugouRanks)
    ) {
        return true;
    }

    // 歌单可以验证 id，不必像 ArtistDetail 那样每次重建左栏。
    if let LibraryView::Playlist(view) = lv {
        return view.read(cx).scroll_storage_key() == *msg;
    }

    false
}

fn make_view(
    message: &ViewSwitchMessage,
    cx: &mut App,
    model: &Entity<NavigationHistory>,
    scroll_state: &ScrollStateStorage,
) -> LibraryView {
    // 每个页面实例（新导航、前进/后退/刷新、启动）都会在用户导航频率上经过这里；
    // 在此采样内存，可以把周期探针解释不了的那部分浏览驱动阶跃归因出来。
    crate::log_mem_event(&format!("library view: {message:?}"));

    match message {
        ViewSwitchMessage::Albums => LibraryView::Album(AlbumView::new(
            cx,
            model.clone(),
            scroll_state
                .scroll_offsets
                .get(&scroll_storage_key(message))
                .copied(),
        )),
        ViewSwitchMessage::Tracks => LibraryView::Tracks(TrackView::new(
            cx,
            scroll_state
                .scroll_offsets
                .get(&scroll_storage_key(message))
                .copied(),
        )),
        ViewSwitchMessage::Artists => LibraryView::Artists(ArtistView::new(
            cx,
            model.clone(),
            scroll_state
                .scroll_offsets
                .get(&scroll_storage_key(message))
                .copied(),
        )),
        ViewSwitchMessage::Files => LibraryView::Files(FilesView::new(
            cx,
            scroll_state.files_expanded.clone(),
            scroll_state
                .scroll_offsets
                .get(&scroll_storage_key(message))
                .copied(),
        )),
        ViewSwitchMessage::Release(id, target_track_id) => LibraryView::Release(ReleaseView::new(
            cx,
            *id,
            *target_track_id,
            scroll_state
                .scroll_offsets
                .get(&scroll_storage_key(message))
                .copied(),
        )),
        ViewSwitchMessage::Artist(id) => LibraryView::ArtistDetail(ArtistDetailView::new(
            cx,
            *id,
            model.clone(),
            scroll_state
                .scroll_offsets
                .get(&scroll_storage_key(message))
                .copied(),
        )),
        ViewSwitchMessage::Playlist(id) => LibraryView::Playlist(PlaylistView::new(
            cx,
            *id,
            scroll_state
                .scroll_offsets
                .get(&scroll_storage_key(message))
                .copied(),
        )),
        #[cfg(feature = "kugou")]
        ViewSwitchMessage::KugouPlaylists => {
            LibraryView::KugouPlaylists(kugou_playlists::KugouPlaylistsView::new(cx))
        }
        #[cfg(feature = "kugou")]
        ViewSwitchMessage::KugouRanks => {
            LibraryView::KugouRanks(kugou_ranks::KugouRanksView::new(cx))
        }
        ViewSwitchMessage::Back => panic!("improper use of make_view (cannot make Back)"),
        ViewSwitchMessage::Forward => panic!("improper use of make_view (cannot make Forward)"),
        ViewSwitchMessage::Refresh => panic!("improper use of make_view (cannot make Refresh)"),
    }
}

/// 在共享历史实体上走一步历史（`go_back`/`go_forward`）并返回目的地
/// （光标能移动的话）。
fn step_history(
    history: &Entity<NavigationHistory>,
    cx: &mut App,
    step: fn(&mut NavigationHistory) -> Option<ViewSwitchMessage>,
) -> Option<ViewSwitchMessage> {
    history.update(cx, |history, cx| {
        let destination = step(history);
        cx.notify();
        destination
    })
}

fn library_section_from_history(history: &NavigationHistory) -> LibrarySection {
    LibrarySection::from_message(&history.current())
        .or_else(|| {
            history
                .last_matching(ViewSwitchMessage::is_key_page)
                .and_then(|message| LibrarySection::from_message(&message))
        })
        .unwrap_or(LibrarySection::Albums)
}

impl Library {
    /// 把即将离开的视图的滚动位置（外加文件视图的展开集合）快照进 `scroll_state`，
    /// 这样重建出来的视图能恢复读者读到的位置。
    fn save_scroll_state(view: &LibraryView, scroll_state: &mut ScrollStateStorage, cx: &App) {
        let (key, offset): (ViewSwitchMessage, Option<f32>) = match view {
            LibraryView::Album(v) => (
                ViewSwitchMessage::Albums,
                Some(v.read(cx).get_scroll_offset(cx)),
            ),
            LibraryView::Tracks(v) => (
                ViewSwitchMessage::Tracks,
                Some(v.read(cx).get_scroll_offset(cx)),
            ),
            LibraryView::Artists(v) => (
                ViewSwitchMessage::Artists,
                Some(v.read(cx).get_scroll_offset(cx)),
            ),
            LibraryView::Files(v) => {
                scroll_state.files_expanded = v.read(cx).expanded_paths();
                (
                    ViewSwitchMessage::Files,
                    Some(v.read(cx).get_scroll_offset()),
                )
            }
            // 详情页从视图自身取 id 组键——离开时拿到的就是它
            LibraryView::Release(v) => (
                v.read(cx).scroll_storage_key(),
                Some(v.read(cx).get_scroll_offset()),
            ),
            LibraryView::ArtistDetail(v) => (
                v.read(cx).scroll_storage_key(),
                Some(v.read(cx).get_scroll_offset()),
            ),
            LibraryView::Playlist(v) => (
                v.read(cx).scroll_storage_key(),
                Some(v.read(cx).get_scroll_offset()),
            ),
            // 在线页的滚动记忆暂不持久化（页面每次切标签重建）
            #[cfg(feature = "kugou")]
            LibraryView::KugouPlaylists(_) => (ViewSwitchMessage::KugouPlaylists, None),
            #[cfg(feature = "kugou")]
            LibraryView::KugouRanks(_) => (ViewSwitchMessage::KugouRanks, None),
        };
        if let Some(offset) = offset {
            scroll_state.scroll_offsets.insert(key, offset);
        }
    }

    fn sync_visible_views(&mut self, model: &Entity<NavigationHistory>, cx: &mut App) {
        let history = model.read(cx);
        let current_msg = history.current();
        let two_column = two_column_enabled(cx);

        self.section = library_section_from_history(history);

        if two_column {
            if current_msg.is_detail_page() {
                self.right_view = Some(self.view.clone());

                let left_msg = history.last_matching(ViewSwitchMessage::is_key_page);

                let needs_new_left = match (&self.left_view, &left_msg) {
                    (None, Some(_)) | (Some(_), None) => true,
                    (Some(lv), Some(msg)) => !navigation_view_matches(msg, lv, cx),
                    (None, None) => false,
                };

                if needs_new_left {
                    self.left_view = left_msg
                        .as_ref()
                        .map(|message| make_view(message, cx, model, &self.scroll_state));
                }
            } else {
                self.left_view = Some(self.view.clone());
                self.right_view = None;
            }
        } else {
            self.left_view = None;
            self.right_view = None;
        }
    }

    pub fn new(cx: &mut App) -> Entity<Self> {
        cx.new(|cx| {
            let switcher_model = cx.global::<Models>().switcher_model.clone();
            let scroll_state = ScrollStateStorage::default();
            let initial_message = switcher_model.read(cx).current();
            let view = make_view(&initial_message, cx, &switcher_model, &scroll_state);
            let section = library_section_from_history(switcher_model.read(cx));

            // 这个视图是缓存的，所以只有被显式置脏才重绘：观察它布局依赖的
            // 每一个宽度实体（可拖拽的队列/歌词面板，以及双栏分割）
            let queue_width = cx.global::<Models>().queue_width.clone();
            cx.observe(&queue_width, |_, _, cx| cx.notify()).detach();

            cx.subscribe(
                &switcher_model,
                move |this: &mut Library, m, message, cx| {
                    Self::save_scroll_state(&this.view, &mut this.scroll_state, cx);
                    // 双栏模式下左栏是独立实体：离开详情页时它不会被 `this.view`
                    // 覆盖，若不在这里快照，回到 key page 会恢复上次作为主视图时的旧位置。
                    if let Some(left) = this.left_view.clone() {
                        Self::save_scroll_state(&left, &mut this.scroll_state, cx);
                    }

                    // 如果我们要离开一个偷走了焦点的视图（例如 PlaylistView），
                    // 就安排一次焦点回收，让 Library 的 div 在下一次渲染时重新拿到焦点。
                    if matches!(this.view, LibraryView::Playlist(_)) {
                        this.reclaim_focus = true;
                    }

                    this.view = match message {
                        ViewSwitchMessage::Back => {
                            if let Some(dest) = step_history(&m, cx, NavigationHistory::go_back) {
                                debug!("back → {:?}", dest);
                                make_view(&dest, cx, &m, &this.scroll_state)
                            } else {
                                this.view.clone()
                            }
                        }

                        ViewSwitchMessage::Forward => {
                            if let Some(dest) = step_history(&m, cx, NavigationHistory::go_forward)
                            {
                                debug!("forward → {:?}", dest);
                                make_view(&dest, cx, &m, &this.scroll_state)
                            } else {
                                this.view.clone()
                            }
                        }

                        ViewSwitchMessage::Refresh => {
                            let current = m.read(cx).current();
                            make_view(&current, cx, &m, &this.scroll_state)
                        }

                        _ => {
                            let navigated = m.update(cx, |history, cx| {
                                let navigated = history.navigate(*message);
                                cx.notify();
                                navigated
                            });

                            // 重新导航到当前页面是空操作，而为它重建视图会丢掉
                            // 该页面持有的、不在滚动状态里的一切。
                            if navigated {
                                make_view(message, cx, &m, &this.scroll_state)
                            } else {
                                this.view.clone()
                            }
                        }
                    };

                    this.sync_visible_views(&m, cx);

                    cx.notify();
                },
            )
            .detach();

            let split_width_entities: Vec<Entity<Pixels>> = cx
                .global::<Models>()
                .split_widths
                .values()
                .cloned()
                .collect();
            for sw in split_width_entities {
                cx.observe(&sw, |_, _, cx| cx.notify()).detach();
            }

            let focus_handle = cx.focus_handle();

            cx.register_command(
                CommandSpec::new(
                    ("playlist::import", 0),
                    Some(CommandCategory::Playlist),
                    tr!("ACTION_IMPORT_PLAYLIST", "Import M3U Playlist"),
                    Import,
                )
                .focus_handle(focus_handle.clone()),
            );

            cx.register_command(
                CommandSpec::new(
                    ("library::go_back", 0),
                    Some(CommandCategory::Library),
                    tr!("ACTION_GO_BACK", "Go Back"),
                    NavigateBack,
                )
                .focus_handle(focus_handle.clone()),
            );

            cx.register_command(
                CommandSpec::new(
                    ("library::go_forward", 0),
                    Some(CommandCategory::Library),
                    tr!("ACTION_GO_FORWARD", "Go Forward"),
                    NavigateForward,
                )
                .focus_handle(focus_handle.clone()),
            );

            cx.register_command(
                CommandSpec::new(
                    ("library::close_detail_view", 0),
                    Some(CommandCategory::Library),
                    tr!("ACTION_CLOSE_DETAIL_VIEW", "Close Detail View"),
                    EscapeBack,
                )
                .focus_handle(focus_handle.clone()),
            );

            cx.on_release(move |_, cx| {
                cx.unregister_command(("playlist::import", 0));
                cx.unregister_command(("library::go_back", 0));
                cx.unregister_command(("library::go_forward", 0));
                cx.unregister_command(("library::close_detail_view", 0));
            })
            .detach();

            let show_update_playlist = cx.new(|_| false);

            App::on_action(cx, {
                let show_update_playlist = show_update_playlist.clone();
                move |_: &Import, cx| {
                    show_update_playlist.update(cx, |v, cx| {
                        *v = true;
                        cx.notify();
                    })
                }
            });

            let settings = cx
                .global::<meliora_settings::SettingsGlobal>()
                .model
                .clone();
            cx.observe(&settings, {
                let switcher_model = switcher_model.clone();
                move |this: &mut Library, _, cx| {
                    this.sync_visible_views(&switcher_model, cx);
                    cx.notify();
                }
            })
            .detach();

            let mut library = Library {
                view,
                left_view: None,
                right_view: None,
                section,
                update_playlist: UpdatePlaylist::new(cx, show_update_playlist),
                focus_handle,
                scroll_state,
                reclaim_focus: true,
                _focus_lost_sub: None,
            };
            library.sync_visible_views(&switcher_model, cx);
            library
        })
    }
}

/// 每个变体的稳定键，用于在导航变化时重新触发切换视图的淡入。
fn library_view_key(view: &LibraryView) -> &'static str {
    match view {
        LibraryView::Album(_) => "album",
        LibraryView::Tracks(_) => "tracks",
        LibraryView::Release(_) => "release",
        LibraryView::Playlist(_) => "playlist",
        LibraryView::Artists(_) => "artists",
        LibraryView::ArtistDetail(_) => "artist",
        LibraryView::Files(_) => "files",
        #[cfg(feature = "kugou")]
        LibraryView::KugouPlaylists(_) => "kugou-playlists",
        #[cfg(feature = "kugou")]
        LibraryView::KugouRanks(_) => "kugou-ranks",
    }
}

impl Render for Library {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _render = crate::tally_render(crate::RenderedView::Library);
        if self._focus_lost_sub.is_none() {
            self._focus_lost_sub = Some(cx.on_focus_lost(window, |this, window, _cx| {
                this.focus_handle.focus(window, _cx);
            }));
        }
        if self.reclaim_focus {
            self.reclaim_focus = false;
            self.focus_handle.focus(window, cx);
        }
        let settings = cx
            .global::<meliora_settings::SettingsGlobal>()
            .model
            .read(cx);
        let full_width = settings.interface.effective_full_width();
        let two_column = settings.interface.two_column_library;

        fn render_library_view(view: &LibraryView) -> AnyElement {
            match view {
                LibraryView::Album(v) => v.clone().into_any_element(),
                LibraryView::Tracks(v) => v.clone().into_any_element(),
                LibraryView::Release(v) => v.clone().into_any_element(),
                LibraryView::Playlist(v) => v.clone().into_any_element(),
                LibraryView::Artists(v) => v.clone().into_any_element(),
                LibraryView::ArtistDetail(v) => v.clone().into_any_element(),
                LibraryView::Files(v) => v.clone().into_any_element(),
                #[cfg(feature = "kugou")]
                LibraryView::KugouPlaylists(v) => v.clone().into_any_element(),
                #[cfg(feature = "kugou")]
                LibraryView::KugouRanks(v) => v.clone().into_any_element(),
            }
        }

        let single_column = |view: &LibraryView| {
            div()
                .w_full()
                .when(!full_width, capped_table_width)
                .h_full()
                .flex()
                .flex_col()
                .flex_shrink(1.0)
                .mr_auto()
                .overflow_hidden()
                .child(render_library_view(view))
                .into_any_element()
        };

        let content = if let (true, Some(left), Some(right)) = (
            two_column,
            self.left_view.as_ref(),
            self.right_view.as_ref(),
        ) {
            // 双栏
            let key = left.split_key();
            let split_widths = &cx.global::<Models>().split_widths;
            let split_width_model = split_widths
                .get(key)
                .unwrap_or_else(|| split_widths.get("albums").unwrap())
                .clone();

            div()
                .w_full()
                .h_full()
                .flex()
                .flex_shrink(1.0)
                .mr_auto()
                .overflow_hidden()
                .child(
                    resizable("split-resizable", split_width_model, ResizeEdge::Right)
                        .percent_mode()
                        .border_width(px(2.0))
                        .min_size(px(0.10))
                        .max_size(px(0.80))
                        .default_size(DEFAULT_SPLIT_FRACTION)
                        .h_full()
                        .child(
                            div()
                                .w_full()
                                .h_full()
                                .flex()
                                .flex_col()
                                .overflow_hidden()
                                .child(render_library_view(left)),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .h_full()
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .child(render_library_view(right)),
                )
                .into_any_element()
        } else if two_column {
            // 单栏——双栏模式，但详情视图不可用
            single_column(self.left_view.as_ref().unwrap_or(&self.view))
        } else {
            // 单栏——双栏模式已关闭
            single_column(&self.view)
        };

        // 每次切换视图都把整个库区域淡入。以当前视图种类为键，于是每次导航都会
        // 重跑这个「每个键只播一次」的挂载动画。
        let view_key = self
            .right_view
            .as_ref()
            .map(library_view_key)
            .unwrap_or_else(|| library_view_key(self.left_view.as_ref().unwrap_or(&self.view)));

        let content = div()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .with_animation(
                ElementId::from((
                    ElementId::from("library-view-fade"),
                    SharedString::from(view_key),
                )),
                Animation::new(Duration::from_millis(180)).with_easing(ease_in_out),
                |this, delta| this.opacity(delta),
            )
            .child(content);

        div()
            .id("library")
            .track_focus(&self.focus_handle)
            // 库内容是切换多种视图的顶层区域，不预设表格/网格语义。
            .role(gpui::Role::Region)
            .key_context("Library")
            .on_action(cx.listener(|this, _: &EscapeBack, _, cx| {
                let switcher = cx.global::<Models>().switcher_model.clone();
                let current = switcher.read(cx).current();

                let parent = match current {
                    ViewSwitchMessage::Release(album_id, _) => {
                        if this.section == LibrarySection::Artists {
                            let artists = cx.artist_ids_for_album(album_id).ok();
                            let parent_artist = match switcher.read(cx).previous() {
                                Some(ViewSwitchMessage::Artist(id))
                                    if artists.as_ref().is_some_and(|list| {
                                        list.iter().any(|(aid, _)| *aid == id)
                                    }) =>
                                {
                                    Some(id)
                                }
                                _ => artists.and_then(|list| list.first().map(|a| a.0)),
                            };
                            parent_artist.map(ViewSwitchMessage::Artist)
                        } else {
                            // 从 Tracks / Playlist / Files 进入专辑时，父页面是导航历史里
                            // 最近一个 key page（可能隔着其它详情页）；直接回 Albums 会丢掉
                            // 用户所在的顶层上下文。`last_matching` 只看光标之前，与
                            // `library_section_from_history` 的推导口径一致。
                            switcher
                                .read(cx)
                                .last_matching(ViewSwitchMessage::is_key_page)
                                .or(Some(ViewSwitchMessage::Albums))
                        }
                    }
                    ViewSwitchMessage::Artist(_) => Some(ViewSwitchMessage::Artists),
                    _ => None, // 已在顶层
                };

                if let Some(dest) = parent {
                    // 若上一条历史就是父页面，则走后退，
                    // 而不是新建一条历史条目。
                    let msg = if switcher.read(cx).previous() == Some(dest) {
                        ViewSwitchMessage::Back
                    } else {
                        dest
                    };
                    switcher.update(cx, |_, cx| {
                        cx.emit(msg);
                    });
                }
            }))
            .on_action(cx.listener(|_, _: &NavigateBack, _, cx| {
                let switcher = cx.global::<Models>().switcher_model.clone();
                switcher.update(cx, |_, cx| {
                    cx.emit(ViewSwitchMessage::Back);
                });
            }))
            .on_action(cx.listener(|_, _: &NavigateForward, _, cx| {
                let switcher = cx.global::<Models>().switcher_model.clone();
                switcher.update(cx, |_, cx| {
                    cx.emit(ViewSwitchMessage::Forward);
                });
            }))
            .on_mouse_down(
                MouseButton::Navigate(gpui::NavigationDirection::Back),
                |_, _, cx| {
                    let switcher = cx.global::<Models>().switcher_model.clone();
                    switcher.update(cx, |_, cx| {
                        cx.emit(ViewSwitchMessage::Back);
                    });
                },
            )
            .on_mouse_down(
                MouseButton::Navigate(gpui::NavigationDirection::Forward),
                |_, _, cx| {
                    let switcher = cx.global::<Models>().switcher_model.clone();
                    switcher.update(cx, |_, cx| {
                        cx.emit(ViewSwitchMessage::Forward);
                    });
                },
            )
            .w_full()
            .h_full()
            .flex()
            .flex_shrink(1.0)
            .max_w_full()
            .max_h_full()
            .overflow_hidden()
            .child(content)
            .child(self.update_playlist.clone())
    }
}

/// 三张顶层表在同一批扫描事件上刷新；三者共用一个观察者。
pub(crate) fn observe_scan_for_table<
    V: 'static,
    T: crate::ui::components::table::table_data::TableData<C> + 'static,
    C: crate::ui::components::table::table_data::Column + 'static,
>(
    cx: &mut Context<V>,
    state: &Entity<ScanEvent>,
    table: Entity<crate::ui::components::table::Table<T, C>>,
) {
    let table_for_availability = table.clone();
    cx.observe(state, move |_, e, cx| {
        // 只在扫描完成时刷新：TableEvent::NewRows 走 `Table::reload_rows`，
        // 它带代际守卫地在运行时上派生重查询（UI 线程只换行 Arc；见
        // `table rows loaded` 的 elapsed_ms 日志）。*进度*上刷新仍然保持禁用：
        // 扫描中途行集频繁变动，每次换 Arc 都会清空所有缓存的行视图。
        // ScanProgress 仍通过它自己的订阅者喂进度 UI。
        let should_refresh = e.read(cx).is_complete_with_changes();
        if should_refresh {
            table.update(cx, |_, cx| {
                cx.emit(crate::ui::components::table::TableEvent::NewRows)
            });
        }
    })
    .detach();

    // 在可用性快照落地（启动）之前构建的行会报「不可用」；等最后一份到达时
    // 精确刷新一次。之后的落地都与上面那次扫描完成刷新重合。
    let album_snapshot = cx
        .global::<crate::ui::models::Models>()
        .available_albums
        .clone();
    let artist_snapshot = cx
        .global::<crate::ui::models::Models>()
        .available_artists
        .clone();
    let announced = std::rc::Rc::new(std::cell::Cell::new(false));
    for slot in [album_snapshot.clone(), artist_snapshot.clone()] {
        let announced = announced.clone();
        let album_snapshot = album_snapshot.clone();
        let artist_snapshot = artist_snapshot.clone();
        let table = table_for_availability.clone();
        cx.observe(&slot, move |_, _, cx| {
            if announced.get()
                || album_snapshot.read(cx).is_none()
                || artist_snapshot.read(cx).is_none()
            {
                return;
            }
            announced.set(true);
            table.update(cx, |_, cx| {
                cx.emit(crate::ui::components::table::TableEvent::NewRows)
            });
        })
        .detach();
    }
}
