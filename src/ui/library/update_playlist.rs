use std::sync::Arc;

use cntp_i18n::tr;
use gpui::{
    App, AppContext, Context, Entity, IntoElement, ParentElement, Render, Styled, Window, div, px,
};
use nucleo::Utf32String;
use tracing::error;

use crate::ui::{
    components::{
        icons::PLAYLIST_ADD,
        modal::modal,
        palette::{ExtraItem, ExtraItemProvider, FinderItemLeft, Palette},
    },
    library_access::{LibraryAccess, is_duplicate_playlist_name, playlist_name_taken_toast},
    models::Models,
};
use meliora_core::toasts::emit_toast;
use meliora_library::{Pool, db, playlist::import_playlist, types::PlaylistTarget};

type MatcherFunc = Box<dyn Fn(&Arc<PlaylistTarget>, &mut App) -> Utf32String + 'static>;
type OnAccept = Box<dyn Fn(&Arc<PlaylistTarget>, &mut App) + 'static>;

pub struct UpdatePlaylist {
    show: Entity<bool>,
    palette: Entity<Palette<PlaylistTarget, MatcherFunc, OnAccept>>,
    load_generation: u64,
}

impl UpdatePlaylist {
    fn load_playlist_targets(&mut self, cx: &mut Context<Self>) {
        self.load_generation = self.load_generation.wrapping_add(1);
        let generation = self.load_generation;
        let pool = cx.global::<Pool>().0.clone();
        let palette = self.palette.clone();

        palette.update(cx, |palette, cx| {
            cx.emit(Vec::<Arc<PlaylistTarget>>::new());
            palette.reset(cx);
        });

        cx.spawn(async move |this, cx| {
            let result = meliora_core::RUNTIME
                .spawn(async move { db::list_playlist_targets(&pool).await })
                .await;

            let _ = this.update(cx, |this, cx| {
                if this.load_generation != generation || !*this.show.read(cx) {
                    return;
                }

                let playlists = match result {
                    Ok(Ok(playlists)) => playlists,
                    Ok(Err(err)) => {
                        error!("Failed to load playlists for the update dialog: {err}");
                        return;
                    }
                    Err(err) => {
                        error!("Playlist loading task failed: {err}");
                        return;
                    }
                };

                this.palette.update(cx, |_, cx| {
                    let new_playlists = playlists.into_iter().map(Arc::new).collect::<Vec<_>>();
                    cx.emit(new_playlists);
                });
                cx.notify();
            });
        })
        .detach();
    }

    pub fn new(cx: &mut App, show: Entity<bool>) -> Entity<Self> {
        cx.new(|cx| {
            cx.observe(&show, move |this: &mut Self, show, cx| {
                if !*show.read(cx) {
                    this.load_generation = this.load_generation.wrapping_add(1);
                    return;
                }
                this.load_playlist_targets(cx);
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

            // 构造时保持空列表，打开后由 show 观察者异步加载最新歌单目标。
            let items: Vec<Arc<PlaylistTarget>> = Vec::new();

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

            Self {
                show,
                palette,
                load_generation: 0,
            }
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
