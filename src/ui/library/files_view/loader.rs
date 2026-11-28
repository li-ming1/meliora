use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::SharedString;
use rustc_hash::FxHashMap;

use crate::ui::models::LIKED_SONGS_PLAYLIST_ID;
use meliora_core::media::{lookup_table::can_be_read, traits::MediaProviderFeatures};
use meliora_playback::queue::QueueItemData;

use super::model::{RawEntry, TrackRef};

fn sort_entries(entries: &mut [RawEntry]) {
    entries.sort_by_cached_key(|entry| (entry_sort_group(entry), entry.name.to_lowercase()));
}

fn entry_sort_group(entry: &RawEntry) -> u8 {
    if entry.is_dir {
        0
    } else if entry.is_audio {
        1
    } else {
        2
    }
}

pub(super) fn queue_items_from_entries(
    entries: &[(PathBuf, Option<TrackRef>)],
) -> Vec<QueueItemData> {
    let mut items = Vec::with_capacity(entries.len());
    for (path, track) in entries {
        items.push(QueueItemData::new(
            path.clone(),
            track.as_ref().map(|track| track.id),
            track.as_ref().and_then(|track| track.album_id),
        ));
    }
    items
}

pub(super) async fn load_dir_entries(path: PathBuf, pool: sqlx::SqlitePool) -> Vec<RawEntry> {
    let mut raw = meliora_core::RUNTIME
        .spawn_blocking(move || -> Vec<RawEntry> {
            let Ok(rd) = std::fs::read_dir(&path) else {
                return Vec::new();
            };

            let mut entries: Vec<RawEntry> = rd
                .flatten()
                .map(|e| {
                    let entry_path = e.path();
                    let name: SharedString = e.file_name().to_string_lossy().into_owned().into();
                    let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
                    let is_audio = if is_dir {
                        false
                    } else {
                        can_be_read(&entry_path, MediaProviderFeatures::ALLOWS_INDEXING)
                            .unwrap_or(false)
                    };
                    RawEntry {
                        name,
                        path: Arc::from(entry_path),
                        is_dir,
                        is_audio,
                        track: None,
                    }
                })
                .collect();

            sort_entries(&mut entries);
            entries
        })
        .await
        .unwrap_or_default();

    let audio_locs: Vec<String> = raw
        .iter()
        .filter(|entry| entry.is_audio)
        .map(|entry| entry.path.to_string_lossy().into_owned())
        .collect();

    let mut track_map = lookup_tracks(&audio_locs, &pool).await;

    // audio_locs 与下方 filter 同源同序同长，zip 保序回填免去第二次
    // to_string_lossy。
    for (entry, loc) in raw
        .iter_mut()
        .filter(|entry| entry.is_audio)
        .zip(audio_locs.iter())
    {
        entry.track = track_map.remove(loc.as_str());
    }

    raw
}

async fn lookup_tracks(locs: &[String], pool: &sqlx::SqlitePool) -> FxHashMap<String, TrackRef> {
    // 位置参数分块绑定，使任何单条语句都不超过后端的宿主参数上限。
    const SQL_BIND_CHUNK: usize = 900;

    let mut track_map: FxHashMap<String, TrackRef> = FxHashMap::default();
    for chunk in locs.chunks(SQL_BIND_CHUNK) {
        let placeholders = meliora_library::db::in_placeholders(chunk.len());
        let sql = format!(
            include_str!("../../../../queries/library/find_tracks_by_locations.sql"),
            placeholders
        );
        let mut query =
            sqlx::query_as::<_, (String, i64, Option<i64>, Option<i64>)>(sqlx::AssertSqlSafe(sql))
                .bind(LIKED_SONGS_PLAYLIST_ID);
        for loc in chunk {
            query = query.bind(loc.as_str());
        }
        // 分块查询失败按原样跳过该块（这些文件显示为未入库），但不静默：照
        // sidebar 先例记 warn，使 Err 与「库里确实没有」在日志里可分辨。
        let rows = match query.fetch_all(pool).await {
            Ok(rows) => rows,
            Err(err) => {
                tracing::warn!(error = %err, "track lookup query failed");
                continue;
            }
        };
        for (location, id, album_id, liked) in rows {
            track_map.insert(
                location,
                TrackRef {
                    id,
                    album_id,
                    liked,
                },
            );
        }
    }
    track_map
}

/// 整夹递归入队的硬上界：一次用户动作最多收集 2000 首，防止误选盘符根目录时
/// 把整块磁盘塞进队列（行实体与拖拽负载都按队列长度线性付费）。命中时记一条
/// WARN——静默少收是观测缺陷。
const RECURSIVE_COLLECT_CAP: usize = 2000;

pub(super) async fn collect_audio_recursive(
    path: PathBuf,
    pool: sqlx::SqlitePool,
) -> Vec<(PathBuf, Option<TrackRef>)> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>, truncated: &mut bool) {
        if out.len() >= RECURSIVE_COLLECT_CAP {
            *truncated = true;
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        let mut dirs: Vec<PathBuf> = Vec::new();
        let mut files: Vec<PathBuf> = Vec::new();
        for e in rd.flatten() {
            let p = e.path();
            if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                dirs.push(p);
            } else if can_be_read(&p, MediaProviderFeatures::ALLOWS_INDEXING).unwrap_or(false) {
                files.push(p);
            }
        }
        let by_name = |p: &PathBuf| {
            p.file_name()
                .map(|n| n.to_string_lossy().to_lowercase())
                .unwrap_or_default()
        };
        dirs.sort_by_cached_key(by_name);
        files.sort_by_cached_key(by_name);
        for d in &dirs {
            walk(d, out, truncated);
        }
        for f in files {
            if out.len() >= RECURSIVE_COLLECT_CAP {
                *truncated = true;
                return;
            }
            out.push(f);
        }
    }

    let (files, truncated): (Vec<PathBuf>, bool) = meliora_core::RUNTIME
        .spawn_blocking(move || {
            let mut out = Vec::new();
            let mut truncated = false;
            walk(&path, &mut out, &mut truncated);
            (out, truncated)
        })
        .await
        .unwrap_or_default();
    if truncated {
        tracing::warn!(
            cap = RECURSIVE_COLLECT_CAP,
            "recursive folder collect hit its cap; remaining audio files were not queued"
        );
    }

    let locs: Vec<String> = files
        .iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
    let mut track_map = lookup_tracks(&locs, &pool).await;

    // locs 与 files 同源同序同长，zip 保序回填免去第二次 to_string_lossy。
    files
        .into_iter()
        .zip(locs)
        .map(|(p, loc)| {
            let track = track_map.remove(loc.as_str());
            (p, track)
        })
        .collect()
}
