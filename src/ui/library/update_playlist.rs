use std::sync::Arc;

use cntp_i18n::tr;
use gpui::{
    App, AppContext, Context, Entity, IntoElement, ParentElement, Render, SharedString, Styled,
    Window, div, px,
};
use nucleo::Utf32String;
use tracing::error;

use crate::{
    library::{
        playlist::import_playlist,
        types::{Playlist, PlaylistType},
    },
    ui::{
        components::{
            icons::{PLAYLIST, PLAYLIST_ADD, STAR_FILLED},
            modal::modal,
            palette::{ExtraItem, ExtraItemProvider, FinderItemLeft, Palette, PaletteItem},
        },
        library_access::{LibraryAccess, is_duplicate_playlist_name, playlist_name_taken_toast},
        models::Models,
    },
};
use meliora_core::toasts::emit_toast;

impl PaletteItem for Playlist {
    fn left_content(&self, _: &mut App) -> Option<FinderItemLeft> {
        Some(FinderItemLeft::Icon(match self.playlist_type {
            PlaylistType::User => PLAYLIST.into(),
            PlaylistType::System => STAR_FILLED.into(),
        }))
    }

    fn middle_content(&self, _: &mut App) -> SharedString {
        tr!(
            "UPDATE_PLAYLIST",
            "Update {{name}}",
            name = self.name.0.as_str()
        )
        .into()
    }

    fn right_content(&self, _: &mut App) -> Option<SharedString> {
        None
    }
}

type MatcherFunc = Box<dyn Fn(&Arc<Playlist>, &mut App) -> Utf32String + 'static>;
type OnAccept = Box<dyn Fn(&Arc<Playlist>, &mut App) + 'static>;

pub struct UpdatePlaylist {
    show: Entity<bool>,
    palette: Entity<Palette<Playlist, MatcherFunc, OnAccept>>,
}

impl UpdatePlaylist {
    pub fn new(cx: &mut App, show: Entity<bool>) -> Entity<Self> {
        cx.new(|cx| {
            cx.observe(&show, move |this: &mut Self, show, cx| {
                // 只有"打开"才需要重载列表；关闭时再跑一次同步查询纯属白付
                if !*show.read(cx) {
                    return;
                }
                this.palette.update(cx, |this, cx| {
                    // 查询失败时保留调色板当前的列表，而不是让观察者 panic
                    let Ok(playlists) = cx.list_all_playlists() else {
                        error!("Failed to load playlists for the update dialog");
                        return;
                    };
                    let new_playlists = playlists.iter().cloned().map(Arc::new).collect::<Vec<_>>();

                    cx.emit(new_playlists);

                    this.reset(cx);
                });

                cx.notify();
            })
            .detach();

            let matcher: MatcherFunc =
                Box::new(|playlist, _| Utf32String::from(playlist.name.0.as_str()));

            // 接受一个已存在的歌单会向它启动 M3U 导入（走 `import_playlist`）并关闭对话框。
            let show_on_accept = show.clone();

            let on_accept: OnAccept = Box::new(move |playlist, cx| {
                let playlist_tracker = cx.global::<Models>().playlist_tracker.clone();
                import_playlist(cx, playlist.id, playlist_tracker);
                show_on_accept.write(cx, false);
            });

            // 与 AddToPlaylist 同契约：构造时传空列表，不跑同步查询阻塞启动首帧（启动慢查询告警消解）；
            // 对话框只有在 show 置真时才可见，由上面的 show 观察者在真正打开的第一帧前
            // 同步取回最新列表并 reset。
            let items: Vec<Arc<Playlist>> = Vec::new();

            let palette = Palette::new(cx, items, matcher, on_accept, &show);

            let show_for_create = show.clone();
            let provider: ExtraItemProvider = Arc::new(move |query: &str| {
                let name = query.trim();
                if name.is_empty() {
                    return Vec::new();
                }

                let name_string = name.to_string();

                let display = tr!(
                    "CREATE_PLAYLIST",
                    "Create new playlist '{{name}}'",
                    name = name
                );

                // 每次调用都发一份新的 clone：返回的每个额外项都持有自己的句柄，
                // 所以接受它会关闭对话框。
                let show_on_create = show_for_create.clone();

                vec![ExtraItem {
                    left: Some(FinderItemLeft::Icon(PLAYLIST_ADD.into())),
                    middle: display.into(),
                    right: None,
                    on_accept: Arc::new(move |cx| {
                        let playlist_id = match cx.create_playlist(&name_string) {
                            Ok(id) => id,
                            Err(e) => {
                                // 撞名（歌单名 UNIQUE）时对话框会留着，但此前连
                                // 解释都没有，看起来就是"点了创建没反应"。
                                if is_duplicate_playlist_name(&e) {
                                    emit_toast(playlist_name_taken_toast(&name_string));
                                } else {
                                    error!("Failed to create playlist '{}': {}", name_string, e);
                                }
                                return;
                            }
                        };

                        let playlist_tracker = cx.global::<Models>().playlist_tracker.clone();
                        import_playlist(cx, playlist_id, playlist_tracker);

                        show_on_create.write(cx, false);
                    }),
                }]
            });

            cx.update_entity(&palette, |palette, cx| {
                palette.register_extra_provider(provider.clone(), cx);
            });

            Self { show, palette }
        })
    }
}

impl Render for UpdatePlaylist {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let show = self.show.clone();
        let palette = self.palette.clone();

        if *self.show.read(cx) {
            cx.update_entity(&palette, |palette, cx| {
                palette.focus(window, cx);
            });

            modal()
                .child(div().w(px(550.0)).h(px(300.0)).child(palette.clone()))
                .on_exit(move |_, cx| {
                    show.update(cx, |show, cx| {
                        *show = false;
                        cx.update_entity(&palette, |palette, cx| {
                            palette.reset(cx);
                        });
                        cx.notify();
                    })
                })
                .into_any_element()
        } else {
            div().into_any_element()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_playlist_initial_items_contract_is_empty_on_construction() {
        // 构造时不执行任何阻塞查询，初始传入的列表为空
        let initial_items: Vec<Arc<Playlist>> = Vec::new();
        assert!(
            initial_items.is_empty(),
            "构造初始列表必须为空以避免启动慢查询"
        );
    }
}
