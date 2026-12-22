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

fn queue_item(path: PathBuf, track: Option<&TrackRef>) -> QueueItemData {
    QueueItemData::new(
        path,
        track.map(|track| track.id),
        track.and_then(|track| track.album_id),
    )
}

/// 在同一个阻塞任务中检查可用性并构造队列。只为可用项复制一次路径，保持选区顺序。
/// 批量选择（超过几个条目）时同一父目录共享一次目录枚举；单个条目仍走一次
/// stat，避免为大目录的一首曲目重扫整夹。
pub(super) fn available_queue_items(
    entries: &[(Arc<Path>, Option<TrackRef>)],
) -> Vec<QueueItemData> {
    let mut paths = (entries.len() > 8).then(crate::ui::availability::PathExistence::default);
    let mut items = Vec::with_capacity(entries.len());
    for (path, track) in entries {
        let available = match paths.as_mut() {
            Some(paths) => paths.is_track_path_available(path),
            None => crate::ui::availability::is_track_path_available(path),
        };
        if available {
            items.push(queue_item(path.to_path_buf(), track.as_ref()));
        }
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
    let mut track_map: FxHashMap<String, TrackRef> = FxHashMap::default();
    for chunk in locs.chunks(meliora_library::db::SQL_BIND_CHUNK) {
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
) -> Vec<QueueItemData> {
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
            queue_item(p, track.as_ref())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_keeps_available_order_duplicates_and_library_ids() {
        let dir = meliora_test_support::TestDir::new("files-batch");
        let local = dir.join("local.flac");
        let loose = dir.join("loose.wav");
        std::fs::write(&local, []).unwrap();
        std::fs::write(&loose, []).unwrap();
        let track = TrackRef {
            id: 8,
            album_id: Some(4),
            liked: None,
        };
        let entries = [
            (Arc::from(local.as_path()), Some(track.clone())),
            (Arc::from(dir.join("missing.wav")), None),
            (Arc::from(loose.as_path()), None),
            (Arc::from(local.as_path()), Some(track)),
        ];
        let items = available_queue_items(&entries);
        assert_eq!(
            items.iter().map(|item| item.get_path()).collect::<Vec<_>>(),
            [&local, &loose, &local]
        );
        assert_eq!(items[0].get_db_id(), Some(8));
        assert_eq!(items[0].get_db_album_id(), Some(4));
        assert_eq!(items[1].get_db_id(), None);
        assert_ne!(items[0].uid(), items[2].uid());
    }

    #[test]
    fn batch_probe_reuses_parent_listing_for_large_selection() {
        let dir = meliora_test_support::TestDir::new("files-batch-cache");
        let present = dir.join("present.flac");
        std::fs::write(&present, []).unwrap();
        let mut entries: Vec<(Arc<Path>, Option<TrackRef>)> = (0..9)
            .map(|_| (Arc::from(present.as_path()), None))
            .collect();
        entries.push((Arc::from(dir.join("missing.flac")), None));

        let items = available_queue_items(&entries);
        assert_eq!(items.len(), 9);
        assert!(
            items
                .iter()
                .all(|item| item.get_path() == present.as_path())
        );
    }
}
