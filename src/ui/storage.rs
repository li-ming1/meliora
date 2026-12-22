use std::{
    collections::HashMap,
    fs,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use gpui::App;
use meliora_core::atomic_file::{DEFAULT_TMP_SUFFIX, StagedFile};
use meliora_core::sync::RecoveredMutex;
use tracing::warn;

// Phase B4c（2026-11-28）：数据模型族迁 meliora-ui-core storage_data——
// StorageData / TableSettings 家族 / TableViewModeSetting / DEFAULT_* 常量 /
// SPLIT_FRACTION_KEYS / CurrentTrack / WindowInformation。glob 再导出保持
// `crate::ui::storage::X` 既有路径全部可用（models.rs 与 components 的引用
// 零 sed）。bin 侧留下的是真正属于根 crate 的两件事：文件 I/O（`Storage`）
// 与 `capture_storage_data`（读根侧 Models / PlaybackInfo 两个 Global；
// 固有方法写不进 member 定义的类型，孤儿规则下它必须是 bin 自由函数）。
pub use meliora_ui_core::storage_data::*;

use crate::ui::models::{Models, PlaybackInfo};

/// 从当前 Global 状态快照出要落盘的 `StorageData`（原 `StorageData::new(cx)`，
/// B4c 起为 bin 侧自由函数；调用点只有 app.rs 的保存路径两处）。
pub fn capture_storage_data(cx: &App) -> StorageData {
    let playback = cx.global::<PlaybackInfo>();
    let models = cx.global::<Models>();

    let split_fractions: HashMap<String, f32> = models
        .split_widths
        .iter()
        .map(|(key, width)| (key.clone(), f32::from(*width.read(cx))))
        .collect();
    let split_fraction = split_fractions
        .get("albums")
        .copied()
        .unwrap_or(f32::from(DEFAULT_SPLIT_FRACTION));

    StorageData {
        current_track: playback.current_track.read(cx).clone(),
        volume: *playback.volume.read(cx),
        sidebar_width: (*models.sidebar_width.read(cx)).into(),
        queue_width: (*models.queue_width.read(cx)).into(),
        show_queue: *models.show_queue.read(cx),
        show_lyrics: *models.show_lyrics.read(cx),
        split_fraction,
        split_fractions,
        table_settings: models.table_settings.read(cx).clone(),
        liked_tracks_sort_method: *models.liked_tracks_sort_method.read(cx),
        playlist_sort_methods: models.playlist_sort_methods.read(cx).clone(),
        sidebar_collapsed: *models.sidebar_collapsed.read(cx),
        lyrics_fraction: (*models.lyrics_height.read(cx)).into(),
        controls_left_width: (*models.controls_left_width.read(cx)).into(),
        controls_right_width: (*models.controls_right_width.read(cx)).into(),
        window_information: models.window_information.read(cx).clone(),
    }
}

#[derive(Debug, Clone)]
pub struct Storage {
    /// 存放数据的文件路径
    path: PathBuf,
    /// 周期保存已移到后台，与退出保存可能并发；顺序票据保证旧快照不会覆盖新快照。
    save_order: Arc<SaveOrder>,
}

#[derive(Debug, Default)]
struct SaveOrder {
    next_seq: AtomicU64,
    written_seq: Mutex<u64>,
}

/// 已在快照捕获现场登记顺序的保存任务；`commit` 可交给后台线程执行。
/// 较大序号的快照永远不能被较早序号的迟到写入覆盖。
#[must_use = "未调用 commit 不会落盘"]
pub struct PreparedStorageSave {
    storage: Storage,
    seq: u64,
    data: StorageData,
}

impl PreparedStorageSave {
    /// 落盘本次快照；若已有更新的快照提交过则直接跳过。
    pub fn commit(self) {
        let mut written_seq = self.storage.save_order.written_seq.lock_recovered();
        if self.seq <= *written_seq {
            return;
        }
        // 先占位再写：即使本次写盘失败，迟到的旧快照也不能把磁盘回退到更早状态。
        *written_seq = self.seq;
        let result =
            StagedFile::create(&self.storage.path, DEFAULT_TMP_SUFFIX).and_then(|mut file| {
                serde_json::to_writer(&mut file, &self.data)
                    .map_err(|e| e.into())
                    .and_then(|()| file.finish())
            });
        if let Err(e) = result {
            warn!("could not save `AppState` {:?}", e);
        }
    }
}

impl Storage {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            save_order: Arc::new(SaveOrder::default()),
        }
    }

    /// 在调用现场登记保存顺序并取得可移交后台的快照。必须先于退出保存的
    /// `prepare_save` 调用，序号才反映快照的新旧。
    pub fn prepare_save(&self, data: StorageData) -> PreparedStorageSave {
        let seq = self.save_order.next_seq.fetch_add(1, Ordering::Relaxed) + 1;
        PreparedStorageSave {
            storage: self.clone(),
            seq,
            data,
        }
    }

    /// 把 `StorageData` 保存到文件系统
    ///
    /// 原子替换：先写同目录临时文件、落盘，再 rename 就位（Windows 侧为
    /// MOVEFILE_REPLACE_EXISTING），断电/崩溃不会留下截断的 `app_data.json`。
    pub fn save(&self, data: &StorageData) {
        self.prepare_save(data.clone()).commit();
    }

    /// 从存储载入 `StorageData`；出现任何错误时使用 `StorageData::default`。
    ///
    /// 旧版本地化表键的迁移**不在这里做**：那会把持久化层反向连到表格 UI
    /// （模块环，2026-12-14 断开）。生产入口 `ui::app` 的启动预取在载入后
    /// 调用 `migrate_legacy_table_settings`。
    pub fn load_or_default(&self) -> StorageData {
        fs::File::open(&self.path)
            .and_then(|file| {
                serde_json::from_reader(file)
                    .map_err(|e| e.into())
                    .map(|data: StorageData| {
                        // 旧版以本地化显示名为表格设置键的迁移由启动方（app 的
                        // storage 预取）在载入后执行：持久化层不反向依赖表格 UI。
                        match &data.current_track {
                            // 校验路径是否仍然存在
                            Some(current_track) if !current_track.get_path().exists() => {
                                StorageData {
                                    current_track: None,
                                    // 使 current_track 失效时保留其他设置
                                    ..data
                                }
                            }
                            _ => data,
                        }
                    })
            })
            // 首次启动没有设置文件，保持静默；serde_json 错误经 into() 后
            // 是 InvalidData/UnexpectedEof，不会被 NotFound 过滤误吞。
            .inspect_err(|e| {
                if e.kind() != std::io::ErrorKind::NotFound {
                    warn!("could not load `AppState` {:?}", e);
                }
            })
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Size, px};

    use super::{Storage, StorageData, TableSettings, TableSortSetting, TableViewModeSetting};
    use crate::ui::models::{CurrentTrack, WindowInformation};
    use meliora_library::db::{LikedTrackSortMethod, PlaylistTrackSortMethod};
    use meliora_test_support::TestDir;
    use std::{collections::HashMap, fs};

    fn create_test_dir() -> TestDir {
        TestDir::new("meliora-storage-test")
    }

    #[test]
    fn out_of_order_saves_keep_the_newest_snapshot() {
        let dir = create_test_dir();
        let storage = Storage::new(dir.join("storage.json"));
        let older = storage.prepare_save(StorageData {
            volume: 0.25,
            ..StorageData::default()
        });
        let newer = storage.prepare_save(StorageData {
            volume: 0.75,
            ..StorageData::default()
        });

        newer.commit();
        older.commit();
        assert_eq!(storage.load_or_default().volume, 0.75);

        storage
            .prepare_save(StorageData {
                volume: 0.5,
                ..StorageData::default()
            })
            .commit();
        assert_eq!(storage.load_or_default().volume, 0.5);
    }

    #[test]
    fn load_or_default_returns_default_when_file_is_missing() {
        let dir = create_test_dir();
        let storage = Storage::new(dir.join("storage.json"));

        let data = storage.load_or_default();

        assert!(data.current_track.is_none());
        assert_eq!(data.volume, StorageData::default().volume);
        assert_eq!(data.sidebar_width, StorageData::default().sidebar_width);
        assert_eq!(data.queue_width, StorageData::default().queue_width);
        assert_eq!(data.show_queue, StorageData::default().show_queue);
        assert_eq!(data.show_lyrics, StorageData::default().show_lyrics);
        assert_eq!(data.split_fraction, StorageData::default().split_fraction);
        assert_eq!(data.lyrics_fraction, StorageData::default().lyrics_fraction);
    }

    #[test]
    fn load_or_default_returns_default_when_json_is_invalid() {
        let dir = create_test_dir();
        let path = dir.join("storage.json");
        fs::write(&path, "{not valid json").unwrap();
        let storage = Storage::new(path);

        let data = storage.load_or_default();

        assert!(data.current_track.is_none());
        assert_eq!(data.volume, StorageData::default().volume);
        assert_eq!(data.sidebar_width, StorageData::default().sidebar_width);
        assert_eq!(data.queue_width, StorageData::default().queue_width);
        assert_eq!(data.show_queue, StorageData::default().show_queue);
        assert_eq!(data.show_lyrics, StorageData::default().show_lyrics);
        assert_eq!(data.split_fraction, StorageData::default().split_fraction);
        assert_eq!(data.lyrics_fraction, StorageData::default().lyrics_fraction);
    }

    #[test]
    fn save_and_load_roundtrip_preserves_valid_data() {
        let dir = create_test_dir();
        let path = dir.join("storage.json");
        let track_path = dir.join("track.flac");
        fs::write(&track_path, b"audio").unwrap();

        let mut table_settings = HashMap::new();
        table_settings.insert(
            "tracks".to_string(),
            TableSettings {
                column_widths: HashMap::from([
                    ("title".to_string(), 240.0),
                    ("artist".to_string(), 180.0),
                ]),
                column_order: vec!["title".to_string(), "artist".to_string()],
                hidden_columns: vec!["album".to_string()],
                view_mode: TableViewModeSetting::Grid,
                sort: Some(TableSortSetting {
                    column: "title".to_string(),
                    ascending: false,
                }),
            },
        );

        let expected = StorageData {
            current_track: Some(CurrentTrack::new(track_path.clone())),
            volume: 0.42,
            sidebar_width: 300.0,
            queue_width: 410.0,
            show_queue: false,
            show_lyrics: true,
            split_fraction: 0.6,
            split_fractions: HashMap::from([
                ("albums".to_string(), 0.55),
                ("tracks".to_string(), 0.45),
            ]),
            table_settings,
            liked_tracks_sort_method: LikedTrackSortMethod::RecentlyAddedAsc,
            playlist_sort_methods: HashMap::from([
                (1, PlaylistTrackSortMethod::Custom),
                (42, PlaylistTrackSortMethod::ArtistDesc),
            ]),
            sidebar_collapsed: true,
            lyrics_fraction: 0.7,
            controls_left_width: 300.0,
            controls_right_width: 250.0,
            window_information: Some(WindowInformation {
                maximized: false,
                size: Size::new(px(800.0), px(800.0)),
            }),
        };

        let storage = Storage::new(path);
        storage.save(&expected);
        let loaded = storage.load_or_default();

        assert_eq!(
            loaded.current_track.as_ref().map(CurrentTrack::get_path),
            Some(&track_path)
        );
        assert_eq!(loaded.volume, expected.volume);
        assert_eq!(loaded.sidebar_width, expected.sidebar_width);
        assert_eq!(loaded.queue_width, expected.queue_width);
        assert_eq!(loaded.show_queue, expected.show_queue);
        assert_eq!(loaded.show_lyrics, expected.show_lyrics);
        assert_eq!(loaded.split_fraction, expected.split_fraction);
        assert_eq!(loaded.split_fractions, expected.split_fractions);
        assert_eq!(
            loaded.liked_tracks_sort_method,
            expected.liked_tracks_sort_method
        );
        assert_eq!(loaded.playlist_sort_methods, expected.playlist_sort_methods);
        assert_eq!(loaded.sidebar_collapsed, expected.sidebar_collapsed);
        assert_eq!(loaded.lyrics_fraction, expected.lyrics_fraction);
        assert_eq!(loaded.controls_left_width, expected.controls_left_width);
        assert_eq!(loaded.controls_right_width, expected.controls_right_width);
        assert_eq!(loaded.window_information, expected.window_information);

        let loaded_table = loaded.table_settings.get("tracks").unwrap();
        let expected_table = expected.table_settings.get("tracks").unwrap();
        assert_eq!(loaded_table.column_widths, expected_table.column_widths);
        assert_eq!(loaded_table.column_order, expected_table.column_order);
        assert_eq!(loaded_table.view_mode, expected_table.view_mode);
    }

    #[test]
    fn load_or_default_clears_invalid_current_track_and_preserves_other_fields() {
        let dir = create_test_dir();
        let path = dir.join("storage.json");
        let missing_track = dir.join("missing.flac");
        let storage = Storage::new(path.clone());

        let mut table_settings = HashMap::new();
        table_settings.insert(
            "albums".to_string(),
            TableSettings {
                column_widths: HashMap::from([("date".to_string(), 90.0)]),
                column_order: vec!["date".to_string()],
                hidden_columns: Vec::new(),
                view_mode: TableViewModeSetting::List,
                sort: None,
            },
        );

        let stored = StorageData {
            current_track: Some(CurrentTrack::new(missing_track)),
            volume: 0.33,
            sidebar_width: 280.0,
            queue_width: 350.0,
            show_queue: false,
            show_lyrics: true,
            split_fraction: 0.55,
            split_fractions: HashMap::from([("artists".to_string(), 0.60)]),
            table_settings,
            liked_tracks_sort_method: LikedTrackSortMethod::TitleDesc,
            playlist_sort_methods: HashMap::from([(7, PlaylistTrackSortMethod::RecentlyAdded)]),
            sidebar_collapsed: true,
            lyrics_fraction: 0.4,
            controls_left_width: 200.0,
            controls_right_width: 190.0,
            window_information: Some(WindowInformation {
                maximized: false,
                size: Size::new(px(800.0), px(800.0)),
            }),
        };

        storage.save(&stored);
        let loaded = storage.load_or_default();

        assert!(loaded.current_track.is_none());
        assert_eq!(loaded.volume, stored.volume);
        assert_eq!(loaded.sidebar_width, stored.sidebar_width);
        assert_eq!(loaded.queue_width, stored.queue_width);
        assert_eq!(loaded.show_queue, stored.show_queue);
        assert_eq!(loaded.show_lyrics, stored.show_lyrics);
        assert_eq!(loaded.split_fraction, stored.split_fraction);
        assert_eq!(loaded.split_fractions, stored.split_fractions);
        assert_eq!(
            loaded.liked_tracks_sort_method,
            stored.liked_tracks_sort_method
        );
        assert_eq!(loaded.playlist_sort_methods, stored.playlist_sort_methods);
        assert_eq!(loaded.sidebar_collapsed, stored.sidebar_collapsed);
        assert_eq!(loaded.lyrics_fraction, stored.lyrics_fraction);
        assert_eq!(loaded.controls_left_width, stored.controls_left_width);
        assert_eq!(loaded.controls_right_width, stored.controls_right_width);
        assert_eq!(loaded.window_information, stored.window_information);

        let loaded_table = loaded.table_settings.get("albums").unwrap();
        let stored_table = stored.table_settings.get("albums").unwrap();
        assert_eq!(loaded_table.column_widths, stored_table.column_widths);
        assert_eq!(loaded_table.column_order, stored_table.column_order);
        assert_eq!(loaded_table.view_mode, stored_table.view_mode);
        assert_eq!(loaded_table.sort, stored_table.sort);
    }
}
