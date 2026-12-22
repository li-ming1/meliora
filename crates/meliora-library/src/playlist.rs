//! 歌单域：M3U 导入/导出与歌单变更事件（`PlaylistEvent` / `PlaylistInfoTransfer`）。
//!
//! 域事件类型定义在本层（架构契约 3），`ui::models` 只 re-export——不要在上层再定义一份。
//! 导出在后台任务里完成（`File::create` + `BufWriter`，`debug_span!("export_playlist")` 带 pl_id/path）
//! ——选路弹窗是异步的，期间主线程不阻塞。行尾按平台取 `LINE_ENDING`（Windows 播放器普遍只认
//! CRLF）。导入用流式解析（`parse_m3u` 是 `Stream`），大歌单不会一次性进内存；`escape_like` 是
//! 路径模糊匹配的通配符转义口。
use std::{ffi::OsStr, path::PathBuf};

use anyhow::Context as _;
use cntp_i18n::tr;
use futures::{StreamExt as _, TryFutureExt as _, TryStreamExt as _};
use gpui::{App, AppContext, Entity, EventEmitter, PathPromptOptions};
use sqlx::{Sqlite, SqlitePool};
use tokio::{fs::File, io::BufWriter};
use tracing::{Instrument as _, debug_span, error, info, warn};

use crate::Pool;
use crate::db::insert_playlist_items_in_tx;

// 歌单变更通知。这些过去住在 `ui::models` 里（审计：`library::scan` 与本模块为了发出
// 它们不得不反向 import UI 层）；它们属于歌单域状态，所以现在搬到这里。tracker 实体本身
// 仍由 UI 层创建（`build_models`）并由 `Models.playlist_tracker` 持有；调用方把它传进
// `import_playlist`（与 `scan::control::start_broadcast` 同一模式），从而本模块保持对
// `crate::ui` 零 import。`ui::models` 会把这两个类型再导出，供既有的
// `ui::models::{PlaylistEvent, PlaylistInfoTransfer}` 使用方继续取用。
pub struct PlaylistInfoTransfer;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PlaylistEvent {
    /// 歌单名称或内容更新。侧栏只需刷新这个歌单的统计行。
    PlaylistUpdated(i64),
    /// 歌单删除，侧栏需去掉它。
    PlaylistDeleted(i64),
    /// 歌单顺序变化会移动多个侧栏行。
    PlaylistOrderChanged,
}

impl EventEmitter<PlaylistEvent> for PlaylistInfoTransfer {}

/// 广播歌单名称或内容变化，让展示该歌单的视图刷新。泛型过 AppContext，
/// 因为许多调用点位于异步任务并持有 AsyncApp。
pub fn announce_playlist_update(
    tracker: &Entity<PlaylistInfoTransfer>,
    cx: &mut impl AppContext,
    playlist_id: i64,
) {
    tracker.update(cx, |_, cx| {
        cx.emit(PlaylistEvent::PlaylistUpdated(playlist_id));
    });
}

/// 广播跨多个歌单的位置变化，只让侧栏重载顺序。
pub fn announce_playlist_order_changed(
    tracker: &Entity<PlaylistInfoTransfer>,
    cx: &mut impl AppContext,
) {
    tracker.update(cx, |_, cx| {
        cx.emit(PlaylistEvent::PlaylistOrderChanged);
    });
}

#[cfg(windows)]
const LINE_ENDING: &str = "\r\n";
#[cfg(not(windows))]
const LINE_ENDING: &str = "\n";

#[derive(sqlx::FromRow)]
struct PlaylistEntry {
    location: String,
    duration: u32,
    track_artist_names: String,
    artist_name: String,
    track_title: String,
    album_title: String,
}

async fn write_m3u(mut w: BufWriter<File>, pool: &SqlitePool, pl_id: i64) -> anyhow::Result<()> {
    use std::io::Write as _;
    use tokio::io::AsyncWriteExt as _;

    w.write_all(b"#EXTM3U").await?;

    {
        let query = include_str!("../../../queries/playlist/list_tracks_for_export.sql");
        let mut entries = sqlx::query_as(query).bind(pl_id).fetch(pool);
        let mut buf = vec![];
        while let Some(PlaylistEntry {
            location,
            duration,
            track_artist_names,
            artist_name,
            track_title,
            album_title,
        }) = entries.try_next().await?
        {
            write!(
                &mut buf,
                "{LINE_ENDING}\
                #EXTINF:{duration},{track_artist_names} - {track_title}{LINE_ENDING}\
                #EXTALB:{album_title}{LINE_ENDING}\
                #EXTART:{artist_name}{LINE_ENDING}\
                {location}{LINE_ENDING}",
            )?;

            w.write_all(&buf).await?;
            buf.clear();
        }
    }

    w.shutdown().await?;
    Ok(())
}

pub fn export_playlist(cx: &App, pl_id: i64, playlist_name: &str) -> anyhow::Result<()> {
    let path_future = cx.prompt_for_new_path(
        directories::UserDirs::new()
            .context("Failed to get user directories")?
            .document_dir()
            .context("Failed to get documents directory")?,
        Some(&format!("{playlist_name}.m3u8")),
    );
    let pool = cx.global::<Pool>().0.clone();

    meliora_core::RUNTIME.spawn(async move {
        let path = match path_future.err_into().await.flatten() {
            Ok(Some(path)) => path,
            Ok(None) => return info!("Playlist export cancelled by user"),
            Err(err) => return error!(?err, "Failed to prompt for path: {err}"),
        };

        if let Err(err) = File::create(&path)
            .err_into()
            .map_ok(BufWriter::new)
            .and_then(|f| write_m3u(f, &pool, pl_id))
            .instrument(debug_span!("export_playlist", pl_id, path = %path.display()))
            .await
        {
            error!(?err, "Failed writing playlist to {}: {err}", path.display());
        }
    });

    Ok(())
}

#[derive(Debug, Default)]
struct M3UEntry {
    duration: Option<u32>,
    track_artist_names: Option<String>,
    track_title: Option<String>,
    album_title: Option<String>,
    artist_name: Option<String>,
    location: PathBuf,
}

fn parse_m3u(file: File) -> impl futures::Stream<Item = anyhow::Result<M3UEntry>> {
    use tokio::io::{AsyncBufReadExt as _, BufReader};
    use tokio_stream::wrappers::LinesStream;

    let lines = LinesStream::new(BufReader::new(file).lines()).enumerate();
    futures::stream::try_unfold(lines, async |mut lines| {
        let mut current_entry = M3UEntry::default();
        while let Some((line, res)) = lines.next().await {
            let txt = match res {
                Ok(txt) => txt,
                // 单行不是合法 UTF-8（GBK/Latin-1 歌单里的中文路径很常见）：
                // 丢掉这一条继续读后面的行。`lines()` 已消费掉坏行，下一次
                // next() 从下一行继续；若在此终止，一条坏路径就会让歌单在
                // 该行之后被整体截断（而导入前刚刚清空过目标歌单）。
                // 其余 IO 错误仍结束整条流——继续读只会重复同一个错误。
                Err(err) if err.kind() == std::io::ErrorKind::InvalidData => {
                    error!(%line, ?err, "M3U line is not valid UTF-8; skipping it");
                    current_entry = M3UEntry::default();
                    continue;
                }
                Err(err) => return Err(err.into()),
            };
            if let Some(line) = txt.strip_prefix("#EXTINF:") {
                let Some((dur, info)) = line.split_once(',') else {
                    continue;
                };

                match dur.parse() {
                    Ok(dur) => current_entry.duration = Some(dur),
                    Err(err) => warn!(%line, ?err, "Failed to parse track duration: {err}"),
                }

                if let Some((artist, title)) = info.split_once(['-', ':', '\u{2013}']) {
                    current_entry.track_artist_names = Some(artist.trim().into());
                    current_entry.track_title = Some(title.trim().into());
                } else {
                    current_entry.track_title = Some(info.trim().into());
                }
            } else if let Some(album_title) = txt.strip_prefix("#EXTALB:") {
                current_entry.album_title = Some(album_title.into());
            } else if let Some(artist_name) = txt.strip_prefix("#EXTART:") {
                current_entry.artist_name = Some(artist_name.into());
            } else if !txt.starts_with('#') && !txt.is_empty() {
                current_entry.location = txt.into();
                tracing::debug!("Parsed track: {current_entry:?}");
                return Ok(Some((current_entry, lines)));
            } else {
                tracing::debug!(%line, "Ignoring line: '{txt}'");
            }
        }

        Ok(None)
    })
}

/// 转义 LIKE 模式里的 `\`、`%`、`_`（配合 SQL 的 `ESCAPE '\'`）：文件名里的
/// 下划线很常见，不转义会把 `a_b` 匹配成 `axb`，把曲目导入到错误的位置。
fn escape_like(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

/// M3U 单条目 → 库内 track id 的两阶段查找。阶段一只做索引化精确路径匹配
/// （`track.location` 上有 UNIQUE 隐式索引，EXPLAIN 为 SEARCH … USING COVERING
/// INDEX），只有没命中的少数条目才进阶段二的模糊匹配。原实现把两支放在同一个
/// 顶层 OR 里，SQLite 因此整体放弃索引 → `SCAN t`，即每条 M3U 曲目一次全表扫描：
/// 按 100k 实测标尺（`list_all_tracks` 283ms）2000 行的导入要数百秒，且占满
/// 3 条连接池，饿住行预取那侧 UI 线程的 `block_on`
/// （见 queries/playlist/lookup_track_by_location.sql）。
/// 这段本体从 `import_playlist` 的流式映射里原样搬来，一条 SQL 都没改。
async fn lookup_m3u_track(pool: &SqlitePool, result: anyhow::Result<M3UEntry>) -> Option<i64> {
    let entry = match result {
        Ok(entry) => entry,
        Err(err) => {
            error!(?err, "Error parsing M3U entry: {err}");
            return None;
        }
    };
    let location = entry.location.clone();
    let exact_query = include_str!("../../../queries/playlist/lookup_track_by_location.sql");
    let exact_hit = sqlx::query_scalar::<Sqlite, i64>(exact_query)
        .bind(entry.location.to_string_lossy().into_owned())
        .fetch_optional(pool)
        .await
        .ok()
        .flatten();
    if let Some(id) = exact_hit {
        return Some(id);
    }

    // 精确匹配本就是原 OR 的第一支，所以命中集严格不劣化。
    let lookup_query = include_str!("../../../queries/playlist/lookup_track.sql");
    match sqlx::query_scalar::<Sqlite, i64>(lookup_query)
        .bind(entry.location.to_string_lossy().into_owned())
        .bind(entry.track_title)
        .bind(entry.artist_name)
        .bind(entry.album_title)
        .bind(entry.track_artist_names)
        .bind(entry.duration)
        .bind(format!(
            "%{}%",
            escape_like(
                entry
                    .location
                    .file_stem()
                    .and_then(OsStr::to_str)
                    .unwrap_or_default()
            )
        ))
        .fetch_one(pool)
        .await
    {
        Ok(id) => Some(id),
        Err(err) => {
            warn!(
                ?err,
                "Failed to find track for '{}': {err}",
                location.display()
            );
            None
        }
    }
}

/// 用 `track_ids` 整体替换歌单内容（保序；同一曲目重复出现只留第一处）。
///
/// 返回歌单是否真的被改了。空列表是「什么都没解析出来」而不是「清空歌单」：返回
/// `false` 且一行不动——M3U 导入取消、一条都对不上时，用户已有的歌单必须原样保留
/// （旧实现在查询跑完后无条件清空再插入，一次失败的导入等于把歌单抹掉）。
/// 清空与插入在同一个事务里：任何一条写入失败，旧内容整体保留。
pub async fn replace_playlist_tracks(
    pool: &SqlitePool,
    playlist_id: i64,
    track_ids: &[i64],
) -> anyhow::Result<bool> {
    // 保序去重：同一曲目在 M3U 里出现两次很常见（列两遍，或相对/绝对路径解析到
    // 同一 track），而 `playlist_item(playlist_id, track_id)` 是唯一索引、插入用
    // 的是普通 INSERT——重复项会让整批导入在**所有查询都跑完之后**因约束冲突
    // 回滚，用户看到的就是"导入失败"。
    let mut seen = rustc_hash::FxHashSet::default();
    let unique: Vec<i64> = track_ids
        .iter()
        .copied()
        .filter(|id| seen.insert(*id))
        .collect();
    if unique.is_empty() {
        return Ok(false);
    }

    let span = debug_span!(
        "replace_playlist_tracks",
        playlist_id,
        tracks = unique.len()
    );
    async move {
        let mut tx = pool.begin().await?;

        let reset_query = include_str!("../../../queries/playlist/empty_playlist.sql");
        sqlx::query(reset_query)
            .bind(playlist_id)
            .execute(&mut *tx)
            .await?;

        insert_playlist_items_in_tx(&mut tx, playlist_id, 0, &unique).await?;

        tx.commit().await?;
        anyhow::Ok(true)
    }
    .instrument(span)
    .await
}

/// 从用户选中的 M3U 文件把曲目导入 `playlist_id`。歌单 tracker 由 UI 调用方传入
/// （在紧邻调用之前的那条语句里从全局 `Models` 读出，正是本函数过去自己去取它的同一个
/// 执行点），因此本模块不引入任何 `crate::ui` 依赖。
pub fn import_playlist(cx: &App, playlist_id: i64, playlist_tracker: Entity<PlaylistInfoTransfer>) {
    let path_future = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some(tr!("SELECT_M3U", "Select a M3U file...").into()),
    });

    let pool = cx.global::<Pool>().0.clone();

    cx.spawn(async move |cx| {
        let task = meliora_core::RUNTIME.spawn(async move {
            let Some(path) = path_future.await??.and_then(|v| v.into_iter().next()) else {
                info!("Playlist import cancelled by user");
                return anyhow::Ok(false);
            };

            let span = tracing::debug_span!("import_playlist", playlist_id, path = %path.display());
            let ids: Vec<i64> = parse_m3u(File::open(path).await?)
                .map(|result| {
                    let pool = pool.clone();
                    async move { lookup_m3u_track(&pool, result).await }
                })
                .buffered(8)
                .filter_map(std::future::ready)
                .collect()
                .instrument(debug_span!(parent: &span, "lookup_tracks"))
                .await;

            let updated = replace_playlist_tracks(&pool, playlist_id, &ids)
                .instrument(span)
                .await?;
            if !updated {
                warn!("M3U import for playlist {playlist_id} resolved to no tracks; leaving playlist untouched");
            }
            anyhow::Ok(updated)
        });

        let updated = match task.err_into().await.flatten() {
            Ok(updated) => updated,
            Err(err) => {
                error!(?err, "Failed to import playlist");
                return;
            }
        };

        if !updated {
            return;
        }

        announce_playlist_update(&playlist_tracker, cx, playlist_id);
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{add_playlist_items, add_tracks_to_playlist_if_missing, create_playlist};
    use crate::testing::{create_test_pool, insert_metadata, track_metadata};
    use sqlx::Row as _;

    #[test]
    fn like_pattern_escapes_wildcards() {
        assert_eq!(escape_like("a_b%c\\d"), "a\\_b\\%c\\\\d");
        assert_eq!(escape_like("plain"), "plain");
    }

    const EXACT_SQL: &str = include_str!("../../../queries/playlist/lookup_track_by_location.sql");
    // sqlx 0.9 禁止运行期拼接的 SQL 串，故在编译期把 EXPLAIN 前缀与查询文件拼成静态串
    // （`concat!` 接受 `include_str!`）。
    const EXPLAIN_EXACT: &str = concat!(
        "EXPLAIN QUERY PLAN ",
        include_str!("../../../queries/playlist/lookup_track_by_location.sql")
    );
    const FUZZY_SQL: &str = include_str!("../../../queries/playlist/lookup_track.sql");

    async fn seed_one(pool: &SqlitePool, path: &camino::Utf8Path) -> i64 {
        let mut conn = pool.acquire().await.unwrap();
        insert_metadata(
            &mut conn,
            &track_metadata("Album A", "Artist B", "Song C", 3),
            path,
        )
        .await
        .unwrap();
        drop(conn);
        sqlx::query_scalar::<_, i64>("SELECT id FROM track WHERE location = ?")
            .bind(path.as_str())
            .fetch_one(pool)
            .await
            .unwrap()
    }

    /// 歌单当前的 (曲目 id, 位置) 序列，按位置排序。
    async fn playlist_rows(pool: &SqlitePool, playlist_id: i64) -> Vec<(i64, i64)> {
        sqlx::query_as(
            "SELECT track_id, position FROM playlist_item WHERE playlist_id = ? ORDER BY position",
        )
        .bind(playlist_id)
        .fetch_all(pool)
        .await
        .unwrap()
    }

    async fn seed_track(pool: &SqlitePool, name: &str) -> i64 {
        seed_one(pool, camino::Utf8Path::new(&format!("/music/{name}.flac"))).await
    }

    /// 空列表不是「清空歌单」：导入取消、或 M3U 一条都对不上时，用户已有的歌单必须原样
    /// 保留。旧实现在查询跑完后无条件清空再插入——一次失败的导入等于把歌单抹掉，
    /// 没有错误也没有提示。
    #[tokio::test]
    async fn replacing_with_no_tracks_leaves_the_playlist_untouched() {
        let (_dir, pool) = create_test_pool("playlist-replace-empty-test").await;
        let a = seed_track(&pool, "a").await;
        let playlist_id = create_playlist(&pool, "test").await.unwrap();
        add_tracks_to_playlist_if_missing(&pool, playlist_id, &[a])
            .await
            .unwrap();

        let updated = replace_playlist_tracks(&pool, playlist_id, &[])
            .await
            .unwrap();

        assert!(!updated);
        assert_eq!(playlist_rows(&pool, playlist_id).await, vec![(a, 1)]);
    }

    #[tokio::test]
    async fn replacing_swaps_the_whole_content_in_order_and_dedupes() {
        let (_dir, pool) = create_test_pool("playlist-replace-swap-test").await;
        let a = seed_track(&pool, "a").await;
        let b = seed_track(&pool, "b").await;
        let c = seed_track(&pool, "c").await;
        let playlist_id = create_playlist(&pool, "test").await.unwrap();
        add_tracks_to_playlist_if_missing(&pool, playlist_id, &[a, b])
            .await
            .unwrap();

        // 旧内容里的 b 不在新列表中；c 出现两次只留第一处
        let updated = replace_playlist_tracks(&pool, playlist_id, &[c, a, c])
            .await
            .unwrap();

        assert!(updated);
        assert_eq!(
            playlist_rows(&pool, playlist_id).await,
            vec![(c, 1), (a, 2)]
        );
    }

    #[tokio::test]
    async fn adding_tracks_skips_existing_and_duplicate_request_ids() {
        let (_dir, pool) = create_test_pool("playlist-add-missing-dedupes").await;
        let a = seed_track(&pool, "a").await;
        let b = seed_track(&pool, "b").await;
        let c = seed_track(&pool, "c").await;
        let playlist_id = create_playlist(&pool, "test").await.unwrap();
        add_tracks_to_playlist_if_missing(&pool, playlist_id, &[a, b])
            .await
            .unwrap();

        add_tracks_to_playlist_if_missing(&pool, playlist_id, &[b, c, c])
            .await
            .unwrap();

        assert_eq!(
            playlist_rows(&pool, playlist_id).await,
            vec![(a, 1), (b, 2), (c, 3)]
        );
    }

    #[tokio::test]
    async fn overlapping_adds_keep_both_batches_and_dense_positions() {
        let (_dir, pool) = create_test_pool("playlist-overlapping-adds").await;
        let a = seed_track(&pool, "a").await;
        let b = seed_track(&pool, "b").await;
        let c = seed_track(&pool, "c").await;
        let playlist_id = create_playlist(&pool, "test").await.unwrap();
        let first = [a, b];
        let second = [b, c];

        let (left, right) = tokio::join!(
            add_tracks_to_playlist_if_missing(&pool, playlist_id, &first),
            add_tracks_to_playlist_if_missing(&pool, playlist_id, &second),
        );
        left.unwrap();
        right.unwrap();

        // 任一批都可能先拿到写锁；后写者须跳过 b，仍插入本批独有的曲目。
        let rows = playlist_rows(&pool, playlist_id).await;
        assert!(
            rows == [(a, 1), (b, 2), (c, 3)] || rows == [(b, 1), (c, 2), (a, 3)],
            "unexpected playlist rows: {rows:?}"
        );
    }

    #[tokio::test]
    async fn dropping_a_partial_album_only_shifts_rows_for_new_tracks() {
        let (_dir, pool) = create_test_pool("playlist-drop-partial-album").await;
        let a = seed_track(&pool, "a").await;
        let b = seed_track(&pool, "b").await;
        let c = seed_track(&pool, "c").await;
        let d = seed_track(&pool, "d").await;
        let playlist_id = create_playlist(&pool, "test").await.unwrap();
        add_tracks_to_playlist_if_missing(&pool, playlist_id, &[a, b])
            .await
            .unwrap();

        let album = [b, d, d, c, a];
        let inserted = add_playlist_items(&pool, playlist_id, &album, Some(2))
            .await
            .unwrap();
        assert_eq!(inserted.len(), 2);
        let retry = add_playlist_items(&pool, playlist_id, &album, Some(1))
            .await
            .unwrap();
        assert!(retry.is_empty());
        assert_eq!(
            playlist_rows(&pool, playlist_id).await,
            vec![(a, 1), (d, 2), (c, 3), (b, 4)]
        );
    }

    /// 替换是全成或全废：清空之后任何一条插入失败，旧内容整体保留——既不留下空歌单，
    /// 也不留下半份新内容。
    #[tokio::test]
    async fn a_failing_replacement_keeps_the_old_content() {
        let (_dir, pool) = create_test_pool("playlist-replace-fail-test").await;
        let a = seed_track(&pool, "a").await;
        let b = seed_track(&pool, "b").await;
        let c = seed_track(&pool, "c").await;
        let playlist_id = create_playlist(&pool, "test").await.unwrap();
        add_tracks_to_playlist_if_missing(&pool, playlist_id, &[a, b])
            .await
            .unwrap();
        // 触发器定义带不了绑定参数；曲目 id 是本库自增的整数，拼进语句没有注入口
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "CREATE TRIGGER reject_track BEFORE INSERT ON playlist_item
             WHEN NEW.track_id = {c}
             BEGIN SELECT RAISE(ABORT, 'injected'); END"
        )))
        .execute(&pool)
        .await
        .unwrap();

        let err = replace_playlist_tracks(&pool, playlist_id, &[c])
            .await
            .unwrap_err();

        assert!(err.to_string().contains("injected"), "{err}");
        assert_eq!(
            playlist_rows(&pool, playlist_id).await,
            vec![(a, 1), (b, 2)]
        );
    }

    /// 非 UTF-8 行只丢自身：GBK/Latin-1 歌单里的中文路径不能让其后条目被截断，
    /// 也不能把坏行之前那条的元数据粘到下一首上。
    #[tokio::test]
    async fn parse_m3u_skips_non_utf8_lines_instead_of_truncating() {
        use futures::StreamExt as _;

        let (dir, _pool) = create_test_pool("meliora-m3u-non-utf8").await;
        let path = dir.join("list.m3u");
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"#EXTINF:1,A - One\n/music/one.flac\n");
        bytes.extend_from_slice(b"#EXTINF:2,B - Two\n/music/");
        bytes.extend_from_slice(&[0xFF, 0xFE]);
        bytes.extend_from_slice(b".flac\n");
        bytes.extend_from_slice(b"#EXTINF:3,C - Three\n/music/three.flac\n");
        std::fs::write(&path, bytes).unwrap();

        let entries: Vec<M3UEntry> = parse_m3u(File::open(&path).await.unwrap())
            .filter_map(|result| std::future::ready(result.ok()))
            .collect()
            .await;

        let locations: Vec<String> = entries
            .iter()
            .map(|entry| entry.location.display().to_string())
            .collect();
        assert_eq!(locations, vec!["/music/one.flac", "/music/three.flac"]);
        assert_eq!(
            entries[1].track_title.as_deref(),
            Some("Three"),
            "坏行之后的条目不应继承前一条的标题"
        );
    }

    /// 两阶段解析的等价性与计划形状回归（2026-10-17 修 `SCAN t` 时钉下）：
    /// 阶段一必须命中索引、且与原模糊查询在精确路径命中时给出同一个 id；
    /// 路径变了的时候原模糊分支仍要能靠标题找回。
    #[tokio::test]
    async fn m3u_lookup_prefers_indexed_exact_location() {
        let (dir, pool) = create_test_pool("meliora-m3u-lookup").await;
        let path = dir.utf8_join("song.flac");
        let id = seed_one(&pool, &path).await;

        let exact: Option<i64> = sqlx::query_scalar::<Sqlite, i64>(EXACT_SQL)
            .bind(path.as_str())
            .fetch_optional(&pool)
            .await
            .unwrap();
        assert_eq!(exact, Some(id), "阶段一必须解析出灌入的曲目");

        let stem = format!("%{}%", path.file_stem().unwrap());
        let fuzzy_same: Option<i64> = sqlx::query_scalar::<Sqlite, i64>(FUZZY_SQL)
            .bind(path.as_str())
            .bind(None::<String>)
            .bind(None::<String>)
            .bind(None::<String>)
            .bind(None::<String>)
            .bind(None::<u32>)
            .bind(&stem)
            .fetch_optional(&pool)
            .await
            .unwrap();
        assert_eq!(exact, fuzzy_same, "精确命中时两阶段与原查询必须同解");

        // 路径不同（M3U 记录的是旧位置）：阶段一未命中，模糊分支按标题找回。
        let fuzzy_moved: Option<i64> = sqlx::query_scalar::<Sqlite, i64>(FUZZY_SQL)
            .bind("/nowhere/song.flac")
            .bind("Song C")
            .bind(None::<String>)
            .bind(None::<String>)
            .bind(None::<String>)
            .bind(None::<u32>)
            .bind("%song%")
            .fetch_optional(&pool)
            .await
            .unwrap();
        assert_eq!(fuzzy_moved, Some(id), "模糊回退必须仍能解析同一曲目");

        let rows = sqlx::query(EXPLAIN_EXACT).fetch_all(&pool).await.unwrap();
        let detail: Vec<String> = rows
            .iter()
            .filter_map(|r| r.try_get::<String, _>("detail").ok())
            .collect();
        let joined = detail.join(" | ");
        assert!(
            joined.contains("USING") && !joined.contains("SCAN"),
            "阶段一必须走索引查找，实际计划：{joined}"
        );
    }

    /// `playlist_item(playlist_id, track_id)` 是唯一索引而导入用普通 INSERT，
    /// 所以导入侧的保序去重不是可选优化：少了它，含重复曲目的 M3U 会在全部
    /// 查询跑完之后因约束冲突让整批事务回滚。
    #[tokio::test]
    async fn duplicate_track_ids_would_violate_the_playlist_unique_index() {
        let (dir, pool) = create_test_pool("meliora-m3u-dup").await;
        let path = dir.utf8_join("song.flac");
        let id = seed_one(&pool, &path).await;

        let mut conn = pool.acquire().await.unwrap();
        let first = sqlx::query(include_str!("../../../queries/playlist/add_track.sql"))
            .bind(1_i64)
            .bind(id)
            .execute(&mut *conn)
            .await;
        assert!(first.is_ok(), "首次插入应成功");

        let second = sqlx::query(include_str!("../../../queries/playlist/add_track.sql"))
            .bind(1_i64)
            .bind(id)
            .execute(&mut *conn)
            .await;
        assert!(
            second.is_err(),
            "重复曲目必须撞唯一索引——证明导入侧去重是必需项"
        );
    }
}
