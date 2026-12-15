use std::collections::hash_map::Entry;

use rustc_hash::{FxHashMap, FxHashSet};
use sqlx::{SqliteConnection, SqlitePool};
use tracing::error;

use super::repository::{FinalizationArtCache, get_or_create_artwork};

/// 本次扫描中为每个专辑找到的最优文件夹封面哈希与来源排名。
pub type FolderArtCandidates = FxHashMap<i64, (u64, i64)>;

pub(crate) fn consider_folder_art(
    candidates: &mut FolderArtCandidates,
    album_id: i64,
    hash: u64,
    source: i64,
) {
    match candidates.entry(album_id) {
        Entry::Vacant(entry) => {
            entry.insert((hash, source));
        }
        Entry::Occupied(mut entry) => {
            let &(current_hash, current_source) = entry.get();
            if (source, hash) < (current_source, current_hash) {
                entry.insert((hash, source));
            }
        }
    }
}

/// 把曲目封面设为专辑胜者——不同的曲目会得到自己的行。返回改写的行数
/// （值守卫让"已经是这个封面"的行计 0）。
async fn assign_track_art(
    conn: &mut SqliteConnection,
    album_id: i64,
    winner_hash: i64,
    winner_id: i64,
    art_cache: &mut FinalizationArtCache,
) -> anyhow::Result<u64> {
    let mut changed = sqlx::query(include_str!(
        "../../../../../queries/scan/assign_track_art.sql"
    ))
    .bind(winner_id)
    .bind(album_id)
    .bind(winner_hash)
    .execute(&mut *conn)
    .await?
    .rows_affected();

    let outliers: Vec<(i64,)> = sqlx::query_as(include_str!(
        "../../../../../queries/scan/list_track_art_hashes.sql"
    ))
    .bind(album_id)
    .bind(winner_hash)
    .fetch_all(&mut *conn)
    .await?;

    for (hash,) in outliers {
        let desired = match art_cache.get(&hash) {
            Some(&cached) => cached,
            None => {
                let id = get_or_create_artwork(conn, hash, None).await;
                art_cache.insert(hash, id);
                id
            }
        };
        // 哈希无 artwork 行（如 retag 换上的损坏封面，解码失败只剩 hash）时
        // 拿到 None：跳过而不是覆盖——bind NULL 会清空曲目现有封面，与
        // finalize「NULL 覆盖会清空封面，保留现有」的策略相悖；缓存里的
        // None 记忆化让同 pass 的其它专辑同样跳过。
        let Some(desired) = desired else {
            continue;
        };
        changed += sqlx::query(include_str!(
            "../../../../../queries/scan/assign_track_art_hash.sql"
        ))
        .bind(desired)
        .bind(album_id)
        .bind(hash)
        .execute(&mut *conn)
        .await?
        .rows_affected();
    }
    Ok(changed)
}

/// 挑选专辑封面——文件夹封面压过内嵌封面，内嵌封面用多数派投票。
async fn finalize_album(
    conn: &mut SqliteConnection,
    album_id: i64,
    is_force: bool,
    examined: &FxHashSet<i64>,
    candidates: &FolderArtCandidates,
    art_cache: &mut FinalizationArtCache,
) -> anyhow::Result<u64> {
    let row: Option<(Option<i64>, i64, Option<i64>)> = sqlx::query_as(include_str!(
        "../../../../../queries/scan/get_album_art_state.sql"
    ))
    .bind(album_id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((incumbent_id, incumbent_source, incumbent_hash)) = row else {
        return Ok(0);
    };

    let folder = candidates
        .get(&album_id)
        .map(|&(hash, source)| (hash as i64, source));

    let (winner_hash, source) = match folder {
        Some((hash, source)) => (hash, source),
        None if !is_force && incumbent_source > 0 && !examined.contains(&album_id) => {
            // 本次扫描没检查过该文件夹——保留现有文件夹封面，但仍然修正曲目封面
            let changed = if let (Some(hash), Some(id)) = (incumbent_hash, incumbent_id) {
                assign_track_art(conn, album_id, hash, id, art_cache).await?
            } else {
                0
            };
            return Ok(changed);
        }
        None => {
            // 回退到整张专辑的内嵌封面多数派
            let majority: Option<(i64,)> = sqlx::query_as(include_str!(
                "../../../../../queries/scan/get_majority_art_hash.sql"
            ))
            .bind(album_id)
            .fetch_optional(&mut *conn)
            .await?;

            let Some((hash,)) = majority else {
                // 哪里都没有封面——清掉该专辑及其曲目（两条语句都有值守卫，
                // 已经为空的行走 0 行）
                let cleared_album = sqlx::query(include_str!(
                    "../../../../../queries/scan/clear_album_art.sql"
                ))
                .bind(album_id)
                .execute(&mut *conn)
                .await?
                .rows_affected();
                let cleared_tracks = sqlx::query(include_str!(
                    "../../../../../queries/scan/clear_track_art.sql"
                ))
                .bind(album_id)
                .execute(&mut *conn)
                .await?
                .rows_affected();
                return Ok(cleared_album + cleared_tracks);
            };

            (hash, 0)
        }
    };

    // 哈希没变——复用已有的 artwork 行
    let winner_id = if incumbent_hash == Some(winner_hash) {
        incumbent_id
    } else {
        get_or_create_artwork(conn, winner_hash, None).await
    };

    // 候选哈希没有对应的 artwork 行（封面解码失败，或只观察到未入库）：
    // 保留现有封面。用 NULL 覆盖会让一次坏 cover.jpg 把整张专辑的封面清空。
    let Some(winner_id) = winner_id else {
        return Ok(0);
    };

    let mut changed = sqlx::query(include_str!(
        "../../../../../queries/scan/update_album_art.sql"
    ))
    .bind(winner_id)
    .bind(source)
    .bind(album_id)
    .execute(&mut *conn)
    .await?
    .rows_affected();

    changed += assign_track_art(conn, album_id, winner_hash, winner_id, art_cache).await?;
    Ok(changed)
}

/// 为被触及的专辑收尾封面，并删除未被使用的 artwork 行。
/// 返回改写了封面链接的专辑/曲目行数（孤儿 artwork 行的清理不计入——UI 不读它）。
pub async fn finalize_scan_art(
    pool: &SqlitePool,
    is_force: bool,
    touched: &FxHashSet<i64>,
    examined: &FxHashSet<i64>,
    candidates: &mut FolderArtCandidates,
    may_have_orphans: bool,
) -> anyhow::Result<u64> {
    let albums: FxHashSet<i64> = touched
        .iter()
        .copied()
        .chain(candidates.keys().copied())
        .chain(examined.iter().copied())
        .collect();

    if albums.is_empty() && !may_have_orphans {
        return Ok(0);
    }

    let mut tx = pool.begin().await?;

    let mut art_cache = FinalizationArtCache::default();
    let mut changed = 0;
    for album_id in albums {
        // 逐专辑保存点：`finalize_album` 是多条写（专辑封面链接 + 逐曲 assign_track_art），
        // 中途失败若不回滚会留下「专辑指向 A、曲目指向 B」的半成品；日志已记错误，
        // 下一轮扫描会重新收尾该专辑。同名保存点每轮 RELEASE，可重复使用。
        sqlx::query("SAVEPOINT album_finalize")
            .execute(&mut *tx)
            .await?;
        match finalize_album(
            &mut tx,
            album_id,
            is_force,
            examined,
            candidates,
            &mut art_cache,
        )
        .await
        {
            Ok(rows) => {
                sqlx::query("RELEASE album_finalize")
                    .execute(&mut *tx)
                    .await?;
                changed += rows;
            }
            Err(e) => {
                sqlx::query("ROLLBACK TO album_finalize")
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("RELEASE album_finalize")
                    .execute(&mut *tx)
                    .await?;
                error!("Failed to finalize artwork for album {}: {:?}", album_id, e);
            }
        }
    }

    sqlx::query(include_str!(
        "../../../../../queries/scan/delete_orphan_artwork.sql"
    ))
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    candidates.clear();
    Ok(changed)
}
