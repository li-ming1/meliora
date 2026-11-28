//! 库域测试助手（`#[doc(hidden)]`：供根 bin 与本 member 测试共用，非公开 API）。
//! Phase B2 自根 crate test_support 迁入——实现依赖本 member 的 db/scan 与
//! meliora_core::media，住在这里才能同时被两侧测试取用；TestDir 经普通依赖
//! 的 meliora-test-support 供给（无依赖环：test-support 不依赖任何 member）。
//! 发布体积影响：这些函数无生产调用方，/OPT:REF 会整体剥离。

use std::sync::Once;

use camino::Utf8Path;
use meliora_core::media::{lofty, lookup_table, symphonia};
use meliora_test_support::TestDir;

/// bench 免计时轮数与正式轮数（Phase B2 随助手迁入，与根侧原值一致）。
const BENCH_WARMUP: usize = 50;
const BENCH_ITERATIONS: usize = 400;

use crate::db;
use crate::scan::artist_match::ArtistMatcher;
use crate::scan::database::{
    WriteCaches, flush_album_artists, flush_track_artists, update_metadata,
};
use crate::scan::decode::FileArt;
use meliora_core::media::metadata::Metadata;
use sqlx::{SqliteConnection, SqlitePool};

/// 每个测试进程只注册一次内置媒体 provider。
pub fn register_test_media_providers() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        lookup_table::register_providers(vec![
            Box::new(lofty::LoftyProvider),
            Box::new(symphonia::SymphoniaProvider),
        ]);
    });
}

pub async fn create_test_pool(prefix: &str) -> (TestDir, SqlitePool) {
    let dir = TestDir::new(prefix);
    let pool = db::create_pool(dir.join("library.db")).await.unwrap();
    (dir, pool)
}

/// 在一个事务里用原始 SQL 造一个合成音乐库：`artists` 个艺术家、`albums` 张专辑
/// （每张挂到同号艺术家）、`albums * tracks_per_album` 首曲目（每首挂到所属专辑的
/// 艺术家）。形状与真实扫描写入足够接近，可用于读路径基准（1 万曲 ≈ 200 专辑 ×
/// 50）；写路径本身由扫描测试和 10 万的 `scale_probe` 覆盖。
pub async fn seed_library(
    pool: &SqlitePool,
    albums: usize,
    tracks_per_album: usize,
    artists: usize,
) {
    let mut tx = pool.begin().await.unwrap();
    for artist in 0..artists {
        sqlx::query("INSERT INTO artist (id, name, name_sortable) VALUES ($1, $2, $3)")
            .bind(artist as i64)
            .bind(format!("artist-{artist:04}"))
            .bind(format!("artist-{artist:04}"))
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    for album in 0..albums {
        sqlx::query("INSERT INTO album (id, title, title_sortable) VALUES ($1, $2, $3)")
            .bind(album as i64)
            .bind(format!("album-{album:04}"))
            .bind(format!("album-{album:04}"))
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("INSERT INTO album_artist (album_id, artist_id) VALUES ($1, $2)")
            .bind(album as i64)
            .bind(album.min(artists - 1) as i64)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    let mut id = 0i64;
    for album in 0..albums {
        for track in 0..tracks_per_album {
            sqlx::query(
                "INSERT INTO track (id, title, title_sortable, album_id, track_number, duration, location) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(id)
            .bind(format!("track-{track:03}"))
            .bind(format!("track-{track:03}"))
            .bind(album as i64)
            .bind(track as i64)
            .bind(180)
            .bind(format!(r"C:\bench\album-{album:04}\track-{track:03}.flac"))
            .execute(&mut *tx)
            .await
            .unwrap();
            sqlx::query("INSERT INTO track_artist (track_id, artist_id) VALUES ($1, $2)")
                .bind(id)
                .bind(album.min(artists - 1) as i64)
                .execute(&mut *tx)
                .await
                .unwrap();
            id += 1;
        }
    }
    tx.commit().await.unwrap();
}

/// 与 [`bench_summarize`] 相同，但以毫秒为单位并显式指定轮次——用于单次运行要
/// 几十 ms 的探针（图像管线、索引构建），那里默认 400 轮要跑几分钟。轮次少于 10
/// 时百分位退化为 min/mean。
pub fn bench_summarize_n(name: &str, warmup: usize, runs: usize, mut f: impl FnMut()) {
    for _ in 0..warmup {
        f();
    }
    let mut samples = Vec::with_capacity(runs);
    for _ in 0..runs {
        let start = std::time::Instant::now();
        f();
        samples.push(start.elapsed().as_secs_f64() * 1_000.0);
    }
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let mean = samples.iter().sum::<f64>() / runs as f64;
    if runs >= 10 {
        println!(
            "{name:<34} min={:>8.1}ms  p50={:>8.1}ms  p90={:>8.1}ms  p99={:>8.1}ms  mean={:>8.1}ms  ({runs} runs)",
            samples[0],
            samples[runs / 2],
            samples[runs * 9 / 10],
            // p99 取第 99 百分位；旧写法 samples[runs.min(100) - 1] 在 runs>100 时
            // 落到第 100 小样本（runs=1000 即 p10），分布类结论会系统性失真
            samples[(runs * 99 / 100).min(runs - 1)],
            mean,
        );
    } else {
        println!(
            "{name:<34} min={:>8.1}ms  mean={:>8.1}ms  ({runs} runs)",
            samples[0], mean,
        );
    }
}

/// 先跑 `BENCH_WARMUP` 轮免计时再计时 `f`，并以微秒打印
/// min/p50/p90/p99/max/mean 摘要——逐行基准读的正是这种微查询格式。
pub fn bench_summarize(name: &str, mut f: impl FnMut()) {
    for _ in 0..BENCH_WARMUP {
        f();
    }
    let mut samples = Vec::with_capacity(BENCH_ITERATIONS);
    for _ in 0..BENCH_ITERATIONS {
        let start = std::time::Instant::now();
        f();
        samples.push(start.elapsed().as_nanos() as u64 / 1_000);
    }
    samples.sort_unstable();
    let mean = samples.iter().sum::<u64>() / samples.len() as u64;
    println!(
        "{name:<28} min={:>6}µs  p50={:>6}µs  p90={:>6}µs  p99={:>6}µs  max={:>6}µs  mean={:>6}µs",
        samples[0],
        samples[samples.len() / 2],
        samples[samples.len() * 9 / 10],
        samples[samples.len() * 99 / 100],
        samples[samples.len() - 1],
        mean,
    );
}

pub fn track_metadata(album: &str, artist: &str, title: &str, track: u64) -> Metadata {
    Metadata {
        name: Some(title.to_string()),
        artist: Some(artist.to_string()),
        album_artist: Some(artist.to_string()),
        album: Some(album.to_string()),
        track_current: Some(track),
        disc_current: Some(1),
        ..Metadata::default()
    }
}

pub async fn insert_metadata(
    conn: &mut SqliteConnection,
    metadata: &Metadata,
    path: &Utf8Path,
) -> anyhow::Result<()> {
    let mut matcher = ArtistMatcher::new();
    let mut caches = WriteCaches::default();
    update_metadata(
        conn,
        metadata,
        path,
        100,
        &FileArt::default(),
        false,
        &mut caches,
    )
    .await?;
    flush_album_artists(conn, &mut matcher, &mut caches.pending_albums).await?;
    flush_track_artists(conn, &mut matcher, &mut caches.pending_tracks).await?;
    Ok(())
}

pub async fn add_track_to_playlist(
    pool: &SqlitePool,
    track_path: &Utf8Path,
    playlist_name: &str,
) -> i64 {
    let playlist_id = db::create_playlist(pool, playlist_name).await.unwrap();
    let (track_id,): (i64,) = sqlx::query_as("SELECT id FROM track WHERE location = $1")
        .bind(track_path.as_str())
        .fetch_one(pool)
        .await
        .unwrap();
    db::add_playlist_item(pool, playlist_id, track_id)
        .await
        .unwrap();
    playlist_id
}

pub async fn count_rows(pool: &SqlitePool, table: &str) -> i64 {
    let sql = format!("SELECT COUNT(*) FROM {table}");
    let row: (i64,) = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .fetch_one(pool)
        .await
        .unwrap();
    row.0
}
