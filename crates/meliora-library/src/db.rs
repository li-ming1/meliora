//! 库连接池与排序方法：建池/迁移、重试窗口、排序枚举与歌单批量写入的分块口径。
//!
//! 迁移动 `migrations/`（`sqlx::migrate!` 是 manifest 相对路径，不可移动）。旧版 Windows 库因
//! 行尾差异对不上的校验和走 `windows_line_ending_recovery_versions` 的重写重试，不是直接失败。
//! 池重试窗口 `POOL_RETRY_WINDOW`（6s）/`POOL_RETRY_INTERVAL`（200ms）只吞瞬时错误（
//! `retryable_sqlite_code`）；退出时 `EXIT_POOL_CLOSE_TIMEOUT`（1s）封住关池等待。
//! 分块绑定上限 `SQL_BIND_CHUNK`（900）与 `in_placeholders` 是同一口径：任何手拼
//! `IN (?,?,...)` 的地方必须经它，否则歌单规模到千级时会撞后端参数上限。
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use rustc_hash::FxHashSet;
use serde::{Deserialize, Serialize};
use sqlx::{
    FromRow, SqlitePool,
    sqlite::{
        SqliteConnectOptions, SqliteConnection, SqliteJournalMode, SqlitePoolOptions, SqliteRow,
        SqliteSynchronous,
    },
};
use tracing::{debug, info, warn};

use super::types::{
    Album, Artist, ArtistWithCounts, Playlist, PlaylistItem, PlaylistTarget, Track,
};

/// 迁移版本中记录的校验和可能只因旧版 Windows 数据库以不同行尾写入才对不上的那些；
/// 打开路径会重写这些校验和并重试，而不是直接失败。
fn windows_line_ending_recovery_versions() -> &'static [i64] {
    &[
        20240730163128,
        20240730163151,
        20240730163200,
        20240817201809,
        20240817201912,
        20240917084650,
        20250424090924,
        20250512214434,
        20250512231103,
        20250825224757,
        20250825225240,
        20250825234341,
        20251022214837,
        // 20261020120000 不是历史遗留：它首次落地时工作区副本是 CRLF（.gitattributes
        // 的 eol=lf 尚未被 git 触碰归一），那一版构建算出的校验和是 CRLF 内容版，
        // 已由该构建完成迁移的库里记着它。工作区归一为 LF 后（blob 一直是 LF），
        // 新构建算 LF 校验和就会撞 VersionMismatch——没有这条就是启动即打不开库。
        20261020120000,
    ]
}

/// 启动建池对瞬态 SQLite I/O / 锁错误做有界重试。
///
/// 触发场景是进程重启交接：硬阀门 `exit(70)` 与更新器「重启以应用」都会在旧进程
/// 尚未释放数据库文件句柄时拉起替换进程（2026-11-10 实测硬阀门重启后建池撞上
/// `SQLITE_IOERR_TRUNCATE` = 1546，弹启动失败对话框，重进一次即恢复）。
/// BUSY(5) / LOCKED(6) / IOERR(10) 家族都是瞬态，窗口内旧进程必然已经退出；
/// 其它错误（库损坏、路径不可写）立即返回，不掩盖真正的问题。
pub async fn create_pool(path: impl AsRef<Path>) -> sqlx::Result<SqlitePool> {
    let path = path.as_ref();
    let started = Instant::now();
    let mut attempt = 0u32;
    loop {
        attempt += 1;
        match create_pool_once(path).await {
            Ok(pool) => {
                if attempt > 1 {
                    info!(
                        attempt,
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        "database pool created after transient-error retry"
                    );
                }
                return Ok(pool);
            }
            Err(error)
                if is_transient_pool_error(&error) && started.elapsed() < POOL_RETRY_WINDOW =>
            {
                // 首个尝试与之后每 1s 留一行：窗口内最多 ~7 行，够定位又不刷屏。
                if attempt == 1 || attempt.is_multiple_of(10) {
                    warn!(
                        attempt,
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        error = ?error,
                        "database pool creation hit a transient SQLite error; retrying"
                    );
                }
                tokio::time::sleep(POOL_RETRY_INTERVAL).await;
            }
            Err(error) => return Err(error),
        }
    }
}

/// 重试窗口覆盖旧进程在重负载下迟迟退出的尾段（交接等待另有 5s 上限）；
/// 再等不到就是真故障，交给启动失败对话框。
const POOL_RETRY_WINDOW: Duration = Duration::from_secs(6);
const POOL_RETRY_INTERVAL: Duration = Duration::from_millis(200);

/// SQLite 主结果码（扩展码低 8 位）：BUSY / LOCKED / IOERR。
fn retryable_sqlite_code(code: &str) -> bool {
    code.parse::<i32>()
        .is_ok_and(|code| matches!(code & 0xFF, 5 | 6 | 10))
}

fn is_transient_pool_error(error: &sqlx::Error) -> bool {
    match error {
        sqlx::Error::Database(db) => db.code().as_deref().is_some_and(retryable_sqlite_code),
        sqlx::Error::Io(_) => true,
        _ => false,
    }
}

/// 退出前确定性释放 SQLite 文件句柄。
///
/// 硬阀门 `exit(70)` 与更新重启都会在旧进程退出后拉起新进程；内核句柄拆解
/// 顺序不保证，单实例互斥量可能先于 SQLite 连接释放，子进程随即建池就会撞
/// `SQLITE_IOERR_TRUNCATE`(1546)（2026-11-10 实证）。有界等待（1s）：连接被
/// 长查询占用时不让退出无限期挂起，超时后交给子进程侧的瞬态重试兜底。
pub async fn close_pool_for_exit(pool: &SqlitePool) {
    let closed = tokio::time::timeout(EXIT_POOL_CLOSE_TIMEOUT, pool.clone().close()).await;
    if closed.is_err() {
        warn!("database pool close timed out on exit; child process will retry");
    }
}

const EXIT_POOL_CLOSE_TIMEOUT: Duration = Duration::from_secs(1);

async fn create_pool_once(path: &Path) -> sqlx::Result<SqlitePool> {
    debug!("Creating database pool at {:?}", path);
    let options = SqliteConnectOptions::new()
        .filename(path)
        .optimize_on_close(true, None)
        .synchronous(SqliteSynchronous::Normal)
        .journal_mode(SqliteJournalMode::Wal)
        // SQLite 的默认页缓存是 2 MB/连接（`cache_size=-2000`），而这个库把封面
        // blob 存在表里（实测 artwork 占库体积 42%），所以几十张专辑就能越过 2 MB。
        // 配对实测（真 migrations 建的 schema、20k 项歌单、OS 文件缓存已热、min-of-7）：
        // 有序列表查询 79.4ms(-2000) → 21.3ms(-8000) = **3.7 倍**，再大到 -32000/-131072
        // 都不再改善（22.5/23.1ms，已到拐点）；全表扫描 19.3 → 12.4ms。
        // 同一批数字也推翻了"给 playlist_item 加 (playlist_id,track_id,position)
        // 覆盖索引"的设想：20k 档的悬崖是页缓存抖动，不是计划形状。
        // 预算：这是**每连接**的额度，3 连接最坏 24 MB，与下面把连接数压到 3
        // 的取舍同源，故取拐点左侧的保守值。
        .pragma("cache_size", "-8000")
        // **刻意不设 `mmap_size`**：2026-10-17 的配对实测（同一 schema、20k 项歌单、
        // cache_size=-8000 固定为基线、min-of-7）给出 21.2→39.7ms / 23.7→48.3ms /
        // 28.8→55.5ms —— **开 64MB mmap 慢约 1.9 倍**（台账第二十七轮）。
        // 机制：`SCAN t USING INDEX` 之后每行都要按 rowid 回表取 `location`，
        // 走 mmap 时每次访问都是缺页（soft fault）+ TLB 未命中，比 read() 的
        // 顺序拷贝更贵；库体 42% 是封面 blob，映射进去还会把地址空间搅浑。
        // 2026-10-20 这条 pragma 曾被以"纯 I/O 策略、零正确性风险"重新加回，
        // 2026-10-21 复查后按实测结论再次移除——**要再开，先重做同输入配对**。
        .create_if_missing(true);
    // 桌面应用读写并发有限：限制连接数（默认 10 个连接 × 各自 page cache 徒增常驻内存）
    let pool = SqlitePoolOptions::new()
        .max_connections(3)
        // 留一枚常驻连接。默认 `min_connections = 0` 且 `idle_timeout = 10min`：
        // 桌面应用的库访问是稀疏的（点一下才查），闲置十分钟后连接全关，下一次
        // UI 线程查询要付整次重开——`sqlite3_open` + `journal_mode=WAL` +
        // `cache_size` 建页缓存。同库实测（同一份 66 曲库、OS 文件缓存已热）：
        // 暖连接里 100 次专辑主键查询 125ms（≈0.13ms/次，含 prepare），
        // 而 100 次「关闭 + 重开 + 设 PRAGMA + 查询」1301ms → **每次重开 ≈11.8ms**。
        // 这正是日志里 `[db] slow ui-thread query` 唯一还在出现的两种形态
        // （`get_album_by_id` 4759µs / 2824µs、启动 `list_all_playlists` 2318µs）
        // 的量级来源：慢的不是 SQL，是连接生命周期。
        // 常驻一枚的代价上界：一份 8MB 页缓存额度（按需真实占用），
        // 与上面把连接数压到 3 的取舍同源；突发仍会借到 3 枚。
        .min_connections(1)
        .connect_with(options)
        .await?;

    let migrations = sqlx::migrate!("../../migrations")
        .set_ignore_missing(true)
        .run(&pool)
        .await;

    if let Err(e) = migrations {
        // 旧版 Windows 数据库在这些版本上会因行尾差异撞上哈希不匹配，
        // 重写它们的校验和并重试；其它任何迁移失败都是致命的
        let recoverable = match &e {
            sqlx::migrate::MigrateError::VersionMismatch(v) => {
                cfg!(target_os = "windows") && windows_line_ending_recovery_versions().contains(v)
            }
            _ => false,
        };
        if !recoverable {
            return Err(e.into());
        }

        // 临时方案触发打点：走到这里的库都真实踩中了名单内版本的行尾校验和
        // 不匹配，记录触发版本供摘除决策。摘除时点按日志观察期定——若干版本
        // 无本行日志后再立独立摘除批（删 SQL + include 点 + 本分支，全量编译
        // 验证）。名单第 14 项 20261020120000 是 2026-10-20 新加的非历史条目
        // （ee4559a7c2），勿按 queries/windows_fix_checksums.sql 头部 TODO 字样
        // 直接删除：「旧库已绝迹」前提不成立，旧库可经 paths.rs 的旧数据目录
        // 整树迁移复活。
        if let sqlx::migrate::MigrateError::VersionMismatch(v) = &e {
            info!(version = *v, "windows checksum shim fired");
        }

        let fix_query = include_str!("../../../queries/windows_fix_checksums.sql");
        sqlx::query(fix_query).execute(&pool).await?;

        sqlx::migrate!("../../migrations")
            .set_ignore_missing(true)
            .run(&pool)
            .await?;
    }

    Ok(pool)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AlbumSortMethod {
    TitleAsc,
    TitleDesc,
    ArtistAsc,
    ArtistDesc,
    ReleaseAsc,
    ReleaseDesc,
    LabelAsc,
    LabelDesc,
    CatalogAsc,
    CatalogDesc,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TrackSortMethod {
    TitleAsc,
    TitleDesc,
    ArtistAsc,
    ArtistDesc,
    AlbumAsc,
    AlbumDesc,
    DurationAsc,
    DurationDesc,
    TrackNumberAsc,
    TrackNumberDesc,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ArtistSortMethod {
    NameAsc,
    NameDesc,
    AlbumsAsc,
    AlbumsDesc,
    TracksAsc,
    TracksDesc,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum LikedTrackSortMethod {
    TitleAsc,
    TitleDesc,
    ReleaseOrder,
    ReleaseOrderDesc,
    RecentlyAdded,
    RecentlyAddedAsc,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum PlaylistTrackSortMethod {
    Custom,
    TitleAsc,
    TitleDesc,
    ArtistAsc,
    ArtistDesc,
    AlbumAsc,
    AlbumDesc,
    DurationAsc,
    DurationDesc,
    RecentlyAdded,
    RecentlyAddedAsc,
}

pub async fn list_albums(
    pool: &SqlitePool,
    sort_method: AlbumSortMethod,
) -> sqlx::Result<Vec<(u32, String)>> {
    let query = match sort_method {
        AlbumSortMethod::TitleAsc => {
            include_str!("../../../queries/library/find_albums_title_asc.sql")
        }
        AlbumSortMethod::TitleDesc => {
            include_str!("../../../queries/library/find_albums_title_desc.sql")
        }
        AlbumSortMethod::ArtistAsc => {
            include_str!("../../../queries/library/find_albums_artist_asc.sql")
        }
        AlbumSortMethod::ArtistDesc => {
            include_str!("../../../queries/library/find_albums_artist_desc.sql")
        }
        AlbumSortMethod::ReleaseAsc => {
            include_str!("../../../queries/library/find_albums_release_asc.sql")
        }
        AlbumSortMethod::ReleaseDesc => {
            include_str!("../../../queries/library/find_albums_release_desc.sql")
        }
        AlbumSortMethod::LabelAsc => {
            include_str!("../../../queries/library/find_albums_label_asc.sql")
        }
        AlbumSortMethod::LabelDesc => {
            include_str!("../../../queries/library/find_albums_label_desc.sql")
        }
        AlbumSortMethod::CatalogAsc => {
            include_str!("../../../queries/library/find_albums_catnum_asc.sql")
        }
        AlbumSortMethod::CatalogDesc => {
            include_str!("../../../queries/library/find_albums_catnum_desc.sql")
        }
    };

    fetch_rows(pool, query).await
}

pub async fn list_tracks(
    pool: &SqlitePool,
    sort_method: TrackSortMethod,
) -> sqlx::Result<Vec<(i64, Option<i64>, String)>> {
    let query = match sort_method {
        TrackSortMethod::TitleAsc => {
            include_str!("../../../queries/library/find_tracks_title_asc.sql")
        }
        TrackSortMethod::TitleDesc => {
            include_str!("../../../queries/library/find_tracks_title_desc.sql")
        }
        TrackSortMethod::ArtistAsc => {
            include_str!("../../../queries/library/find_tracks_artist_asc.sql")
        }
        TrackSortMethod::ArtistDesc => {
            include_str!("../../../queries/library/find_tracks_artist_desc.sql")
        }
        TrackSortMethod::AlbumAsc => {
            include_str!("../../../queries/library/find_tracks_album_asc.sql")
        }
        TrackSortMethod::AlbumDesc => {
            include_str!("../../../queries/library/find_tracks_album_desc.sql")
        }
        TrackSortMethod::DurationAsc => {
            include_str!("../../../queries/library/find_tracks_length_asc.sql")
        }
        TrackSortMethod::DurationDesc => {
            include_str!("../../../queries/library/find_tracks_length_desc.sql")
        }
        TrackSortMethod::TrackNumberAsc => {
            include_str!("../../../queries/library/find_tracks_number_asc.sql")
        }
        TrackSortMethod::TrackNumberDesc => {
            include_str!("../../../queries/library/find_tracks_number_desc.sql")
        }
    };

    fetch_rows(pool, query).await
}

/// 单参数查询的共用收尾：结果全进程共享、从不原地改写，所以直接包成 `Arc`
/// （同一份结果只存一次，而不是每个调用点各拷一份 vector）。`T` 由调用点的
/// 返回类型推出；`query` 仍由各站点 `include_str!` 传入，SQL 留在看得见的位置。
async fn fetch_shared_vec<T>(
    pool: &SqlitePool,
    query: &'static str,
    id: i64,
) -> sqlx::Result<Arc<Vec<T>>>
where
    T: for<'r> FromRow<'r, SqliteRow> + Send + Unpin,
{
    Ok(Arc::new(
        sqlx::query_as::<_, T>(query)
            .bind(id)
            .fetch_all(pool)
            .await?,
    ))
}

/// 同上，主键单行版。
async fn fetch_shared_one<T>(
    pool: &SqlitePool,
    query: &'static str,
    id: i64,
) -> sqlx::Result<Arc<T>>
where
    T: for<'r> FromRow<'r, SqliteRow> + Send + Unpin,
{
    Ok(Arc::new(
        sqlx::query_as::<_, T>(query)
            .bind(id)
            .fetch_one(pool)
            .await?,
    ))
}

/// 无绑定参数的整表查询收尾（列表 / 搜索 / 可用性一类）：结果按所有权交回调用点，
/// 不需要 `Arc` 包装。`T` 由调用点的返回类型推出——此前七个站点都在签名与
/// `query_as::<_, T>` 里把同一个元组类型写两遍。
async fn fetch_rows<T>(pool: &SqlitePool, query: &'static str) -> sqlx::Result<Vec<T>>
where
    T: for<'r> FromRow<'r, SqliteRow> + Send + Unpin,
{
    sqlx::query_as::<_, T>(query).fetch_all(pool).await
}

/// 同上，带一个绑定 id 的版本（`fetch_shared_vec` 的不包 `Arc` 姊妹）。
async fn fetch_bound_rows<T>(
    pool: &SqlitePool,
    query: &'static str,
    id: i64,
) -> sqlx::Result<Vec<T>>
where
    T: for<'r> FromRow<'r, SqliteRow> + Send + Unpin,
{
    sqlx::query_as::<_, T>(query).bind(id).fetch_all(pool).await
}

pub async fn list_tracks_in_album(
    pool: &SqlitePool,
    album_id: i64,
) -> sqlx::Result<Arc<Vec<Track>>> {
    let query = include_str!("../../../queries/library/find_tracks_in_album.sql");

    fetch_shared_vec(pool, query, album_id).await
}

pub async fn get_album_by_id(pool: &SqlitePool, album_id: i64) -> sqlx::Result<Arc<Album>> {
    let query = include_str!("../../../queries/library/find_album_metadata_by_id.sql");

    fetch_shared_one(pool, query, album_id).await
}

pub async fn get_artist_by_id(pool: &SqlitePool, artist_id: i64) -> sqlx::Result<Arc<Artist>> {
    let query = include_str!("../../../queries/library/find_artist_by_id.sql");

    fetch_shared_one(pool, query, artist_id).await
}

pub async fn list_artists(
    pool: &SqlitePool,
    sort_method: ArtistSortMethod,
) -> sqlx::Result<Vec<i64>> {
    let query = match sort_method {
        ArtistSortMethod::NameAsc => {
            include_str!("../../../queries/library/find_artists_name_asc.sql")
        }
        ArtistSortMethod::NameDesc => {
            include_str!("../../../queries/library/find_artists_name_desc.sql")
        }
        ArtistSortMethod::AlbumsAsc => {
            include_str!("../../../queries/library/find_artists_albums_asc.sql")
        }
        ArtistSortMethod::AlbumsDesc => {
            include_str!("../../../queries/library/find_artists_albums_desc.sql")
        }
        ArtistSortMethod::TracksAsc => {
            include_str!("../../../queries/library/find_artists_tracks_asc.sql")
        }
        ArtistSortMethod::TracksDesc => {
            include_str!("../../../queries/library/find_artists_tracks_desc.sql")
        }
    };

    sqlx::query_scalar::<_, i64>(query).fetch_all(pool).await
}

pub async fn list_albums_by_artist(
    pool: &SqlitePool,
    artist_id: i64,
) -> sqlx::Result<Vec<(u32, String)>> {
    let query = include_str!("../../../queries/library/find_albums_by_artist.sql");

    fetch_bound_rows(pool, query, artist_id).await
}

pub async fn get_artist_with_counts(
    pool: &SqlitePool,
    artist_id: i64,
) -> sqlx::Result<Arc<ArtistWithCounts>> {
    let query = include_str!("../../../queries/library/find_artist_with_counts_by_id.sql");

    fetch_shared_one(pool, query, artist_id).await
}

pub async fn list_liked_tracks_by_artist(
    pool: &SqlitePool,
    artist_id: i64,
    sort_method: LikedTrackSortMethod,
) -> sqlx::Result<Arc<Vec<Track>>> {
    let query = match sort_method {
        LikedTrackSortMethod::TitleAsc => {
            include_str!("../../../queries/library/find_liked_tracks_by_artist_title_asc.sql")
        }
        LikedTrackSortMethod::TitleDesc => {
            include_str!("../../../queries/library/find_liked_tracks_by_artist_title_desc.sql")
        }
        LikedTrackSortMethod::ReleaseOrder => {
            include_str!("../../../queries/library/find_liked_tracks_by_artist_release_asc.sql")
        }
        LikedTrackSortMethod::ReleaseOrderDesc => {
            include_str!("../../../queries/library/find_liked_tracks_by_artist_release_desc.sql")
        }
        LikedTrackSortMethod::RecentlyAdded => {
            include_str!("../../../queries/library/find_liked_tracks_by_artist_recent_desc.sql")
        }
        LikedTrackSortMethod::RecentlyAddedAsc => {
            include_str!("../../../queries/library/find_liked_tracks_by_artist_recent_asc.sql")
        }
    };

    fetch_shared_vec(pool, query, artist_id).await
}

pub async fn list_all_tracks_by_artist(
    pool: &SqlitePool,
    artist_id: i64,
) -> sqlx::Result<Arc<Vec<Track>>> {
    let query = include_str!("../../../queries/library/find_all_tracks_by_artist.sql");

    fetch_shared_vec(pool, query, artist_id).await
}

pub async fn list_standalone_tracks_by_artist(
    pool: &SqlitePool,
    artist_id: i64,
    sort_method: LikedTrackSortMethod,
) -> sqlx::Result<Arc<Vec<Track>>> {
    let query = match sort_method {
        LikedTrackSortMethod::TitleAsc => {
            include_str!("../../../queries/library/find_standalone_tracks_by_artist_title_asc.sql")
        }
        LikedTrackSortMethod::TitleDesc => {
            include_str!("../../../queries/library/find_standalone_tracks_by_artist_title_desc.sql")
        }
        LikedTrackSortMethod::ReleaseOrder => {
            include_str!(
                "../../../queries/library/find_standalone_tracks_by_artist_release_asc.sql"
            )
        }
        LikedTrackSortMethod::ReleaseOrderDesc => {
            include_str!(
                "../../../queries/library/find_standalone_tracks_by_artist_release_desc.sql"
            )
        }
        LikedTrackSortMethod::RecentlyAdded => {
            include_str!(
                "../../../queries/library/find_standalone_tracks_by_artist_recent_desc.sql"
            )
        }
        LikedTrackSortMethod::RecentlyAddedAsc => {
            include_str!("../../../queries/library/find_standalone_tracks_by_artist_recent_asc.sql")
        }
    };

    fetch_shared_vec(pool, query, artist_id).await
}

pub async fn get_track_by_id(pool: &SqlitePool, track_id: i64) -> sqlx::Result<Arc<Track>> {
    let query = include_str!("../../../queries/library/find_track_by_id.sql");

    fetch_shared_one(pool, query, track_id).await
}

pub async fn get_track_by_path(pool: &SqlitePool, path: &Path) -> sqlx::Result<Option<Arc<Track>>> {
    let query = include_str!("../../../queries/library/find_track_by_path.sql");

    let track = sqlx::query_as(query)
        .bind(path.to_string_lossy().as_ref())
        .fetch_optional(pool)
        .await?
        .map(Arc::new);

    Ok(track)
}

/// 列出全部专辑用于搜索。返回 (id, title, artist display override, artist names)。
#[allow(clippy::type_complexity)]
pub async fn list_albums_search(
    pool: &SqlitePool,
) -> sqlx::Result<Vec<(i64, String, Option<String>, String)>> {
    let query = include_str!("../../../queries/library/find_albums_search.sql");

    fetch_rows(pool, query).await
}

/// 列出全部曲目用于搜索。返回 (id, title, artist_names, album_id)。
pub async fn list_tracks_search(
    pool: &SqlitePool,
) -> sqlx::Result<Vec<(i64, String, String, Option<i64>)>> {
    let query = include_str!("../../../queries/library/find_tracks_search.sql");

    fetch_rows(pool, query).await
}

/// 列出全部歌手用于搜索。返回 (id, name)。
pub async fn list_artists_search(pool: &SqlitePool) -> sqlx::Result<Vec<(i64, String)>> {
    let query = include_str!("../../../queries/library/find_artists_search.sql");

    fetch_rows(pool, query).await
}

/// 全部 (album id, track location) 配对：用一条查询就算出专辑可用性（还有曲目留在
/// 盘上），取代每个专辑一次完整的 `list_tracks_in_album` 取数。
pub async fn list_album_availability(pool: &SqlitePool) -> sqlx::Result<Vec<(i64, String)>> {
    let query = include_str!("../../../queries/library/find_album_availability.sql");

    fetch_rows(pool, query).await
}

/// 全部 `(track_id, artist_id)` 署名配对：用一条查询就算出歌手可用性（署名的曲目还有
/// 留在盘上的），取代每行歌手一次完整的 `list_all_tracks_by_artist` 取数。产出的是相对
/// track 表自身 id 的整数配对——调用方在 Rust 里把它们与基础的
/// `(location, id, album_id)` 行做 join，因此没有哪条署名需要在 SQL 上重新搬运自己的
/// location 字符串。
///
/// 这条查询必须与 `find_all_tracks_by_artist` 对齐：歌手同时通过 `album_artist`
/// （专辑级）与 `track_artist`（曲目级）两处署名。只查其中一处，就会把另一处署名的
/// 所有歌手置灰，而大多数库正是那样署名的。
pub async fn list_track_artist_credits(pool: &SqlitePool) -> sqlx::Result<Vec<(i64, i64)>> {
    let query = include_str!("../../../queries/library/find_track_artist_credits.sql");

    fetch_rows(pool, query).await
}

pub async fn add_playlist_item(
    pool: &SqlitePool,
    playlist_id: i64,
    track_id: i64,
) -> sqlx::Result<i64> {
    let query = include_str!("../../../queries/playlist/add_track.sql");

    Ok(sqlx::query(query)
        .bind(playlist_id)
        .bind(track_id)
        .execute(pool)
        .await?
        .last_insert_rowid())
}

/// 已在歌单中的曲目保留原位，批内重复只取第一次，按输入顺序返回新增条目的 id。
/// 指定落点时只给实际新增的曲目腾位置。整批同事务提交，失败全回滚。
pub async fn add_playlist_items(
    pool: &SqlitePool,
    playlist_id: i64,
    track_ids: &[i64],
    target_position: Option<i64>,
) -> sqlx::Result<Vec<i64>> {
    if track_ids.is_empty() {
        return Ok(Vec::new());
    }

    // 查重前先拿写锁。否则两批都把同一首歌判为缺失，后写者撞唯一索引时，
    // 本批独有的曲目也会一起回滚。所有分块都使用这一个连接和事务。
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let missing = missing_playlist_track_ids(&mut tx, playlist_id, track_ids).await?;
    if missing.is_empty() {
        tx.commit().await?;
        return Ok(Vec::new());
    }

    // 单条追加按 MAX(position) + 1 定位。批量路径只查一次最大值，再给每行绑定连续位置。
    // 目标位早于尾部时先整体后移，再从目标位直接插入。
    let max_position_query = include_str!("../../../queries/playlist/playlist_max_position.sql");
    let max_position: i64 = sqlx::query_scalar(max_position_query)
        .bind(playlist_id)
        .fetch_one(&mut *tx)
        .await?;
    let insert_base_position = if let Some(new_position) = target_position
        && new_position <= max_position
    {
        // 先挪开既有行，再把新块直接插入腾出的区间，省去逐行 UPDATE 新条目的回写。
        sqlx::query(include_str!(
            "../../../queries/playlist/shift_positions_up.sql"
        ))
        .bind(missing.len() as i64)
        .bind(playlist_id)
        .bind(new_position)
        .execute(&mut *tx)
        .await?;
        new_position - 1
    } else {
        max_position
    };
    let item_ids =
        insert_playlist_items_in_tx(&mut tx, playlist_id, insert_base_position, &missing).await?;

    tx.commit().await?;
    Ok(item_ids)
}

pub async fn create_playlist(pool: &SqlitePool, name: &str) -> sqlx::Result<i64> {
    let query = include_str!("../../../queries/playlist/create_playlist.sql");

    Ok(sqlx::query(query)
        .bind(name)
        .execute(pool)
        .await?
        .last_insert_rowid())
}

pub async fn delete_playlist(pool: &SqlitePool, playlist_id: i64) -> sqlx::Result<()> {
    let query = include_str!("../../../queries/playlist/delete_playlist.sql");

    sqlx::query(query).bind(playlist_id).execute(pool).await?;

    Ok(())
}

pub async fn rename_playlist(pool: &SqlitePool, playlist_id: i64, name: &str) -> sqlx::Result<()> {
    let query = include_str!("../../../queries/playlist/rename_playlist.sql");

    sqlx::query(query)
        .bind(name)
        .bind(playlist_id)
        .execute(pool)
        .await?;

    Ok(())
}

pub async fn list_all_playlists(pool: &SqlitePool) -> sqlx::Result<Arc<Vec<Playlist>>> {
    let query = include_str!("../../../queries/playlist/get_all_playlists.sql");

    Ok(Arc::new(sqlx::query_as(query).fetch_all(pool).await?))
}

pub async fn list_playlist_targets(pool: &SqlitePool) -> sqlx::Result<Vec<PlaylistTarget>> {
    let query = include_str!("../../../queries/playlist/list_playlist_targets.sql");

    sqlx::query_as(query).fetch_all(pool).await
}

pub async fn get_playlist(pool: &SqlitePool, playlist_id: i64) -> sqlx::Result<Arc<Playlist>> {
    let query = include_str!("../../../queries/playlist/get_playlist.sql");

    fetch_shared_one(pool, query, playlist_id).await
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct PlaylistTrackRow {
    #[sqlx(rename = "id")]
    pub playlist_item_id: i64,
    pub track_id: i64,
    pub album_id: i64,
    pub location: String,
}

pub async fn list_playlist_tracks(
    pool: &SqlitePool,
    playlist_id: i64,
) -> sqlx::Result<Arc<Vec<PlaylistTrackRow>>> {
    let query = include_str!("../../../queries/playlist/get_track_listing.sql");

    // 顺序留在 SQL 的 `ORDER BY pl.position`。试过搬到 Rust（SELECT 带 position，
    // 取完 sort_by_key），计划证明买不到东西：SELECT 一旦需要 position，
    // `(playlist_id, track_id)` 就不再覆盖，planner 仍走
    // `idx_playlist_item_playlist_position` + rowid 回查，访问顺序与随机回查都没变，
    // 只是多排一次序。sqlx 口径同轮实测 5000 行 23.9ms / 10000 行 39.0ms，
    // 与改动前分不出来（§44 第十八轮·自我证伪，改动已回滚）。
    // 真要治 2 万行那一档，得让索引同时覆盖 track_id 与 position
    // ——`(playlist_id, track_id, position)` 是迁移成本，本机歌单规模远未触发。
    // 契约测试 `list_playlist_tracks_returns_position_ascending` 与形态无关，保留。
    fetch_shared_vec(pool, query, playlist_id).await
}

pub async fn list_playlist_tracks_sorted(
    pool: &SqlitePool,
    playlist_id: i64,
    sort_method: PlaylistTrackSortMethod,
) -> sqlx::Result<Arc<Vec<PlaylistTrackRow>>> {
    let query = match sort_method {
        PlaylistTrackSortMethod::Custom => {
            return list_playlist_tracks(pool, playlist_id).await;
        }
        PlaylistTrackSortMethod::TitleAsc => {
            include_str!("../../../queries/playlist/get_track_listing_title_asc.sql")
        }
        PlaylistTrackSortMethod::TitleDesc => {
            include_str!("../../../queries/playlist/get_track_listing_title_desc.sql")
        }
        PlaylistTrackSortMethod::ArtistAsc => {
            include_str!("../../../queries/playlist/get_track_listing_artist_asc.sql")
        }
        PlaylistTrackSortMethod::ArtistDesc => {
            include_str!("../../../queries/playlist/get_track_listing_artist_desc.sql")
        }
        PlaylistTrackSortMethod::AlbumAsc => {
            include_str!("../../../queries/playlist/get_track_listing_album_asc.sql")
        }
        PlaylistTrackSortMethod::AlbumDesc => {
            include_str!("../../../queries/playlist/get_track_listing_album_desc.sql")
        }
        PlaylistTrackSortMethod::DurationAsc => {
            include_str!("../../../queries/playlist/get_track_listing_length_asc.sql")
        }
        PlaylistTrackSortMethod::DurationDesc => {
            include_str!("../../../queries/playlist/get_track_listing_length_desc.sql")
        }
        PlaylistTrackSortMethod::RecentlyAdded => {
            include_str!("../../../queries/playlist/get_track_listing_recent_desc.sql")
        }
        PlaylistTrackSortMethod::RecentlyAddedAsc => {
            include_str!("../../../queries/playlist/get_track_listing_recent_asc.sql")
        }
    };

    fetch_shared_vec(pool, query, playlist_id).await
}

pub async fn reorder_playlist(
    pool: &SqlitePool,
    playlist_id: i64,
    new_position: i64,
) -> sqlx::Result<()> {
    // move 脚本里的两条 UPDATE 必须同时生效或全不生效：只提交位移那一条，
    // 会让其后的每个歌单都错一位。原位置读取也放进同一事务，免得位移区间
    // 按过期锚点计算——防御性加固：playlist 表的 position 现无任何后台写者
    // （create=MAX+1 追加、delete=纯删、rename 不动位，reorder 仅 UI 线程
    // 串行调用），与 move/remove 同批收敛只为防未来后台写者。
    let mut tx = pool.begin().await?;

    let original_position: i64 = sqlx::query_scalar(include_str!(
        "../../../queries/playlist/get_playlist_position.sql"
    ))
    .bind(playlist_id)
    .fetch_one(&mut *tx)
    .await?;

    let move_query = if original_position < new_position {
        include_str!("../../../queries/playlist/move_playlist_down.sql")
    } else if original_position > new_position {
        include_str!("../../../queries/playlist/move_playlist_up.sql")
    } else {
        return Ok(());
    };

    sqlx::query(move_query)
        .bind(new_position)
        .bind(original_position)
        .bind(playlist_id)
        .execute(&mut *tx)
        .await?;

    tx.commit().await?;

    Ok(())
}

pub async fn move_playlist_item(
    pool: &SqlitePool,
    item_id: i64,
    new_position: i64,
) -> sqlx::Result<()> {
    // 原位置读取必须与位移 UPDATE 同事务：playlist_item 的 position 有真实
    // 后台写者（remove_tracks_from_playlist 的整表 renumber、add_playlist_items
    // 的区间平移），事务外读到的 position 在窗口内被并发改写时，位移区间按
    // 过期锚点计算会产生重复 position；窗口内条目被删除则事务内查询返回
    // RowNotFound → Err，对外行为与原先事务外失败一致。残余限制：new_position
    // 仍由调用方在事务外读出，对手提交后目标位可能漂移——越界只产生空洞
    // （相对顺序不破），事务内 clamp 留作后续工作；并发冲突时 DEFERRED 事务
    // 读后写升级可能返回 BUSY 类错误（未运行验证），由调用方现有 error 日志
    // 路径承接，属可接受的行为变化（原行为是静默损坏）。
    // 不能给 (playlist_id, position) 补 UNIQUE 兜底：add_playlist_items 的
    // 平移式写法（先整体 +块长再逐条定位）中间态瞬时同位，直接加约束该路径
    // 必然失败；需两阶段偏移（先挪负区间再回正）或改写法，属独立工程。
    let mut tx = pool.begin().await?;
    let original_item = get_playlist_item_in_tx(&mut tx, item_id).await?;

    let move_query = if original_item.position < new_position {
        include_str!("../../../queries/playlist/move_track_down.sql")
    } else if original_item.position > new_position {
        include_str!("../../../queries/playlist/move_track_up.sql")
    } else {
        return Ok(());
    };

    // 位移 + 重排这两条语句必须同时生效或全不生效
    sqlx::query(move_query)
        .bind(new_position)
        .bind(original_item.position)
        .bind(item_id)
        .bind(original_item.playlist_id)
        .execute(&mut *tx)
        .await?;

    tx.commit().await?;

    Ok(())
}

pub async fn remove_playlist_item(pool: &SqlitePool, item_id: i64) -> sqlx::Result<()> {
    let query = include_str!("../../../queries/playlist/remove_track.sql");

    // 位置压缩与删除必须同时生效或全不生效；原位置读取同进事务（对手面与
    // move_playlist_item 相同：后台整表 renumber / 区间平移）。窗口内条目被
    // 并发删除 → 事务内 RowNotFound → Err，对外行为与原先事务外失败一致。
    let mut tx = pool.begin().await?;
    let item = get_playlist_item_in_tx(&mut tx, item_id).await?;

    sqlx::query(query)
        .bind(item.playlist_id)
        .bind(item.position)
        .bind(item_id)
        .execute(&mut *tx)
        .await?;

    tx.commit().await?;

    Ok(())
}

pub async fn get_playlist_item(pool: &SqlitePool, item_id: i64) -> sqlx::Result<PlaylistItem> {
    let query = include_str!("../../../queries/playlist/select_playlist_item.sql");

    sqlx::query_as(query).bind(item_id).fetch_one(pool).await
}

/// [`get_playlist_item`] 的事务内变体：move/remove 的原位置读取必须与后续
/// UPDATE 同一事务（竞态窗口见各调用点注释）；走 pool 的事务外读取正是
/// 被收敛掉的窗口。
async fn get_playlist_item_in_tx(
    tx: &mut SqliteConnection,
    item_id: i64,
) -> sqlx::Result<PlaylistItem> {
    let query = include_str!("../../../queries/playlist/select_playlist_item.sql");

    sqlx::query_as(query).bind(item_id).fetch_one(tx).await
}

pub async fn playlist_has_track(
    pool: &SqlitePool,
    playlist_id: i64,
    track_id: i64,
) -> sqlx::Result<Option<i64>> {
    let query = include_str!("../../../queries/playlist/playlist_has_track.sql");

    sqlx::query_scalar(query)
        .bind(playlist_id)
        .bind(track_id)
        .fetch_optional(pool)
        .await
}

/// 一个曲目已在的全部歌单 id 集合。add-to-playlist 弹窗的逐歌单
/// playlist_has_track（N 个歌单 = N 次 UI 线程 block_on）收敛为这一次查询。
pub async fn playlist_ids_for_track(
    pool: &SqlitePool,
    track_id: i64,
) -> sqlx::Result<FxHashSet<i64>> {
    let query = include_str!("../../../queries/playlist/playlist_ids_for_track.sql");
    let ids: Vec<i64> = sqlx::query_scalar(query)
        .bind(track_id)
        .fetch_all(pool)
        .await?;

    Ok(ids.into_iter().collect())
}

/// 任何 `IN (?,?,...)` 分块绑定的唯一上限：始终留在 SQLite 绑定变量上限之下
/// （旧版构建 999，现代 32766），因此任何选择规模都不会让整批以
/// "too many SQL variables" 失败。UI 侧的手拼查询也取这一个常量。
pub const SQL_BIND_CHUNK: usize = 900;

/// `?,?,?`——IN 子句 `n` 个参数的绑定槽列表。
/// 与 `src/ui/library_table.rs` 的分块行预取共用。
pub fn in_placeholders(n: usize) -> String {
    // 直接拼进结果 String：旧写法 vec!["?"; n].join(",") 要先付一个 Vec 再付
    // 一个 String，两次分配；这里只付一次，且 n=900 时容量一次到位。
    let mut slots = String::with_capacity(n.saturating_mul(2));
    for index in 0..n {
        if index > 0 {
            slots.push(',');
        }
        slots.push('?');
    }
    slots
}

pub async fn playlist_contains_all_tracks(
    pool: &SqlitePool,
    playlist_id: i64,
    track_ids: &[i64],
) -> sqlx::Result<bool> {
    if track_ids.is_empty() {
        return Ok(true);
    }

    // 分块是为了参数个数永远碰不到 SQLite 的变量上限；每块按自己的完整大小计数，
    // 等价于对整批做一次 COUNT（各块互不相交）
    for chunk in track_ids.chunks(SQL_BIND_CHUNK) {
        let sql = format!(
            include_str!("../../../queries/playlist/count_playlist_tracks_in_chunk.sql"),
            in_placeholders(chunk.len())
        );

        let mut query = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql)).bind(playlist_id);
        for &id in chunk {
            query = query.bind(id);
        }

        let count: i64 = query.fetch_one(pool).await?;
        if count as usize != chunk.len() {
            return Ok(false);
        }
    }

    Ok(true)
}

pub async fn add_tracks_to_playlist_if_missing(
    pool: &SqlitePool,
    playlist_id: i64,
    track_ids: &[i64],
) -> sqlx::Result<()> {
    add_playlist_items(pool, playlist_id, track_ids, None)
        .await
        .map(|_| ())
}

async fn missing_playlist_track_ids(
    connection: &mut SqliteConnection,
    playlist_id: i64,
    track_ids: &[i64],
) -> sqlx::Result<Vec<i64>> {
    let mut existing = HashSet::new();
    for chunk in track_ids.chunks(SQL_BIND_CHUNK) {
        let sql = format!(
            include_str!("../../../queries/playlist/playlist_existing_track_ids_for_batch.sql"),
            in_placeholders(chunk.len())
        );
        let mut query = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql)).bind(playlist_id);
        for &track_id in chunk {
            query = query.bind(track_id);
        }
        existing.extend(query.fetch_all(&mut *connection).await?);
    }

    let mut missing = Vec::with_capacity(track_ids.len());
    for &track_id in track_ids {
        if existing.insert(track_id) {
            missing.push(track_id);
        }
    }

    Ok(missing)
}

/// 在调用方事务中从 base_position 后开始分块插入曲目，并按输入顺序返回新条目 id。
/// SQLite 的 RETURNING 输出顺序未定义，因此每块按 track_id 建映射后恢复调用顺序。
pub(crate) async fn insert_playlist_items_in_tx(
    connection: &mut SqliteConnection,
    playlist_id: i64,
    base_position: i64,
    track_ids: &[i64],
) -> sqlx::Result<Vec<i64>> {
    let mut item_ids = Vec::with_capacity(track_ids.len());
    for (chunk_index, chunk) in track_ids.chunks(SQL_BIND_CHUNK).enumerate() {
        let encoded_ids = serde_json::to_string(chunk)
            .map_err(|error| sqlx::Error::Protocol(error.to_string()))?;
        let query = sqlx::query_as::<_, (i64, i64)>(include_str!(
            "../../../queries/playlist/insert_playlist_items_chunk.sql"
        ))
        .bind(encoded_ids)
        .bind(playlist_id)
        .bind(base_position + (chunk_index * SQL_BIND_CHUNK) as i64);

        let inserted: HashMap<i64, i64> = query
            .fetch_all(&mut *connection)
            .await?
            .into_iter()
            .map(|(item_id, track_id)| (track_id, item_id))
            .collect();

        for track_id in chunk {
            let Some(item_id) = inserted.get(track_id) else {
                return Err(sqlx::Error::Protocol(
                    "bulk playlist insert did not return every inserted track".into(),
                ));
            };
            item_ids.push(*item_id);
        }
    }
    Ok(item_ids)
}

pub async fn remove_tracks_from_playlist(
    pool: &SqlitePool,
    playlist_id: i64,
    track_ids: &[i64],
) -> sqlx::Result<()> {
    if track_ids.is_empty() {
        return Ok(());
    }

    // 整批一条 DELETE 取代逐曲目的「查-选-删-重排」链条（remove_track.sql 每删一条
    // 都要重写其后所有行：从 3000 项歌单删 100 条过去要付约 100 次 O(n) 更新加 200 次
    // 查询）。删除由唯一 (playlist_id, track_id) 索引承接；位置在同一事务里一次性
    // 重新压缩。DELETE 做了分块以使参数个数碰不到 SQLite 的变量上限；各块共用该事务，
    // 整批仍是全成或全废。
    let renumber_query = include_str!("../../../queries/playlist/renumber_playlist_positions.sql");

    let mut tx = pool.begin().await?;

    for chunk in track_ids.chunks(SQL_BIND_CHUNK) {
        let sql = format!(
            include_str!("../../../queries/playlist/delete_playlist_tracks_in_chunk.sql"),
            in_placeholders(chunk.len())
        );

        let mut delete_query = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(playlist_id);
        for &id in chunk {
            delete_query = delete_query.bind(id);
        }

        delete_query.execute(&mut *tx).await?;
    }

    sqlx::query(renumber_query)
        .bind(playlist_id)
        .execute(&mut *tx)
        .await?;

    tx.commit().await?;
    Ok(())
}

/// 列出与某专辑相连的全部 (id, name) 歌手配对。
pub async fn artist_ids_for_album(
    pool: &SqlitePool,
    album_id: i64,
) -> sqlx::Result<Vec<(i64, String)>> {
    let query = include_str!("../../../queries/library/find_artist_ids_for_album.sql");

    fetch_bound_rows(pool, query, album_id).await
}

/// 列出与某曲目相连的全部 (id, name) 歌手配对（经由其专辑或独立链接）。
pub async fn artist_ids_for_track(
    pool: &SqlitePool,
    track_id: i64,
) -> sqlx::Result<Vec<(i64, String)>> {
    let query = include_str!("../../../queries/library/find_artist_ids_for_track.sql");

    fetch_bound_rows(pool, query, track_id).await
}

pub async fn list_all_tracks(pool: &SqlitePool) -> sqlx::Result<Vec<(String, i64, i64)>> {
    let query = include_str!("../../../queries/library/get_all_tracks.sql");

    sqlx::query_as(query).fetch_all(pool).await
}

pub async fn list_album_paths(pool: &SqlitePool, album_id: i64) -> sqlx::Result<Vec<String>> {
    let query = include_str!("../../../queries/scan/list_album_paths.sql");

    sqlx::query_scalar::<_, String>(query)
        .bind(album_id)
        .fetch_all(pool)
        .await
}

pub async fn lyrics_for_track(pool: &SqlitePool, track_id: i64) -> sqlx::Result<Option<String>> {
    let query = include_str!("../../../queries/library/get_lyrics_by_track_id.sql");

    let row: Option<(String,)> = sqlx::query_as(query)
        .bind(track_id)
        .fetch_optional(pool)
        .await?;

    Ok(row.map(|(content,)| content))
}

#[cfg(test)]
mod tests;

// Phase B2 自根 ui/library_access.rs 迁入：唯一消费者是本 member 的测试。
/// 歌单名撞上 `playlist.name TEXT NOT NULL UNIQUE`
/// （`migrations/20250825224757_create_playlist_table.sql`）的判定。SQLite 的
/// UNIQUE 对 TEXT 区分大小写，所以同名必然冲突。
///
/// 创建/重命名歌单是高频路径，撞名很容易碰到，调用方必须能把它和其它 DB 失败
/// 区分开：撞名要提示用户改名（此前四个入口全部静默失败，见 audit-2026-10-22
/// P2-6），其它失败只值得记日志。
pub fn is_duplicate_playlist_name(err: &sqlx::Error) -> bool {
    matches!(err, sqlx::Error::Database(db_err) if db_err.is_unique_violation())
}
