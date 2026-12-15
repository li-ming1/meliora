//! 文件浏览的单行：行高固定（`ROW_HEIGHT` = 32）、选中态由 `FileBrowser` 拥有（行只读不写），
//! 批量操作（入队/加入歌单等，`BatchAction`）只在行右键菜单里出现。
//!
//! 行本身也实现 `HasLikedState`（与表格行一致），点赞图标不另开一套状态。`path_hash` 只用来
//! 做元素 id / 缓存键，不参与相等判定。
use std::{
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use cntp_i18n::{tr, trn};
use gpui::{prelude::FluentBuilder, *};
use rustc_hash::FxHasher;
use smallvec::SmallVec;

use crate::ui::design::{SPACE_MD, SPACE_SM, SPACE_XS};
use crate::ui::{
    availability::{BATCH_ACTION_TICKET, available_paths, is_track_path_available},
    components::{
        context::context,
        icons::{
            CHEVRON_DOWN, CHEVRON_RIGHT, FILE, FOLDER, FOLDER_OPEN, MUSIC, PLAY, PLAYLIST_ADD,
            STAR, STAR_FILLED, icon,
        },
        managed_image::{ManagedImageKey, managed_image},
        menu::{menu, menu_item, menu_separator},
        table::table_data::elevated_menu_element,
    },
    library::{
        add_to_playlist::open_add_to_playlist,
        context_menus::track::TrackContextMenu,
        context_menus::{
            TrackContextMenuContext, navigate_to_track_album_and_reveal, play_items_next,
            play_items_now, queue_items,
        },
        files_view::{FileBrowser, FlatRow, TrackRef, file_context_menu::FileContextMenu},
    },
    library_access::LibraryAccess,
    models::{
        HasLikedState, Models, PlaybackInfo, is_song_liked, subscribe_liked_updates,
        toggle_album_like,
    },
    theme::Theme,
    util::two_column_enabled,
};
use meliora_library::types::Track;
use meliora_playback::queue::QueueItemData;

pub const ROW_HEIGHT: f32 = 32.0;
const ICON_SIZE: f32 = 14.0;
const ART_SIZE: f32 = 20.0;

pub(super) struct FileRowItem {
    flat_row: FlatRow,
    /// 列表持有浏览会话，行缓存中的条目不延长它的生命周期。
    files_view: WeakEntity<FileBrowser>,
    is_liked: Option<i64>,
    /// 行右键菜单的稳定元素 id 哈希；路径在一行视图的生命周期内永不变化。
    path_hash: usize,
    /// 本行上次重绘时是否为「当前播放曲目」：切歌只让旧/新两行重绘。
    was_current: bool,
}

fn path_hash(path: &Path) -> usize {
    let mut h = FxHasher::default();
    path.hash(&mut h);
    h.finish() as usize
}

impl FileRowItem {
    pub(super) fn new(
        cx: &mut App,
        flat_row: FlatRow,
        files_view: Entity<FileBrowser>,
    ) -> Entity<Self> {
        cx.new(|cx| {
            cx.observe(&files_view, |_, _, cx| cx.notify()).detach();
            let files_view = files_view.downgrade();

            // 行的构造只是纯内存状态：完整的曲目行（右键菜单要用）与文件可用性 stat
            // 都在菜单真正打开时才惰性解析，和菜单树的其余部分一样。
            // 构造过去要每行一次 block_on DB 查询再加一次 stat。
            // TrackRef.liked 是 playlist_item 的行 id；行里存的是曲目 id 约定
            // （见 HasLikedState），所以把它归约成一个已点赞标志。
            let is_liked = flat_row
                .track
                .as_ref()
                .and_then(|t| t.liked.is_some().then_some(t.id));
            subscribe_liked_updates(cx, |this: &FileRowItem| {
                this.flat_row.track.as_ref().map(|t| t.id)
            });

            let path_hash = path_hash(&flat_row.path);

            let mut was_current = false;
            if flat_row.is_audio {
                let current_track = cx.global::<PlaybackInfo>().current_track.clone();
                was_current = current_track
                    .read(cx)
                    .as_ref()
                    .is_some_and(|current| current.get_path() == &*flat_row.path);
                // 切歌只改变旧/新两行的高亮；没有这道守卫，current_track 的
                // 每次通知都会让 keep-around 带内所有行重绘。
                cx.observe(&current_track, |this: &mut FileRowItem, track, cx| {
                    let is_current = track
                        .read(cx)
                        .as_ref()
                        .is_some_and(|current| current.get_path() == &*this.flat_row.path);
                    if is_current != this.was_current {
                        this.was_current = is_current;
                        cx.notify();
                    }
                })
                .detach();
            }

            Self {
                flat_row,
                files_view,
                is_liked,
                path_hash,
                was_current,
            }
        })
    }

    fn render_batch_menu(
        audio_items: &Rc<Vec<(Arc<Path>, Option<TrackRef>)>>,
        track_ids: &Rc<Vec<i64>>,
        cx: &mut App,
    ) -> AnyElement {
        // 缓存的 liked-ids 集合（见 is_song_liked）：批量菜单只需要点赞/未点赞这个布尔值
        // 来选图标与标签，而取消赞是按曲目 id 删除的——这里零 DB 访问，所以 shift 选中
        // 500 行的菜单打开时完全不碰数据库。
        let liked_ids: SmallVec<[i64; 32]> = track_ids
            .iter()
            .copied()
            .filter(|id| is_song_liked(cx, *id).is_some())
            .collect();
        let any_liked = !liked_ids.is_empty();
        let count = audio_items.len();

        let audio_items = Rc::clone(audio_items);

        menu()
            .item(menu_item(
                "files_multi_play",
                Some(PLAY),
                trn!(
                    "PLAY_N_NOW",
                    "Play {{count}} track now",
                    "Play {{count}} tracks now",
                    count = count
                ),
                {
                    let audio_items = audio_items.clone();
                    move |_, _, cx| {
                        queue_batch_items(audio_items.clone(), BatchAction::PlayNow, cx);
                    }
                },
            ))
            .item(menu_item(
                "files_multi_play_next",
                None::<SharedString>,
                tr!("PLAY_NEXT"),
                {
                    let audio_items = audio_items.clone();
                    move |_, _, cx| {
                        queue_batch_items(audio_items.clone(), BatchAction::PlayNext, cx);
                    }
                },
            ))
            .item(menu_item(
                "files_multi_queue",
                None::<SharedString>,
                trn!(
                    "ADD_N_TO_QUEUE",
                    "Add {{count}} track to queue",
                    "Add {{count}} tracks to queue",
                    count = count
                ),
                {
                    move |_, _, cx| {
                        queue_batch_items(audio_items.clone(), BatchAction::Enqueue, cx);
                    }
                },
            ))
            .when(!track_ids.is_empty(), |m| {
                let track_ids = Rc::clone(track_ids);
                let like_ids = track_ids.clone();
                m.item(menu_separator())
                    .item(menu_item(
                        "files_multi_add_to_playlist",
                        Some(PLAYLIST_ADD),
                        tr!("ADD_TO_PLAYLIST"),
                        {
                            move |_, _, cx| {
                                open_add_to_playlist((*track_ids).clone(), cx);
                            }
                        },
                    ))
                    .item(menu_item(
                        "files_multi_like",
                        Some(if any_liked { STAR_FILLED } else { STAR }),
                        if any_liked {
                            tr!("UNLIKE")
                        } else {
                            tr!("LIKE")
                        },
                        move |_, _, cx| {
                            if any_liked {
                                // 与"按 track id 取消收藏"不同：只摘除已赞子集，
                                // 未赞的其余选中项保持原状
                                toggle_album_like(liked_ids.to_vec(), true, cx);
                            } else {
                                // 全部未赞（any_liked 为假），整批一次入赞
                                toggle_album_like((*like_ids).clone(), false, cx);
                            }
                        },
                    ))
            })
            .into_any_element()
    }
}

enum BatchAction {
    PlayNow,
    PlayNext,
    Enqueue,
}

/// 整个选区的可用性在一次 blocking-task 批次里解析：同步循环过去要在 UI 线程上
/// 每个选中行 stat 一个文件，而失活网络挂载上单次 `Path::exists` 就能花掉几毫秒。
/// 可用子集随后照旧排队，只是晚一个任务跳转。
fn queue_batch_items(
    items: Rc<Vec<(Arc<Path>, Option<TrackRef>)>>,
    action: BatchAction,
    cx: &mut App,
) {
    let ticket = BATCH_ACTION_TICKET.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    cx.spawn(async move |cx| {
        let paths: Vec<PathBuf> = items.iter().map(|(path, _)| path.to_path_buf()).collect();
        let available = meliora_core::RUNTIME
            .spawn_blocking(move || available_paths(paths))
            .await
            .unwrap_or_default();
        // 更新的点击已取代这一次（后点击优先，见 BATCH_ACTION_TICKET）
        if ticket != BATCH_ACTION_TICKET.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }

        cx.update(|cx| {
            let data = items
                .iter()
                .filter(|(path, _)| available.contains(path.as_ref()))
                .map(|(path, track)| {
                    QueueItemData::new(
                        path.to_path_buf(),
                        track.as_ref().map(|track| track.id),
                        track.as_ref().and_then(|track| track.album_id),
                    )
                })
                .collect::<Vec<_>>();

            match action {
                BatchAction::PlayNow => play_items_now(cx, data),
                BatchAction::PlayNext => play_items_next(cx, data),
                BatchAction::Enqueue => queue_items(cx, data),
            }
        });
    })
    .detach();
}

impl HasLikedState for FileRowItem {
    fn is_liked(&self) -> Option<i64> {
        self.is_liked
    }

    fn set_liked(&mut self, item_id: Option<i64>) {
        self.is_liked = item_id;
    }
}

impl Render for FileRowItem {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Arc 引用计数自增；行是从共享的扁平列表里 clone 出来的
        let FlatRow {
            path,
            name,
            depth,
            is_dir,
            is_audio,
            expanded,
            loading,
            has_children,
            track: track_ref,
        } = self.flat_row.clone();

        // 行只在 FileBrowser 存活期间被渲染；upgrade 失败 = 视图正在释放，
        // 渲染一个无选中态的朴素行即可。
        let Some(files_view) = self.files_view.upgrade() else {
            return div().into_any_element();
        };
        let is_selected = files_view.read(cx).selection_contains(&path);

        let is_current = is_audio
            && cx
                .global::<PlaybackInfo>()
                .current_track
                .read(cx)
                .as_ref()
                .is_some_and(|current| current.get_path() == &*path);

        let theme = cx.global::<Theme>();
        let bg = if is_selected {
            theme.queue_item_selected
        } else if is_current {
            theme.queue_item_current
        } else {
            theme.queue_item
        };
        let text_color = theme.text;
        let guide_color = theme.border_color;
        let icon_color = theme.text_secondary;
        let hover_bg = theme.queue_item_hover;
        let radius_sm = theme.radius_sm;

        let two_column = two_column_enabled(cx);

        let hash_id = self.path_hash;
        let context_id = ElementId::named_usize("fctx", hash_id);

        let is_liked = self.is_liked;
        // 在菜单打开时才解析（见下面的 menu_on_open），不是每行一次。
        let menu_track_id = track_ref.as_ref().map(|track| track.id);
        let path_for_menu = path.clone();
        let files_view_for_menu = files_view.clone();

        let click_path = path.clone();
        let click_files_view = files_view.clone();
        let track_ref_for_click = track_ref.clone();

        let row_content = div()
            .id(hash_id)
            .px(px(6.0))
            .rounded(px(radius_sm))
            .flex()
            .items_center()
            .w_full()
            .h(px(ROW_HEIGHT))
            .bg(bg)
            .cursor_pointer()
            .hover(|s| s.bg(hover_bg))
            .children((0..depth).map(|_| {
                div()
                    .flex_shrink_0()
                    .w(px(8.0))
                    .h_full()
                    .border_l_1()
                    .border_color(guide_color)
                    .ml(SPACE_MD)
            }))
            .child(
                div()
                    .flex_shrink_0()
                    .ml(SPACE_SM)
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(is_dir && has_children, |d| {
                        d.child(
                            icon(if expanded {
                                CHEVRON_DOWN
                            } else {
                                CHEVRON_RIGHT
                            })
                            .size(px(11.0))
                            .text_color(icon_color)
                            .when(loading, |i| i.opacity(0.5)),
                        )
                    }),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .w(px(ART_SIZE))
                    .h(px(ART_SIZE))
                    .ml(SPACE_XS)
                    .mr(px(if track_ref.is_some() { 9.0 } else { 6.0 }))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(if let Some(t) = &track_ref {
                        if let Some(album_id) = t.album_id {
                            managed_image(("file-art", hash_id), ManagedImageKey::Album(album_id))
                                .w_full()
                                .h_full()
                                .thumb()
                                .rounded(px(radius_sm))
                                .into_any_element()
                        } else {
                            icon(MUSIC)
                                .size(px(ICON_SIZE))
                                .text_color(icon_color)
                                .into_any_element()
                        }
                    } else if is_dir {
                        icon(if expanded { FOLDER_OPEN } else { FOLDER })
                            .size(px(ICON_SIZE))
                            .text_color(icon_color)
                            .into_any_element()
                    } else if is_audio {
                        icon(MUSIC)
                            .size(px(ICON_SIZE))
                            .text_color(icon_color)
                            .into_any_element()
                    } else {
                        icon(FILE)
                            .size(px(ICON_SIZE))
                            .text_color(icon_color)
                            .into_any_element()
                    }),
            )
            .child(
                div()
                    .flex_grow(1.0)
                    .text_ellipsis()
                    .overflow_hidden()
                    .text_color(text_color)
                    .text_sm()
                    .child(name),
            )
            .pr(SPACE_SM)
            .on_click(move |ev: &ClickEvent, _win, cx| {
                let modifiers = ev.modifiers();
                let ctrl = modifiers.control || modifiers.platform;

                if ev.click_count() >= 2 && is_audio {
                    click_files_view.update(cx, |view, cx| {
                        view.play_folder(click_path.to_path_buf(), cx);
                    });
                } else if ctrl {
                    click_files_view.update(cx, |view, cx| {
                        view.toggle_selection(click_path.to_path_buf(), cx)
                    });
                } else if modifiers.shift {
                    click_files_view.update(cx, |view, cx| {
                        view.select_range(click_path.to_path_buf(), cx)
                    });
                } else {
                    click_files_view.update(cx, |view, cx| {
                        if is_dir {
                            view.toggle(click_path.to_path_buf(), cx);
                        }
                        view.select(click_path.to_path_buf(), cx);
                    });

                    if !is_dir
                        && two_column
                        && track_ref_for_click.is_some()
                        && let Ok(Some(track)) = cx.get_track_by_path(&click_path)
                    {
                        navigate_to_track_album_and_reveal(cx, &track);
                    }
                }
            })
            .on_aux_click({
                let fv = files_view;
                move |ev: &ClickEvent, _, cx| {
                    if ev.is_right_click() && !fv.read(cx).selection_contains(&path) {
                        fv.update(cx, |view, cx| view.select(path.to_path_buf(), cx));
                    }
                }
            });

        let ctx = context(context_id)
            .w_full()
            .with(row_content)
            .menu_on_open(move |window, cx| {
                // 构建器在菜单悬停时也会重跑。快照只在打开时取一次，收起后随帧状态释放。
                let batch = window.use_keyed_state(
                    ElementId::named_usize("fctx-batch", hash_id),
                    cx,
                    |_, cx| {
                        files_view_for_menu
                            .read(cx)
                            .selected_batch_items(&path_for_menu)
                    },
                );
                let batch_items = batch.read(cx).clone();
                let menu = if let Some((audio_items, track_ids)) = batch_items {
                    Self::render_batch_menu(&audio_items, &track_ids, cx)
                } else if let Some(track_id) = menu_track_id {
                    // 完整曲目只在菜单打开时取一次：构建器在打开期间的每次重绘都会
                    // 重跑，不能在这里查 DB。窗口键控状态只在菜单打开期间被访问，
                    // 收起后的第一帧即随帧状态释放（gpui `Frame::finish` 只把本帧
                    // 访问过的状态带进下一帧），下一次打开自然重新取数。
                    let track_state = window.use_keyed_state(
                        ElementId::named_usize("fctx-track", hash_id),
                        cx,
                        |_, _| None::<Option<Arc<Track>>>,
                    );
                    let cached = track_state.read(cx).clone();
                    let track = match cached {
                        Some(track) => track,
                        None => {
                            let fetched = cx.get_track_by_id(track_id).ok();
                            track_state.update(cx, |slot, _| *slot = Some(fetched.clone()));
                            fetched
                        }
                    };
                    let is_file_available =
                        match cx.global::<Models>().available_tracks.read(cx).as_ref() {
                            Some(set) => set.contains(&track_id),
                            None => is_track_path_available(&path_for_menu),
                        };

                    if let Some(track) = track {
                        let play_from_here = Rc::new({
                            let files_view = files_view_for_menu.clone();
                            let path = path_for_menu.clone();
                            move |cx: &mut App, _: &Track| {
                                files_view.update(cx, |view, cx| {
                                    view.play_folder(path.to_path_buf(), cx);
                                });
                            }
                        });

                        TrackContextMenu::new(
                            Rc::new((*track).clone()),
                            is_file_available,
                            is_liked,
                            TrackContextMenuContext {
                                show_go_to_album: track.album_id.is_some(),
                                show_go_to_artist: true,
                                play_from_here: Some(play_from_here),
                            },
                            None,
                        )
                        .into_any_element()
                    } else {
                        FileContextMenu::new(
                            path_for_menu.clone(),
                            is_dir,
                            is_audio,
                            is_file_available,
                            files_view_for_menu.clone(),
                        )
                        .into_any_element()
                    }
                } else {
                    let is_file_available = is_track_path_available(&path_for_menu);

                    FileContextMenu::new(
                        path_for_menu.clone(),
                        is_dir,
                        is_audio,
                        is_file_available,
                        files_view_for_menu.clone(),
                    )
                    .into_any_element()
                };

                elevated_menu_element(cx, menu)
            });

        div().w_full().child(ctx).into_any_element()
    }
}
