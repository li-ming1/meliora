use std::sync::Arc;

use xxhash_rust::xxh3::xxh3_64;

use super::*;
use crate::scan::decode::{ProcessedArt, RawArt, process_owned_album_art};
use crate::testing::{
    add_track_to_playlist, count_rows, create_test_pool, insert_metadata, track_metadata,
};
use chrono::{TimeZone, Utc};
use meliora_test_support::TestDir;

fn names(values: &[&str]) -> smallvec::SmallVec<[String; 2]> {
    values.iter().map(|value| (*value).to_string()).collect()
}

#[test]
fn artist_lists_write_json_and_read_legacy_values() {
    let values = names(&["Artist A", "Artist B"]);
    assert_eq!(
        encode_artist_list(&values),
        Some(r#"["Artist A","Artist B"]"#.to_string())
    );
    assert_eq!(
        decode_artist_list(Some(r#"["Artist A","Artist B"]"#)),
        vec!["Artist A", "Artist B"]
    );
    assert_eq!(
        decode_artist_list(Some("Artist A; Artist B")),
        vec!["Artist A", "Artist B"]
    );
}

#[test]
fn binds_year_only_release_dates() {
    let metadata = Metadata {
        year: Some(1995),
        ..Metadata::default()
    };

    assert_eq!(
        bind_release_date(&metadata),
        (Some("1995-01-01".to_string()), Some(DATE_PRECISION_YEAR))
    );
}

#[test]
fn binds_year_month_release_dates() {
    let metadata = Metadata {
        year_month: Some((1995, 6)),
        ..Metadata::default()
    };

    assert_eq!(
        bind_release_date(&metadata),
        (
            Some("1995-06-01".to_string()),
            Some(DATE_PRECISION_YEAR_MONTH),
        )
    );
}

#[test]
fn binds_full_release_dates() {
    let metadata = Metadata {
        date: Some(Utc.with_ymd_and_hms(1995, 6, 24, 0, 0, 0).single().unwrap()),
        ..Metadata::default()
    };

    assert_eq!(
        bind_release_date(&metadata),
        (
            Some("1995-06-24".to_string()),
            Some(DATE_PRECISION_FULL_DATE),
        )
    );
}

#[tokio::test]
async fn update_metadata_inserts_artist_album_track() {
    let (dir, pool) = create_test_pool("db-test").await;
    let mut conn = pool.acquire().await.unwrap();
    let path = dir.utf8_join("track.flac");

    let meta = track_metadata("Album", "Artist", "Track", 1);
    insert_metadata(&mut conn, &meta, &path).await.unwrap();

    assert_eq!(count_rows(&pool, "artist").await, 1);
    assert_eq!(count_rows(&pool, "album").await, 1);
    assert_eq!(count_rows(&pool, "track").await, 1);
    assert_eq!(count_rows(&pool, "album_path").await, 1);
}

#[tokio::test]
async fn update_metadata_deduplicates_album() {
    let (dir, pool) = create_test_pool("db-test").await;
    let mut conn = pool.acquire().await.unwrap();

    let meta1 = track_metadata("Album", "Artist", "Track 1", 1);
    let meta2 = track_metadata("Album", "Artist", "Track 2", 2);

    insert_metadata(&mut conn, &meta1, &dir.utf8_join("track1.flac"))
        .await
        .unwrap();
    insert_metadata(&mut conn, &meta2, &dir.utf8_join("track2.flac"))
        .await
        .unwrap();

    assert_eq!(count_rows(&pool, "album").await, 1);
    assert_eq!(count_rows(&pool, "artist").await, 1);
    assert_eq!(count_rows(&pool, "track").await, 2);
}

#[tokio::test]
async fn update_metadata_keeps_different_artists_separate() {
    let (dir, pool) = create_test_pool("db-test").await;
    let mut conn = pool.acquire().await.unwrap();

    let mut meta1 = track_metadata("Album", "Artist A", "Track 1", 1);
    meta1.mbid_album = Some("mbid-1".to_string());
    let mut meta2 = track_metadata("Album", "Artist B", "Track 2", 1);
    meta2.mbid_album = Some("mbid-2".to_string());

    insert_metadata(&mut conn, &meta1, &dir.utf8_join("track1.flac"))
        .await
        .unwrap();
    insert_metadata(&mut conn, &meta2, &dir.utf8_join("track2.flac"))
        .await
        .unwrap();

    assert_eq!(count_rows(&pool, "album").await, 2);
}

#[tokio::test]
async fn update_metadata_updates_existing_track_title() {
    let (dir, pool) = create_test_pool("db-test").await;
    let mut conn = pool.acquire().await.unwrap();
    let path = dir.utf8_join("track.flac");

    let mut meta = track_metadata("Album", "Artist", "Track", 1);
    insert_metadata(&mut conn, &meta, &path).await.unwrap();

    meta.name = Some("Updated Track".to_string());
    insert_metadata(&mut conn, &meta, &path).await.unwrap();

    let track: (String,) = sqlx::query_as("SELECT title FROM track WHERE location = $1")
        .bind(path.as_str())
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(track.0, "Updated Track");
}

#[tokio::test]
async fn update_metadata_rejects_mixed_folder_for_same_album_disc() {
    let (dir, pool) = create_test_pool("db-test").await;
    let mut conn = pool.acquire().await.unwrap();

    let path1 = track_path(&dir, "disc1a", "track.flac");
    let path2 = track_path(&dir, "disc1b", "track.flac");

    // 旧文件夹在磁盘上仍有音频文件：重复副本语义按磁盘存在性判定
    std::fs::write(&path1, b"").unwrap();

    let meta = track_metadata("Album", "Artist", "Track", 1);
    insert_metadata(&mut conn, &meta, &path1).await.unwrap();
    insert_metadata(&mut conn, &meta, &path2).await.unwrap();

    assert_eq!(count_rows(&pool, "track").await, 1);
}

#[tokio::test]
async fn update_metadata_accepts_case_variant_folder_for_same_album_disc() {
    let (dir, pool) = create_test_pool("db-case-test").await;
    if !crate::scan::fs_case::is_case_insensitive(&dir.utf8_path()) {
        return;
    }
    let mut conn = pool.acquire().await.unwrap();

    let path1 = dir.utf8_path().join("Disc1").join("track1.flac");
    let path2 = dir.utf8_path().join("disc1").join("track2.flac");

    let meta1 = track_metadata("Album", "Artist", "Track 1", 1);
    let meta2 = track_metadata("Album", "Artist", "Track 2", 2);
    insert_metadata(&mut conn, &meta1, &path1).await.unwrap();
    insert_metadata(&mut conn, &meta2, &path2).await.unwrap();

    assert_eq!(count_rows(&pool, "track").await, 2);
}

#[tokio::test]
async fn relocate_track_updates_location_and_preserves_references() {
    let (dir, pool) = create_test_pool("db-relocate-test").await;
    let mut conn = pool.acquire().await.unwrap();

    let old = dir.utf8_join("disc1").join("track.flac");
    let new = dir.utf8_join("Disc1").join("track.flac");

    let mut meta = track_metadata("Album", "Artist", "Track", 1);
    meta.lyrics = Some("lyrics".to_string());
    insert_metadata(&mut conn, &meta, &old).await.unwrap();
    drop(conn);

    add_track_to_playlist(&pool, &old, "Playlist").await;
    let (row_id_before,): (i64,) = sqlx::query_as("SELECT id FROM track WHERE location = $1")
        .bind(old.as_str())
        .fetch_one(&pool)
        .await
        .unwrap();

    let mut conn = pool.acquire().await.unwrap();
    let updated = relocate_track(&mut conn, &mut ArtistMatcher::new(), &old, &new)
        .await
        .unwrap();
    drop(conn);

    assert!(updated.is_empty());
    assert_eq!(count_rows(&pool, "track").await, 1);
    assert_eq!(count_rows(&pool, "lyrics").await, 1);
    assert_eq!(count_rows(&pool, "playlist_item").await, 1);

    let (row_id_after, location, folder): (i64, String, String) =
        sqlx::query_as("SELECT id, location, folder FROM track")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(row_id_after, row_id_before);
    assert_eq!(location, new.as_str());
    assert_eq!(folder, new.parent().unwrap().as_str());

    let album_folder: (String,) = sqlx::query_as("SELECT path FROM album_path")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(album_folder.0, new.parent().unwrap().as_str());
}

#[tokio::test]
async fn relocate_track_keeps_album_claim_while_old_folder_keeps_tracks() {
    // 回归：单文件搬迁曾无条件把整个旧文件夹的认领改指到新文件夹。同专辑其余
    // 曲目下次重读时会命中 `album_path_still_populated`（认领指向的新文件夹里
    // 正好有刚搬走那一首）而被判成重复副本，整张专辑静默消失。认领只在该文件夹
    // 已经搬空（整目录改名）时才跟着走。
    let (dir, pool) = create_test_pool("db-relocate-claim-test").await;
    let mut conn = pool.acquire().await.unwrap();

    let old_folder = dir.utf8_join("disc1");
    let new_folder = dir.utf8_join("other");
    let first = old_folder.join("01.flac");
    let second = old_folder.join("02.flac");
    let moved = new_folder.join("01.flac");

    insert_metadata(
        &mut conn,
        &track_metadata("Album", "Artist", "First", 1),
        &first,
    )
    .await
    .unwrap();
    insert_metadata(
        &mut conn,
        &track_metadata("Album", "Artist", "Second", 2),
        &second,
    )
    .await
    .unwrap();

    let mut matcher = ArtistMatcher::new();
    relocate_track(&mut conn, &mut matcher, &first, &moved)
        .await
        .unwrap();
    let (claimed,): (String,) = sqlx::query_as("SELECT path FROM album_path")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert_eq!(
        claimed,
        old_folder.as_str(),
        "旧文件夹还有曲目时认领不得搬走"
    );

    relocate_track(
        &mut conn,
        &mut matcher,
        &second,
        &new_folder.join("02.flac"),
    )
    .await
    .unwrap();
    let (claimed,): (String,) = sqlx::query_as("SELECT path FROM album_path")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert_eq!(claimed, new_folder.as_str(), "文件夹搬空后认领应跟着走");
}

#[tokio::test]
async fn relocate_track_merges_into_existing_row() {
    let (dir, pool) = create_test_pool("db-relocate-test").await;
    let mut conn = pool.acquire().await.unwrap();

    let stale_path = dir.utf8_join("TRACK.FLAC");
    let current_path = dir.utf8_join("Track.flac");

    let meta = track_metadata("Album", "Artist", "Track", 1);
    insert_metadata(&mut conn, &meta, &stale_path)
        .await
        .unwrap();
    insert_metadata(&mut conn, &meta, &current_path)
        .await
        .unwrap();
    drop(conn);

    let playlist_id = add_track_to_playlist(&pool, &stale_path, "Playlist").await;
    let (kept_id,): (i64,) = sqlx::query_as("SELECT id FROM track WHERE location = $1")
        .bind(current_path.as_str())
        .fetch_one(&pool)
        .await
        .unwrap();

    let mut conn = pool.acquire().await.unwrap();
    let updated = relocate_track(
        &mut conn,
        &mut ArtistMatcher::new(),
        &stale_path,
        &current_path,
    )
    .await
    .unwrap();
    drop(conn);

    assert_eq!(updated, vec![playlist_id]);
    assert_eq!(count_rows(&pool, "track").await, 1);

    let (track_id,): (i64,) = sqlx::query_as("SELECT track_id FROM playlist_item")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(track_id, kept_id);
}

#[tokio::test]
async fn relocate_track_merges_standalone_track_row() {
    // 回归：standalone 曲目（无专辑 tag，track.album_id 存 NULL）的大小写合并
    // 此前在 merge_stale_track 的可空列解码处 ColumnDecode、Err 上抛令整次
    // relocate 失败——新旧行长期并存、每次重扫重复报错。修复后正常合并。
    let (dir, pool) = create_test_pool("db-relocate-standalone-test").await;
    let mut conn = pool.acquire().await.unwrap();

    let stale_path = dir.utf8_join("TRACK.FLAC");
    let current_path = dir.utf8_join("Track.flac");

    let mut meta = track_metadata("Album", "Artist", "Track", 1);
    meta.album = None;
    insert_metadata(&mut conn, &meta, &stale_path)
        .await
        .unwrap();
    insert_metadata(&mut conn, &meta, &current_path)
        .await
        .unwrap();
    drop(conn);

    let playlist_id = add_track_to_playlist(&pool, &stale_path, "Playlist").await;
    let (kept_id,): (i64,) = sqlx::query_as("SELECT id FROM track WHERE location = $1")
        .bind(current_path.as_str())
        .fetch_one(&pool)
        .await
        .unwrap();

    let mut conn = pool.acquire().await.unwrap();
    let updated = relocate_track(
        &mut conn,
        &mut ArtistMatcher::new(),
        &stale_path,
        &current_path,
    )
    .await
    .unwrap();
    drop(conn);

    assert_eq!(updated, vec![playlist_id]);
    assert_eq!(count_rows(&pool, "track").await, 1);

    let (track_id,): (i64,) = sqlx::query_as("SELECT track_id FROM playlist_item")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(track_id, kept_id);
}

#[tokio::test]
async fn update_metadata_allows_same_album_different_disc_in_different_folder() {
    let (dir, pool) = create_test_pool("db-test").await;
    let mut conn = pool.acquire().await.unwrap();

    let path1 = track_path(&dir, "disc1", "track.flac");
    let mut meta1 = track_metadata("Album", "Artist", "Track 1", 1);
    meta1.disc_current = Some(1);

    let path2 = track_path(&dir, "disc2", "track.flac");
    let mut meta2 = track_metadata("Album", "Artist", "Track 2", 1);
    meta2.disc_current = Some(2);

    insert_metadata(&mut conn, &meta1, &path1).await.unwrap();
    insert_metadata(&mut conn, &meta2, &path2).await.unwrap();

    assert_eq!(count_rows(&pool, "track").await, 2);
    assert_eq!(count_rows(&pool, "album_path").await, 2);
}

#[tokio::test]
async fn insert_track_drops_out_of_range_track_number_instead_of_wrapping() {
    let (dir, pool) = create_test_pool("db-test").await;
    let mut conn = pool.acquire().await.unwrap();

    let normal_path = track_path(&dir, "", "normal.flac");
    let normal = track_metadata("Album", "Artist", "Normal", 3);
    insert_metadata(&mut conn, &normal, &normal_path)
        .await
        .unwrap();

    // 2^31 + 1：旧 `as i32` 会按低 32 位回绕成负数入库；守卫应放弃编号落 NULL。
    let huge_path = track_path(&dir, "", "huge.flac");
    let mut huge = track_metadata("Album", "Artist", "Huge", 1);
    huge.track_current = Some(2147483649);
    insert_metadata(&mut conn, &huge, &huge_path).await.unwrap();
    drop(conn);

    let (normal_number,): (Option<i32>,) =
        sqlx::query_as("SELECT track_number FROM track WHERE location = $1")
            .bind(normal_path.as_str())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(normal_number, Some(3));
    let (huge_number,): (Option<i32>,) =
        sqlx::query_as("SELECT track_number FROM track WHERE location = $1")
            .bind(huge_path.as_str())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(huge_number, None);
}

#[tokio::test]
async fn update_metadata_upserts_and_deletes_lyrics() {
    let (dir, pool) = create_test_pool("db-test").await;
    let mut conn = pool.acquire().await.unwrap();
    let path = dir.utf8_join("track.flac");

    let mut meta = track_metadata("Album", "Artist", "Track", 1);
    meta.lyrics = Some("hello lyrics".to_string());
    insert_metadata(&mut conn, &meta, &path).await.unwrap();
    assert_eq!(count_rows(&pool, "lyrics").await, 1);

    meta.lyrics = None;
    insert_metadata(&mut conn, &meta, &path).await.unwrap();
    assert_eq!(count_rows(&pool, "lyrics").await, 0);
}

#[tokio::test]
async fn update_metadata_uses_album_artist_for_artist_row() {
    let (dir, pool) = create_test_pool("db-test").await;
    let mut conn = pool.acquire().await.unwrap();
    let path = dir.utf8_join("track.flac");

    let mut meta = track_metadata("Album", "Artist", "Track", 1);
    meta.artist = Some("Track Artist".to_string());
    meta.album_artist = Some("Album Artist".to_string());
    insert_metadata(&mut conn, &meta, &path).await.unwrap();

    let artist_name: (String,) = sqlx::query_as("SELECT name FROM artist")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(artist_name.0, "Album Artist");

    let track_artist: (String,) = sqlx::query_as("SELECT artist_names FROM track")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(track_artist.0, "Track Artist");
}

#[tokio::test]
async fn update_metadata_uses_artist_sort() {
    let (dir, pool) = create_test_pool("db-test").await;
    let mut conn = pool.acquire().await.unwrap();
    let path = dir.utf8_join("track.flac");

    let mut meta = track_metadata("Album", "Artist", "Track", 1);
    meta.artist_sort = Some("Sorted Name".to_string());
    insert_metadata(&mut conn, &meta, &path).await.unwrap();

    let sort_name: (String,) = sqlx::query_as("SELECT name_sortable FROM artist")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(sort_name.0, "Sorted Name");
}

#[test]
fn sort_mentions_artist_matches_on_word_boundaries() {
    assert!(sort_mentions_artist("Rundgren, Todd", "Todd Rundgren"));
    assert!(sort_mentions_artist("REM", "R.E.M."));
    assert!(sort_mentions_artist(
        "Artist, Main & Guy, Featured",
        "Featured Guy"
    ));
    assert!(!sort_mentions_artist("Santana, Carlos", "Ana"));
    assert!(!sort_mentions_artist("Artist, Main", "Featured Guy"));
}

#[tokio::test]
async fn update_metadata_uses_album_artist_sort_tag() {
    let (dir, pool) = create_test_pool("db-test").await;
    let mut conn = pool.acquire().await.unwrap();

    let mut meta = track_metadata("Album", "Artist", "Track", 1);
    meta.album_artist_sort = Some("Sorted Album Artist".to_string());
    insert_metadata(&mut conn, &meta, &dir.utf8_join("track1.flac"))
        .await
        .unwrap();

    let sort: (String,) = sqlx::query_as("SELECT artist_sort FROM album")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(sort.0, "Sorted Album Artist");
}

#[tokio::test]
async fn update_metadata_retag_applies_added_album_artist_sort() {
    let (dir, pool) = create_test_pool("db-retag-add-test").await;
    let mut conn = pool.acquire().await.unwrap();
    let path = dir.utf8_join("track1.flac");

    let meta = track_metadata("Album", "Artist", "Track", 1);
    insert_metadata(&mut conn, &meta, &path).await.unwrap();

    let (sort,): (String,) = sqlx::query_as("SELECT artist_sort FROM album")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(sort, "Artist");

    let mut retagged = track_metadata("Album", "Artist", "Track", 1);
    retagged.album_artist_sort = Some("Sorted Album Artist".to_string());
    force_write(&mut conn, &retagged, &path).await;

    let (sort,): (String,) = sqlx::query_as("SELECT artist_sort FROM album")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(sort, "Sorted Album Artist");
}

#[tokio::test]
async fn update_metadata_retag_falls_back_when_album_artist_sort_removed() {
    let (dir, pool) = create_test_pool("db-retag-remove-test").await;
    let mut conn = pool.acquire().await.unwrap();
    let path = dir.utf8_join("track1.flac");

    let mut meta = track_metadata("Album", "Artist", "Track", 1);
    meta.album_artist_sort = Some("Sorted Album Artist".to_string());
    insert_metadata(&mut conn, &meta, &path).await.unwrap();

    let (sort,): (String,) = sqlx::query_as("SELECT artist_sort FROM album")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(sort, "Sorted Album Artist");

    let (name_sort,): (String,) = sqlx::query_as("SELECT name_sortable FROM artist")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(name_sort, "Artist");

    let retagged = track_metadata("Album", "Artist", "Track", 1);
    force_write(&mut conn, &retagged, &path).await;

    let (sort,): (String,) = sqlx::query_as("SELECT artist_sort FROM album")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(sort, "Artist");

    let (name_sort,): (String,) = sqlx::query_as("SELECT name_sortable FROM artist")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(name_sort, "Artist");
}

#[tokio::test]
async fn update_metadata_album_sort_follows_earliest_artist() {
    let (dir, pool) = create_test_pool("db-earliest-test").await;
    let mut conn = pool.acquire().await.unwrap();

    let mut meta1 = track_metadata("Album", "Zulu", "Track 1", 1);
    meta1.artists = names(&["Zulu"]);
    meta1.album_artist = None;
    insert_metadata(&mut conn, &meta1, &dir.utf8_join("track1.flac"))
        .await
        .unwrap();

    let mut meta2 = track_metadata("Album", "Zulu", "Track 2", 2);
    meta2.artists = names(&["Alpha"]);
    meta2.album_artist = None;
    insert_metadata(&mut conn, &meta2, &dir.utf8_join("track2.flac"))
        .await
        .unwrap();

    let (sort,): (String,) = sqlx::query_as("SELECT artist_sort FROM album")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(sort, "Alpha");
}

#[tokio::test]
async fn update_metadata_links_unknown_artist_for_artist_less_album() {
    let (dir, pool) = create_test_pool("db-test").await;
    let mut conn = pool.acquire().await.unwrap();

    let mut meta = track_metadata("Album", "Artist", "Track", 1);
    meta.artist = None;
    meta.album_artist = None;
    insert_metadata(&mut conn, &meta, &dir.utf8_join("track1.flac"))
        .await
        .unwrap();

    let (name,): (String,) = sqlx::query_as("SELECT name FROM artist")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(name, "Unknown Artist");
    assert_eq!(count_rows(&pool, "album_artist").await, 1);

    let sort: (String,) = sqlx::query_as("SELECT artist_sort FROM album")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(sort.0, "Unknown Artist");
}

#[tokio::test]
async fn update_metadata_ignores_empty_artist_tags() {
    let (dir, pool) = create_test_pool("db-test").await;
    let mut conn = pool.acquire().await.unwrap();

    let mut meta = track_metadata("Album", "Artist", "Track", 1);
    meta.artist = Some("".to_string());
    meta.album_artist = Some("   ".to_string());
    insert_metadata(&mut conn, &meta, &dir.utf8_join("track1.flac"))
        .await
        .unwrap();

    assert_eq!(count_rows(&pool, "artist").await, 1);
    let (name,): (String,) = sqlx::query_as("SELECT name FROM artist")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(name, "Unknown Artist");
    let (override_,): (String,) = sqlx::query_as("SELECT artist_display_override FROM album")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(override_, "");
}

#[tokio::test]
async fn update_metadata_artist_sort_alone_does_not_link_real_artist() {
    let (dir, pool) = create_test_pool("db-test").await;
    let mut conn = pool.acquire().await.unwrap();

    let mut tagged = track_metadata("Real Album", "The Beatles", "Track", 1);
    tagged.artist_sort = Some("Beatles, The".to_string());
    insert_metadata(&mut conn, &tagged, &dir.utf8_join("track1.flac"))
        .await
        .unwrap();

    let mut bare = track_metadata("Mystery Album", "Artist", "Track", 1);
    bare.artist = None;
    bare.album_artist = None;
    bare.artist_sort = Some("Beatles, The".to_string());
    insert_metadata(&mut conn, &bare, &dir.utf8_join("track2.flac"))
        .await
        .unwrap();

    let (name,): (String,) = sqlx::query_as(
        "SELECT ar.name FROM album_artist aa
             JOIN artist ar ON ar.id = aa.artist_id
             JOIN album al ON al.id = aa.album_id
             WHERE al.title = 'Mystery Album'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(name, "Unknown Artist");

    let (count,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM album_artist aa
             JOIN artist ar ON ar.id = aa.artist_id
             WHERE ar.name = 'The Beatles'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(count, 1);
}

async fn write(
    conn: &mut SqliteConnection,
    meta: &Metadata,
    path: &Utf8Path,
    caches: &mut WriteCaches,
) -> TrackWriteOutcome {
    update_metadata(conn, meta, path, 100, &FileArt::default(), false, caches)
        .await
        .unwrap()
}

async fn force_write(conn: &mut SqliteConnection, meta: &Metadata, path: &Utf8Path) {
    let mut caches = WriteCaches::default();
    update_metadata(
        conn,
        meta,
        path,
        100,
        &FileArt::default(),
        true,
        &mut caches,
    )
    .await
    .unwrap();
    flush_album_artists(conn, &mut ArtistMatcher::new(), &mut caches.pending_albums)
        .await
        .unwrap();
    flush_track_artists(conn, &mut ArtistMatcher::new(), &mut caches.pending_tracks)
        .await
        .unwrap();
}

async fn assert_track_release_date(pool: &SqlitePool, date: &str, precision: Option<i32>) {
    let (stored_date, stored_precision): (Option<String>, Option<i32>) =
        sqlx::query_as("SELECT release_date, date_precision FROM track")
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(stored_date.as_deref(), Some(date));
    assert_eq!(stored_precision, precision);
}

fn track_path(dir: &TestDir, folder: &str, file: &str) -> Utf8PathBuf {
    let folder = dir.join(folder);
    std::fs::create_dir_all(&folder).unwrap();
    Utf8PathBuf::from_path_buf(folder.join(file)).unwrap()
}

async fn sole_claim(conn: &mut SqliteConnection) -> String {
    let (path,): (String,) = sqlx::query_as("SELECT path FROM album_path")
        .fetch_one(conn)
        .await
        .unwrap();
    path
}

#[tokio::test]
async fn update_metadata_heals_stale_album_path_claim() {
    let (dir, pool) = create_test_pool("db-heal-test").await;
    let mut conn = pool.acquire().await.unwrap();

    let path_a = track_path(&dir, "a", "track1.flac");
    let path_b1 = track_path(&dir, "b", "track1.flac");
    let path_b2 = track_path(&dir, "b", "track2.flac");

    let mut meta1 = track_metadata("Album", "Artist", "Track 1", 1);
    meta1.disc_current = Some(1);
    insert_metadata(&mut conn, &meta1, &path_a).await.unwrap();

    // disc 2 的过期认领——该文件夹里没有任何 disc 2 行
    let stale = dir.utf8_join("stale");
    let (album_id,): (i64,) = sqlx::query_as("SELECT id FROM album")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    sqlx::query("INSERT INTO album_path (album_id, path, disc_num) VALUES ($1, $2, 2)")
        .bind(album_id)
        .bind(stale.as_str())
        .execute(&mut *conn)
        .await
        .unwrap();

    let mut caches = WriteCaches::default();

    let mut meta2 = track_metadata("Album", "Artist", "Track 1", 1);
    meta2.disc_current = Some(2);
    let outcome = write(&mut conn, &meta2, &path_b1, &mut caches).await;
    assert!(matches!(outcome, TrackWriteOutcome::Written));

    // 同一次扫描里的第二个 disc 2 文件必须经由缓存看到更新后的认领
    let mut meta3 = track_metadata("Album", "Artist", "Track 2", 2);
    meta3.disc_current = Some(2);
    let outcome = write(&mut conn, &meta3, &path_b2, &mut caches).await;
    assert!(matches!(outcome, TrackWriteOutcome::Written));

    let claim: (String,) =
        sqlx::query_as("SELECT path FROM album_path WHERE album_id = $1 AND disc_num = 2")
            .bind(album_id)
            .fetch_one(&mut *conn)
            .await
            .unwrap();
    assert_eq!(claim.0, path_b1.parent().unwrap().as_str());
    assert_eq!(count_rows(&pool, "track").await, 3);
}

#[tokio::test]
async fn update_metadata_rejects_genuine_duplicate_folder() {
    let (dir, pool) = create_test_pool("db-dup-test").await;
    let mut conn = pool.acquire().await.unwrap();

    let path_a = track_path(&dir, "a", "track1.flac");
    let path_b = track_path(&dir, "b", "track1.flac");

    // 两个文件夹在磁盘上都有音频文件：真重复副本
    std::fs::write(&path_a, b"").unwrap();
    std::fs::write(&path_b, b"").unwrap();

    let meta = track_metadata("Album", "Artist", "Track 1", 1);
    insert_metadata(&mut conn, &meta, &path_a).await.unwrap();

    let outcome = write(&mut conn, &meta, &path_b, &mut WriteCaches::default()).await;
    assert_eq!(outcome, TrackWriteOutcome::SkippedDuplicateFolder);

    assert_eq!(count_rows(&pool, "track").await, 1);
    assert_eq!(
        sole_claim(&mut conn).await,
        path_a.parent().unwrap().as_str()
    );
}

#[tokio::test]
async fn update_metadata_populated_check_matches_case_variant_claim() {
    let (dir, pool) = create_test_pool("db-case-populated-test").await;
    if !crate::scan::fs_case::is_case_insensitive(&dir.utf8_path()) {
        return;
    }
    let mut conn = pool.acquire().await.unwrap();

    let path_a = track_path(&dir, "Claimed", "track1.flac");
    // 认领文件夹在磁盘上仍有音频文件（大小写不敏感卷上 lower 指向同一目录）
    std::fs::write(&path_a, b"").unwrap();

    let meta = track_metadata("Album", "Artist", "Track 1", 1);
    insert_metadata(&mut conn, &meta, &path_a).await.unwrap();

    // 在大小写不敏感的卷上是同一个文件夹，但路径字符串不同
    let lower = dir.utf8_join("claimed");
    sqlx::query("UPDATE album_path SET path = $1")
        .bind(lower.as_str())
        .execute(&mut *conn)
        .await
        .unwrap();

    let path_b = track_path(&dir, "Other", "track1.flac");

    // 全新的缓存，好让认领从数据库读出来
    let outcome = write(&mut conn, &meta, &path_b, &mut WriteCaches::default()).await;

    assert_eq!(outcome, TrackWriteOutcome::SkippedDuplicateFolder);
    assert_eq!(count_rows(&pool, "track").await, 1);
    assert_eq!(sole_claim(&mut conn).await, lower.as_str());
}

/// 认领的文件夹在磁盘上已拿不出音频文件（从未监视位置移入的专辑：源行没有任何
/// 事件清理）时，认领让给新位置而不是拒绝——按 DB 行拒绝会被写进扫描记录，目标
/// 文件从此被所有扫描跳过，专辑静默永久丢失。
#[tokio::test]
async fn update_metadata_reclaims_album_path_when_claimed_folder_lost_its_files() {
    let (dir, pool) = create_test_pool("db-stale-claim-test").await;
    let mut conn = pool.acquire().await.unwrap();

    // 目录 F：真文件入库，随后物理删除文件——DB 行与认领仍在（没有事件清理它）
    let path_a = track_path(&dir, "a", "track1.flac");
    std::fs::write(&path_a, b"").unwrap();

    let meta1 = track_metadata("Album", "Artist", "Track 1", 1);
    insert_metadata(&mut conn, &meta1, &path_a).await.unwrap();

    std::fs::remove_file(&path_a).unwrap();

    let mut caches = WriteCaches::default();

    // 同元数据出现在目录 G：磁盘探测判定 F 是陈旧认领，让位给 G
    let path_b1 = track_path(&dir, "b", "track1.flac");
    let outcome = write(&mut conn, &meta1, &path_b1, &mut caches).await;
    assert!(matches!(outcome, TrackWriteOutcome::Written));

    // 同一次扫描里 G 的第二个文件经由缓存看到修复后的认领
    let path_b2 = track_path(&dir, "b", "track2.flac");
    let meta2 = track_metadata("Album", "Artist", "Track 2", 2);
    let outcome = write(&mut conn, &meta2, &path_b2, &mut caches).await;
    assert!(matches!(outcome, TrackWriteOutcome::Written));

    assert_eq!(
        sole_claim(&mut conn).await,
        path_b1.parent().unwrap().as_str()
    );
    // F 的陈旧行仍在（清理由全量扫描负责），G 的两行已入库
    assert_eq!(count_rows(&pool, "track").await, 3);
}

#[tokio::test]
async fn update_metadata_writes_album_less_track() {
    let (dir, pool) = create_test_pool("db-noalbum-test").await;
    let mut conn = pool.acquire().await.unwrap();
    let path = dir.utf8_join("track.flac");

    let mut meta = track_metadata("Album", "Artist", "Track", 1);
    meta.album = None;

    let mut caches = WriteCaches::default();
    let outcome = write(&mut conn, &meta, &path, &mut caches).await;
    assert!(matches!(outcome, TrackWriteOutcome::Written));

    assert_eq!(count_rows(&pool, "album").await, 0);
    assert_eq!(count_rows(&pool, "album_path").await, 0);
    assert_eq!(count_rows(&pool, "track").await, 1);
    let (album_id,): (Option<i64>,) = sqlx::query_as("SELECT album_id FROM track")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(album_id, None);

    flush_track_artists(
        &mut conn,
        &mut ArtistMatcher::new(),
        &mut caches.pending_tracks,
    )
    .await
    .unwrap();
    assert_eq!(count_rows(&pool, "track_artist").await, 1);
    let (name,): (String,) = sqlx::query_as("SELECT name FROM artist")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(name, "Artist");
}

/// 合法的小 PNG；颜色不同则字节与哈希都不同。
fn solid_png(r: u8, g: u8, b: u8) -> Vec<u8> {
    let img = image::RgbImage::from_pixel(16, 16, image::Rgb([r, g, b]));
    let mut buf = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut buf, image::ImageFormat::Png)
        .unwrap();
    buf.into_inner()
}

/// 造一枚已成功处理的封面候选：processed 必须就绪——get_or_create_artwork 只有
/// 拿到数据才会为未见过的哈希建 artwork 行（repository.rs `let data = data?`）。
fn staged_art(bytes: Vec<u8>, source: ArtSource) -> ScannedArt {
    let hash = xxh3_64(&bytes);
    let (image, thumb) = process_owned_album_art(RawArt::Owned(bytes.into_boxed_slice())).unwrap();
    ScannedArt {
        raw: None,
        processed: Some(Arc::new(ProcessedArt { image, thumb })),
        hash,
        source,
    }
}

fn folder_only_art(bytes: Vec<u8>) -> FileArt {
    FileArt {
        folder: Some(staged_art(bytes, ArtSource::Folder(1))),
        ..FileArt::default()
    }
}

fn embedded_only_art(bytes: Vec<u8>) -> FileArt {
    FileArt {
        embedded: Some(staged_art(bytes, ArtSource::Embedded)),
        ..FileArt::default()
    }
}

/// 观察到文件夹封面却暂存不出 artwork 行（解码失败的坏 cover.jpg）：
/// folder 在场但无 processed，stage 后得到 None。
fn unstaged_folder_art() -> FileArt {
    FileArt {
        folder: Some(ScannedArt {
            raw: None,
            processed: None,
            hash: 0xDEAD_BEEF,
            source: ArtSource::Folder(1),
        }),
        representative: true,
        ..FileArt::default()
    }
}

async fn track_artwork_id(pool: &SqlitePool, location: &str) -> Option<i64> {
    let (artwork_id,): (Option<i64>,) =
        sqlx::query_as("SELECT artwork_id FROM track WHERE location = $1")
            .bind(location)
            .fetch_one(pool)
            .await
            .unwrap();
    artwork_id
}

/// 无专辑曲目删掉 cover.jpg 后重扫：曲目封面链接必须就地清掉。无专辑曲目不在
/// finalize 的按专辑收尾范围内（touched 只收专辑 id），update_metadata 是唯一
/// 写点；对照曲目证明清的是本行而非全体无专辑曲目。
#[tokio::test]
async fn update_metadata_clears_album_less_track_art_when_cover_disappears() {
    let (dir, pool) = create_test_pool("db-noalbum-art-test").await;
    let mut conn = pool.acquire().await.unwrap();

    let mut meta = track_metadata("Album", "Artist", "Track", 1);
    meta.album = None; // track_current = 1 → 代表曲目

    let gone = dir.utf8_join("gone.flac");
    let kept = dir.utf8_join("kept.flac");
    let mut caches = WriteCaches::default();

    // 第一轮：两首无专辑曲目各自持有不同的文件夹封面
    update_metadata(
        &mut conn,
        &meta,
        &gone,
        100,
        &folder_only_art(solid_png(255, 0, 0)),
        false,
        &mut caches,
    )
    .await
    .unwrap();
    update_metadata(
        &mut conn,
        &meta,
        &kept,
        100,
        &folder_only_art(solid_png(0, 255, 0)),
        false,
        &mut caches,
    )
    .await
    .unwrap();
    assert!(track_artwork_id(&pool, gone.as_str()).await.is_some());
    assert!(track_artwork_id(&pool, kept.as_str()).await.is_some());

    // gone 的 cover.jpg 被删除后重扫：代表曲目查过文件夹且内嵌/文件夹皆无
    update_metadata(
        &mut conn,
        &meta,
        &gone,
        100,
        &FileArt {
            representative: true,
            ..FileArt::default()
        },
        false,
        &mut caches,
    )
    .await
    .unwrap();

    assert_eq!(track_artwork_id(&pool, gone.as_str()).await, None);
    assert!(track_artwork_id(&pool, kept.as_str()).await.is_some());
}

/// 封面状态未被证明消失时不得清：非代表曲目没查过文件夹（folder 为 None 只是
/// "没查"），坏 cover.jpg 观察到了却暂存不出行——两者都保留现状，与 finalize
/// 对专辑"候选哈希无行则保留现有封面"的约定同源。
#[tokio::test]
async fn update_metadata_keeps_album_less_art_when_cover_state_unproven() {
    let (dir, pool) = create_test_pool("db-noalbum-keep-test").await;
    let mut conn = pool.acquire().await.unwrap();

    let mut meta = track_metadata("Album", "Artist", "Track", 1);
    meta.album = None;

    let unexamined = dir.utf8_join("unexamined.flac");
    let corrupt = dir.utf8_join("corrupt.flac");
    let mut caches = WriteCaches::default();

    // unexamined 的封面来自内嵌（生产中非代表曲目只可能这样拿到封面）
    update_metadata(
        &mut conn,
        &meta,
        &unexamined,
        100,
        &embedded_only_art(solid_png(10, 20, 30)),
        false,
        &mut caches,
    )
    .await
    .unwrap();
    // corrupt 的封面来自文件夹
    update_metadata(
        &mut conn,
        &meta,
        &corrupt,
        100,
        &folder_only_art(solid_png(40, 50, 60)),
        false,
        &mut caches,
    )
    .await
    .unwrap();
    assert!(track_artwork_id(&pool, unexamined.as_str()).await.is_some());
    assert!(track_artwork_id(&pool, corrupt.as_str()).await.is_some());

    // 非代表曲目重扫（FileArt::default 的 representative=false）：文件夹未被检查
    update_metadata(
        &mut conn,
        &meta,
        &unexamined,
        100,
        &FileArt::default(),
        false,
        &mut caches,
    )
    .await
    .unwrap();
    // 代表曲目重扫，cover.jpg 在场但解码失败
    update_metadata(
        &mut conn,
        &meta,
        &corrupt,
        100,
        &unstaged_folder_art(),
        false,
        &mut caches,
    )
    .await
    .unwrap();

    assert!(track_artwork_id(&pool, unexamined.as_str()).await.is_some());
    assert!(track_artwork_id(&pool, corrupt.as_str()).await.is_some());
}

/// 暂存封面时的一次数据库错误不得在本次扫描内被记忆化。旧实现把 `None` 一并写进
/// `caches.art_ids`：第一首曲目暂存失败之后，同一次扫描里带同一张封面的后续曲目
/// 全部不再重试——一次抖动固化成「该哈希本趟扫描永久无封面」，且不进
/// `ScanFailures`，只有一行 warn。触发器扮演被 `logged()` 抑掉的那次写入失败；
/// 撤掉之后，同一份缓存必须重试并建出封面行。
#[tokio::test]
async fn update_metadata_retries_art_staging_after_transient_db_failure() {
    let (dir, pool) = create_test_pool("db-stage-retry-test").await;
    let mut conn = pool.acquire().await.unwrap();
    sqlx::query(
        "CREATE TRIGGER reject_artwork BEFORE INSERT ON artwork
         BEGIN SELECT RAISE(ABORT, 'injected'); END",
    )
    .execute(&mut *conn)
    .await
    .unwrap();

    let art = embedded_only_art(solid_png(255, 0, 0));
    let mut caches = WriteCaches::default();
    let first = dir.utf8_join("t1.flac");
    update_metadata(
        &mut conn,
        &track_metadata("Album", "Artist", "Track 1", 1),
        &first,
        100,
        &art,
        false,
        &mut caches,
    )
    .await
    .unwrap();

    // 暂存失败：曲目行照常入库（哈希留着），但没有可指向的封面行，专辑也没有临时封面
    assert_eq!(count_rows(&pool, "track").await, 1);
    assert_eq!(count_rows(&pool, "artwork").await, 0);
    assert_eq!(track_artwork_id(&pool, first.as_str()).await, None);
    let (album_art,): (Option<i64>,) = sqlx::query_as("SELECT artwork_id FROM album")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(album_art, None);

    sqlx::query("DROP TRIGGER reject_artwork")
        .execute(&mut *conn)
        .await
        .unwrap();

    // 同一次扫描的下一首曲目带同一张封面：必须重试成功
    let second = dir.utf8_join("t2.flac");
    update_metadata(
        &mut conn,
        &track_metadata("Album", "Artist", "Track 2", 2),
        &second,
        100,
        &art,
        false,
        &mut caches,
    )
    .await
    .unwrap();

    assert_eq!(count_rows(&pool, "artwork").await, 1);
    let artwork_id = track_artwork_id(&pool, second.as_str()).await.unwrap();
    let (album_art,): (Option<i64>,) = sqlx::query_as("SELECT artwork_id FROM album")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(album_art, Some(artwork_id));
    // 失败那一首的链接要等下一轮扫描才补：那轮用的是全新的缓存
    assert_eq!(track_artwork_id(&pool, first.as_str()).await, None);

    let mut next_scan = WriteCaches::default();
    update_metadata(
        &mut conn,
        &track_metadata("Album", "Artist", "Track 1", 1),
        &first,
        100,
        &art,
        false,
        &mut next_scan,
    )
    .await
    .unwrap();
    assert_eq!(
        track_artwork_id(&pool, first.as_str()).await,
        Some(artwork_id)
    );
}

#[tokio::test]
async fn update_metadata_claims_multi_artist_single() {
    let (dir, pool) = create_test_pool("db-single-claim-test").await;
    let mut conn = pool.acquire().await.unwrap();
    let path = dir.utf8_join("track.flac");

    let mut meta = track_metadata(
        "Album",
        "Porter Robinson (feat. Frost Children)",
        "Track",
        1,
    );
    meta.album = None;
    meta.artists = names(&["Porter Robinson", "Frost Children"]);
    meta.artist_sort = Some("Robinson, Porter; Frost Children".to_string());
    meta.album_artist_keys = names(&["Robinson, Porter", "Frost Children"]);

    let mut caches = WriteCaches::default();
    write(&mut conn, &meta, &path, &mut caches).await;
    flush_track_artists(
        &mut conn,
        &mut ArtistMatcher::new(),
        &mut caches.pending_tracks,
    )
    .await
    .unwrap();

    let artists: Vec<(String, String)> = sqlx::query_as(
        "SELECT ar.name, ar.name_sortable FROM track_artist ta
             JOIN artist ar ON ar.id = ta.artist_id
             ORDER BY ar.name",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        artists,
        [
            ("Frost Children".to_string(), "Frost Children".to_string()),
            (
                "Porter Robinson".to_string(),
                "Robinson, Porter".to_string()
            )
        ]
    );
}

#[tokio::test]
async fn update_metadata_retag_removes_dropped_single_artists() {
    let (dir, pool) = create_test_pool("db-single-retag-test").await;
    let mut conn = pool.acquire().await.unwrap();
    let path = dir.utf8_join("track.flac");

    let mut meta = track_metadata(
        "Album",
        "Porter Robinson (feat. Frost Children)",
        "Track",
        1,
    );
    meta.album = None;
    meta.artists = names(&["Porter Robinson", "Frost Children"]);
    insert_metadata(&mut conn, &meta, &path).await.unwrap();
    assert_eq!(count_rows(&pool, "track_artist").await, 2);

    meta.artists = names(&["Porter Robinson"]);
    insert_metadata(&mut conn, &meta, &path).await.unwrap();

    assert_eq!(count_rows(&pool, "track_artist").await, 1);
    sweep_orphan_artists(&pool).await;
    assert_eq!(count_rows(&pool, "artist").await, 1);
    let (name,): (String,) = sqlx::query_as("SELECT name FROM artist")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(name, "Porter Robinson");
}

#[tokio::test]
async fn update_metadata_writes_artists_for_album_track() {
    // 语义翻转（上游 16904fd / 迁移 20261031090000）：专辑曲目的曲目级署名
    // 不再被 adopt 触发器清空，扫描对全部曲目维护 track_artist——专辑级与
    // 曲目级是并列的信贷来源，旧断言「收编即清空」钉的是被上游定为 bug 的
    // 行为。
    let (dir, pool) = create_test_pool("db-album-track-artists-test").await;
    let mut conn = pool.acquire().await.unwrap();
    let path = dir.utf8_join("track.flac");

    let mut meta = track_metadata("Real Album", "Main Artist feat. Guest Artist", "Track", 1);
    meta.artists = names(&["Main Artist", "Guest Artist"]);
    meta.album_artist_keys = names(&["Main Artist"]);
    insert_metadata(&mut conn, &meta, &path).await.unwrap();

    assert_eq!(count_rows(&pool, "track_artist").await, 2);
    assert_eq!(count_rows(&pool, "album_artist").await, 1);
    assert_eq!(count_rows(&pool, "artist").await, 2);

    let track_artists: Vec<(String,)> = sqlx::query_as(
        "SELECT a.name
         FROM track_artist ta
         JOIN artist a ON a.id = ta.artist_id
         ORDER BY a.name",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        track_artists,
        [("Guest Artist".to_string(),), ("Main Artist".to_string(),)]
    );
}

#[tokio::test]
async fn update_metadata_stores_track_release_date() {
    let (dir, pool) = create_test_pool("db-track-date-test").await;
    let mut conn = pool.acquire().await.unwrap();
    let path = dir.utf8_join("track.flac");

    let mut meta = track_metadata("Album", "Artist", "Track", 1);
    meta.album = None;
    meta.date = Some(Utc.with_ymd_and_hms(1995, 6, 24, 0, 0, 0).single().unwrap());
    write(&mut conn, &meta, &path, &mut WriteCaches::default()).await;

    assert_track_release_date(&pool, "1995-06-24", Some(DATE_PRECISION_FULL_DATE)).await;
}

#[tokio::test]
async fn update_metadata_stores_year_only_track_release_date() {
    let (dir, pool) = create_test_pool("db-track-year-test").await;
    let mut conn = pool.acquire().await.unwrap();
    let path = dir.utf8_join("track.flac");

    let mut meta = track_metadata("Album", "Artist", "Track", 1);
    meta.album = None;
    meta.year = Some(1995);
    write(&mut conn, &meta, &path, &mut WriteCaches::default()).await;

    assert_track_release_date(&pool, "1995-01-01", Some(DATE_PRECISION_YEAR)).await;
}

/// 先写别名再写规范名，以及反过来写。两种顺序都应当只得到一个歌手。
async fn assert_alias_merge(prefix: &str, alias_first: bool) {
    let (dir, pool) = create_test_pool(prefix).await;
    let mut conn = pool.acquire().await.unwrap();

    let mut alias = track_metadata("Alias Album", "TR-i", "Track 1", 1);
    alias.artist_sort = Some("Rundgren, Todd".to_string());
    let mut canonical = track_metadata("Canonical Album", "Todd Rundgren", "Track 1", 1);
    canonical.artist_sort = Some("Rundgren, Todd".to_string());

    let (first, second) = if alias_first {
        (&alias, &canonical)
    } else {
        (&canonical, &alias)
    };
    insert_metadata(&mut conn, first, &dir.utf8_join("track1.flac"))
        .await
        .unwrap();
    insert_metadata(&mut conn, second, &dir.utf8_join("track2.flac"))
        .await
        .unwrap();

    assert_eq!(count_rows(&pool, "artist").await, 1);
    let (name,): (String,) = sqlx::query_as("SELECT name FROM artist")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(name, "Todd Rundgren");

    let (display,): (String,) =
        sqlx::query_as("SELECT artist_display_override FROM album WHERE title = 'Alias Album'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(display, "TR-i");

    assert_eq!(count_rows(&pool, "album_artist").await, 2);
}

#[tokio::test]
async fn update_metadata_merges_aliases_by_sort_name() {
    assert_alias_merge("db-alias-test", true).await;
}

#[tokio::test]
async fn update_metadata_unclaimed_sort_key_falls_back_to_display_name() {
    let (dir, pool) = create_test_pool("db-unclaimed-test").await;
    let mut conn = pool.acquire().await.unwrap();

    let mut alias = track_metadata("Alias Album", "TR-i", "Track 1", 1);
    alias.artists = names(&["TR-i"]);
    alias.artist_sort = Some("Rundgren, Todd".to_string());
    alias.album_artist_keys = names(&["Rundgren, Todd"]);
    insert_metadata(&mut conn, &alias, &dir.utf8_join("track1.flac"))
        .await
        .unwrap();

    assert_eq!(count_rows(&pool, "artist").await, 1);
    let (name,): (String,) = sqlx::query_as("SELECT name FROM artist")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(name, "TR-i");
}

#[tokio::test]
async fn update_metadata_unclaimed_sort_key_alias_still_merges() {
    let (dir, pool) = create_test_pool("db-unclaimed-alias-test").await;
    let mut conn = pool.acquire().await.unwrap();

    let mut alias = track_metadata("Alias Album", "TR-i", "Track 1", 1);
    alias.artists = names(&["TR-i"]);
    alias.artist_sort = Some("Rundgren, Todd".to_string());
    alias.album_artist_keys = names(&["Rundgren, Todd"]);
    insert_metadata(&mut conn, &alias, &dir.utf8_join("track1.flac"))
        .await
        .unwrap();
    assert_eq!(count_rows(&pool, "artist").await, 1);

    let mut canonical = track_metadata("Canonical Album", "Todd Rundgren", "Track 1", 1);
    canonical.artists = names(&["Todd Rundgren"]);
    canonical.artist_sort = Some("Rundgren, Todd".to_string());
    insert_metadata(&mut conn, &canonical, &dir.utf8_join("track2.flac"))
        .await
        .unwrap();

    assert_eq!(count_rows(&pool, "artist").await, 1);
    let (name, sort): (String, String) = sqlx::query_as("SELECT name, name_sortable FROM artist")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(name, "Todd Rundgren");
    assert_eq!(sort, "Rundgren, Todd");
}

#[tokio::test]
async fn update_metadata_alias_merge_is_order_independent() {
    assert_alias_merge("db-alias-rev-test", false).await;
}

#[tokio::test]
async fn update_metadata_upgrades_artist_sort_on_name_adoption() {
    let (dir, pool) = create_test_pool("db-sort-upgrade-test").await;
    let mut conn = pool.acquire().await.unwrap();

    let meta = track_metadata("Album 1", "TR-i", "Track 1", 1);
    insert_metadata(&mut conn, &meta, &dir.utf8_join("track1.flac"))
        .await
        .unwrap();

    let mut tagged = track_metadata("Album 2", "TR-i", "Track 1", 1);
    tagged.artist_sort = Some("Rundgren, Todd".to_string());
    insert_metadata(&mut conn, &tagged, &dir.utf8_join("track2.flac"))
        .await
        .unwrap();

    let mut canonical = track_metadata("Album 3", "Todd Rundgren", "Track 1", 1);
    canonical.artist_sort = Some("Rundgren, Todd".to_string());
    insert_metadata(&mut conn, &canonical, &dir.utf8_join("track3.flac"))
        .await
        .unwrap();

    assert_eq!(count_rows(&pool, "artist").await, 1);
    let (name, sort): (String, String) = sqlx::query_as("SELECT name, name_sortable FROM artist")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(name, "Todd Rundgren");
    assert_eq!(sort, "Rundgren, Todd");
}

#[tokio::test]
async fn update_metadata_links_multiple_artists_from_artists_tag() {
    let (dir, pool) = create_test_pool("db-multi-test").await;
    let mut conn = pool.acquire().await.unwrap();

    let mut meta = track_metadata("Album", "Mark Pritchard & Thom Yorke", "Track 1", 1);
    meta.artists = names(&["Thom Yorke", "Mark Pritchard"]);
    meta.album_artist = None;
    insert_metadata(&mut conn, &meta, &dir.utf8_join("track1.flac"))
        .await
        .unwrap();

    assert_eq!(count_rows(&pool, "artist").await, 2);
    assert_eq!(count_rows(&pool, "album_artist").await, 2);

    for artist in ["Thom Yorke", "Mark Pritchard"] {
        let (count,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM album al
                 JOIN album_artist aa ON aa.album_id = al.id
                 JOIN artist ar ON ar.id = aa.artist_id
                 WHERE ar.name = $1",
        )
        .bind(artist)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(count, 1, "missing album for {artist}");
    }
}

#[tokio::test]
async fn update_metadata_splits_multi_artists_despite_combined_sort() {
    let (dir, pool) = create_test_pool("db-combined-sort-test").await;
    let mut conn = pool.acquire().await.unwrap();
    let path = dir.utf8_join("track1.flac");

    let mut meta = track_metadata("Album", "Mark Pritchard & Thom Yorke", "Track 1", 1);
    meta.artist_sort = Some("Pritchard, Mark & Yorke, Thom".to_string());
    meta.album_artist = None;
    insert_metadata(&mut conn, &meta, &path).await.unwrap();
    assert_eq!(count_rows(&pool, "artist").await, 1);

    meta.artists = names(&["Mark Pritchard", "Thom Yorke"]);
    insert_metadata(&mut conn, &meta, &path).await.unwrap();
    assert_eq!(count_rows(&pool, "album_artist").await, 2);

    sweep_orphan_artists(&pool).await;
    assert_eq!(count_rows(&pool, "artist").await, 2);
    for artist in ["Thom Yorke", "Mark Pritchard"] {
        let (count,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM album_artist aa
                 JOIN artist ar ON ar.id = aa.artist_id
                 WHERE ar.name = $1",
        )
        .bind(artist)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(count, 1, "missing album for {artist}");
    }
}

#[tokio::test]
async fn update_metadata_recompute_removes_dropped_artists() {
    let (dir, pool) = create_test_pool("db-recompute-test").await;
    let mut conn = pool.acquire().await.unwrap();
    let path = dir.utf8_join("track1.flac");

    let mut meta = track_metadata("Album", "Mark Pritchard & Thom Yorke", "Track 1", 1);
    meta.artists = names(&["Thom Yorke", "Mark Pritchard"]);
    meta.album_artist = None;
    insert_metadata(&mut conn, &meta, &path).await.unwrap();
    assert_eq!(count_rows(&pool, "album_artist").await, 2);

    meta.artists = names(&["Thom Yorke"]);
    insert_metadata(&mut conn, &meta, &path).await.unwrap();
    assert_eq!(count_rows(&pool, "album_artist").await, 1);

    sweep_orphan_artists(&pool).await;
    assert_eq!(count_rows(&pool, "artist").await, 1);
}

#[tokio::test]
async fn update_metadata_retag_rebuilds_old_album_artists() {
    let (dir, pool) = create_test_pool("db-retag-album-test").await;
    let mut conn = pool.acquire().await.unwrap();
    let path1 = dir.utf8_join("track1.flac");
    let path2 = dir.utf8_join("track2.flac");

    let mut meta1 = track_metadata("Album A", "Artist X", "Track 1", 1);
    meta1.artists = names(&["Artist X"]);
    let mut meta2 = track_metadata("Album A", "Artist Y", "Track 2", 2);
    meta2.artists = names(&["Artist Y"]);
    insert_metadata(&mut conn, &meta1, &path1).await.unwrap();
    insert_metadata(&mut conn, &meta2, &path2).await.unwrap();
    assert_eq!(count_rows(&pool, "album_artist").await, 2);

    meta1.album = Some("Album B".to_string());
    insert_metadata(&mut conn, &meta1, &path1).await.unwrap();

    let links: Vec<(String, String)> = sqlx::query_as(
        "SELECT al.title, ar.name FROM album_artist aa
             JOIN album al ON al.id = aa.album_id
             JOIN artist ar ON ar.id = aa.artist_id
             ORDER BY al.title",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        links,
        [
            ("Album A".to_string(), "Artist Y".to_string()),
            ("Album B".to_string(), "Artist X".to_string())
        ]
    );
}

#[tokio::test]
async fn recompute_recreates_artist_deleted_with_its_last_link() {
    let (dir, pool) = create_test_pool("db-evict-test").await;
    let mut conn = pool.acquire().await.unwrap();
    let path = dir.utf8_join("track.flac");

    // 共用同一个 matcher，所以第二次重算时 Artist Y 已经在缓存里
    let mut caches = WriteCaches::default();
    let mut matcher = ArtistMatcher::new();

    let mut meta = track_metadata("Album", "Artist X", "Track 1", 1);
    meta.artists = names(&["Artist X", "Artist Y"]);
    write(&mut conn, &meta, &path, &mut caches).await;
    flush_album_artists(&mut conn, &mut matcher, &mut caches.pending_albums)
        .await
        .unwrap();
    assert_eq!(count_rows(&pool, "artist").await, 2);

    meta.artists = names(&["Artist X"]);
    write(&mut conn, &meta, &path, &mut caches).await;
    flush_album_artists(&mut conn, &mut matcher, &mut caches.pending_albums)
        .await
        .unwrap();
    assert_eq!(count_rows(&pool, "artist").await, 1);

    let id = matcher.resolve(&mut conn, "Artist Y", None).await.unwrap();
    let (stored,): (i64,) = sqlx::query_as("SELECT id FROM artist WHERE name = 'Artist Y'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(id, stored);
}

#[tokio::test]
async fn update_metadata_excludes_featured_artists_from_album_links() {
    let (dir, pool) = create_test_pool("db-featured-test").await;
    let mut conn = pool.acquire().await.unwrap();
    let path = dir.utf8_join("track1.flac");

    let mut meta = track_metadata("Album", "Main Artist", "Track 1", 1);
    meta.artists = names(&["Main Artist", "Featured Guy"]);
    meta.artist_sort = Some("Artist, Main".to_string());
    meta.album_artist = None;
    insert_metadata(&mut conn, &meta, &path).await.unwrap();

    assert_eq!(count_rows(&pool, "album_artist").await, 1);
    let (name,): (String,) = sqlx::query_as(
        "SELECT ar.name FROM album_artist aa JOIN artist ar ON ar.id = aa.artist_id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(name, "Main Artist");

    meta.artist_sort = Some("Artist, Main & Guy, Featured".to_string());
    insert_metadata(&mut conn, &meta, &path).await.unwrap();
    assert_eq!(count_rows(&pool, "album_artist").await, 2);

    meta.artist_sort = Some("Artist, Main".to_string());
    insert_metadata(&mut conn, &meta, &path).await.unwrap();
    assert_eq!(count_rows(&pool, "album_artist").await, 1);
}

#[tokio::test]
async fn list_albums_sorts_by_artist_sort_not_display() {
    let (dir, pool) = create_test_pool("db-albumsort-test").await;
    let mut conn = pool.acquire().await.unwrap();

    let mut zebra = track_metadata("Zebra Album", "Zebra Display", "Track 1", 1);
    zebra.artist_sort = Some("Alpha Sort".to_string());
    insert_metadata(&mut conn, &zebra, &dir.utf8_join("track1.flac"))
        .await
        .unwrap();
    let mut alpha = track_metadata("Alpha Album", "Alpha Display", "Track 1", 1);
    alpha.artist_sort = Some("Zulu Sort".to_string());
    insert_metadata(&mut conn, &alpha, &dir.utf8_join("track2.flac"))
        .await
        .unwrap();

    let ordered = crate::db::list_albums(&pool, crate::db::AlbumSortMethod::ArtistAsc)
        .await
        .unwrap();
    let titles: Vec<String> = ordered.into_iter().map(|(_, title)| title).collect();
    assert_eq!(titles, ["Zebra Album", "Alpha Album"]);
}

#[tokio::test]
async fn update_metadata_links_display_artist_without_artists_tag() {
    let (dir, pool) = create_test_pool("db-single-test").await;
    let mut conn = pool.acquire().await.unwrap();

    let meta = track_metadata("Album", "Artist", "Track 1", 1);
    insert_metadata(&mut conn, &meta, &dir.utf8_join("track1.flac"))
        .await
        .unwrap();

    assert_eq!(count_rows(&pool, "artist").await, 1);
    assert_eq!(count_rows(&pool, "album_artist").await, 1);
}

#[tokio::test]
async fn delete_track_cleans_album_junction_and_orphan_artist() {
    let (dir, pool) = create_test_pool("db-cleanup-test").await;
    let mut conn = pool.acquire().await.unwrap();

    let meta = track_metadata("Album", "Artist", "Track 1", 1);
    insert_metadata(&mut conn, &meta, &dir.utf8_join("track1.flac"))
        .await
        .unwrap();

    sqlx::query("DELETE FROM track")
        .execute(&mut *conn)
        .await
        .unwrap();

    assert_eq!(count_rows(&pool, "album").await, 0);
    assert_eq!(count_rows(&pool, "album_artist").await, 0);

    sweep_orphan_artists(&pool).await;
    assert_eq!(count_rows(&pool, "artist").await, 0);
}

#[tokio::test]
async fn delete_track_keeps_artist_with_other_albums() {
    let (dir, pool) = create_test_pool("db-cleanup-keep-test").await;
    let mut conn = pool.acquire().await.unwrap();

    let meta1 = track_metadata("Album 1", "Artist", "Track 1", 1);
    insert_metadata(&mut conn, &meta1, &dir.utf8_join("track1.flac"))
        .await
        .unwrap();
    let meta2 = track_metadata("Album 2", "Artist", "Track 1", 1);
    insert_metadata(&mut conn, &meta2, &dir.utf8_join("track2.flac"))
        .await
        .unwrap();

    sqlx::query("DELETE FROM track WHERE location LIKE '%track1.flac'")
        .execute(&mut *conn)
        .await
        .unwrap();

    assert_eq!(count_rows(&pool, "album").await, 1);
    assert_eq!(count_rows(&pool, "album_artist").await, 1);
    assert_eq!(count_rows(&pool, "artist").await, 1);
}

#[tokio::test]
async fn albums_search_includes_override_and_artist_names() {
    let (dir, pool) = create_test_pool("db-search-test").await;
    let mut conn = pool.acquire().await.unwrap();

    let mut alias = track_metadata("Album", "TR-i", "Track 1", 1);
    alias.artist_sort = Some("Rundgren, Todd".to_string());
    insert_metadata(&mut conn, &alias, &dir.utf8_join("track1.flac"))
        .await
        .unwrap();
    let mut canonical = track_metadata("Other Album", "Todd Rundgren", "Track 1", 1);
    canonical.artist_sort = Some("Rundgren, Todd".to_string());
    insert_metadata(&mut conn, &canonical, &dir.utf8_join("track2.flac"))
        .await
        .unwrap();

    let rows: Vec<(i64, String, Option<String>, String)> = sqlx::query_as(include_str!(
        "../../../../../queries/library/find_albums_search.sql"
    ))
    .fetch_all(&pool)
    .await
    .unwrap();

    let album = rows
        .iter()
        .find(|(_, title, _, _)| title == "Album")
        .unwrap();
    assert_eq!(album.2.as_deref(), Some("TR-i"));
    assert_eq!(album.3, "Todd Rundgren");
}

async fn linked_artist_names(pool: &SqlitePool, album: &str) -> Vec<String> {
    let mut names: Vec<String> = sqlx::query_scalar(
        "SELECT ar.name FROM album_artist aa
             JOIN artist ar ON ar.id = aa.artist_id
             JOIN album al ON al.id = aa.album_id
             WHERE al.title = $1",
    )
    .bind(album)
    .fetch_all(pool)
    .await
    .unwrap();
    names.sort();
    names
}

#[tokio::test]
async fn update_metadata_links_all_null_separated_tpe1_artists() {
    let (dir, pool) = create_test_pool("db-null-tpe1-test").await;
    let mut conn = pool.acquire().await.unwrap();

    // lofty 交出的是以 null 分隔的 TPE1 的显示形态与匹配形态
    let mut meta = track_metadata("Album", "Artist 1, Artist 2", "Track 1", 1);
    meta.album_artist = None;
    meta.artists = names(&["Artist 1", "Artist 2"]);
    insert_metadata(&mut conn, &meta, &dir.utf8_join("track1.flac"))
        .await
        .unwrap();

    assert_eq!(
        linked_artist_names(&pool, "Album").await,
        vec!["Artist 1", "Artist 2"]
    );
    let (override_,): (String,) = sqlx::query_as("SELECT artist_display_override FROM album")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(override_, "Artist 1, Artist 2");
    let (artist_names,): (String,) = sqlx::query_as("SELECT artist_names FROM track")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(artist_names, "Artist 1, Artist 2");
}

#[tokio::test]
async fn update_metadata_single_tpe2_claims_one_of_multi_tpe1() {
    let (dir, pool) = create_test_pool("db-claim-test").await;
    let mut conn = pool.acquire().await.unwrap();

    // TPE2 = "Artist A"，TPE1 = A/B/C -> 只链接 A
    let mut meta = track_metadata("Album", "Artist A, Artist B, Artist C", "Track 1", 1);
    meta.album_artist = Some("Artist A".to_string());
    meta.album_artist_keys = names(&["Artist A"]);
    meta.artists = names(&["Artist A", "Artist B", "Artist C"]);
    insert_metadata(&mut conn, &meta, &dir.utf8_join("track1.flac"))
        .await
        .unwrap();

    assert_eq!(linked_artist_names(&pool, "Album").await, vec!["Artist A"]);
}

#[tokio::test]
async fn update_metadata_connector_album_artist_counts_as_one_artist() {
    let (dir, pool) = create_test_pool("db-connector-test").await;
    let mut conn = pool.acquire().await.unwrap();

    // TPE2 = "Artist A & Artist B" 是一个整体——专辑把它当单个歌手回退使用
    let mut meta = track_metadata("Album", "Artist A, Artist B", "Track 1", 1);
    meta.album_artist = Some("Artist A & Artist B".to_string());
    meta.album_artist_keys = names(&["Artist A & Artist B"]);
    meta.artists = names(&["Artist A", "Artist B"]);
    insert_metadata(&mut conn, &meta, &dir.utf8_join("track1.flac"))
        .await
        .unwrap();

    assert_eq!(
        linked_artist_names(&pool, "Album").await,
        vec!["Artist A & Artist B"]
    );
}

#[tokio::test]
async fn update_metadata_keys_claimed_artists_by_album_artist_sort() {
    let (dir, pool) = create_test_pool("db-keys-test").await;
    let mut conn = pool.acquire().await.unwrap();

    let mut first = track_metadata("Other Album", "Pritchard, Mark", "Track 1", 1);
    first.album_artist = None;
    insert_metadata(&mut conn, &first, &dir.utf8_join("track1.flac"))
        .await
        .unwrap();

    // TSO2 = "Pritchard, Mark & Yorke, Thom" 认领并键住两个 TPE1 名字
    let mut meta = track_metadata("Album", "Mark Pritchard, Thom Yorke", "Track 1", 1);
    meta.album_artist = Some("Mark Pritchard and Thom Yorke".to_string());
    meta.album_artist_keys = names(&["Pritchard, Mark", "Yorke, Thom"]);
    meta.artists = names(&["Mark Pritchard", "Thom Yorke"]);
    insert_metadata(&mut conn, &meta, &dir.utf8_join("track2.flac"))
        .await
        .unwrap();

    assert_eq!(count_rows(&pool, "artist").await, 2);
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT name, name_sortable FROM artist ORDER BY name_sortable")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        rows,
        vec![
            ("Pritchard, Mark".to_string(), "Pritchard, Mark".to_string()),
            ("Thom Yorke".to_string(), "Yorke, Thom".to_string()),
        ]
    );
    assert_eq!(
        linked_artist_names(&pool, "Album").await,
        vec!["Pritchard, Mark", "Thom Yorke"]
    );
    let (override_,): (String,) =
        sqlx::query_as("SELECT artist_display_override FROM album WHERE title = 'Album'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(override_, "Mark Pritchard and Thom Yorke");
}

#[tokio::test]
async fn update_metadata_mismatched_album_artist_falls_back_to_tpe2() {
    let (dir, pool) = create_test_pool("db-mismatch-test").await;
    let mut conn = pool.acquire().await.unwrap();

    // TPE1 = "Artist A"，TPE2 = "Artist B"：A 无人认领，专辑链接 B
    let mut meta = track_metadata("Album", "Artist A", "Track 1", 1);
    meta.album_artist = Some("Artist B".to_string());
    meta.album_artist_keys = names(&["Artist B"]);
    meta.artists = names(&["Artist A"]);
    insert_metadata(&mut conn, &meta, &dir.utf8_join("track1.flac"))
        .await
        .unwrap();

    assert_eq!(linked_artist_names(&pool, "Album").await, vec!["Artist B"]);
}

#[tokio::test]
async fn update_metadata_album_artist_links_union_across_tracks() {
    let (dir, pool) = create_test_pool("db-union-test").await;
    let mut conn = pool.acquire().await.unwrap();

    let mut meta1 = track_metadata("Album", "Artist A", "Track 1", 1);
    meta1.album_artist = Some("Artist A".to_string());
    meta1.album_artist_keys = names(&["Artist A"]);
    insert_metadata(&mut conn, &meta1, &dir.utf8_join("track1.flac"))
        .await
        .unwrap();
    let mut meta2 = track_metadata("Album", "Artist B", "Track 2", 2);
    meta2.album_artist = Some("Artist B".to_string());
    meta2.album_artist_keys = names(&["Artist B"]);
    insert_metadata(&mut conn, &meta2, &dir.utf8_join("track2.flac"))
        .await
        .unwrap();

    assert_eq!(
        linked_artist_names(&pool, "Album").await,
        vec!["Artist A", "Artist B"]
    );
}

#[tokio::test]
async fn update_metadata_retag_changes_existing_artist_sort() {
    // 回归（上游 ae5d78b）：撞名升级分支此前只在「入参 sort 回退成名字」时
    // 采纳——显式 sort tag 的 retag 永远跟不上存量行
    let (dir, pool) = create_test_pool("db-artist-sort-change-test").await;
    let mut conn = pool.acquire().await.unwrap();
    let path = dir.utf8_join("track1.flac");

    let mut meta = track_metadata("Album", "Artist", "Track", 1);
    meta.artist_sort = Some("Old Sort".to_string());
    insert_metadata(&mut conn, &meta, &path).await.unwrap();

    let (sort,): (String,) = sqlx::query_as("SELECT name_sortable FROM artist")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(sort, "Old Sort");

    // 非 force 重扫也必须应用改动的 tag
    let mut retagged = track_metadata("Album", "Artist", "Track", 1);
    retagged.artist_sort = Some("New Sort".to_string());
    insert_metadata(&mut conn, &retagged, &path).await.unwrap();

    let (sort,): (String,) = sqlx::query_as("SELECT name_sortable FROM artist")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(sort, "New Sort");
}

#[tokio::test]
async fn update_metadata_retag_changes_existing_album_artist_sort() {
    let (dir, pool) = create_test_pool("db-album-artist-sort-change-test").await;
    let mut conn = pool.acquire().await.unwrap();
    let path = dir.utf8_join("track1.flac");

    let mut meta = track_metadata("Album", "Artist", "Track", 1);
    meta.album_artist_sort = Some("Old Album Sort".to_string());
    insert_metadata(&mut conn, &meta, &path).await.unwrap();

    let (sort,): (String,) = sqlx::query_as("SELECT artist_sort FROM album")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(sort, "Old Album Sort");

    // 非 force 重扫也必须应用改动的 tag
    let mut retagged = track_metadata("Album", "Artist", "Track", 1);
    retagged.album_artist_sort = Some("New Album Sort".to_string());
    insert_metadata(&mut conn, &retagged, &path).await.unwrap();

    let (sort,): (String,) = sqlx::query_as("SELECT artist_sort FROM album")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(sort, "New Album Sort");

    // 无 sort tag 的文件不得清空专辑已有的 tag
    let untagged = track_metadata("Album", "Artist", "Track", 1);
    insert_metadata(&mut conn, &untagged, &path).await.unwrap();

    let (sort,): (String,) = sqlx::query_as("SELECT artist_sort FROM album")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(sort, "New Album Sort");
}

#[tokio::test]
async fn update_metadata_retag_updates_album_artist_display() {
    // 回归（上游 bde230c）：display_override 属可变展示元数据，非 force retag
    // 必须经锚定分支就地复用原专辑行并更新它，而不是分裂出第二张同
    // title+mbid 的幽灵专辑
    let (dir, pool) = create_test_pool("db-retag-album-display-test").await;
    let mut conn = pool.acquire().await.unwrap();
    let path1 = dir.utf8_join("track1.flac");
    let path2 = dir.utf8_join("track2.flac");

    let mut first = track_metadata("Album", "Old Display", "Track 1", 1);
    let second = track_metadata("Album", "Old Display", "Track 2", 2);
    insert_metadata(&mut conn, &first, &path1).await.unwrap();
    insert_metadata(&mut conn, &second, &path2).await.unwrap();

    first.album_artist = Some("New Display".to_string());
    first.album_artist_sort = Some("Artist, Canonical".to_string());
    insert_metadata(&mut conn, &first, &path1).await.unwrap();

    let albums: Vec<(String,)> = sqlx::query_as("SELECT artist_display_override FROM album")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(albums, [("New Display".to_string(),)]);

    let albums_on_tracks: (i64,) =
        sqlx::query_as("SELECT COUNT(DISTINCT album_id) FROM track WHERE location IN ($1, $2)")
            .bind(path1.as_str())
            .bind(path2.as_str())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(albums_on_tracks.0, 1);
}

#[tokio::test]
async fn update_metadata_adopt_keeps_track_artist_links() {
    // 回归（上游 20260818000000 迁移）：曲目从无专辑被收编进专辑时，
    // update_track_album_adopt 触发器曾删除其全部曲目级歌手链接。触发器
    // 已删，收编后 track_artist 必须原样保留且继续由扫描维护。
    let (dir, pool) = create_test_pool("db-adopt-keeps-track-artists-test").await;
    let mut conn = pool.acquire().await.unwrap();
    let path = dir.utf8_join("track1.flac");

    // 先建一条带曲目级署名的无专辑曲目
    let mut standalone = track_metadata("Album", "Album Artist", "Track", 1);
    standalone.album = None;
    standalone.artist = Some("Track Artist".to_string());
    standalone.artists = names(&["Track Artist"]);
    insert_metadata(&mut conn, &standalone, &path)
        .await
        .unwrap();

    let track_links: Vec<(String,)> =
        sqlx::query_as("SELECT a.name FROM track_artist ta JOIN artist a ON a.id = ta.artist_id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(track_links, [("Track Artist".to_string(),)]);

    // 重扫：曲目进了专辑（专辑歌手另有署名），曲目级链接不得丢失
    let mut adopted = track_metadata("Album", "Album Artist", "Track", 1);
    adopted.artist = Some("Track Artist".to_string());
    adopted.artists = names(&["Track Artist"]);
    adopted.album_artist_keys = names(&["Album Artist"]);
    insert_metadata(&mut conn, &adopted, &path).await.unwrap();

    let track_links: Vec<(String,)> =
        sqlx::query_as("SELECT a.name FROM track_artist ta JOIN artist a ON a.id = ta.artist_id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(track_links, [("Track Artist".to_string(),)]);

    let album_links: Vec<(String,)> =
        sqlx::query_as("SELECT a.name FROM album_artist aa JOIN artist a ON a.id = aa.artist_id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(album_links, [("Album Artist".to_string(),)]);
}

// 文件夹探测的语义是「专辑自己的文件应当就在这一层」：只 stat 一层不深扫。
// 任一分支判反都会让真重复副本的拒绝失效（专辑被两个文件夹各写一次）或把
// 陈旧认领当真（目标位置的文件从此被所有扫描跳过、专辑静默永久丢失）。

#[tokio::test]
async fn folder_probe_reports_missing_folder_as_gone() {
    let dir = TestDir::new("folder_probe_missing");
    let missing = dir.utf8_path().join("does-not-exist");
    assert!(!super::tracks::claimed_folder_holds_audio(&missing).await);
}

#[tokio::test]
async fn folder_probe_treats_file_at_path_as_gone() {
    let dir = TestDir::new("folder_probe_file");
    let file = dir.join("track.flac");
    std::fs::write(&file, b"x").unwrap();
    assert!(!super::tracks::claimed_folder_holds_audio(&dir.utf8_path().join("track.flac")).await);
}

#[tokio::test]
async fn folder_probe_ignores_non_audio_entries() {
    let dir = TestDir::new("folder_probe_non_audio");
    std::fs::write(dir.join("cover.jpg"), b"x").unwrap();
    std::fs::write(dir.join("notes.txt"), b"x").unwrap();
    assert!(!super::tracks::claimed_folder_holds_audio(&dir.utf8_path()).await);
}

#[tokio::test]
async fn folder_probe_finds_audio_case_insensitively() {
    let dir = TestDir::new("folder_probe_audio");
    std::fs::write(dir.join("Song.FLAC"), b"x").unwrap();
    assert!(super::tracks::claimed_folder_holds_audio(&dir.utf8_path()).await);
}

#[tokio::test]
async fn folder_probe_does_not_descend_into_subdirectories() {
    let dir = TestDir::new("folder_probe_subdir");
    std::fs::create_dir_all(dir.join("disc 1")).unwrap();
    std::fs::write(dir.join("disc 1").join("track.flac"), b"x").unwrap();
    // 子目录里的音频不算「这一层能拿出音频」——认领的文件夹本身必须是曲目的父目录
    assert!(!super::tracks::claimed_folder_holds_audio(&dir.utf8_path()).await);
}

/// 同一张专辑因 album-artist tag 不同分裂成两行（`''` 与 `'X'`）时，`get_album_id`
/// 必须可预测地选行。旧实现无 `ORDER BY`，`fetch_one` 拿到的是 rowid 顺序的第一行，
/// 于是展示歌手在两次扫描之间来回翻。
#[tokio::test]
async fn get_album_id_prefers_anchor_then_matching_override() {
    let (_dir, pool) = create_test_pool("album-identity").await;
    let mut conn = pool.acquire().await.unwrap();

    // 先建 override 为空的行（id 更小），再建 override='X' 的行——旧实现只会拿到前者
    let mut ids = Vec::new();
    for override_tag in ["", "X"] {
        let (id,): (i64,) = sqlx::query_as(
            "INSERT INTO album (title, title_sortable, artist_display_override, mbid) \
             VALUES (?1, ?1, ?2, ?3) RETURNING id",
        )
        .bind("Shared Album")
        .bind(override_tag)
        .bind("mbid-1")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
        ids.push(id);
    }
    let (untagged, tagged) = (ids[0], ids[1]);

    async fn pick(
        conn: &mut sqlx::SqliteConnection,
        override_tag: Option<&str>,
        anchor: Option<i64>,
    ) -> i64 {
        let (id,): (i64,) = sqlx::query_as(super::albums::GET_ALBUM_ID_SQL)
            .bind("Shared Album")
            .bind("mbid-1")
            .bind(override_tag)
            .bind(anchor)
            .fetch_one(conn)
            .await
            .unwrap();
        id
    }

    // 无锚定 + tag='X'：选 override 精确一致的那行
    assert_eq!(pick(&mut conn, Some("X"), None).await, tagged);
    // 有锚定：锚定行优先，哪怕本曲 tag 指向另一行（重扫落回原专辑，不来回翻）
    assert_eq!(pick(&mut conn, Some("X"), Some(untagged)).await, untagged);
    // 无 tag（绑 `NULL`）：匹配 override 为空的行，与写侧 COALESCE 同口径
    assert_eq!(pick(&mut conn, None, None).await, untagged);
    // tag 与两行都不匹配：前两个键全部并列，落到 `id ASC` 的确定性兜底
    assert_eq!(pick(&mut conn, Some("Nobody"), None).await, untagged);
    // 锚定 id 不在候选集：不能因此不选（否则 `fetch_one` 直接 RowNotFound）
    assert_eq!(pick(&mut conn, Some("X"), Some(999)).await, tagged);
}

/// 插一行专辑（`title` 同时作排序名），返回 id。
async fn insert_display_row(
    conn: &mut sqlx::SqliteConnection,
    title: &str,
    override_tag: &str,
) -> i64 {
    sqlx::query_as::<_, (i64,)>(
        "INSERT INTO album (title, title_sortable, artist_display_override, mbid) \
         VALUES (?1, ?1, ?2, 'mbid-1') RETURNING id",
    )
    .bind(title)
    .bind(override_tag)
    .fetch_one(conn)
    .await
    .unwrap()
    .0
}

async fn display_override_of(conn: &mut sqlx::SqliteConnection, id: i64) -> String {
    sqlx::query_as::<_, (String,)>("SELECT artist_display_override FROM album WHERE id = ?1")
        .bind(id)
        .fetch_one(conn)
        .await
        .unwrap()
        .0
}

/// 以一首曲目的身份写展示名：`explicit` = 这首曲目带明确的 album-artist tag。
async fn write_display_override(
    conn: &mut sqlx::SqliteConnection,
    id: i64,
    override_tag: Option<&str>,
    explicit: bool,
) -> Result<sqlx::sqlite::SqliteQueryResult, sqlx::Error> {
    sqlx::query(super::albums::UPDATE_ALBUM_DISPLAY_SQL)
        .bind(id)
        .bind(override_tag)
        .bind(explicit)
        .execute(conn)
        .await
}

/// 分裂的两行（`''` 与 `'X'`）并存时，把展示名写到已锚定那行不能撞唯一索引。
/// 旧查询直接写会报 `UNIQUE constraint failed`，错误经 `insert_album` 调用点的 `?`
/// 冒出去，等于那首曲目整条扫描写入失败。触发形态：本曲带 album-artist tag `X`，
/// 但锚定（`previous_album_id`）落在 `''` 行——`get_album_id` 按锚定优先返回它。
#[tokio::test]
async fn update_album_display_skips_override_owned_by_split_row() {
    let (_dir, pool) = create_test_pool("album-display-guard").await;
    let mut conn = pool.acquire().await.unwrap();

    let untagged = insert_display_row(&mut conn, "Shared Album", "").await;
    insert_display_row(&mut conn, "Shared Album", "X").await;

    // 向已存 `''` 的行写 `'X'`：另一行已占着这个 override，跳过而不是报错
    write_display_override(&mut conn, untagged, Some("X"), true)
        .await
        .expect("撞唯一索引会让这首曲目整条扫描写入失败");
    assert_eq!(display_override_of(&mut conn, untagged).await, "");

    // 不冲突的写入照旧生效（守卫不能把这条路径整个堵死）
    write_display_override(&mut conn, untagged, Some("Y"), true)
        .await
        .unwrap();
    assert_eq!(display_override_of(&mut conn, untagged).await, "Y");
}

/// 展示歌手只认明确的 album-artist tag：没有 tag 的曲目的回退值（track artist）
/// 只填空、不覆盖。旧查询不区分来路，回退值照写——去掉 SQL 里「非明确则保留」的
/// 分支，第一条断言会翻成 `Y`（用 Python `sqlite3` 对旧 SQL 复现过）。
#[tokio::test]
async fn fallback_display_only_fills_an_empty_album_artist() {
    let (_dir, pool) = create_test_pool("album-display-fallback").await;
    let mut conn = pool.acquire().await.unwrap();

    let explicit = insert_display_row(&mut conn, "Tagged Album", "X").await;
    // 不带 album-artist tag 的曲目：回退值不改写已有的展示名
    write_display_override(&mut conn, explicit, Some("Y"), false)
        .await
        .unwrap();
    assert_eq!(display_override_of(&mut conn, explicit).await, "X");
    // 带明确 tag 的曲目照旧同步（retag 之后展示名跟着走）
    write_display_override(&mut conn, explicit, Some("Z"), true)
        .await
        .unwrap();
    assert_eq!(display_override_of(&mut conn, explicit).await, "Z");
    // 连 artist tag 都没有（`NULL`）：保留
    write_display_override(&mut conn, explicit, None, false)
        .await
        .unwrap();
    assert_eq!(display_override_of(&mut conn, explicit).await, "Z");

    // 空展示名仍由回退值填上：没有任何 album-artist tag 的专辑得有个可显示的歌手
    let empty = insert_display_row(&mut conn, "Untagged Album", "").await;
    write_display_override(&mut conn, empty, Some("Y"), false)
        .await
        .unwrap();
    assert_eq!(display_override_of(&mut conn, empty).await, "Y");
}

/// 端到端回归：一张专辑（真 MBID）里一部分曲目带 album-artist tag、一部分不带。
/// 旧规则「谁的展示值最后写谁」让展示歌手取决于扫描顺序——后写的不带 tag 那首
/// 会把整张专辑改成自己的曲目歌手。
#[tokio::test]
async fn update_metadata_untagged_track_keeps_explicit_album_artist() {
    let (dir, pool) = create_test_pool("db-display-fallback-test").await;
    let mut conn = pool.acquire().await.unwrap();

    let mut tagged = track_metadata("Album", "X", "Track 1", 1);
    tagged.mbid_album = Some("mbid-1".to_string());
    let mut untagged = track_metadata("Album", "Y", "Track 2", 2);
    untagged.album_artist = None;
    untagged.mbid_album = tagged.mbid_album.clone();
    insert_metadata(&mut conn, &tagged, &dir.utf8_join("track1.flac"))
        .await
        .unwrap();
    insert_metadata(&mut conn, &untagged, &dir.utf8_join("track2.flac"))
        .await
        .unwrap();

    // 同一张专辑只有一行，展示歌手是带 tag 那首给出的专辑歌手
    assert_eq!(count_rows(&pool, "album").await, 1);
    let (display,): (String,) = sqlx::query_as("SELECT artist_display_override FROM album")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(display, "X");
}
