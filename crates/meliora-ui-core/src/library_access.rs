//! UI 线程上的数据库访问：为 [`gpui::App`] 实现的 [`LibraryAccess`] trait，
//! 外加围绕它的 UI 线程阻塞测量。
//!
//! 住在 UI 层（从 `library::db` 搬出来）是因为这个 trait 会在 UI 线程上同步地把
//! 查询结果交给视图代码——留在这里是为了让数据库层不沾 gpui 依赖。

use std::{
    future::Future,
    path::Path,
    pin::{Pin, pin},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use cntp_i18n::tr;
use gpui::App;
use rustc_hash::FxHashSet;

use meliora_core::toasts::Toast;
use meliora_library::{
    Pool,
    db::{self, LikedTrackSortMethod, PlaylistTrackRow, PlaylistTrackSortMethod},
    types::{Album, Artist, ArtistWithCounts, Playlist, PlaylistItem, Track},
};

// Phase B2：实现迁 meliora-library::db（唯一消费者曾是 member 测试），
// UI 侧经此处 re-export 保持既有路径。
pub use meliora_library::db::is_duplicate_playlist_name;

pub trait LibraryAccess {
    fn list_tracks_in_album(&self, album_id: i64) -> sqlx::Result<Arc<Vec<Track>>>;
    fn get_album_by_id(&self, album_id: i64) -> sqlx::Result<Arc<Album>>;
    fn get_artist_by_id(&self, artist_id: i64) -> sqlx::Result<Arc<Artist>>;
    fn get_track_by_id(&self, track_id: i64) -> sqlx::Result<Arc<Track>>;
    fn get_track_by_path(&self, path: &Path) -> sqlx::Result<Option<Arc<Track>>>;
    fn create_playlist(&self, name: &str) -> sqlx::Result<i64>;
    fn delete_playlist(&self, playlist_id: i64) -> sqlx::Result<()>;
    fn rename_playlist(&self, playlist_id: i64, name: &str) -> sqlx::Result<()>;
    fn list_all_playlists(&self) -> sqlx::Result<Arc<Vec<Playlist>>>;
    fn list_playlist_tracks(&self, playlist_id: i64) -> sqlx::Result<Arc<Vec<PlaylistTrackRow>>>;
    fn list_playlist_tracks_sorted(
        &self,
        playlist_id: i64,
        sort_method: PlaylistTrackSortMethod,
    ) -> sqlx::Result<Arc<Vec<PlaylistTrackRow>>>;
    fn move_playlist_item(&self, item_id: i64, new_position: i64) -> sqlx::Result<()>;
    fn reorder_playlist(&self, playlist_id: i64, new_position: i64) -> sqlx::Result<()>;
    fn get_playlist_item(&self, item_id: i64) -> sqlx::Result<PlaylistItem>;
    fn playlist_has_track(&self, playlist_id: i64, track_id: i64) -> sqlx::Result<Option<i64>>;
    fn playlist_ids_for_track(&self, track_id: i64) -> sqlx::Result<FxHashSet<i64>>;
    fn playlist_contains_all_tracks(
        &self,
        playlist_id: i64,
        track_ids: &[i64],
    ) -> sqlx::Result<bool>;
    fn list_albums_by_artist(&self, artist_id: i64) -> sqlx::Result<Vec<(u32, String)>>;
    fn get_artist_with_counts(&self, artist_id: i64) -> sqlx::Result<Arc<ArtistWithCounts>>;
    fn list_liked_tracks_by_artist(
        &self,
        artist_id: i64,
        sort_method: LikedTrackSortMethod,
    ) -> sqlx::Result<Arc<Vec<Track>>>;
    fn list_standalone_tracks_by_artist(
        &self,
        artist_id: i64,
        sort_method: LikedTrackSortMethod,
    ) -> sqlx::Result<Arc<Vec<Track>>>;
    fn list_all_tracks_by_artist(&self, artist_id: i64) -> sqlx::Result<Arc<Vec<Track>>>;
    fn artist_ids_for_album(&self, album_id: i64) -> sqlx::Result<Vec<(i64, String)>>;
    fn artist_ids_for_track(&self, track_id: i64) -> sqlx::Result<Vec<(i64, String)>>;
    fn list_album_paths(&self, album_id: i64) -> sqlx::Result<Vec<String>>;
}

// ---------------------------------------------------------------------------
// UI 线程数据库阻塞测量
//
// `LibraryAccess for App` 的每个方法都会把 UI 线程停在 `RUNTIME.block_on` 上。
// 准则 §2.3 禁止阻塞主线程、§14 禁止在 UI 热路径上访问数据库，所以这些
// `block_on` 是欠账——但其中哪些值得改成后台加载，是一个靠数据而不是靠直觉回答的
// 问题（§1/§36）。下面经 `blocking_query` 走的那些方法，正是行与视图构建路径会调
// 的那批，也就是调用量的所在；剩下的方法可以用同样的方式加进来。
// ---------------------------------------------------------------------------

/// 慢过这个值的单次查询会带着方法名被记录。
const UI_QUERY_SLOW_MICROS: u64 = 2_000;

/// UI 线程查询的会话累计量，由 `[mem] periodic` 每 30s 读一次当分母。
/// 曾经的"每累计 250ms 报一条曲线"在 29 小时日志语料里**一行都没产出**
/// （累计从未跨过第一个台阶），却让人误以为"有打点就有数据"——改为随探针常报。
static UI_QUERY_CALLS: AtomicU64 = AtomicU64::new(0);
static UI_QUERY_TOTAL_MICROS: AtomicU64 = AtomicU64::new(0);
static UI_QUERY_PEAK_MICROS: AtomicU64 = AtomicU64::new(0);

/// 会话累计：UI 线程查询的调用次数、被停的总毫秒、单次峰值微秒。
/// 与 `[mem] periodic` 一样只在真实进程里存在（探针本体是 `#[cfg(not(test))]`）。
#[cfg(not(test))]
pub fn ui_query_stats() -> (u64, u64, u64) {
    (
        UI_QUERY_CALLS.load(Ordering::Relaxed),
        UI_QUERY_TOTAL_MICROS.load(Ordering::Relaxed) / 1000,
        UI_QUERY_PEAK_MICROS.load(Ordering::Relaxed),
    )
}

/// 跑一次 UI 线程上的数据库查询，并记录它把 UI 线程停了多久。
fn blocking_query<T>(method: &'static str, future: impl Future<Output = T>) -> T {
    // 保留查询各自的借用和返回类型。等待路径只接收栈上固定的 Future，
    // 让不同查询共用同一份运行时调度、计时和慢查询日志代码。
    let mut result = None;
    wait_for_query(method, pin!(async { result = Some(future.await) }));
    result.expect("completed query wrote its result")
}

#[inline(never)]
fn wait_for_query(method: &'static str, query: Pin<&mut dyn Future<Output = ()>>) {
    let started = std::time::Instant::now();
    meliora_core::RUNTIME.block_on(query);
    let micros = started.elapsed().as_micros() as u64;

    UI_QUERY_CALLS.fetch_add(1, Ordering::Relaxed);
    UI_QUERY_TOTAL_MICROS.fetch_add(micros, Ordering::Relaxed);
    UI_QUERY_PEAK_MICROS.fetch_max(micros, Ordering::Relaxed);

    if micros >= UI_QUERY_SLOW_MICROS {
        tracing::warn!(method, micros, "[db] slow ui-thread query");
    }
}

/// 歌单撞名时给用户的提示。**默认文本只在这一处定义**：`cntp_i18n_gen` 把同一键的
/// 第二处默认文本报成 Duplicate definition，所以创建/重命名的几个入口共用这条
/// 消息，而不是各写一份 `tr!`。
pub fn playlist_name_taken_toast(name: &str) -> Toast {
    Toast::warning(tr!(
        "PLAYLIST_NAME_TAKEN",
        "A playlist named \"{{name}}\" already exists",
        name = name
    ))
}

impl LibraryAccess for App {
    fn list_tracks_in_album(&self, album_id: i64) -> sqlx::Result<Arc<Vec<Track>>> {
        let pool: &Pool = self.global();
        blocking_query(
            "list_tracks_in_album",
            db::list_tracks_in_album(&pool.0, album_id),
        )
    }

    fn get_album_by_id(&self, album_id: i64) -> sqlx::Result<Arc<Album>> {
        let pool: &Pool = self.global();
        blocking_query("get_album_by_id", db::get_album_by_id(&pool.0, album_id))
    }

    fn get_artist_by_id(&self, artist_id: i64) -> sqlx::Result<Arc<Artist>> {
        let pool: &Pool = self.global();
        blocking_query("get_artist_by_id", db::get_artist_by_id(&pool.0, artist_id))
    }

    fn get_track_by_id(&self, track_id: i64) -> sqlx::Result<Arc<Track>> {
        let pool: &Pool = self.global();
        blocking_query("get_track_by_id", db::get_track_by_id(&pool.0, track_id))
    }

    fn get_track_by_path(&self, path: &Path) -> sqlx::Result<Option<Arc<Track>>> {
        let pool: &Pool = self.global();
        blocking_query("get_track_by_path", db::get_track_by_path(&pool.0, path))
    }

    fn create_playlist(&self, name: &str) -> sqlx::Result<i64> {
        let pool: &Pool = self.global();
        blocking_query("create_playlist", db::create_playlist(&pool.0, name))
    }

    fn delete_playlist(&self, playlist_id: i64) -> sqlx::Result<()> {
        let pool: &Pool = self.global();
        blocking_query("delete_playlist", db::delete_playlist(&pool.0, playlist_id))
    }

    fn rename_playlist(&self, playlist_id: i64, name: &str) -> sqlx::Result<()> {
        let pool: &Pool = self.global();
        blocking_query(
            "rename_playlist",
            db::rename_playlist(&pool.0, playlist_id, name),
        )
    }

    fn list_all_playlists(&self) -> sqlx::Result<Arc<Vec<Playlist>>> {
        let pool: &Pool = self.global();
        blocking_query("list_all_playlists", db::list_all_playlists(&pool.0))
    }

    fn list_playlist_tracks(&self, playlist_id: i64) -> sqlx::Result<Arc<Vec<PlaylistTrackRow>>> {
        let pool: &Pool = self.global();
        blocking_query(
            "list_playlist_tracks",
            db::list_playlist_tracks(&pool.0, playlist_id),
        )
    }

    fn list_playlist_tracks_sorted(
        &self,
        playlist_id: i64,
        sort_method: PlaylistTrackSortMethod,
    ) -> sqlx::Result<Arc<Vec<PlaylistTrackRow>>> {
        let pool: &Pool = self.global();
        blocking_query(
            "list_playlist_tracks_sorted",
            db::list_playlist_tracks_sorted(&pool.0, playlist_id, sort_method),
        )
    }

    fn move_playlist_item(&self, item_id: i64, new_position: i64) -> sqlx::Result<()> {
        let pool: &Pool = self.global();
        blocking_query(
            "move_playlist_item",
            db::move_playlist_item(&pool.0, item_id, new_position),
        )
    }

    fn reorder_playlist(&self, playlist_id: i64, new_position: i64) -> sqlx::Result<()> {
        let pool: &Pool = self.global();
        blocking_query(
            "reorder_playlist",
            db::reorder_playlist(&pool.0, playlist_id, new_position),
        )
    }

    fn get_playlist_item(&self, item_id: i64) -> sqlx::Result<PlaylistItem> {
        let pool: &Pool = self.global();
        blocking_query("get_playlist_item", db::get_playlist_item(&pool.0, item_id))
    }

    fn playlist_has_track(&self, playlist_id: i64, track_id: i64) -> sqlx::Result<Option<i64>> {
        let pool: &Pool = self.global();
        blocking_query(
            "playlist_has_track",
            db::playlist_has_track(&pool.0, playlist_id, track_id),
        )
    }

    fn playlist_ids_for_track(&self, track_id: i64) -> sqlx::Result<FxHashSet<i64>> {
        let pool: &Pool = self.global();
        blocking_query(
            "playlist_ids_for_track",
            db::playlist_ids_for_track(&pool.0, track_id),
        )
    }

    fn playlist_contains_all_tracks(
        &self,
        playlist_id: i64,
        track_ids: &[i64],
    ) -> sqlx::Result<bool> {
        let pool: &Pool = self.global();
        blocking_query(
            "playlist_contains_all_tracks",
            db::playlist_contains_all_tracks(&pool.0, playlist_id, track_ids),
        )
    }

    fn list_albums_by_artist(&self, artist_id: i64) -> sqlx::Result<Vec<(u32, String)>> {
        let pool: &Pool = self.global();
        blocking_query(
            "list_albums_by_artist",
            db::list_albums_by_artist(&pool.0, artist_id),
        )
    }

    fn get_artist_with_counts(&self, artist_id: i64) -> sqlx::Result<Arc<ArtistWithCounts>> {
        let pool: &Pool = self.global();
        blocking_query(
            "get_artist_with_counts",
            db::get_artist_with_counts(&pool.0, artist_id),
        )
    }

    fn list_liked_tracks_by_artist(
        &self,
        artist_id: i64,
        sort_method: LikedTrackSortMethod,
    ) -> sqlx::Result<Arc<Vec<Track>>> {
        let pool: &Pool = self.global();
        blocking_query(
            "list_liked_tracks_by_artist",
            db::list_liked_tracks_by_artist(&pool.0, artist_id, sort_method),
        )
    }

    fn list_standalone_tracks_by_artist(
        &self,
        artist_id: i64,
        sort_method: LikedTrackSortMethod,
    ) -> sqlx::Result<Arc<Vec<Track>>> {
        let pool: &Pool = self.global();
        blocking_query(
            "list_standalone_tracks_by_artist",
            db::list_standalone_tracks_by_artist(&pool.0, artist_id, sort_method),
        )
    }

    fn list_all_tracks_by_artist(&self, artist_id: i64) -> sqlx::Result<Arc<Vec<Track>>> {
        let pool: &Pool = self.global();
        blocking_query(
            "list_all_tracks_by_artist",
            db::list_all_tracks_by_artist(&pool.0, artist_id),
        )
    }

    fn artist_ids_for_album(&self, album_id: i64) -> sqlx::Result<Vec<(i64, String)>> {
        let pool: &Pool = self.global();
        blocking_query(
            "artist_ids_for_album",
            db::artist_ids_for_album(&pool.0, album_id),
        )
    }

    fn artist_ids_for_track(&self, track_id: i64) -> sqlx::Result<Vec<(i64, String)>> {
        let pool: &Pool = self.global();
        blocking_query(
            "artist_ids_for_track",
            db::artist_ids_for_track(&pool.0, track_id),
        )
    }

    fn list_album_paths(&self, album_id: i64) -> sqlx::Result<Vec<String>> {
        let pool: &Pool = self.global();
        blocking_query("list_album_paths", db::list_album_paths(&pool.0, album_id))
    }
}

#[cfg(test)]
mod tests {
    use super::blocking_query;

    #[test]
    fn blocking_query_preserves_borrowed_results_and_database_errors() {
        let name = String::from("track");
        let result = blocking_query("borrowed", async {
            tokio::time::sleep(std::time::Duration::ZERO).await;
            name.as_str()
        });
        assert_eq!(result, "track");

        let missing: sqlx::Result<i64> =
            blocking_query("missing", async { Err(sqlx::Error::RowNotFound) });
        assert!(matches!(missing, Err(sqlx::Error::RowNotFound)));
    }
}
