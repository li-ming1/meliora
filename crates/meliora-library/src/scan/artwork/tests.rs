use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use rustc_hash::FxHashSet;
use tokio::task::spawn_blocking;
use xxhash_rust::xxh3::xxh3_64;

use super::*;
use crate::scan::{
    artist_match::ArtistMatcher,
    database::{
        WriteCaches, flush_album_artists, flush_track_artists, sweep_orphan_artists,
        update_metadata,
    },
    decode::{ArtSource, FileArt, ProcessedArt, RawArt, ScannedArt, process_owned_album_art},
    discover::read_scan_directory,
    sidecar::{FolderArtCandidate, FolderArtObservationMap},
};
use crate::testing::{count_rows, create_test_pool, seed_library, track_metadata};
use meliora_core::media::metadata::Metadata;
use meliora_test_support::{Lcg, TestDir};

/// 合法的小 PNG。颜色不同则字节不同。
fn png(r: u8, g: u8, b: u8) -> Vec<u8> {
    let img = image::RgbImage::from_pixel(16, 16, image::Rgb([r, g, b]));
    let mut buf = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut buf, image::ImageFormat::Png)
        .unwrap();
    buf.into_inner()
}

fn red() -> Vec<u8> {
    png(255, 0, 0)
}

fn green() -> Vec<u8> {
    png(0, 255, 0)
}

fn blue() -> Vec<u8> {
    png(0, 0, 255)
}

fn scanned(bytes: Vec<u8>, source: ArtSource) -> ScannedArt {
    let hash = xxh3_64(&bytes);
    let (image, thumb) = process_owned_album_art(RawArt::Owned(bytes.into_boxed_slice())).unwrap();
    ScannedArt {
        hash,
        raw: None,
        processed: Some(Arc::new(ProcessedArt { image, thumb })),
        source,
    }
}

fn raw_embedded(bytes: Vec<u8>) -> FileArt {
    FileArt {
        embedded: Some(ScannedArt {
            hash: xxh3_64(&bytes),
            raw: Some(RawArt::Owned(bytes.into_boxed_slice())),
            processed: None,
            source: ArtSource::Embedded,
        }),
        folder: None,
        representative: false,
    }
}

fn embedded_art(bytes: Vec<u8>) -> FileArt {
    FileArt {
        embedded: Some(scanned(bytes, ArtSource::Embedded)),
        folder: None,
        representative: false,
    }
}

fn with_folder_art(embedded: Vec<u8>, cover: Vec<u8>) -> FileArt {
    let mut art = embedded_art(embedded);
    art.folder = Some(scanned(cover, ArtSource::Folder(1)));
    art
}

#[test]
fn folder_candidates_keep_the_best_rank_then_lowest_hash() {
    let mut candidates = FolderArtCandidates::default();

    consider_folder_art(&mut candidates, 1, 30, 2);
    consider_folder_art(&mut candidates, 1, 20, 3);
    consider_folder_art(&mut candidates, 1, 40, 1);
    consider_folder_art(&mut candidates, 1, 10, 1);

    assert_eq!(candidates.get(&1), Some(&(10, 1)));
}

#[tokio::test]
async fn artwork_processor_reuses_each_hash_until_it_is_resolved() {
    let processor = ArtworkProcessor::new([]);
    let bytes = red();
    let mut first = raw_embedded(bytes.clone());
    let mut duplicate = raw_embedded(bytes);

    processor.process_file_art(&mut first).await;
    processor.process_file_art(&mut duplicate).await;

    let first_processed = first.embedded.as_ref().unwrap().processed.as_ref().unwrap();
    let duplicate_processed = duplicate
        .embedded
        .as_ref()
        .unwrap()
        .processed
        .as_ref()
        .unwrap();
    assert!(Arc::ptr_eq(first_processed, duplicate_processed));

    let mut ids = ArtIdCache::default();
    ids.insert(first.embedded.as_ref().unwrap().hash, Some(1));
    processor.mark_resolved(&first, &ids);

    let mut after_resolve = raw_embedded(red());
    processor.process_file_art(&mut after_resolve).await;
    let after_resolve = after_resolve.embedded.unwrap();
    assert!(after_resolve.raw.is_none());
    assert!(after_resolve.processed.is_none());
}

#[tokio::test]
async fn artwork_processor_skips_preexisting_hashes() {
    let bytes = red();
    let hash = xxh3_64(&bytes);
    let processor = ArtworkProcessor::new([hash]);
    let mut existing = raw_embedded(bytes);

    processor.process_file_art(&mut existing).await;

    let existing = existing.embedded.unwrap();
    assert!(existing.raw.is_none());
    assert!(existing.processed.is_none());
}

/// 把夹具专辑（"Album"/"Artist"）的第 `track_no` 首曲目写成 `t{track_no}.flac`。
async fn write_album_track(dir: &TestDir, pool: &SqlitePool, track_no: u64, art: &FileArt) {
    write_track_cached(
        dir,
        pool,
        &track_metadata("Album", "Artist", &format!("Track {track_no}"), track_no),
        &format!("t{track_no}.flac"),
        art,
        false,
        &mut WriteCaches::default(),
    )
    .await;
}

async fn write_album(dir: &TestDir, pool: &SqlitePool, arts: &[&FileArt]) {
    let mut caches = WriteCaches::default();
    write_album_cached(dir, pool, arts, false, &mut caches).await;
}

async fn write_album_cached(
    dir: &TestDir,
    pool: &SqlitePool,
    arts: &[&FileArt],
    is_force: bool,
    caches: &mut WriteCaches,
) {
    for (i, art) in arts.iter().enumerate() {
        write_track_cached(
            dir,
            pool,
            &track_metadata("Album", "Artist", &format!("Track {}", i + 1), i as u64 + 1),
            &format!("t{}.flac", i + 1),
            art,
            is_force,
            caches,
        )
        .await;
    }
}

async fn finalize(pool: &SqlitePool, is_force: bool) -> u64 {
    let mut candidates = FolderArtCandidates::default();
    finalize_with(pool, is_force, &FxHashSet::default(), &mut candidates).await
}

async fn finalize_with(
    pool: &SqlitePool,
    is_force: bool,
    examined: &FxHashSet<i64>,
    candidates: &mut FolderArtCandidates,
) -> u64 {
    let touched: FxHashSet<i64> = sqlx::query_scalar("SELECT id FROM album")
        .fetch_all(pool)
        .await
        .unwrap()
        .into_iter()
        .collect();
    finalize_scan_art(pool, is_force, &touched, examined, candidates, true)
        .await
        .unwrap()
}

/// 对经 `caches` 写入的那些专辑跑一次扫描结束时的挑选，但不把封面落盘。
async fn finalize_from_caches(pool: &SqlitePool, is_force: bool, caches: &mut WriteCaches) {
    let touched: FxHashSet<i64> = caches.albums.values().copied().collect();
    finalize_scan_art(
        pool,
        is_force,
        &touched,
        &caches.examined_albums,
        &mut caches.folder_art_candidates,
        false,
    )
    .await
    .unwrap();
}

/// 跑一趟文件夹封面 examine，返回被暂存的内容。
async fn examine_observations(
    pool: &SqlitePool,
    observations: &FolderArtObservationMap,
) -> (FxHashSet<i64>, FolderArtCandidates, ArtIdCache) {
    let processor = ArtworkProcessor::new([]);
    let loader = FolderArtLoader::new(processor.concurrency());
    let mut examined = FxHashSet::default();
    let mut candidates = FolderArtCandidates::default();
    let mut art_ids = ArtIdCache::default();
    examine_folder_art(
        pool,
        observations,
        &loader,
        &processor,
        &mut examined,
        &mut candidates,
        &mut art_ids,
    )
    .await
    .unwrap();
    (examined, candidates, art_ids)
}

async fn album_row(pool: &SqlitePool) -> (i64, Option<i64>, i64) {
    sqlx::query_as("SELECT id, artwork_id, artwork_source FROM album")
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn assert_album_art(pool: &SqlitePool, id: Option<i64>, source: i64) {
    let (_, album_art, src) = album_row(pool).await;
    assert_eq!(album_art, id);
    assert_eq!(src, source);
}

async fn track_art(pool: &SqlitePool) -> Vec<(Option<i64>, Option<i64>)> {
    sqlx::query_as("SELECT track_number, artwork_id FROM track ORDER BY track_number")
        .fetch_all(pool)
        .await
        .unwrap()
}

async fn artwork_id_for_hash(pool: &SqlitePool, bytes: &[u8]) -> Option<i64> {
    sqlx::query_scalar("SELECT id FROM artwork WHERE hash = $1")
        .bind(xxh3_64(bytes) as i64)
        .fetch_optional(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn update_metadata_processes_embedded_art_immediately() {
    let (dir, pool) = create_test_pool("artwork-stage-test").await;
    let a = red();

    write_album_track(&dir, &pool, 1, &embedded_art(a.clone())).await;

    // finalize 之前 track 就已经指向该封面行
    let (art_hash, track_art): (i64, Option<i64>) =
        sqlx::query_as("SELECT art_hash, artwork_id FROM track")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(art_hash, xxh3_64(&a) as i64);
    assert_eq!(track_art, artwork_id_for_hash(&pool, &a).await);
    assert!(track_art.is_some());
}

#[tokio::test]
async fn album_gets_provisional_art_at_write_time() {
    let (dir, pool) = create_test_pool("artwork-provisional-test").await;
    let a = red();
    let b = green();

    write_album_track(&dir, &pool, 1, &embedded_art(a.clone())).await;

    // finalize 之前专辑就已指向第一首曲目的封面
    let a_id = artwork_id_for_hash(&pool, &a).await.unwrap();
    assert_album_art(&pool, Some(a_id), 0).await;

    // 扫描途中后面曲目的封面不得顶掉已经选定的那张
    write_album_track(&dir, &pool, 2, &embedded_art(b.clone())).await;
    assert_album_art(&pool, Some(a_id), 0).await;

    write_album_track(&dir, &pool, 3, &embedded_art(b.clone())).await;

    finalize(&pool, false).await;
    let b_id = artwork_id_for_hash(&pool, &b).await.unwrap();
    assert_album_art(&pool, Some(b_id), 0).await;
}

#[tokio::test]
async fn folder_art_is_the_provisional_pick() {
    let (dir, pool) = create_test_pool("artwork-provisional-folder-test").await;
    let a = red();
    let cover = blue();

    let representative = with_folder_art(a, cover.clone());
    write_album_track(&dir, &pool, 1, &representative).await;

    let cover_id = artwork_id_for_hash(&pool, &cover).await.unwrap();
    assert_album_art(&pool, Some(cover_id), 1).await;
}

#[tokio::test]
async fn folder_art_wins_and_differing_tracks_get_own_rows() {
    let (dir, pool) = create_test_pool("artwork-folder-test").await;
    let a = red();
    let b = green();
    let cover = blue();

    let representative = with_folder_art(a.clone(), cover.clone());
    write_album_track(&dir, &pool, 1, &representative).await;
    write_album_track(&dir, &pool, 2, &embedded_art(a.clone())).await;
    write_album_track(&dir, &pool, 3, &embedded_art(b.clone())).await;

    finalize(&pool, false).await;

    let cover_id = artwork_id_for_hash(&pool, &cover).await.unwrap();
    let a_id = artwork_id_for_hash(&pool, &a).await.unwrap();
    let b_id = artwork_id_for_hash(&pool, &b).await.unwrap();

    assert_album_art(&pool, Some(cover_id), 1).await;

    // 内嵌封面与文件夹胜者不同的曲目保留自己的行
    assert_eq!(
        track_art(&pool).await,
        vec![
            (Some(1), Some(a_id)),
            (Some(2), Some(a_id)),
            (Some(3), Some(b_id)),
        ]
    );
    assert_eq!(count_rows(&pool, "artwork").await, 3);
}

#[tokio::test]
async fn majority_embedded_wins_and_conforming_tracks_share_the_album_row() {
    let (dir, pool) = create_test_pool("artwork-majority-test").await;
    let a = red();
    let b = green();

    let a_art = embedded_art(a.clone());
    let b_art = embedded_art(b.clone());
    write_album(&dir, &pool, &[&a_art, &a_art, &b_art]).await;

    finalize(&pool, false).await;

    let a_id = artwork_id_for_hash(&pool, &a).await.unwrap();
    let b_id = artwork_id_for_hash(&pool, &b).await.unwrap();

    assert_album_art(&pool, Some(a_id), 0).await;
    assert_eq!(
        track_art(&pool).await,
        vec![
            (Some(1), Some(a_id)),
            (Some(2), Some(a_id)),
            (Some(3), Some(b_id)),
        ]
    );
    assert_eq!(count_rows(&pool, "artwork").await, 2);
}

#[tokio::test]
async fn rescan_with_no_changes_keeps_artwork_rows_stable() {
    let (dir, pool) = create_test_pool("artwork-stable-test").await;
    let a = red();
    let b = green();

    let a_art = embedded_art(a.clone());
    let b_art = embedded_art(b.clone());
    let album = [&a_art, &a_art, &b_art];
    write_album(&dir, &pool, &album).await;
    finalize(&pool, false).await;

    let before = (album_row(&pool).await, track_art(&pool).await);

    write_album(&dir, &pool, &album).await;
    finalize(&pool, false).await;

    assert_eq!(before, (album_row(&pool).await, track_art(&pool).await));
    assert_eq!(count_rows(&pool, "artwork").await, 2);
}

#[tokio::test]
async fn partial_rescan_keeps_folder_incumbent_until_force_scan() {
    let (dir, pool) = create_test_pool("artwork-incumbent-test").await;
    let a = red();
    let b = green();
    let cover = blue();

    let representative = with_folder_art(a.clone(), cover.clone());
    write_album_track(&dir, &pool, 1, &representative).await;
    write_album_track(&dir, &pool, 2, &embedded_art(a.clone())).await;
    finalize(&pool, false).await;

    let cover_id = artwork_id_for_hash(&pool, &cover).await.unwrap();
    let a_id = artwork_id_for_hash(&pool, &a).await.unwrap();

    // 对非首曲目的定向重扫不会暂存文件夹封面——已有的文件夹封面保持不变
    write_album_track(&dir, &pool, 3, &embedded_art(b.clone())).await;
    finalize(&pool, false).await;
    assert_album_art(&pool, Some(cover_id), 1).await;

    let b_id = artwork_id_for_hash(&pool, &b).await.unwrap();
    assert_eq!(
        track_art(&pool).await,
        vec![
            (Some(1), Some(a_id)),
            (Some(2), Some(a_id)),
            (Some(3), Some(b_id)),
        ]
    );

    // 强制重扫且没有文件夹封面——内嵌多数派顶替已有的文件夹封面
    write_album_track(&dir, &pool, 3, &embedded_art(b.clone())).await;
    finalize(&pool, true).await;
    assert_album_art(&pool, Some(a_id), 0).await;
    assert_eq!(
        track_art(&pool).await,
        vec![
            (Some(1), Some(a_id)),
            (Some(2), Some(a_id)),
            (Some(3), Some(b_id)),
        ]
    );
}

#[tokio::test]
async fn rescan_without_art_clears_artwork() {
    for (is_force, prefix) in [
        (false, "artwork-clear-test"),
        (true, "artwork-force-clear-test"),
    ] {
        let (dir, pool) = create_test_pool(prefix).await;
        let a = red();
        let mut caches = WriteCaches::default();
        let a_art = embedded_art(a);
        write_album_cached(&dir, &pool, &[&a_art, &a_art], false, &mut caches).await;
        finalize_from_caches(&pool, false, &mut caches).await;
        assert_eq!(count_rows(&pool, "artwork").await, 1);

        // 文件失去了内嵌封面并被重扫——已无文件夹候选
        let no_art = FileArt::default();
        write_album_cached(&dir, &pool, &[&no_art, &no_art], is_force, &mut caches).await;
        finalize_from_caches(&pool, is_force, &mut caches).await;

        assert_album_art(&pool, None, 0).await;
        assert_eq!(
            track_art(&pool).await,
            vec![(Some(1), None), (Some(2), None)]
        );
        assert_eq!(count_rows(&pool, "artwork").await, 0);
    }
}

#[tokio::test]
async fn orphan_artwork_is_swept_after_track_deletion() {
    let (dir, pool) = create_test_pool("artwork-orphan-test").await;
    let a = red();
    let b = green();

    write_album_track(&dir, &pool, 1, &embedded_art(a)).await;
    write_album_track(&dir, &pool, 2, &embedded_art(b)).await;
    finalize(&pool, false).await;
    assert_eq!(count_rows(&pool, "artwork").await, 2);

    sqlx::query("DELETE FROM track")
        .execute(&pool)
        .await
        .unwrap();
    // 专辑已被删除——未使用封面清理会把这张封面一并删掉
    finalize(&pool, false).await;
    assert_eq!(count_rows(&pool, "artwork").await, 0);
}

/// 专辑里一首曲目的封面哈希查不到 artwork 行（retag 换上的损坏封面：解码失败，库里
/// 只剩哈希）时，收尾必须保留它现有的封面链接。旧实现把解析出的空值直接绑进「按哈希
/// 改链接」那条语句——`artwork_id IS NOT NULL` 对它恒真，于是把这首曲目的封面清空，
/// 与同文件「空值覆盖会清空封面，保留现有」的策略相悖。
#[tokio::test]
async fn outlier_without_an_artwork_row_keeps_its_current_cover() {
    let (dir, pool) = create_test_pool("artwork-outlier-unresolved-test").await;
    let a = red();
    let b = green();
    let a_art = embedded_art(a.clone());
    let b_art = embedded_art(b.clone());
    // 多数派是 a（4 首里 3 首），首曲目是少数派 b
    write_album(&dir, &pool, &[&b_art, &a_art, &a_art, &a_art]).await;
    finalize(&pool, false).await;
    let a_id = artwork_id_for_hash(&pool, &a).await.unwrap();
    let b_id = artwork_id_for_hash(&pool, &b).await.unwrap();
    let expected = vec![
        (Some(1), Some(b_id)),
        (Some(2), Some(a_id)),
        (Some(3), Some(a_id)),
        (Some(4), Some(a_id)),
    ];
    assert_eq!(track_art(&pool).await, expected);

    // 第 2 首 retag 成一张解码不出来的封面：哈希换成了没有对应行的那个，链接还指着上一张
    let unresolved = xxh3_64(b"a cover that failed to decode") as i64;
    sqlx::query("UPDATE track SET art_hash = $1 WHERE track_number = 2")
        .bind(unresolved)
        .execute(&pool)
        .await
        .unwrap();

    finalize(&pool, false).await;

    assert_album_art(&pool, Some(a_id), 0).await;
    assert_eq!(track_art(&pool).await, expected);
}

/// 封面收尾会改写的全部可观测行，按专辑标题归组：专辑行的封面链接 + 各曲目的
/// 封面链接（按曲目号排序）。
#[derive(Debug, PartialEq)]
struct ArtRows {
    album: (Option<i64>, i64),
    tracks: Vec<(Option<i64>, Option<i64>)>,
}

/// `art_rows_by_album` 的原始行：(专辑标题, 专辑封面, 封面来源, 曲目 id, 曲目号, 曲目封面)。
/// `LEFT JOIN` 没接上曲目时后三列全空。
type ArtRow = (
    String,
    Option<i64>,
    i64,
    Option<i64>,
    Option<i64>,
    Option<i64>,
);

async fn art_rows_by_album(pool: &SqlitePool) -> BTreeMap<String, ArtRows> {
    let rows: Vec<ArtRow> = sqlx::query_as(
        "SELECT al.title, al.artwork_id, al.artwork_source, t.id, t.track_number, t.artwork_id
         FROM album al LEFT JOIN track t ON t.album_id = al.id
         ORDER BY al.title, t.track_number",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    let mut by_album = BTreeMap::new();
    for (title, album_art, source, id, number, art) in rows {
        let entry = by_album.entry(title).or_insert_with(|| ArtRows {
            album: (album_art, source),
            tracks: Vec::new(),
        });
        if id.is_some() {
            entry.tracks.push((number, art));
        }
    }
    by_album
}

async fn album_id_by_title(pool: &SqlitePool, title: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM album WHERE title = $1")
        .bind(title)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// 一张专辑收尾失败时，它的行必须一行都不动：逐专辑保存点回滚掉已执行的那部分
/// 写入。旧实现只记日志、保留半成品——专辑行已改指多数派，曲目行的修补却没做，
/// 而外层事务照常提交，这个中间态会被 UI 读到，直到下一轮扫描才重新收尾。
/// 这里让「甲」专辑的曲目封面写入失败；「乙」专辑同一趟里照常收尾。
#[tokio::test]
async fn failed_album_finalization_leaves_that_album_untouched() {
    let (dir, pool) = create_test_pool("artwork-finalize-savepoint-test").await;
    let a = red();
    let b = green();
    let a_art = embedded_art(a.clone());
    let b_art = embedded_art(b);
    let mut caches = WriteCaches::default();
    // 两张专辑形状相同：首曲目是少数派（临时封面落在它上面），其余三首带多数派 a；
    // 第 4 首在写入时暂存失败过（哈希在、链接为空），收尾会把它补指到多数派
    for (title, prefix) in [("甲", "jia"), ("乙", "yi")] {
        for (i, art) in [&b_art, &a_art, &a_art, &a_art].into_iter().enumerate() {
            write_track_cached(
                &dir,
                &pool,
                &track_metadata(title, "Artist", &format!("Track {}", i + 1), i as u64 + 1),
                &format!("{prefix}{}.flac", i + 1),
                art,
                false,
                &mut caches,
            )
            .await;
        }
    }
    sqlx::query("UPDATE track SET artwork_id = NULL WHERE track_number = 4")
        .execute(&pool)
        .await
        .unwrap();

    let first = album_id_by_title(&pool, "甲").await;
    // 触发器定义带不了绑定参数；专辑 id 是本库自增的整数，拼进语句没有注入口
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE TRIGGER reject_track_art BEFORE UPDATE OF artwork_id ON track
         WHEN NEW.album_id = {first}
         BEGIN SELECT RAISE(ABORT, 'injected'); END"
    )))
    .execute(&pool)
    .await
    .unwrap();

    let before = art_rows_by_album(&pool).await;

    let changed = finalize(&pool, false).await;

    // 甲：专辑行与曲目行都保持原样（临时封面仍是首曲目的少数派，第 4 首仍为空）
    assert_eq!(art_rows_by_album(&pool).await["甲"], before["甲"]);
    // 乙：同一趟里照常收尾——专辑行改指多数派，第 4 首补上；改动数只计乙的两行
    let a_id = artwork_id_for_hash(&pool, &a).await.unwrap();
    assert_eq!(art_rows_by_album(&pool).await["乙"].album, (Some(a_id), 0));
    assert_eq!(changed, 2);

    // 故障消失后的下一趟：甲被重新收尾（保存点每轮复用，失败的那趟没有留下后患）
    sqlx::query("DROP TRIGGER reject_track_art")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(finalize(&pool, false).await, 2);
    let after = art_rows_by_album(&pool).await;
    assert_eq!(after["甲"], after["乙"]);
}

/// 一张测试专辑的形状（`finalization_is_album_independent_under_failures` 的图纸）。
struct AlbumPlan {
    /// 每首曲目的内嵌封面（调色板下标；`None` = 这首没有内嵌封面）。
    arts: Vec<Option<usize>>,
    /// 写入时暂存失败过的曲目下标：哈希在库里，封面链接为空。
    broken: Vec<usize>,
}

/// 用固定种子生成一批形状各异的专辑，并挑出要注入失败的子集。
/// 返回（专辑图纸，失败子集，失败点是否在专辑行——否则在曲目行）。
fn generate_plan(rng: &mut Lcg) -> (Vec<AlbumPlan>, BTreeSet<usize>, bool) {
    let mut albums = Vec::new();
    for _ in 0..8 {
        let count = 3 + rng.next_below(4) as usize;
        let majority = rng.next_below(3) as usize;
        let arts: Vec<Option<usize>> = (0..count)
            .map(|track| {
                if track > 0 && rng.chance(80) {
                    Some(majority)
                } else if rng.chance(15) {
                    None
                } else {
                    Some(rng.next_below(3) as usize)
                }
            })
            .collect();
        let broken: Vec<usize> = (0..count)
            .filter(|&track| arts[track].is_some() && rng.chance(30))
            .collect();
        albums.push(AlbumPlan { arts, broken });
    }
    let failing: BTreeSet<usize> = (0..albums.len()).filter(|_| rng.chance(35)).collect();
    let fail_at_album_row = rng.chance(50);
    (albums, failing, fail_at_album_row)
}

/// 按 `plan` 建库：第 `i` 张专辑标题为 `Album {i}`，曲目文件名 `a{i}-t{j}.flac`。
/// 目录随库一起返回——它必须比连接池活得久，否则清理会撞上仍打开的数据库文件。
async fn build_plan(plan: &[AlbumPlan], prefix: &str) -> (TestDir, SqlitePool) {
    let (dir, pool) = create_test_pool(prefix).await;
    let palette = [red(), green(), blue()];
    let mut caches = WriteCaches::default();
    for (i, album) in plan.iter().enumerate() {
        for (j, art) in album.arts.iter().enumerate() {
            let file_art = art.map_or_else(FileArt::default, |color| {
                embedded_art(palette[color].clone())
            });
            write_track_cached(
                &dir,
                &pool,
                &track_metadata(
                    &format!("Album {i}"),
                    "Artist",
                    &format!("Track {}", j + 1),
                    j as u64 + 1,
                ),
                &format!("a{i}-t{j}.flac"),
                &file_art,
                false,
                &mut caches,
            )
            .await;
        }
        for &j in &album.broken {
            sqlx::query("UPDATE track SET artwork_id = NULL WHERE location = $1")
                .bind(dir.utf8_join(&format!("a{i}-t{j}.flac")).as_str())
                .execute(&pool)
                .await
                .unwrap();
        }
    }
    (dir, pool)
}

/// 不变量：封面收尾按专辑独立——某张专辑收尾失败时，它自己的行一行不动，同一趟里
/// 其它专辑的结果与「没有发生任何失败」完全相同。反例形态：失败专辑已执行的写入
/// 留在事务里（半成品），或者它经共享的封面行缓存、保存点污染了排在后面的专辑。
/// 每轮按图纸建两份相同的库：参照库无故障收尾，另一库给一个子集注入失败（失败点
/// 轮换在专辑行 / 曲目行），再逐专辑比对。
#[tokio::test]
async fn finalization_is_album_independent_under_failures() {
    for round in 0..4u32 {
        let mut rng = Lcg::new(0xA_1205 ^ u64::from(round).wrapping_mul(0x9E37_79B9));
        let (plan, mut failing, fail_at_album_row) = generate_plan(&mut rng);

        let (_reference_dir, reference) = build_plan(&plan, "artwork-independent-reference").await;
        let before = art_rows_by_album(&reference).await;
        finalize(&reference, false).await;
        let after = art_rows_by_album(&reference).await;

        let (_failing_dir, pool) = build_plan(&plan, "artwork-independent-failing").await;
        // 两库出自同一张图纸：收尾之前的可观测行必须一致，否则后面的比对没有意义
        assert_eq!(art_rows_by_album(&pool).await, before, "第 {round} 轮");

        // 触发器只在该行本来就会被改写时才触发——无故障那趟里没动的行，失败那趟里
        // 同样碰不到。先按参照结果判清每个子集成员会不会真的失败。
        let fires = |i: usize| {
            let title = format!("Album {i}");
            if fail_at_album_row {
                before[&title].album != after[&title].album
            } else {
                before[&title].tracks != after[&title].tracks
            }
        };
        if !failing.iter().any(|&i| fires(i)) {
            // 随机子集恰好没挑中会出错的专辑：补一个进去，不让这一轮空转
            if let Some(i) = (0..plan.len()).find(|&i| fires(i)) {
                failing.insert(i);
            }
        }
        let failed: BTreeSet<usize> = failing.iter().copied().filter(|&i| fires(i)).collect();
        assert!(!failed.is_empty(), "第 {round} 轮没有专辑真的触发失败");

        // 触发器定义带不了绑定参数；专辑 id 是本库自增的整数，拼进语句没有注入口
        let mut ids = Vec::new();
        for &i in &failing {
            ids.push(
                album_id_by_title(&pool, &format!("Album {i}"))
                    .await
                    .to_string(),
            );
        }
        let (table, column) = if fail_at_album_row {
            ("album", "id")
        } else {
            ("track", "album_id")
        };
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "CREATE TRIGGER reject_art BEFORE UPDATE OF artwork_id ON {table}
             WHEN NEW.{column} IN ({})
             BEGIN SELECT RAISE(ABORT, 'injected'); END",
            ids.join(", ")
        )))
        .execute(&pool)
        .await
        .unwrap();

        finalize(&pool, false).await;

        let result = art_rows_by_album(&pool).await;
        for i in 0..plan.len() {
            let title = format!("Album {i}");
            let expected = if failed.contains(&i) {
                &before[&title]
            } else {
                &after[&title]
            };
            assert_eq!(
                result[&title],
                *expected,
                "第 {round} 轮 {title}（应当{})",
                if failed.contains(&i) {
                    "保持收尾前的原样"
                } else {
                    "与无故障参照一致"
                }
            );
        }
    }
}

/// 一张专辑在某一时刻的封面可观测状态，封面行与内嵌哈希都用调色板下标表示：下标 `i`
/// 对应真实哈希（也是 artwork 行 id）`SPEC_KEY_BASE + i`，下标序即哈希序。规格测试
/// 不经过扫描写入路径，直接把它写成库里的行。
#[derive(Debug, Clone, PartialEq)]
struct CoverState {
    /// 专辑行的 (封面行, 封面来源)；`None` = 链接为空。
    album: (Option<usize>, i64),
    /// 各曲目的 (封面行, 内嵌封面哈希)，按曲目号升序。
    tracks: Vec<(Option<usize>, Option<usize>)>,
}

/// 一趟收尾里一张专辑走的那条分支（`finalize_spec` 的判定次序）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Branch {
    /// 有文件夹封面候选：它压过一切。
    Candidate,
    /// 没检查过该文件夹：保留现有文件夹封面，只修正曲目链接。
    KeepIncumbent,
    /// 哪里都没有封面：清空专辑与曲目的链接。
    Clear,
    /// 没有文件夹封面：回退到内嵌封面的多数派。
    Majority,
    /// 选出的哈希没有 artwork 行：整张专辑一行不动。
    WinnerMissing,
}

/// `finalize_album` 的显式规格——由收尾前的状态与本趟输入推出收尾后的状态。
/// `rows` 是库里真实存在的封面行（调色板下标）：对不上行的候选哈希一律落空。
/// 实现改了这里也得改（反之不成立）：测试比对的是两边对同一输入的答案。
fn finalize_spec(
    before: &CoverState,
    rows: &BTreeSet<usize>,
    candidate: Option<(usize, i64)>,
    examined: bool,
    is_force: bool,
) -> (CoverState, Branch) {
    // 专辑封面定为 `winner`（哈希 `hash`、来源 `source`）之后的整张专辑
    fn assign(
        before: &CoverState,
        rows: &BTreeSet<usize>,
        winner: usize,
        hash: usize,
        source: i64,
    ) -> CoverState {
        CoverState {
            album: (Some(winner), source),
            tracks: before
                .tracks
                .iter()
                .map(|&(link, embedded)| {
                    // 没有内嵌哈希或与胜者同哈希的曲目指向胜者；少数派指向自己哈希的行，
                    // 该哈希没有行就保持原链接（NULL 覆盖会清掉现有封面）
                    let desired = match embedded {
                        None => Some(winner),
                        Some(hash_value) if hash_value == hash => Some(winner),
                        Some(outlier) => {
                            if rows.contains(&outlier) {
                                Some(outlier)
                            } else {
                                link
                            }
                        }
                    };
                    (desired, embedded)
                })
                .collect(),
        }
    }

    let (hash, source, branch) = match candidate {
        Some((hash, source)) => (hash, source, Branch::Candidate),
        None if !is_force && before.album.1 > 0 && !examined => {
            // 现有文件夹封面保留；链接为空时连曲目都不动
            return match before.album.0 {
                None => (before.clone(), Branch::KeepIncumbent),
                Some(incumbent) => (
                    assign(before, rows, incumbent, incumbent, before.album.1),
                    Branch::KeepIncumbent,
                ),
            };
        }
        None => {
            // 多数派：票数最多，并列取哈希最小（`ORDER BY COUNT(*) DESC, art_hash ASC`）
            let mut votes: BTreeMap<usize, u32> = BTreeMap::new();
            for &(_, embedded) in &before.tracks {
                if let Some(hash_value) = embedded {
                    *votes.entry(hash_value).or_default() += 1;
                }
            }
            let Some((hash, _)) = votes
                .iter()
                .reduce(|best, next| if next.1 > best.1 { next } else { best })
            else {
                return (
                    CoverState {
                        album: (None, 0),
                        tracks: before
                            .tracks
                            .iter()
                            .map(|&(_, embedded)| (None, embedded))
                            .collect(),
                    },
                    Branch::Clear,
                );
            };
            (*hash, 0, Branch::Majority)
        }
    };

    // 哈希没变则复用专辑行的现有链接，否则该哈希必须有 artwork 行——两种情形下胜者
    // 都是下标 `hash` 的行（现有链接按外键必然指向存在的行）
    if !rows.contains(&hash) {
        return (before.clone(), Branch::WinnerMissing);
    }
    (assign(before, rows, hash, hash, source), branch)
}

/// 两态之间会被改写的行数，与 UPDATE 语句的值守卫同口径：专辑行比对 (封面, 来源)，
/// 曲目行只比对封面链接。
fn changed_rows(before: &CoverState, after: &CoverState) -> u64 {
    u64::from(before.album != after.album)
        + before
            .tracks
            .iter()
            .zip(&after.tracks)
            .filter(|(was, now)| was.0 != now.0)
            .count() as u64
}

/// 一张专辑这一趟的输入：(收尾前状态, 本趟是否检查过它的文件夹, 文件夹封面候选的
/// (哈希下标, 来源))。
type AlbumInput = (CoverState, bool, Option<(usize, i64)>);

/// 一轮规格测试的输入：库里存在的封面行、全局开关，以及每张专辑的本趟输入。
struct SpecRound {
    rows: BTreeSet<usize>,
    is_force: bool,
    albums: Vec<AlbumInput>,
}

/// 调色板大小：每轮从中随机挑哪些下标有 artwork 行。
const SPEC_PALETTE: usize = 5;
/// 下标 `i` 的封面行 id 与哈希都是 `SPEC_KEY_BASE + i`。
const SPEC_KEY_BASE: i64 = 7_000;

fn generate_round(rng: &mut Lcg) -> SpecRound {
    let rows: BTreeSet<usize> = (0..SPEC_PALETTE).filter(|_| rng.chance(55)).collect();
    let existing: Vec<usize> = rows.iter().copied().collect();
    // 链接按外键只能指向现存的行；候选与内嵌哈希不受此限——「哈希对不上行」正是
    // 要覆盖的形状
    let link = |rng: &mut Lcg| {
        (rng.chance(75) && !existing.is_empty())
            .then(|| existing[rng.next_below(existing.len() as u64) as usize])
    };
    let hash = |rng: &mut Lcg| {
        rng.chance(75)
            .then(|| rng.next_below(SPEC_PALETTE as u64) as usize)
    };

    let albums = (0..12)
        .map(|_| {
            let state = CoverState {
                album: (
                    link(rng),
                    if rng.chance(40) {
                        0
                    } else {
                        1 + rng.next_below(3) as i64
                    },
                ),
                tracks: (0..rng.next_below(5))
                    .map(|_| (link(rng), hash(rng)))
                    .collect(),
            };
            let candidate = rng.chance(45).then(|| {
                (
                    rng.next_below(SPEC_PALETTE as u64) as usize,
                    1 + rng.next_below(3) as i64,
                )
            });
            (state, rng.chance(50), candidate)
        })
        .collect();

    SpecRound {
        rows,
        is_force: rng.chance(30),
        albums,
    }
}

/// 按 `round` 建库：第 `i` 张专辑标题 `Album {i}`，曲目号从 1 起。
async fn build_round(round: &SpecRound, prefix: &str) -> (TestDir, SqlitePool) {
    let key = |index: Option<usize>| index.map(|index| SPEC_KEY_BASE + index as i64);

    let (dir, pool) = create_test_pool(prefix).await;
    let mut tx = pool.begin().await.unwrap();
    for &index in &round.rows {
        sqlx::query("INSERT INTO artwork (id, hash, image, thumb) VALUES ($1, $1, x'00', x'00')")
            .bind(SPEC_KEY_BASE + index as i64)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    for (i, (state, _, _)) in round.albums.iter().enumerate() {
        let (album_id,): (i64,) = sqlx::query_as(
            "INSERT INTO album (title, title_sortable, artwork_id, artwork_source)
             VALUES ($1, $1, $2, $3) RETURNING id",
        )
        .bind(format!("Album {i}"))
        .bind(key(state.album.0))
        .bind(state.album.1)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        for (j, &(link, embedded)) in state.tracks.iter().enumerate() {
            sqlx::query(
                "INSERT INTO track
                     (title, title_sortable, duration, location, album_id, track_number,
                      artwork_id, art_hash)
                 VALUES ($1, $1, 0, $2, $3, $4, $5, $6)",
            )
            .bind(format!("Track {}", j + 1))
            .bind(format!("a{i}-t{j}.flac"))
            .bind(album_id)
            .bind(j as i64 + 1)
            .bind(key(link))
            .bind(key(embedded))
            .execute(&mut *tx)
            .await
            .unwrap();
        }
    }
    tx.commit().await.unwrap();
    (dir, pool)
}

/// 读回库里每张专辑的封面状态，按专辑 id 升序（即建库次序）。
async fn cover_states(pool: &SqlitePool) -> Vec<CoverState> {
    let index = |key: Option<i64>| key.map(|key| (key - SPEC_KEY_BASE) as usize);

    let mut states: BTreeMap<i64, CoverState> = sqlx::query_as::<_, (i64, i64, Option<i64>)>(
        "SELECT al.id, al.artwork_source, aw.hash FROM album al
             LEFT JOIN artwork aw ON aw.id = al.artwork_id",
    )
    .fetch_all(pool)
    .await
    .unwrap()
    .into_iter()
    .map(|(id, source, album)| {
        (
            id,
            CoverState {
                album: (index(album), source),
                tracks: Vec::new(),
            },
        )
    })
    .collect();
    for (album_id, link, embedded) in sqlx::query_as::<_, (i64, Option<i64>, Option<i64>)>(
        "SELECT t.album_id, aw.hash, t.art_hash FROM track t
         LEFT JOIN artwork aw ON aw.id = t.artwork_id
         ORDER BY t.album_id, t.track_number",
    )
    .fetch_all(pool)
    .await
    .unwrap()
    {
        states
            .get_mut(&album_id)
            .unwrap()
            .tracks
            .push((index(link), index(embedded)));
    }
    states.into_values().collect()
}

/// 库里现存的封面行（调色板下标）。
async fn remaining_rows(pool: &SqlitePool) -> BTreeSet<usize> {
    sqlx::query_scalar::<_, i64>("SELECT hash FROM artwork")
        .fetch_all(pool)
        .await
        .unwrap()
        .into_iter()
        .map(|key| (key - SPEC_KEY_BASE) as usize)
        .collect()
}

/// 按规格测试的输入跑一趟收尾：库里全部专辑都在收尾范围内。
async fn finalize_round(pool: &SqlitePool, round: &SpecRound) -> u64 {
    let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM album ORDER BY id")
        .fetch_all(pool)
        .await
        .unwrap();
    let touched: FxHashSet<i64> = ids.iter().copied().collect();
    let examined: FxHashSet<i64> = ids
        .iter()
        .zip(&round.albums)
        .filter(|(_, (_, examined, _))| *examined)
        .map(|(id, _)| *id)
        .collect();
    let mut candidates: FolderArtCandidates = ids
        .iter()
        .zip(&round.albums)
        .filter_map(|(id, (_, _, candidate))| {
            candidate.map(|(hash, source)| (*id, ((SPEC_KEY_BASE + hash as i64) as u64, source)))
        })
        .collect();

    finalize_scan_art(
        pool,
        round.is_force,
        &touched,
        &examined,
        &mut candidates,
        true,
    )
    .await
    .unwrap()
}

/// 不变量：封面收尾里每张专辑的终态由它的收尾前状态与本趟输入唯一决定，且与写下来的
/// 规格（`finalize_spec`）逐行一致。前面的用例各钉一条分支的典型形状；这里让随机
/// 形状把五条分支、哈希对不上行的落空、多数派并列、零曲目专辑混着走，断言四件事：
/// 终态逐行等于规格、改写行数等于两态间的差异行数、没人引用的封面行被清扫、同一
/// 输入再收尾一遍零改写。
/// 反例形态：某条分支在某种初始状态下多改/漏改一行；值守卫与规格的行计数不一致；
/// 孤儿清扫删掉了仍被引用的行（外键会直接报错）或漏了行；第二趟不幂等。
#[tokio::test]
async fn finalize_matches_its_written_spec_for_random_states() {
    let mut branches = BTreeSet::new();

    for round in 0..8u32 {
        let mut rng = Lcg::new(0xF1A1_1205 ^ u64::from(round).wrapping_mul(0x9E37_79B9));
        let input = generate_round(&mut rng);
        let expected: Vec<(CoverState, Branch)> = input
            .albums
            .iter()
            .map(|(before, examined, candidate)| {
                finalize_spec(before, &input.rows, *candidate, *examined, input.is_force)
            })
            .collect();
        let before: Vec<CoverState> = input
            .albums
            .iter()
            .map(|(state, _, _)| state.clone())
            .collect();
        let after: Vec<CoverState> = expected.iter().map(|(state, _)| state.clone()).collect();
        let expected_changed: u64 = input
            .albums
            .iter()
            .zip(&expected)
            .map(|((was, _, _), (now, _))| changed_rows(was, now))
            .sum();

        let (_dir, pool) = build_round(&input, "artwork-finalize-spec").await;
        assert_eq!(
            cover_states(&pool).await,
            before,
            "第 {round} 轮：建库结果与图纸不符"
        );

        assert_eq!(
            finalize_round(&pool, &input).await,
            expected_changed,
            "第 {round} 轮：改写行数"
        );
        assert_eq!(cover_states(&pool).await, after, "第 {round} 轮：终态");
        branches.extend(expected.iter().map(|(_, branch)| *branch));

        // 孤儿清扫：收尾后没有任何专辑或曲目引用的封面行一律删除
        let referenced: BTreeSet<usize> = after
            .iter()
            .flat_map(|state| {
                std::iter::once(state.album.0).chain(state.tracks.iter().map(|&(link, _)| link))
            })
            .flatten()
            .collect();
        assert_eq!(
            remaining_rows(&pool).await,
            referenced,
            "第 {round} 轮：孤儿清扫"
        );

        // 幂等：同一输入再收尾一遍零改写
        assert_eq!(
            finalize_round(&pool, &input).await,
            0,
            "第 {round} 轮：第二趟的改写行数"
        );
        assert_eq!(
            cover_states(&pool).await,
            after,
            "第 {round} 轮：第二趟的终态"
        );
    }

    assert_eq!(
        branches,
        BTreeSet::from([
            Branch::Candidate,
            Branch::KeepIncumbent,
            Branch::Clear,
            Branch::Majority,
            Branch::WinnerMissing,
        ]),
        "随机形状没有走全五条分支"
    );
}

async fn write_track_cached(
    dir: &TestDir,
    pool: &SqlitePool,
    meta: &Metadata,
    name: &str,
    art: &FileArt,
    is_force: bool,
    caches: &mut WriteCaches,
) {
    let mut conn = pool.acquire().await.unwrap();
    update_metadata(
        &mut conn,
        meta,
        &dir.utf8_join(name),
        100,
        art,
        is_force,
        caches,
    )
    .await
    .unwrap();
    flush_album_artists(
        &mut conn,
        &mut ArtistMatcher::new(),
        &mut caches.pending_albums,
    )
    .await
    .unwrap();
    flush_track_artists(
        &mut conn,
        &mut ArtistMatcher::new(),
        &mut caches.pending_tracks,
    )
    .await
    .unwrap();
}

async fn examine_and_finalize(dir: &TestDir, pool: &SqlitePool) {
    // read_scan_directory 会经由 media provider 表解码曲目元数据，
    // 而那张表只在 provider 注册之后才存在。
    crate::testing::register_test_media_providers();
    let directory = dir.utf8_path();
    let read_directory = directory.clone();
    let snapshot = spawn_blocking(move || read_scan_directory(&read_directory))
        .await
        .unwrap()
        .unwrap();
    let observations = [(directory, snapshot.folder_art)].into_iter().collect();
    let (examined, mut candidates, _) = examine_observations(pool, &observations).await;
    finalize_with(pool, false, &examined, &mut candidates).await;
}

#[tokio::test]
async fn examine_folder_art_does_not_store_art_without_an_album_claim() {
    let (dir, pool) = create_test_pool("artwork-unclaimed-folder-test").await;
    let cover_path = dir.utf8_join("cover.png");
    std::fs::write(&cover_path, blue()).unwrap();
    let observations = [(
        dir.utf8_path(),
        Some(FolderArtCandidate {
            path: cover_path,
            rank: 0,
        }),
    )]
    .into_iter()
    .collect();
    let (examined, candidates, art_ids) = examine_observations(&pool, &observations).await;

    assert_eq!(count_rows(&pool, "artwork").await, 0);
    assert!(examined.is_empty());
    assert!(candidates.is_empty());
    assert!(art_ids.is_empty());
}

#[tokio::test]
async fn examine_folder_art_picks_up_cover_added_without_track_changes() {
    let (dir, pool) = create_test_pool("artwork-examine-add-test").await;
    let a = red();
    let cover = blue();

    let a_art = embedded_art(a.clone());
    write_album(&dir, &pool, &[&a_art, &a_art]).await;
    finalize(&pool, false).await;
    let a_id = artwork_id_for_hash(&pool, &a).await.unwrap();
    assert_album_art(&pool, Some(a_id), 0).await;

    // 新封面被暂存，且没有重读音频
    std::fs::write(dir.join("cover.jpg"), &cover).unwrap();
    examine_and_finalize(&dir, &pool).await;

    let cover_id = artwork_id_for_hash(&pool, &cover).await.unwrap();
    assert_album_art(&pool, Some(cover_id), 1).await;
    // 各曲目的内嵌封面与文件夹胜者不同——它们保留自己的行
    assert_eq!(
        track_art(&pool).await,
        vec![(Some(1), Some(a_id)), (Some(2), Some(a_id))]
    );
}

#[tokio::test]
async fn examine_folder_art_dethrones_incumbent_after_cover_deleted() {
    let (dir, pool) = create_test_pool("artwork-examine-delete-test").await;
    let a = red();
    let cover = blue();

    std::fs::write(dir.join("cover.jpg"), &cover).unwrap();
    let representative = with_folder_art(a.clone(), cover.clone());
    write_album_track(&dir, &pool, 1, &representative).await;
    write_album_track(&dir, &pool, 2, &embedded_art(a.clone())).await;
    finalize(&pool, false).await;

    let cover_id = artwork_id_for_hash(&pool, &cover).await.unwrap();
    assert_album_art(&pool, Some(cover_id), 1).await;

    // 封面被删之后，内嵌多数派无需强制扫描就顶替文件夹封面
    std::fs::remove_file(dir.join("cover.jpg")).unwrap();
    examine_and_finalize(&dir, &pool).await;

    let a_id = artwork_id_for_hash(&pool, &a).await.unwrap();
    assert_album_art(&pool, Some(a_id), 0).await;
    assert_eq!(
        track_art(&pool).await,
        vec![(Some(1), Some(a_id)), (Some(2), Some(a_id))]
    );
}

#[tokio::test]
async fn examine_folder_art_with_unchanged_cover_keeps_incumbent_stable() {
    let (dir, pool) = create_test_pool("artwork-examine-stable-test").await;
    let a = red();
    let cover = blue();

    std::fs::write(dir.join("cover.jpg"), &cover).unwrap();
    let representative = with_folder_art(a.clone(), cover.clone());
    write_album_track(&dir, &pool, 1, &representative).await;
    write_album_track(&dir, &pool, 2, &embedded_art(a.clone())).await;
    finalize(&pool, false).await;

    let before = (album_row(&pool).await, track_art(&pool).await);

    // 同一张封面重新暂存——胜者不变，没有任何行被移动
    examine_and_finalize(&dir, &pool).await;

    assert_eq!(before, (album_row(&pool).await, track_art(&pool).await));
    assert_eq!(count_rows(&pool, "artwork").await, 2);
}

/// 一次扫描在其目录已带内嵌封面的专辑里找不到封面文件时，绝不能把它们标成 examined：
/// finalize 只能把同一个多数派重新投一遍，而这遍重投在每次扫描上都要为每个专辑付至多
/// 五条语句。文件夹在位者那一例恰好相反——那里「封面不见了」才是新信息（见
/// `examine_folder_art_dethrones_incumbent_after_cover_deleted`）。
#[tokio::test]
async fn examine_without_cover_and_embedded_incumbent_marks_no_albums() {
    let (dir, pool) = create_test_pool("artwork-examine-embedded-noop-test").await;
    let a = red();
    let a_art = embedded_art(a.clone());

    write_album(&dir, &pool, &[&a_art, &a_art]).await;
    finalize(&pool, false).await;
    let a_id = artwork_id_for_hash(&pool, &a).await.unwrap();
    assert_album_art(&pool, Some(a_id), 0).await;

    let observations: FolderArtObservationMap = [(dir.utf8_path(), None)].into_iter().collect();
    let (examined, candidates, _) = examine_observations(&pool, &observations).await;

    assert!(
        examined.is_empty(),
        "an embedded incumbent in a cover-less directory has nothing to learn, got {examined:?}"
    );
    assert!(candidates.is_empty());
}

#[tokio::test]
async fn folder_art_loader_retries_after_read_failure() {
    let loader = FolderArtLoader::new(1);
    let dir = TestDir::new("folder-art-retry");
    let path = dir.utf8_join("cover.jpg");
    let candidate = FolderArtCandidate {
        path: path.clone(),
        rank: 1,
    };

    // 文件还不存在：加载会失败，这条死条目必须被丢掉，
    // 不能留成一个永远 join 到 None future 的 Loading 行
    assert!(loader.load(candidate.clone()).await.is_none());

    std::fs::write(&path, red()).unwrap();
    let loaded = loader
        .load(candidate)
        .await
        .expect("retry after failure should read the now-existing file");
    assert_eq!(loaded.hash, xxh3_64(&red()));
}

/// finalize 那一趟可能写下的全部内容，收进一个值：专辑封面指针与来源、曲目封面指针、
/// artwork 表规模。两次指纹相同就意味着其间那一趟一行都没动。
async fn art_fingerprint(pool: &SqlitePool) -> (i64, i64, i64, i64, i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM album WHERE artwork_id IS NULL), \
                (SELECT COALESCE(SUM(artwork_id), 0) FROM album), \
                (SELECT COALESCE(SUM(artwork_source), 0) FROM album), \
                (SELECT COUNT(*) FROM track WHERE artwork_id IS NULL), \
                (SELECT COALESCE(SUM(artwork_id), 0) FROM track), \
                (SELECT COUNT(*) FROM artwork)",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

/// **每次**扫描完成都要跑的那趟封面工作的规模成本，包括什么都没改的扫描。
///
/// 形态取自生产：`execution.rs::finish_completed` 无条件调 `finalize_artwork`，
/// 而 `examine_folder_art` 会把目录里放着封面图的每个专辑标成 `examined`。正是在
/// `examined` 里这件事关掉了 finalize 的「保留现有」提前返回，于是每个专辑都要把多数派
/// 哈希重新投一遍、专辑封面重新发布、曲目封面重新指派——每个专辑 3 SELECT + 2 UPDATE——
/// 哪怕这次扫描一行都没写。
///
/// 两股风暴都调生产的 `finalize_scan_art`，所以对照组就是旧代码本身，且每一组都被断言
/// 零行移动——这条断言正是重点：一趟不可能改变答案的工作就是重算。
/// - `folder`：每个专辑目录都放着一张封面，因此 examine 为每个专辑暂存一个候选，
///   并仍然把它标成 examined——每个专辑 4 条语句（状态 SELECT、带守卫的专辑 UPDATE、
///   带守卫的曲目 UPDATE、离群项 SELECT）
/// - `embedded`：任何地方都没有封面文件，内嵌封面已经收敛（`artwork_source = 0`），
///   examine 仍把每个专辑标成 examined——每个专辑 5 条语句，多出的正是那次多数派重投
/// - `gated`：没有任何 examined、没有任何改动——即 `albums.is_empty()` 的提前返回，
///   也就是一趟「跳过自己改不动的东西」的工作所能达到的上限
///
/// 这里试过第三种形态——`examined` 全满且**没有**候选——它不是稳态：意思相当于「所有封面
/// 文件都消失了」，而 finalize 会正确地把文件夹在位者换成品内嵌多数派（见
/// `examine_folder_art_dethrones_incumbent_after_cover_deleted`）。它会移动行，所以是
/// 排除掉，而不是当作浪费来测量。
///
/// 本处未测量：`examine_folder_art` 每次扫描还会对所有文件夹封面文件做一次 `fs::read`
/// （加载器的弱缓存活不过一次扫描），这部分要用真实图片才能量化——未经证实。
///
/// 播种 4k 专辑 / 60k 曲目，因此不参与默认测试运行：
/// `cargo test --release --features kugou artwork_finalize -- --ignored --nocapture`
#[tokio::test]
#[ignore = "scale bench: seeds 4k albums / 60k tracks"]
async fn report_zero_change_artwork_finalize_storm() {
    const ALBUMS: usize = 4_000;
    const PER_ALBUM: usize = 15;
    const REPS: usize = 3;

    let (_dir, pool) = create_test_pool("artwork-storm-scale").await;
    seed_library(&pool, ALBUMS, PER_ALBUM, 1_000).await;

    // 每个专辑一行 artwork（artwork id == album id）并发布为文件夹封面，另加一条
    // album_path 认领：这是一座填满内容的库面对一次「什么都没改」的扫描时所呈现的状态。
    // 全部用集合式写入，因此播种不会漏进被测的那段。
    let mut tx = pool.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO artwork (id, hash, image, thumb) \
         SELECT id, 5000000 + id, x'8950', x'8950' FROM album",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query("UPDATE album SET artwork_id = id, artwork_source = 1")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("UPDATE track SET art_hash = 5000000 + album_id, artwork_id = album_id")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO album_path (album_id, path, disc_num) \
         SELECT id, printf('C:\\bench\\album-%04d', id), 1 FROM album",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();

    sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("ANALYZE").execute(&pool).await.unwrap();

    let albums: Vec<i64> = sqlx::query_scalar("SELECT id FROM album ORDER BY id")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(albums.len(), ALBUMS);
    let (tracks,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM track")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(tracks as usize, ALBUMS * PER_ALBUM);

    let examined: FxHashSet<i64> = albums.iter().copied().collect();
    let none: FxHashSet<i64> = FxHashSet::default();
    // examine_folder_art 对「每个专辑目录都放着一张封面」的库会暂存什么：每个专辑
    // 一个候选，哈希与在位者相同。
    let folder_candidates: FolderArtCandidates = albums
        .iter()
        .map(|&id| (id, ((5_000_000 + id) as u64, 1_i64)))
        .collect();

    let mut folder = Vec::new();
    let mut embedded = Vec::new();
    let mut gated = Vec::new();

    // `finalize_scan_art` 会清空交给它的候选表，所以每一轮都得从全新的副本开始。
    for rep in 0..REPS {
        let stamp = art_fingerprint(&pool).await;
        let mut candidates = folder_candidates.clone();
        let started = std::time::Instant::now();
        finalize_scan_art(&pool, false, &none, &examined, &mut candidates, false)
            .await
            .unwrap();
        folder.push(started.elapsed());
        assert_eq!(
            stamp,
            art_fingerprint(&pool).await,
            "folder-shape storm moved rows (rep {rep}) - it is not recomputation"
        );

        let started = std::time::Instant::now();
        finalize_scan_art(
            &pool,
            false,
            &none,
            &none,
            &mut FolderArtCandidates::default(),
            false,
        )
        .await
        .unwrap();
        gated.push(started.elapsed());
    }

    // 「没有封面文件」那种形态——本机库的真实情况（普查发现封面文件为零，
    // 每一行 artwork 都来自内嵌封面）。
    sqlx::query("UPDATE album SET artwork_source = 0")
        .execute(&pool)
        .await
        .unwrap();
    for rep in 0..REPS {
        let stamp = art_fingerprint(&pool).await;
        let started = std::time::Instant::now();
        finalize_scan_art(
            &pool,
            false,
            &none,
            &examined,
            &mut FolderArtCandidates::default(),
            false,
        )
        .await
        .unwrap();
        embedded.push(started.elapsed());
        assert_eq!(
            stamp,
            art_fingerprint(&pool).await,
            "embedded-shape storm moved rows (rep {rep}) - it is not recomputation"
        );
    }

    // 扫描完成每次运行都要付的其余开销，无论有无变更，单独隔离出来。
    let mut claims = Vec::new();
    let mut claims_plain = Vec::new();
    let mut art_ids = Vec::new();
    let mut sweep = Vec::new();
    let mut orphan_artists = Vec::new();
    let mut orphan = Vec::new();
    for _ in 0..REPS {
        // 已发布形态（它 join album 取 `artwork_source`，正是这一点让 examine
        // 可以跳过标记）与它所替代的形态对比，好把那次 join 的代价记录在案。
        let started = std::time::Instant::now();
        let rows: Vec<(i64, String, i64)> = sqlx::query_as(include_str!(
            "../../../../../queries/scan/list_album_path_claims.sql"
        ))
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(rows.len(), ALBUMS);
        claims.push(started.elapsed());

        let started = std::time::Instant::now();
        let rows: Vec<(i64, String)> =
            sqlx::query_as("SELECT album_id, path FROM album_path WHERE disc_num IN (-1, 0, 1)")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(rows.len(), ALBUMS);
        claims_plain.push(started.elapsed());

        let started = std::time::Instant::now();
        let ids: Vec<(i64, i64)> = sqlx::query_as(include_str!(
            "../../../../../queries/scan/list_artwork_ids.sql"
        ))
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(ids.len(), ALBUMS);
        art_ids.push(started.elapsed());

        // 清理用的存活扫描会分页走完每一条曲目行（页大小是
        // discover::full::CLEANUP_PAGE_SIZE，对该模块私有）。
        // 起点必须是 -1 而非 0：查询谓词是 WHERE id > $1，而本测试播种用显式 id
        // 从 0 起（test_support.rs seed_library；生产 create_track 不插 id，rowid
        // 从 1 起，故生产同款分页无此问题）——起点 0 把 id=0 那一行永久排除在
        // 所有页之外，seen 恒少 1（R24 实测 59999/60000 panic 的根因）。
        let started = std::time::Instant::now();
        let mut last = -1i64;
        let mut seen = 0usize;
        loop {
            let page: Vec<(i64, String)> = sqlx::query_as(include_str!(
                "../../../../../queries/scan/list_track_locations_paged.sql"
            ))
            .bind(last)
            .bind(1000i64)
            .fetch_all(&pool)
            .await
            .unwrap();
            if page.is_empty() {
                break;
            }
            seen += page.len();
            last = page.last().unwrap().0;
        }
        assert_eq!(seen, ALBUMS * PER_ALBUM);
        sweep.push(started.elapsed());

        let started = std::time::Instant::now();
        sweep_orphan_artists(&pool).await;
        orphan_artists.push(started.elapsed());

        let mut tx = pool.begin().await.unwrap();
        let started = std::time::Instant::now();
        sqlx::query(include_str!(
            "../../../../../queries/scan/delete_orphan_artwork.sql"
        ))
        .execute(&mut *tx)
        .await
        .unwrap();
        orphan.push(started.elapsed());
        tx.rollback().await.unwrap();
    }

    println!(
        "scale: {ALBUMS} albums / {tracks} tracks / 1000 artists, one artwork row + one album_path claim per album"
    );
    let report = |label: &str, times: &[std::time::Duration], stmts: Option<u32>| {
        let min = *times.iter().min().unwrap();
        let max = *times.iter().max().unwrap();
        match stmts {
            Some(stmts) => println!(
                "  {label:<26} min={min:.3?} max={max:.3?}  per-album={:.2}us  {stmts} stmts/album",
                min.as_micros() as f64 / ALBUMS as f64,
            ),
            None => println!("  {label:<26} min={min:.3?} max={max:.3?}"),
        }
    };
    report("finalize folder-shape", &folder, Some(4));
    report("finalize embedded-shape", &embedded, Some(5));
    report("finalize gated (ceiling)", &gated, None);
    report("list_album_path_claims", &claims, None);
    report("  (old 2-column shape)", &claims_plain, None);
    report("list_artwork_ids", &art_ids, None);
    report("track liveness sweep", &sweep, None);
    report("sweep_orphan_artists", &orphan_artists, None);
    report("delete_orphan_artwork", &orphan, None);

    let fixed = *embedded.iter().min().unwrap()
        + *claims.iter().min().unwrap()
        + *art_ids.iter().min().unwrap()
        + *sweep.iter().min().unwrap()
        + *orphan_artists.iter().min().unwrap()
        + *orphan.iter().min().unwrap();
    println!(
        "  => zero-change scan, fixed DB cost at this scale: {fixed:.3?} \
         (gated ceiling removes the embedded storm only)"
    );
}

/// 无封面专辑的收尾不应产生写：clear_* 已带值守卫，连续两次 finalize 的
/// rows_affected 都必须为 0。
#[tokio::test]
async fn finalize_counts_zero_writes_for_an_album_without_art() {
    let (dir, pool) = create_test_pool("artwork-finalize-empty-count").await;
    let no_art = FileArt {
        embedded: None,
        folder: None,
        representative: false,
    };
    write_album_track(&dir, &pool, 1, &no_art).await;

    assert_eq!(finalize(&pool, false).await, 0);
    assert_eq!(finalize(&pool, false).await, 0);
}

/// 多数派封面与写入时的暂定封面不同：首轮翻转专辑链接（有写），同样的数据
/// 再跑一遍必须计 0（update_album_art 与 assign_track_art 的值守卫）。
/// 夹具不能张张相同：曲目写入时专辑/曲目已 provisional 链上该封面，全同数据
/// 的首轮就是 0 写——那种形状由无封面的
/// `finalize_counts_zero_writes_for_an_album_without_art` 与写入时链接的
/// `album_gets_provisional_art_at_write_time` 覆盖。
#[tokio::test]
async fn finalize_counts_zero_on_a_second_identical_pass() {
    let (dir, pool) = create_test_pool("artwork-finalize-count").await;
    let a = red();
    let b = green();

    write_album_track(&dir, &pool, 1, &embedded_art(a.clone())).await;
    write_album_track(&dir, &pool, 2, &embedded_art(b.clone())).await;
    write_album_track(&dir, &pool, 3, &embedded_art(b.clone())).await;

    assert!(finalize(&pool, false).await > 0);
    assert_eq!(finalize(&pool, false).await, 0);
}
