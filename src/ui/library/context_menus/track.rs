use std::{rc::Rc, sync::Arc};

use cntp_i18n::tr;
use gpui::prelude::FluentBuilder;
use gpui::{IntoElement, RenderOnce, SharedString, Window};

use crate::ui::{
    components::{
        context::ContextMenuBuilder,
        icons::{DISC, FOLDER_SEARCH, PLAY, PLAYLIST_ADD, PLAYLIST_REMOVE, PLUS, USERS},
        menu::{menu, menu_item, menu_separator},
    },
    models::{Models, is_song_liked, is_track_available_snapshot, toggle_like_by_id},
    util::reveal_path_for_file_manager,
};
use meliora_library::types::Track;

use super::{
    PlaylistMenuInfo, TrackContextMenuContext, like_toggle_icon_and_label, navigate_to_track_album,
    navigate_to_track_artist, open_add_to_playlist, play_track_next, play_track_now, queue_track,
    remove_from_playlist, rescan_track, track_show_in_file_manager_label,
};
use meliora_library::Pool;

#[derive(IntoElement)]
pub struct TrackContextMenu {
    track: Rc<Track>,
    is_available: bool,
    is_liked: Option<i64>,
    context: TrackContextMenuContext,
    playlist_info: Option<PlaylistMenuInfo>,
}

impl TrackContextMenu {
    /// 为表格行构造曲目右键菜单。行以 `Arc` 引用计数进入构建器；完整的 `Track`
    /// （含 PathBuf）只在菜单真正打开时才深拷贝，而不是表格渲染时每行每帧一次。
    pub(crate) fn for_table(
        track: Arc<Track>,
        is_available: bool,
        context: &TrackContextMenuContext,
    ) -> ContextMenuBuilder {
        let context = context.clone();
        // 菜单打开期间构建器每次渲染都重跑，所以它的函数体只能读缓存/快照——
        // 不得有阻塞查询或系统调用。
        Rc::new(move |_, cx| {
            // 用缓存的已点赞集合：这里跑 DB 查询会阻塞 UI 线程（见 is_song_liked 的文档）
            let is_liked = is_song_liked(cx, track.id);
            // 深拷贝推迟到菜单打开时；每帧成本只是 Arc 引用计数
            let track = Rc::new((*track).clone());
            Self::new(track, is_available, is_liked, context.clone(), None).into_any_element()
        })
    }

    pub fn new(
        track: Rc<Track>,
        is_available: bool,
        is_liked: Option<i64>,
        context: TrackContextMenuContext,
        playlist_info: Option<PlaylistMenuInfo>,
    ) -> Self {
        Self {
            track,
            is_available,
            is_liked,
            context,
            playlist_info,
        }
    }
}

impl RenderOnce for TrackContextMenu {
    fn render(self, _window: &mut Window, cx: &mut gpui::App) -> impl IntoElement {
        let track = self.track.clone();
        let track_for_play = self.track.clone();
        let track_for_next = self.track.clone();
        let track_for_queue = self.track.clone();
        let track_for_artist = self.track.clone();
        let track_for_album = self.track.clone();
        let track_for_reveal = self.track.clone();
        let track_for_rescan = self.track.clone();
        let can_go_to_artist = self.context.show_go_to_artist
            && track
                .artist_names
                .as_ref()
                .is_some_and(|names| !names.0.is_empty());
        let can_go_to_album = track_for_album.album_id.is_some();
        // 只读快照：菜单保持打开时每次重绘都会跑这里，绝不能做 DB 查询或
        // `path.exists()` 之类的系统调用（艺术家项同理，按曲目字段判断）。
        let can_reveal_track = is_track_available_snapshot(cx, &track_for_reveal);
        let play_from_here = self.context.play_from_here.clone();
        let playlist_info = self.playlist_info;
        let is_available = self.is_available;
        let is_liked = self.is_liked;
        let like_track_id = self.track.id;
        let (like_icon, like_label) = like_toggle_icon_and_label(is_liked);

        menu()
            .item(
                menu_item("track_play", Some(PLAY), tr!("PLAY"), move |_, _, cx| {
                    play_track_now(cx, &track_for_play);
                })
                .disabled(!is_available),
            )
            .item(
                menu_item(
                    "track_play_next",
                    None::<SharedString>,
                    tr!("PLAY_NEXT", "Play next"),
                    move |_, _, cx| {
                        play_track_next(cx, &track_for_next);
                    },
                )
                .disabled(!is_available),
            )
            .when_some(play_from_here, |menu, play_from_here| {
                menu.item(
                    menu_item(
                        "track_play_from_here",
                        None::<&str>,
                        tr!("PLAY_FROM_HERE", "Play from here"),
                        move |_, _, cx| play_from_here(cx, &track),
                    )
                    .disabled(!is_available),
                )
            })
            .item(
                menu_item(
                    "track_add_to_queue",
                    Some(PLUS),
                    tr!("ADD_TO_QUEUE", "Add to queue"),
                    move |_, _, cx| {
                        queue_track(cx, &track_for_queue);
                    },
                )
                .disabled(!is_available),
            )
            .item(menu_separator())
            .when(self.context.show_go_to_artist, |menu| {
                menu.item(
                    menu_item(
                        "track_go_to_artist",
                        Some(USERS),
                        tr!("GO_TO_ARTIST"),
                        move |ev, _, cx| {
                            navigate_to_track_artist(cx, &track_for_artist, ev.position());
                        },
                    )
                    .disabled(!can_go_to_artist),
                )
            })
            .when(self.context.show_go_to_album, |menu| {
                menu.item(
                    menu_item(
                        "track_go_to_album",
                        Some(DISC),
                        tr!("GO_TO_ALBUM"),
                        move |_, _, cx| {
                            navigate_to_track_album(cx, &track_for_album);
                        },
                    )
                    .disabled(!can_go_to_album),
                )
            })
            .item(
                menu_item(
                    "track_show_in_file_manager",
                    Some(FOLDER_SEARCH),
                    track_show_in_file_manager_label(),
                    move |_, _, cx| {
                        reveal_path_for_file_manager(track_for_reveal.location.as_path(), cx);
                    },
                )
                .disabled(!can_reveal_track),
            )
            .item(menu_item(
                "track_rescan",
                None::<SharedString>,
                tr!("RESCAN_TRACK", "Rescan track"),
                move |_, _, cx| {
                    rescan_track(cx, &track_for_rescan);
                },
            ))
            .item(menu_separator())
            .item(
                menu_item(
                    "track_toggle_like",
                    Some(like_icon),
                    like_label,
                    move |_, _, cx| {
                        toggle_like_by_id(like_track_id, is_liked, cx);
                    },
                )
                .disabled(!is_available),
            )
            .item(
                menu_item(
                    "track_add_to_playlist",
                    Some(PLAYLIST_ADD),
                    tr!("ADD_TO_PLAYLIST", "Add to playlist"),
                    move |_, _, cx| {
                        open_add_to_playlist(vec![like_track_id], cx);
                    },
                )
                .disabled(!is_available),
            )
            .when_some(playlist_info, |menu, info| {
                let playlist_tracker = cx.global::<Models>().playlist_tracker.clone();
                let pool = cx.global::<Pool>().0.clone();

                // 不按 `is_available` 禁用：从歌单移除是纯 DB 操作，文件缺失
                // （离线盘/文件被移走）恰恰是用户最需要清掉这条记录的场景。
                menu.item(menu_item(
                    "track_remove_from_playlist",
                    Some(PLAYLIST_REMOVE),
                    tr!("REMOVE_FROM_PLAYLIST", "Remove from playlist"),
                    move |_, _, cx| {
                        remove_from_playlist(
                            info.item_id,
                            info.id,
                            pool.clone(),
                            playlist_tracker.clone(),
                            cx,
                        );
                    },
                ))
            })
    }
}
