use std::{collections::HashMap, fs, path::PathBuf};

use gpui::App;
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
}

impl Storage {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// 把 `StorageData` 保存到文件系统
    ///
    /// 先写同目录临时文件再 rename 原子替换（Windows 侧为
    /// MOVEFILE_REPLACE_EXISTING），断电/崩溃不会留下截断的 `app_data.json`。
    pub fn save(&self, data: &StorageData) {
        // 临时文件放同目录保证同卷 rename；`.tmp` 后缀拼接原文件名，避开真实扩展名
        let mut tmp_name = self.path.file_name().unwrap_or_default().to_os_string();
        tmp_name.push(".tmp");
        let tmp_path = self.path.with_file_name(tmp_name);

        let result = fs::File::create(&tmp_path)
            .and_then(|file| {
                serde_json::to_writer(&file, data)
                    .map_err(|e| e.into())
                    .and_then(|()| file.sync_all())
            })
            // file 已在此前闭包结束时 drop，Windows rename 替换不受句柄阻塞
            .and_then(|()| fs::rename(&tmp_path, &self.path));
        if let Err(e) = result {
            warn!("could not save `AppState` {:?}", e);
            // 旧文件原样保留，只清理残留临时文件
            let _ = fs::remove_file(&tmp_path);
        }
    }

    /// 从存储载入 `StorageData`；出现任何错误时使用 `StorageData::default`
    pub fn load_or_default(&self) -> StorageData {
        fs::File::open(&self.path)
            .and_then(|file| {
                serde_json::from_reader(file)
                    .map_err(|e| e.into())
                    .map(|mut data: StorageData| {
                        // 旧版以本地化显示名为表格设置键，先统一迁到稳定键
                        crate::ui::library_table::migrate_legacy_table_settings(
                            &mut data.table_settings,
                        );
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
