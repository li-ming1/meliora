pub mod album;
pub mod info_section;
pub mod track;

use std::{path::PathBuf, rc::Rc, sync::Arc};

use camino::Utf8PathBuf;
use cntp_i18n::{I18nString, tr};
use gpui::{App, Entity, Pixels, Point, SharedString};

use crate::ui::{
    availability::is_track_available,
    components::icons::{STAR, STAR_FILLED},
    library::add_to_playlist::{open_add_album_to_playlist, open_add_to_playlist},
    library_access::LibraryAccess,
    models::{Models, PlaylistInfoTransfer},
    navigation::ViewSwitchMessage,
    queue_actions::QueueIntent,
};
use meliora_library::{
    db::{self},
    playlist::announce_playlist_update,
    scan::ScanInterface,
    types::{Album, Track},
};
use meliora_playback::{interface::PlaybackInterface, queue::QueueItemData};

#[derive(Clone, Copy)]
pub struct PlaylistMenuInfo {
    pub id: i64,
    pub item_id: i64,
}

type TrackPlayFromHereHandler = Rc<dyn Fn(&mut App, &Track) + 'static>;

/// 库曲目 → 队列项。不做逐曲目的 `Path::exists` 探测：调用方交来的是整张表/整个歌单
/// （大库下一次点击就是 10k 次 stat），而播放引擎会跳过已丢失的文件。
/// 行的可用性用户从行数据里本来就看得见。
pub fn queue_items_from_tracks(tracks: &[Track]) -> Vec<QueueItemData> {
    tracks
        .iter()
        .map(|track| {
            let item = QueueItemData::new(track.location.clone(), Some(track.id), track.album_id);
            item.set_known_duration(Some(track.duration));
            item
        })
        .collect()
}

/// 歌单行 → 队列项，`queue_items_from_tracks` 的 `PlaylistTrackRow` 姊妹。
/// 不做逐行 `exists()` 探测：调用方交来整张歌单，播放引擎会跳过已丢失的文件。
pub fn queue_items_from_playlist_rows(rows: &[db::PlaylistTrackRow]) -> Vec<QueueItemData> {
    rows.iter()
        .map(|row| {
            QueueItemData::new(
                row.location.clone().into(),
                Some(row.track_id),
                Some(row.album_id),
            )
        })
        .collect()
}

fn queue_item_data(location: PathBuf, id: i64, album_id: Option<i64>) -> QueueItemData {
    QueueItemData::new(location, Some(id), album_id)
}

#[derive(Clone, Default)]
pub struct TrackContextMenuContext {
    pub show_go_to_album: bool,
    pub show_go_to_artist: bool,
    pub play_from_here: Option<TrackPlayFromHereHandler>,
}

#[derive(Clone, Copy)]
pub struct AlbumContextMenuContext {
    pub show_go_to_artist: bool,
}

impl Default for AlbumContextMenuContext {
    fn default() -> Self {
        Self {
            show_go_to_artist: true,
        }
    }
}

/// 专辑、歌单和文件浏览共用同一组列表操作。登记时决定先后，执行时再读取播放状态。
pub(super) enum BatchAction {
    PlayNow,
    PlayNext,
    Enqueue,
    Replace,
    ReplaceFrom(PathBuf),
    Shuffle,
}

impl BatchAction {
    pub(super) fn intent(&self) -> QueueIntent {
        match self {
            Self::PlayNext | Self::Enqueue => QueueIntent::Add,
            Self::PlayNow | Self::Replace | Self::ReplaceFrom(_) | Self::Shuffle => {
                QueueIntent::Play
            }
        }
    }

    pub(super) fn apply(self, cx: &mut App, items: Vec<QueueItemData>) {
        let playback = cx.global::<PlaybackInterface>();
        match self {
            Self::PlayNow => playback.queue_and_play(items),
            Self::PlayNext => playback.insert_next(items),
            Self::Enqueue => playback.queue_list(items),
            Self::Replace => playback.replace_queue(items),
            Self::ReplaceFrom(path) => {
                if let Some(index) = items.iter().position(|item| item.get_path() == &path) {
                    playback.replace_queue_with_index(items, index);
                } else {
                    playback.replace_queue(items);
                }
            }
            Self::Shuffle => playback.shuffle_queue(items),
        }
    }
}

pub fn play_from_track(cx: &mut App, track: &Track, queue_items: Vec<QueueItemData>) {
    if !is_track_available(track) || queue_items.is_empty() {
        return;
    }
    let action = BatchAction::ReplaceFrom(track.location.clone());
    QueueIntent::Play.run(cx, move |cx| action.apply(cx, queue_items));
}

pub fn play_from_track_listing(
    cx: &mut App,
    track: &Track,
    playlist_id: Option<i64>,
    queue_context: Option<Arc<Vec<Track>>>,
) {
    let pool = cx.global::<meliora_library::Pool>().0.clone();
    let track = track.clone();
    let album_id = track.album_id;
    let task = meliora_core::RUNTIME.spawn(async move {
        let items = if let Some(tracks) = queue_context {
            queue_items_from_tracks(&tracks)
        } else if let Some(playlist_id) = playlist_id {
            let rows = db::list_playlist_tracks(&pool, playlist_id).await?;
            queue_items_from_playlist_rows(&rows)
        } else if let Some(album_id) = album_id {
            let tracks = db::list_tracks_in_album(&pool, album_id).await?;
            queue_items_from_tracks(&tracks)
        } else {
            vec![queue_item_data(track.location.clone(), track.id, album_id)]
        };
        Ok::<_, sqlx::Error>((track, items))
    });
    QueueIntent::Play.after(cx, task, |cx, loaded| match loaded {
        Ok((track, items)) if !items.is_empty() && is_track_available(&track) => {
            BatchAction::ReplaceFrom(track.location).apply(cx, items);
        }
        Ok(_) => {}
        Err(err) => tracing::warn!("track listing load failed: {err}"),
    });
}

/// 曲目点赞/取消赞切换用的星标图标与本地化标签，按当前已点赞状态取键
/// （已点赞行的 id，未点赞时为 `None`）。
pub(crate) fn like_toggle_icon_and_label(is_liked: Option<i64>) -> (&'static str, I18nString) {
    if is_liked.is_some() {
        (STAR_FILLED, tr!("UNLIKE"))
    } else {
        (STAR, tr!("LIKE"))
    }
}

pub fn track_show_in_file_manager_label() -> SharedString {
    if cfg!(target_os = "macos") {
        tr!("SHOW_IN_FINDER", "Show in Finder").into()
    } else if cfg!(target_os = "windows") {
        tr!("SHOW_IN_FILE_EXPLORER", "Show in File Explorer").into()
    } else {
        tr!("SHOW_IN_FILE_MANAGER", "Show in File Manager").into()
    }
}

pub fn remove_from_playlist(
    item_id: i64,
    playlist_id: i64,
    pool: sqlx::SqlitePool,
    playlist_tracker: Entity<PlaylistInfoTransfer>,
    cx: &mut App,
) {
    cx.spawn(async move |cx| {
        let task = meliora_core::RUNTIME
            .spawn(async move { db::remove_playlist_item(&pool, item_id).await });

        match task.await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                tracing::error!("could not remove track from playlist: {err:?}");
                return;
            }
            Err(err) => {
                tracing::error!("remove-from-playlist task panicked: {err:?}");
                return;
            }
        }

        announce_playlist_update(&playlist_tracker, cx, playlist_id);
    })
    .detach();
}

pub(crate) fn play_now(cx: &mut App, data: QueueItemData) {
    // 追加与开播是播放线程内的一个原子命令：不再先猜长度再发 Jump。
    QueueIntent::Play.run(cx, move |cx| {
        cx.global::<PlaybackInterface>().queue_and_play(vec![data]);
    });
}

pub(crate) fn play_next(cx: &mut App, data: QueueItemData) {
    QueueIntent::Add.run(cx, move |cx| {
        cx.global::<PlaybackInterface>().insert_next(vec![data]);
    });
}

pub(crate) fn queue_item(cx: &mut App, data: QueueItemData) {
    QueueIntent::Add.run(cx, move |cx| cx.global::<PlaybackInterface>().queue(data));
}

fn play_track_now(cx: &mut App, track: &Track) {
    let data = queue_item_data(track.location.clone(), track.id, track.album_id);
    play_now(cx, data);
}

pub fn play_track_next(cx: &mut App, track: &Track) {
    let data = queue_item_data(track.location.clone(), track.id, track.album_id);
    play_next(cx, data);
}

/// 只持 track_id 的调用方（搜索面板中键）用：曲目加载与队列插入都异步，
/// 避免在 UI 线程 `block_on` 取完整 Track。
pub(crate) fn play_track_next_by_id(cx: &mut App, track_id: i64) {
    let pool = cx.global::<meliora_library::Pool>().0.clone();
    let task =
        meliora_core::RUNTIME.spawn(async move { db::get_track_by_id(&pool, track_id).await });
    QueueIntent::Add.after(cx, task, |cx, loaded| match loaded {
        Ok(track) => {
            let item = queue_item_data(track.location.clone(), track.id, track.album_id);
            cx.global::<PlaybackInterface>().insert_next(vec![item]);
        }
        Err(err) => tracing::warn!("track load failed for play next: {err}"),
    });
}

fn queue_track(cx: &mut App, track: &Track) {
    let data = queue_item_data(track.location.clone(), track.id, track.album_id);
    queue_item(cx, data);
}

pub(crate) fn navigate_to_track_artist(cx: &mut App, track: &Track, position: Point<Pixels>) {
    let Ok(artists) = cx.artist_ids_for_track(track.id) else {
        return;
    };

    navigate_to_artists(cx, artists, position);
}

pub(crate) fn navigate_to_track_album(cx: &mut App, track: &Track) {
    navigate_to_album(cx, track, None);
}

fn switch_to_album(cx: &mut App, album_id: i64, target_track_id: Option<i64>) {
    let switcher = cx.global::<Models>().switcher_model.clone();
    switcher.update(cx, |_, cx| {
        cx.emit(ViewSwitchMessage::Release(album_id, target_track_id));
    });
}

fn navigate_to_album(cx: &mut App, track: &Track, target_track_id: Option<i64>) {
    let Some(album_id) = track.album_id else {
        return;
    };

    switch_to_album(cx, album_id, target_track_id);
}

pub(crate) fn navigate_to_track_album_and_reveal(cx: &mut App, track: &Track) {
    navigate_to_album(cx, track, Some(track.id));
}

/// 文件行已持有 `TrackRef` 的 album/track 身份，不必再回库取完整 `Track`。
pub(crate) fn navigate_to_album_and_reveal(cx: &mut App, album_id: i64, track_id: i64) {
    switch_to_album(cx, album_id, Some(track_id));
}

pub(crate) fn navigate_to_album_artists(cx: &mut App, album_id: i64, position: Point<Pixels>) {
    let Ok(artists) = cx.artist_ids_for_album(album_id) else {
        return;
    };

    navigate_to_artists(cx, artists, position);
}

pub(crate) fn navigate_to_artists(
    cx: &mut App,
    artists: Vec<(i64, String)>,
    position: Point<Pixels>,
) {
    match artists.as_slice() {
        [] => {}
        [(id, _)] => navigate_to_artist(cx, *id),
        _ => {
            let model = cx.global::<Models>().artist_picker_model.clone();
            model.update(cx, |m, cx| {
                *m = Some((
                    position,
                    artists
                        .into_iter()
                        .map(|(id, name)| (id, name.into()))
                        .collect(),
                ));
                cx.notify();
            });
        }
    }
}

pub(crate) fn navigate_to_artist(cx: &mut App, artist_id: i64) {
    let switcher = cx.global::<Models>().switcher_model.clone();
    switcher.update(cx, |_, cx| {
        cx.emit(ViewSwitchMessage::Artist(artist_id));
    });
}

pub(crate) fn load_album_queue_items(
    cx: &App,
    album_id: i64,
) -> tokio::task::JoinHandle<sqlx::Result<Vec<QueueItemData>>> {
    let pool = cx.global::<meliora_library::Pool>().0.clone();
    meliora_core::RUNTIME.spawn(async move {
        let tracks = db::list_tracks_in_album(&pool, album_id).await?;
        Ok(queue_items_from_tracks(&tracks))
    })
}

fn spawn_album_queue_action(cx: &mut App, album_id: i64, action: BatchAction) {
    let task = load_album_queue_items(cx, album_id);
    action
        .intent()
        .after(cx, task, move |cx, loaded| match loaded {
            Ok(items) if !items.is_empty() => action.apply(cx, items),
            Ok(_) => {}
            Err(err) => tracing::warn!("album tracks load failed: {err}"),
        });
}

fn play_album_now(cx: &mut App, album: &Album) {
    spawn_album_queue_action(cx, album.id, BatchAction::Replace);
}

pub fn play_album_next(cx: &mut App, album: &Album) {
    play_album_next_by_id(cx, album.id);
}

pub(crate) fn play_album_next_by_id(cx: &mut App, album_id: i64) {
    spawn_album_queue_action(cx, album_id, BatchAction::PlayNext);
}

fn shuffle_album(cx: &mut App, album: &Album) {
    spawn_album_queue_action(cx, album.id, BatchAction::Shuffle);
}

fn queue_album(cx: &mut App, album: &Album) {
    spawn_album_queue_action(cx, album.id, BatchAction::Enqueue);
}

pub(crate) fn rescan_album(cx: &App, album: &Album) {
    let paths = match cx.list_album_paths(album.id) {
        Ok(paths) => paths,
        Err(err) => {
            tracing::error!("could not list paths for album rescan: {err:?}");
            return;
        }
    };

    let utf8_paths: Vec<Utf8PathBuf> = paths.into_iter().map(Utf8PathBuf::from).collect();
    cx.global::<ScanInterface>().rescan_paths(utf8_paths);
}

pub(crate) fn rescan_track(cx: &App, track: &Track) {
    let path = match Utf8PathBuf::from_path_buf(track.location.clone()) {
        Ok(path) => path,
        Err(path) => {
            tracing::error!("cannot rescan track with non-UTF-8 path: {:?}", path);
            return;
        }
    };

    cx.global::<ScanInterface>().rescan_paths(vec![path]);
}
