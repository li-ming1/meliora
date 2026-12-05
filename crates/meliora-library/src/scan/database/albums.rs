use rustc_hash::{FxHashMap, FxHashSet};
use sqlx::SqliteConnection;

use crate::types::{DATE_PRECISION_FULL_DATE, DATE_PRECISION_YEAR, DATE_PRECISION_YEAR_MONTH};
use meliora_core::media::metadata::Metadata;

pub type AlbumCacheKey = (String, String, Option<String>);

pub(super) fn bind_release_date(metadata: &Metadata) -> (Option<String>, Option<i32>) {
    if let Some(date) = metadata.date {
        return (
            Some(date.format("%Y-%m-%d").to_string()),
            Some(DATE_PRECISION_FULL_DATE),
        );
    }

    if let Some((year, month)) = metadata.year_month {
        return (
            Some(format!("{year:04}-{month:02}-01")),
            Some(DATE_PRECISION_YEAR_MONTH),
        );
    }

    if let Some(year) = metadata.year {
        return (Some(format!("{year:04}-01-01")), Some(DATE_PRECISION_YEAR));
    }

    (None, None)
}

/// 按 `(title, mbid)` 选专辑行（优先级与缘由见查询文件头部）。测试直接用它，
/// 不再手抄一份 `include_str!` 路径。
pub(super) const GET_ALBUM_ID_SQL: &str =
    include_str!("../../../../../queries/scan/get_album_id.sql");

/// 命中已有专辑后同步展示名；回退值只填空、`NOT EXISTS` 守卫防撞唯一索引
/// （规则与缘由见查询文件头部）。
pub(super) const UPDATE_ALBUM_DISPLAY_SQL: &str =
    include_str!("../../../../../queries/scan/update_album_display.sql");

/// 专辑展示歌手的候选值与它的来路。没有 album-artist tag 时回退到曲目歌手——
/// 回退值只能给空展示名填空，不能改写专辑已有的展示名。
#[derive(Clone, Copy)]
pub(super) struct AlbumDisplay<'a> {
    pub value: Option<&'a str>,
    /// `value` 来自明确的 album-artist tag（空白串视同没有）。
    pub is_explicit: bool,
}

pub(super) fn album_display(metadata: &Metadata) -> AlbumDisplay<'_> {
    let album_artist = metadata
        .album_artist
        .as_deref()
        .filter(|s| !s.trim().is_empty());
    let artist = metadata.artist.as_deref().filter(|s| !s.trim().is_empty());
    AlbumDisplay {
        value: album_artist.or(artist),
        is_explicit: album_artist.is_some(),
    }
}

pub(super) async fn insert_album(
    conn: &mut SqliteConnection,
    metadata: &Metadata,
    display: AlbumDisplay<'_>,
    previous_album_id: Option<i64>,
    is_force: bool,
    force_encountered_albums: &mut FxHashSet<i64>,
    album_cache: &mut FxHashMap<AlbumCacheKey, i64>,
) -> anyhow::Result<Option<i64>> {
    let Some(album) = &metadata.album else {
        return Ok(None);
    };

    let mbid = metadata
        .mbid_album
        .clone()
        .unwrap_or_else(|| "none".to_string());

    let cache_key: AlbumCacheKey = (
        album.clone(),
        mbid.clone(),
        display.value.map(str::to_string),
    );

    if !is_force && let Some(&cached_id) = album_cache.get(&cache_key) {
        return Ok(Some(cached_id));
    }

    let result: Result<(i64,), sqlx::Error> = sqlx::query_as(GET_ALBUM_ID_SQL)
        .bind(album)
        .bind(&mbid)
        .bind(display.value)
        .bind(previous_album_id)
        .fetch_one(&mut *conn)
        .await;

    let should_force = if let Ok((id,)) = &result
        && is_force
    {
        force_encountered_albums.insert(*id)
    } else {
        false
    };

    match result {
        Ok((id,)) if !should_force => {
            // 非 force 重扫命中已有专辑时也要应用改动的 tag：锚定/mbid 分支
            // 命中的行其 display_override 可能已过时（上游 bde230c）；无 tag
            // 的文件保持专辑现有值不清空（COALESCE 见查询），回退值（本曲没有
            // album-artist tag）只填空
            sqlx::query(UPDATE_ALBUM_DISPLAY_SQL)
                .bind(id)
                .bind(display.value)
                .bind(display.is_explicit)
                .execute(&mut *conn)
                .await?;
            if let Some(sort_tag) = metadata
                .album_artist_sort
                .as_deref()
                .filter(|s| !s.trim().is_empty())
            {
                sqlx::query(include_str!(
                    "../../../../../queries/scan/update_album_artist_sort_tag.sql"
                ))
                .bind(id)
                .bind(sort_tag)
                .execute(&mut *conn)
                .await?;
            }
            album_cache.insert(cache_key, id);
            Ok(Some(id))
        }
        // 强制扫描会把已有专辑从头重建，否则只补建缺失的那一张
        Ok(_) | Err(sqlx::Error::RowNotFound) => {
            let (release_date, date_precision) = bind_release_date(metadata);

            let result: (i64,) =
                sqlx::query_as(include_str!("../../../../../queries/scan/create_album.sql"))
                    .bind(album)
                    .bind(metadata.sort_album.as_ref().unwrap_or(album))
                    .bind(display.value)
                    .bind(
                        metadata
                            .album_artist_sort
                            .as_deref()
                            .filter(|s| !s.trim().is_empty()),
                    )
                    .bind(release_date)
                    .bind(date_precision)
                    .bind(&metadata.label)
                    .bind(&metadata.catalog)
                    .bind(&metadata.isrc)
                    .bind(&mbid)
                    .bind(metadata.vinyl_numbering)
                    .fetch_one(&mut *conn)
                    .await?;

            album_cache.insert(cache_key, result.0);
            Ok(Some(result.0))
        }
        Err(e) => Err(e.into()),
    }
}
