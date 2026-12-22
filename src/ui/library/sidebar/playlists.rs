//! 歌单侧栏列表：整表渲染 + `ScrollHandle` 滚动（行高固定 55px，拖拽/悬停布局依赖这个值），
//! 行内交互含导航、拖入曲目、新建/重命名/删除 popover。
//!
//! 新建/重命名/删除确认三种 popover 的待定状态全挂在本实体上（`close_popover` /
//! `clear_pending_delete_playlist` 是统一的清口）。
//! `spawn_add_missing_tracks` 是“拖入曲目”的去重入口：直接把事件里的路径全部插库会重复。
use std::{collections::HashMap, sync::Arc};

use cntp_i18n::{tr, trn};
use gpui::{
    App, AppContext, Context, DragMoveEvent, Entity, FontWeight, InteractiveElement, IntoElement,
    MouseButton, ParentElement, Render, ScrollHandle, SharedString, StatefulInteractiveElement,
    StyleRefinement, Styled, Window, div, prelude::FluentBuilder, px, rgba,
};
use tracing::error;

use crate::ui::{
    components::{
        button::{ButtonIntent, button},
        context::context,
        drag_drop::{
            AlbumDragData, DragData, DragDropItemState, DragDropListConfig, DragDropListManager,
            DragPreview, DropIndicator, TrackDragData, check_drag_cancelled, handle_drag_move,
            handle_drop,
        },
        icons::{CROSS, FILE_EXPORT, PENCIL, PLAY, PLAYLIST, PLUS, SHUFFLE, STAR},
        menu::{menu, menu_item, menu_separator},
        popover::{PopoverPosition, popover},
        scrollbar::{ScrollableHandle, floating_scrollbar},
        sidebar::sidebar_item,
        textbox::Textbox,
    },
    library::context_menus::{BatchAction, queue_items_from_playlist_rows},
    library_access::{LibraryAccess, is_duplicate_playlist_name, playlist_name_taken_toast},
    models::{Models, PlaylistEvent},
    navigation::{NavigationHistory, ViewSwitchMessage},
    theme::Theme,
    util::{reduced_motion_enabled, two_column_enabled},
};
use meliora_core::sync::RecoveredRwLock;
use meliora_core::toasts::{Toast, emit_toast};
use meliora_library::{
    Pool,
    db::{self},
    playlist::{announce_playlist_order_changed, announce_playlist_update, export_playlist},
    types::{Playlist, PlaylistType},
};

const PLAYLIST_SIDEBAR_LIST_ID: &str = "sidebar-playlists";
const PLAYLIST_SIDEBAR_ITEM_HEIGHT: f32 = 55.0; // 因为有 gap，实际高度还要 + 1 px

pub struct PlaylistList {
    playlists: Arc<Vec<Playlist>>,
    /// 每次重载都自增，使晚于新一轮完成的慢加载不能覆盖它（与 `Table::reload_rows`
    /// 同一个守卫）。
    playlists_generation: u64,
    /// 同一歌单可能连续收到多个内容更新；只接受该歌单最后一次查询结果。
    playlist_row_generations: HashMap<i64, u64>,
    /// 有一次重载正在运行时上执行。
    reload_in_flight: bool,
    /// 重载已在途期间收到 PlaylistEvent 时置位：在途的快照可能早于该事件的 DB 写入，
    /// 所以只排一次后续重载，而不是每个事件一次查询。
    reload_queued: bool,
    nav_model: Entity<NavigationHistory>,
    scroll_handle: ScrollHandle,
    popover_open: bool,
    new_playlist_input: Entity<Textbox>,
    rename_popover_playlist: Option<i64>,
    rename_playlist_input: Entity<Textbox>,
    pending_delete_playlist: Option<i64>,
    drag_drop_manager: Entity<DragDropListManager>,
}

impl PlaylistList {
    pub fn new(cx: &mut App, nav_model: Entity<NavigationHistory>) -> Entity<Self> {
        cx.new(|cx| {
            let sidebar_collapsed = cx.global::<Models>().sidebar_collapsed.clone();
            cx.observe(&sidebar_collapsed, |_, _, cx| cx.notify())
                .detach();

            let playlist_tracker = cx.global::<Models>().playlist_tracker.clone();

            cx.subscribe(
                &playlist_tracker,
                |this: &mut Self, _, event: &PlaylistEvent, cx| match event {
                    PlaylistEvent::PlaylistUpdated(playlist_id) => {
                        this.reload_playlist(*playlist_id, cx);
                    }
                    PlaylistEvent::PlaylistDeleted(_) | PlaylistEvent::PlaylistOrderChanged => {
                        this.reload_playlists(cx);
                    }
                },
            )
            .detach();

            cx.observe(&nav_model, |_, _, cx| {
                cx.notify();
            })
            .detach();

            let weak_self = cx.entity().downgrade();
            let new_playlist_input =
                Textbox::new_with_submit(cx, StyleRefinement::default(), move |cx| {
                    if let Some(entity) = weak_self.upgrade() {
                        entity.update(cx, |this, cx| this.handle_submit(cx));
                    }
                });

            let weak_self_rename = cx.entity().downgrade();
            let rename_playlist_input =
                Textbox::new_with_submit(cx, StyleRefinement::default(), move |cx| {
                    if let Some(entity) = weak_self_rename.upgrade() {
                        entity.update(cx, |this, cx| this.handle_rename_submit(cx));
                    }
                });

            let drag_drop_config =
                DragDropListConfig::new(PLAYLIST_SIDEBAR_LIST_ID, px(PLAYLIST_SIDEBAR_ITEM_HEIGHT));
            let drag_drop_manager = DragDropListManager::new(cx, drag_drop_config);

            let mut this = Self {
                playlists: Arc::new(Vec::new()),
                playlists_generation: 0,
                playlist_row_generations: HashMap::new(),
                reload_in_flight: false,
                reload_queued: false,
                nav_model,
                scroll_handle: ScrollHandle::new(),
                popover_open: false,
                new_playlist_input,
                rename_popover_playlist: None,
                rename_playlist_input,
                pending_delete_playlist: None,
                drag_drop_manager,
            };
            // 首次列表加载发生在 UI 线程之外（见 reload_playlists）。
            this.reload_playlists(cx);
            this
        })
    }

    /// 在后台运行时上重载完整列表统计，用于初次加载、删除和重排。普通歌单更新
    /// 只重查受影响的一行。旧快照在新结果落地前继续显示，途中到达的事件合并为
    /// 一次后续完整加载。
    fn reload_playlists(&mut self, cx: &mut Context<Self>) {
        if self.reload_in_flight {
            self.reload_queued = true;
            return;
        }
        self.reload_in_flight = true;
        self.playlists_generation = self.playlists_generation.wrapping_add(1);
        let generation = self.playlists_generation;
        self.playlist_row_generations.clear();
        let pool = cx.global::<Pool>().0.clone();

        cx.spawn(async move |this, cx| {
            let playlists = meliora_core::RUNTIME
                .spawn(async move { db::list_all_playlists(&pool).await })
                .await;

            let _ = this.update(cx, |this, cx| {
                this.reload_in_flight = false;
                // 更新的一次重载已取代这一轮：丢弃陈旧结果。
                if this.playlists_generation != generation {
                    return;
                }

                match playlists {
                    Ok(Ok(playlists)) => {
                        this.playlists = playlists;
                        cx.notify();
                    }
                    Ok(Err(err)) => tracing::warn!(error = %err, "playlist list query failed"),
                    Err(err) => tracing::warn!(error = ?err, "playlist list task failed"),
                }

                if this.reload_queued {
                    this.reload_queued = false;
                    this.reload_playlists(cx);
                }
            });
        })
        .detach();
    }

    /// 内容或名称变化只更新一行，避免每次歌单操作都重新聚合所有歌单的曲目统计。
    fn reload_playlist(&mut self, playlist_id: i64, cx: &mut Context<Self>) {
        if self.reload_in_flight {
            self.reload_queued = true;
            return;
        }

        let generation = self.playlists_generation;
        let row_generation = self
            .playlist_row_generations
            .get(&playlist_id)
            .copied()
            .unwrap_or(0)
            .wrapping_add(1);
        self.playlist_row_generations
            .insert(playlist_id, row_generation);
        let pool = cx.global::<Pool>().0.clone();

        cx.spawn(async move |this, cx| {
            let playlist = meliora_core::RUNTIME
                .spawn(async move { db::get_playlist(&pool, playlist_id).await })
                .await;

            let _ = this.update(cx, |this, cx| {
                if this.reload_in_flight
                    || this.playlists_generation != generation
                    || this.playlist_row_generations.get(&playlist_id) != Some(&row_generation)
                {
                    return;
                }

                let playlist = match playlist {
                    Ok(Ok(playlist)) => playlist,
                    Ok(Err(err)) => {
                        tracing::warn!(playlist_id, error = %err, "playlist row query failed");
                        return;
                    }
                    Err(err) => {
                        tracing::warn!(playlist_id, error = ?err, "playlist row task failed");
                        return;
                    }
                };

                let mut playlists = this.playlists.as_ref().clone();
                if let Some(existing) = playlists
                    .iter_mut()
                    .find(|existing| existing.id == playlist_id)
                {
                    *existing = (*playlist).clone();
                } else {
                    playlists.push((*playlist).clone());
                }
                playlists.sort_by_key(|playlist| playlist.position);
                this.playlists = Arc::new(playlists);
                cx.notify();
            });
        })
        .detach();
    }

    fn handle_submit(&mut self, cx: &mut Context<Self>) {
        let name = self.new_playlist_input.read(cx).value(cx);
        if name.is_empty() {
            return;
        }

        match cx.create_playlist(&name) {
            Ok(id) => {
                let playlist_tracker = cx.global::<Models>().playlist_tracker.clone();
                announce_playlist_update(&playlist_tracker, cx, id);
                self.popover_open = false;
                self.new_playlist_input.update(cx, |tb, cx| tb.reset(cx));
            }
            Err(err) => {
                // 撞名是这条路径上最常见的失败（`playlist.name` 是 UNIQUE）。
                // 此前这里是 `if let Ok(id)`：失败时连日志都没有，popover 照常
                // 关闭、输入框照常清空——用户看到的就是"回车之后毫无反应"。
                // 撞名时保留 popover 与输入内容，让用户就地改名。
                if is_duplicate_playlist_name(&err) {
                    emit_toast(playlist_name_taken_toast(name.as_str()));
                } else {
                    error!("Failed to create playlist '{}': {err}", name);
                }
            }
        }
        cx.notify();
    }

    fn close_popover(&mut self, cx: &mut Context<Self>) {
        self.popover_open = false;
        // 取消/点外关闭也要清空输入，重开时不带上次半截歌单名。
        self.new_playlist_input.update(cx, |tb, cx| tb.reset(cx));
        cx.notify();
    }

    fn handle_rename_submit(&mut self, cx: &mut Context<Self>) {
        let name = self.rename_playlist_input.read(cx).value(cx);
        if name.is_empty() {
            return;
        }

        if let Some(pl_id) = self.rename_popover_playlist {
            match cx.rename_playlist(pl_id, &name) {
                Ok(()) => {
                    let playlist_tracker = cx.global::<Models>().playlist_tracker.clone();
                    announce_playlist_update(&playlist_tracker, cx, pl_id);
                    self.rename_popover_playlist = None;
                    self.rename_playlist_input.update(cx, |tb, cx| tb.reset(cx));
                }
                Err(err) => {
                    // 撞名（含"改成另一个已存在歌单的名字"）在 UNIQUE 上必然失败。
                    // 此前只 `error!` 一条然后照常关闭 popover，用户同样看不到解释。
                    if is_duplicate_playlist_name(&err) {
                        emit_toast(playlist_name_taken_toast(name.as_str()));
                    } else {
                        error!("Failed to rename playlist: {err}");
                    }
                }
            }
        }

        cx.notify();
    }

    fn close_rename_popover(&mut self, cx: &mut Context<Self>) {
        self.rename_popover_playlist = None;
        cx.notify();
    }

    fn clear_pending_delete_playlist(&mut self, cx: &mut Context<Self>) {
        if self.pending_delete_playlist.take().is_some() {
            cx.notify();
        }
    }
}

fn delete_playlist_and_refresh(pl_id: i64, cx: &mut App) {
    if let Err(err) = cx.delete_playlist(pl_id) {
        error!("Failed to delete playlist: {}", err);
        return;
    }

    let playlist_tracker = cx.global::<Models>().playlist_tracker.clone();
    playlist_tracker.update(cx, |_, cx| cx.emit(PlaylistEvent::PlaylistDeleted(pl_id)));

    let playlist_sort_methods = cx.global::<Models>().playlist_sort_methods.clone();
    playlist_sort_methods.update(cx, |map, _| {
        map.remove(&pl_id);
    });

    let switcher_model = cx.global::<Models>().switcher_model.clone();
    switcher_model.update(cx, |history, cx| {
        history.retain(|v| *v != ViewSwitchMessage::Playlist(pl_id));
        cx.emit(ViewSwitchMessage::Refresh);
        cx.notify();
    })
}

/// 菜单里的歌单队列操作在运行时线程查询行并构造队列项，成功后回到 UI 线程应用；
/// 查询失败保留现状（旧队列不动/不插入）。
fn spawn_playlist_queue_action(cx: &mut App, playlist_id: i64, action: BatchAction) {
    let pool = cx.global::<Pool>().0.clone();
    let task = meliora_core::RUNTIME.spawn(async move {
        let rows = db::list_playlist_tracks(&pool, playlist_id).await?;
        Ok::<_, sqlx::Error>(queue_items_from_playlist_rows(&rows))
    });
    action
        .intent()
        .after(cx, task, move |cx, loaded| match loaded {
            Ok(items) => action.apply(cx, items),
            Err(err) => tracing::warn!("playlist {playlist_id}: could not load tracks: {err}"),
        });
}

/// 在后台运行时上把一批曲目加入歌单（已在的行走跳过）并在成功时广播 PlaylistUpdated；
/// 发后即忘。`what` 只用于日志措辞（"tracks" / "album tracks"）。
fn spawn_add_missing_tracks(
    pl_id: i64,
    track_ids: Vec<i64>,
    what: &'static str,
    cx: &mut Context<PlaylistList>,
) {
    let pool = cx.global::<Pool>().0.clone();
    let playlist_tracker = cx.global::<Models>().playlist_tracker.clone();

    cx.spawn(async move |_, cx| {
        let task = meliora_core::RUNTIME.spawn(async move {
            db::add_tracks_to_playlist_if_missing(&pool, pl_id, &track_ids).await
        });

        match task.await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                error!("could not add {what} to playlist: {err:?}");
                return;
            }
            Err(err) => {
                error!("add {what} to playlist task panicked: {err:?}");
                return;
            }
        }

        announce_playlist_update(&playlist_tracker, cx, pl_id);
    })
    .detach();
}

/// 拖入整张专辑：在运行时线程查专辑曲目并直接加入歌单，不让 UI 线程做同步查询。
fn spawn_add_album_tracks(pl_id: i64, album_id: i64, cx: &mut Context<PlaylistList>) {
    let pool = cx.global::<Pool>().0.clone();
    let playlist_tracker = cx.global::<Models>().playlist_tracker.clone();

    cx.spawn(async move |_, cx| {
        let task = meliora_core::RUNTIME.spawn(async move {
            let tracks = db::list_tracks_in_album(&pool, album_id).await?;
            let track_ids: Vec<i64> = tracks.iter().map(|t| t.id).collect();
            if track_ids.is_empty() {
                return Ok(false);
            }
            db::add_tracks_to_playlist_if_missing(&pool, pl_id, &track_ids).await?;
            Ok::<_, sqlx::Error>(true)
        });

        match task.await {
            Ok(Ok(true)) => {}
            Ok(Ok(false)) => return,
            Ok(Err(err)) => {
                error!("could not add album tracks to playlist: {err:?}");
                return;
            }
            Err(err) => {
                error!("add album tracks to playlist task panicked: {err:?}");
                return;
            }
        }

        announce_playlist_update(&playlist_tracker, cx, pl_id);
    })
    .detach();
}

impl Render for PlaylistList {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        check_drag_cancelled(self.drag_drop_manager.clone(), cx);

        let theme = cx.global::<Theme>();
        let collapsed = *cx.global::<Models>().sidebar_collapsed.read(cx);
        let scroll_handle = self.scroll_handle.clone();
        let playlist_count = self.playlists.len();
        let allow_reorder = !collapsed;
        let mut main = div()
            .pt(px(6.0))
            .id("sidebar-playlist")
            .flex_grow(1.0)
            .min_h(px(0.0))
            .overflow_y_scroll()
            .track_scroll(&scroll_handle)
            .when(allow_reorder, |this| {
                this.on_drag_move::<DragData>(cx.listener(
                    move |this: &mut PlaylistList, event: &DragMoveEvent<DragData>, _, cx| {
                        let before = {
                            let manager = this.drag_drop_manager.read(cx);
                            (manager.state.is_dragging, manager.state.drop_target)
                        };
                        let scroll_handle: ScrollableHandle = this.scroll_handle.clone().into();
                        let reduced_motion = reduced_motion_enabled(cx);

                        let scrolled = handle_drag_move(
                            this.drag_drop_manager.clone(),
                            scroll_handle,
                            event,
                            playlist_count,
                            cx,
                            reduced_motion,
                        );

                        // 只在可见内容真的移动时重绘：drag move 以鼠标上报频率触发，
                        // 无条件 notify 会让每次移动都把整个侧栏重渲染一遍
                        let changed = {
                            let manager = this.drag_drop_manager.read(cx);
                            scrolled
                                || (manager.state.is_dragging, manager.state.drop_target) != before
                        };
                        if changed {
                            cx.notify();
                        }
                    },
                ))
                .on_drop(cx.listener(
                    move |this: &mut PlaylistList, drag_data: &DragData, _, cx| {
                        let playlists = this.playlists.clone();
                        handle_drop(
                            this.drag_drop_manager.clone(),
                            drag_data,
                            cx,
                            move |from, to, cx| {
                                if from >= playlists.len() {
                                    return;
                                }
                                let source = &playlists[from];

                                let new_position = if to < playlists.len() {
                                    playlists[to].position
                                } else {
                                    playlists.iter().map(|p| p.position).max().unwrap_or(0) + 1
                                };

                                if source.position == new_position {
                                    return;
                                }

                                if let Err(e) = cx.reorder_playlist(source.id, new_position) {
                                    error!("Failed to reorder playlist: {}", e);
                                    return;
                                }

                                let tracker = cx.global::<Models>().playlist_tracker.clone();
                                announce_playlist_order_changed(&tracker, cx);
                            },
                        );
                        cx.notify();
                    },
                ))
            });

        let current_view = self.nav_model.read(cx).current();

        let two_column = two_column_enabled(cx);

        let sidebar_view = if two_column && current_view.is_detail_page() {
            self.nav_model
                .read(cx)
                .last_matching(ViewSwitchMessage::is_key_page)
                .unwrap_or(current_view)
        } else {
            current_view
        };

        let rename_input = self.rename_playlist_input.clone();
        let weak_entity = cx.entity().downgrade();

        for (idx, playlist) in self.playlists.iter().enumerate() {
            let pl_id = playlist.id;

            let playlist_label: SharedString = if playlist.is_liked_songs() {
                tr!("LIKED_SONGS", "Liked Songs").into()
            } else {
                playlist.name.0.clone()
            };

            let item_state = DragDropItemState::for_index(self.drag_drop_manager.read(cx), idx);

            let mut item = sidebar_item(("main-sidebar-pl", playlist.id as u64)).icon(
                if playlist.playlist_type == PlaylistType::System {
                    STAR
                } else {
                    PLAYLIST
                },
            );

            if collapsed {
                item = item.collapsed().collapsed_label(playlist_label.clone());
            } else {
                item = item
                    .child(
                        div()
                            .child(playlist_label.clone())
                            .text_ellipsis()
                            .flex_shrink(1.0)
                            .overflow_x_hidden()
                            .w_full(),
                    )
                    .child(
                        div()
                            .font_weight(FontWeight::NORMAL)
                            .text_color(theme.text_secondary)
                            .text_xs()
                            .text_ellipsis()
                            .flex_shrink(1.0)
                            .w_full()
                            .overflow_x_hidden()
                            .mt(px(2.0))
                            .child(trn!(
                                "PLAYLIST_TRACK_COUNT",
                                "{{count}} track",
                                "{{count}} tracks",
                                count = playlist.track_count
                            )),
                    );
            }

            let is_system_playlist = playlist.playlist_type == PlaylistType::System;

            let item = item
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.nav_model.update(cx, move |_, cx| {
                        cx.emit(ViewSwitchMessage::Playlist(pl_id));
                    });
                }))
                .when(
                    sidebar_view == ViewSwitchMessage::Playlist(playlist.id),
                    |this| this.active(),
                )
                .when(allow_reorder, |this| {
                    let drag_label = playlist_label.clone();
                    this.on_drag(
                        DragData::new(idx, PLAYLIST_SIDEBAR_LIST_ID),
                        move |_, _, _, cx| DragPreview::new(cx, drag_label.clone()),
                    )
                    .drag_over::<DragData>(|style, _, _, _| style.bg(rgba(0x88888822)))
                })
                .drag_over::<TrackDragData>(|style, _, _, _| style.bg(rgba(0x88888822)))
                .drag_over::<AlbumDragData>(|style, _, _, _| style.bg(rgba(0x88888822)))
                .on_drop(cx.listener(
                    move |_: &mut PlaylistList, drag_data: &TrackDragData, _, cx| {
                        let is_from_queue = drag_data
                            .source_list_id
                            .as_ref()
                            .map(|id| *id == "queue".into())
                            .unwrap_or(false);

                        let track_ids: Vec<i64> = if is_from_queue {
                            let Some(_source_index) = drag_data.source_index else {
                                return;
                            };
                            let queue = cx.global::<Models>().queue.read(cx);
                            let queue_data = queue.data.read_recovered();
                            let all_indices = drag_data.all_indices();
                            all_indices
                                .into_iter()
                                .filter_map(|i| queue_data.get(i).and_then(|item| item.get_db_id()))
                                .collect()
                        } else {
                            drag_data.track_id.into_iter().collect()
                        };

                        if track_ids.is_empty() {
                            return;
                        }

                        spawn_add_missing_tracks(pl_id, track_ids, "tracks", cx);
                    },
                ))
                .on_drop(cx.listener(
                    move |_: &mut PlaylistList, drag_data: &AlbumDragData, _, cx| {
                        spawn_add_album_tracks(pl_id, drag_data.album_id, cx);
                    },
                ));

            let rename_open = self.rename_popover_playlist == Some(pl_id);
            // 供惰性菜单构建器使用的快照：它在菜单打开时运行，并捕获本次渲染的状态
            // （确认点击之后的重新渲染会用新值重建构建器）
            let pending_delete_open = self.pending_delete_playlist == Some(pl_id);
            let weak_self = weak_entity.clone();
            let weak_self2 = weak_entity.clone();
            let weak_context = weak_entity.clone();
            // 惰性构建器是每次渲染都重建的 move 闭包，所以让它自己拿一份引用计数，
            // 而不是把 `weak_entity` 消费掉
            let menu_weak_entity = weak_entity.clone();
            let name = playlist.name.0.clone();

            main = main.child(
                div()
                    .relative()
                    .when(item_state.is_being_dragged, |this| this.opacity(0.5))
                    .child(
                        context(("playlist", pl_id as usize))
                            .with(item)
                            .on_close(move |_, cx| {
                                if let Some(entity) = weak_context.upgrade() {
                                    entity.update(cx, |this, cx| {
                                        this.clear_pending_delete_playlist(cx);
                                    });
                                }
                            })
                            // 菜单树只在菜单打开时构建，绕开逐项重绘路径
                            // （与 grid_item 的右键菜单同一套惰性模式）
                            .menu_on_open(move |_, cx| {
                                let theme = cx.global::<Theme>();
                                div().bg(theme.elevated_background).child(
                                    menu()
                                        .item(menu_item(
                                            "playlist_play",
                                            Some(PLAY),
                                            tr!("PLAY"),
                                            move |_, _, cx| {
                                                spawn_playlist_queue_action(
                                                    cx, pl_id, BatchAction::Replace,
                                                );
                                            },
                                        ))
                                        .item(menu_item(
                                            "playlist_play_next",
                                            None::<&'static str>,
                                            tr!("PLAY_NEXT"),
                                            move |_, _, cx| {
                                                spawn_playlist_queue_action(
                                                    cx, pl_id, BatchAction::PlayNext,
                                                );
                                            },
                                        ))
                                        .item(menu_item(
                                            "playlist_shuffle",
                                            Some(SHUFFLE),
                                            tr!("SHUFFLE"),
                                            move |_, _, cx| {
                                                spawn_playlist_queue_action(
                                                    cx, pl_id, BatchAction::Shuffle,
                                                );
                                            },
                                        ))
                                        .item(menu_item(
                                            "playlist_add_to_queue",
                                            Some(PLUS),
                                            tr!("ADD_TO_QUEUE"),
                                            move |_, _, cx| {
                                                spawn_playlist_queue_action(
                                                    cx, pl_id, BatchAction::Enqueue,
                                                );
                                            },
                                        ))
                                        .item(menu_separator())
                                        .when(!is_system_playlist, |menu| {
                                            menu.item(menu_item(
                                                "rename_playlist",
                                                Some(PENCIL),
                                                tr!("RENAME_PLAYLIST", "Rename playlist"),
                                                {
                                                    // 惰性构建器是 Fn（菜单可反复打开）：
                                                    // 给处理器自己一份引用计数，
                                                    // 而不是把构建器的捕获移动出来
                                                    let weak_self = weak_self.clone();
                                                    let name = name.clone();
                                                    move |_, window, cx| {
                                                        if let Some(entity) = weak_self.upgrade() {
                                                            let name = name.clone();
                                                            entity.update(cx, move |this, cx| {
                                                                this.rename_popover_playlist =
                                                                    Some(pl_id);
                                                                this.rename_playlist_input
                                                                    .read(cx)
                                                                    .focus_handle()
                                                                    .focus(window, cx);

                                                                this.rename_playlist_input.update(
                                                                    cx,
                                                                    move |input, cx| {
                                                                        input.set_value(cx, name);
                                                                    },
                                                                );

                                                                cx.notify();
                                                            });
                                                        }
                                                    }
                                                },
                                            ))
                                        })
                                        .item(menu_item(
                                            "export_playlist",
                                            Some(FILE_EXPORT),
                                            tr!("EXPORT_PLAYLIST", "Export to M3U"),
                                            {
                                                let playlist_label = playlist_label.clone();
                                                move |_, _, cx| {
                                                    if let Err(err) =
                                                        export_playlist(cx, pl_id, &playlist_label)
                                                    {
                                                        emit_toast(Toast::error(tr!(
                                                            "EXPORT_PLAYLIST_FAILED",
                                                            "Failed to export playlist"
                                                        )));
                                                        tracing::error!(
                                                            ?err,
                                                            "playlist export failed"
                                                        );
                                                    }
                                                }
                                            },
                                        ))
                                        .when(!is_system_playlist, |menu| {
                                            if pending_delete_open {
                                                let weak_for_delete = menu_weak_entity.clone();
                                                menu.item(
                                                    menu_item(
                                                        "delete_playlist_confirm",
                                                        Some(CROSS),
                                                        tr!(
                                                            "DELETE_PLAYLIST_CONFIRM",
                                                            "Click again to delete"
                                                        ),
                                                        move |_, _, cx| {
                                                            if let Some(entity) =
                                                                weak_for_delete.upgrade()
                                                            {
                                                                entity.update(cx, |this, cx| {
                                                                    this.clear_pending_delete_playlist(cx);
                                                                });
                                                            }
                                                            delete_playlist_and_refresh(pl_id, cx);
                                                        },
                                                    )
                                                    .text_color(theme.status_error)
                                                    .icon_color(theme.status_error),
                                                )
                                            } else {
                                                let weak_for_confirm = menu_weak_entity.clone();
                                                menu.item(menu_item(
                                                    "delete_playlist",
                                                    Some(CROSS),
                                                    tr!("DELETE_PLAYLIST", "Delete playlist"),
                                                    move |_, _, cx| {
                                                        if let Some(entity) =
                                                            weak_for_confirm.upgrade()
                                                        {
                                                            entity.update(cx, |this, cx| {
                                                                this.pending_delete_playlist =
                                                                    Some(pl_id);
                                                                cx.notify();
                                                            });
                                                        }
                                                        cx.stop_propagation();
                                                    },
                                                ))
                                            }
                                        }),
                                    )
                                    .into_any_element()
                            }),
                    )
                    .when(rename_open && !is_system_playlist, |this| {
                        this.child(
                            popover()
                                .position(PopoverPosition::RightTop)
                                .edge_offset(px(12.0))
                                .on_dismiss(move |_, cx| {
                                    if let Some(entity) = weak_self2.upgrade() {
                                        entity.update(cx, |this, cx| this.close_rename_popover(cx));
                                    }
                                })
                                .min_w(px(250.0))
                                .flex()
                                .flex_col()
                                .gap(px(6.0))
                                .on_any_mouse_down(|_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.close_rename_popover(cx);
                                }))
                                .child(rename_input.clone())
                                .child(
                                    div()
                                        .flex()
                                        .justify_end()
                                        .gap(px(6.0))
                                        .child(
                                            button()
                                                .id(("cancel-rename", pl_id as u64))
                                                .child(tr!("CANCEL"))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.close_rename_popover(cx);
                                                })),
                                        )
                                        .child(
                                            button()
                                                .id(("rename-playlist", pl_id as u64))
                                                .intent(ButtonIntent::Primary)
                                                .child(tr!("RENAME", "Rename"))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.handle_rename_submit(cx);
                                                })),
                                        ),
                                ),
                        )
                    })
                    .child(DropIndicator::with_state(
                        item_state.is_drop_target_before,
                        item_state.is_drop_target_after,
                        theme.button_primary,
                    )),
            );
        }

        let popover_open = self.popover_open;
        let new_playlist_input = self.new_playlist_input.clone();
        let weak_self = cx.entity().downgrade();

        let new_pl_label = tr!("NEW_PLAYLIST", "New Playlist");
        main = main.child(
            div()
                .relative()
                .child(
                    sidebar_item("new-playlist-btn")
                        .icon(PLUS)
                        .when(collapsed, |this| {
                            this.collapsed().collapsed_label(new_pl_label.clone())
                        })
                        .when(!collapsed, |this| this.child(new_pl_label))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();

                                this.popover_open = !popover_open;
                                if !popover_open {
                                    this.new_playlist_input
                                        .read(cx)
                                        .focus_handle()
                                        .focus(window, cx);
                                }
                                cx.notify();
                            }),
                        ),
                )
                .when(popover_open, |this| {
                    let weak_self_for_dismiss = weak_self.clone();
                    this.child(
                        popover()
                            .position(PopoverPosition::RightTop)
                            .edge_offset(px(12.0))
                            .on_dismiss(move |_, cx| {
                                if let Some(entity) = weak_self_for_dismiss.upgrade() {
                                    entity.update(cx, |this, cx| this.close_popover(cx));
                                }
                            })
                            .min_w(px(250.0))
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .on_any_mouse_down(|_, _, cx| {
                                cx.stop_propagation();
                            })
                            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.close_popover(cx);
                            }))
                            .child(new_playlist_input.clone())
                            .child(
                                div()
                                    .flex()
                                    .justify_end()
                                    .gap(px(6.0))
                                    .child(
                                        button()
                                            .id("cancel-playlist")
                                            .child(tr!("CANCEL", "Cancel"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.close_popover(cx);
                                            })),
                                    )
                                    .child(
                                        button()
                                            .id("create-playlist")
                                            .intent(ButtonIntent::Primary)
                                            .child(tr!("CREATE", "Create"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.handle_submit(cx);
                                            })),
                                    ),
                            ),
                    )
                }),
        );

        div()
            .gap(px(2.0))
            .mt(px(-6.0))
            .flex()
            .flex_col()
            .w_full()
            .flex_grow(1.0)
            .min_h(px(0.0))
            .relative()
            .child(main)
            .when(!collapsed, |this| {
                this.child(floating_scrollbar("playlist_list_scrollbar", scroll_handle))
            })
    }
}
