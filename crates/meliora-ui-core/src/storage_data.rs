//! `app_data.json` 的数据模型（Phase B4c 自 bin storage.rs 迁入）。
//!
//! 拥有各自独立分隔比例的五个视图键见 [`SPLIT_FRACTION_KEYS`]；表格设置按
//! 稳定键（`Column::ident`）存储。bin 侧的 I/O 包装（`Storage`）与
//! `capture_storage_data` 留在根 crate——后者读根侧 `Models`/`PlaybackInfo`
//! 两个 Global，且固有方法无法在类型定义 crate 之外补写（孤儿规则）。

use std::{collections::HashMap, path::PathBuf};

use gpui::{Pixels, Size, px};
use serde::{Deserialize, Serialize};

use meliora_library::db::{LikedTrackSortMethod, PlaylistTrackSortMethod};

/// 窗口几何镜像（退出时随 `StorageData` 持久化）。
#[derive(Clone, Serialize, Deserialize, Debug, PartialEq)]
pub struct WindowInformation {
    pub maximized: bool,
    pub size: Size<Pixels>,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct CurrentTrack(PathBuf);

impl CurrentTrack {
    pub fn new(path: PathBuf) -> Self {
        CurrentTrack(path)
    }

    pub fn get_path(&self) -> &PathBuf {
        &self.0
    }
}

impl PartialEq<std::path::PathBuf> for CurrentTrack {
    fn eq(&self, other: &std::path::PathBuf) -> bool {
        &self.0 == other
    }
}

pub const DEFAULT_SIDEBAR_WIDTH: Pixels = px(225.0);
pub const DEFAULT_QUEUE_WIDTH: Pixels = px(275.0);
pub const DEFAULT_SPLIT_FRACTION: Pixels = px(0.50);
pub const DEFAULT_LYRICS_FRACTION: Pixels = px(0.35);
pub const DEFAULT_CONTROLS_LEFT_WIDTH: Pixels = px(275.0);
pub const DEFAULT_CONTROLS_RIGHT_WIDTH: Pixels = px(220.0);

fn default_sidebar_width() -> f32 {
    f32::from(DEFAULT_SIDEBAR_WIDTH)
}

fn default_queue_width() -> f32 {
    f32::from(DEFAULT_QUEUE_WIDTH)
}

fn default_split_fraction() -> f32 {
    f32::from(DEFAULT_SPLIT_FRACTION)
}

fn default_volume() -> f64 {
    1.0
}

fn default_table_settings() -> HashMap<String, TableSettings> {
    HashMap::new()
}

fn default_table_view_mode() -> TableViewModeSetting {
    TableViewModeSetting::List
}

fn default_liked_tracks_sort_method() -> LikedTrackSortMethod {
    LikedTrackSortMethod::ReleaseOrder
}

fn default_playlist_sort_methods() -> HashMap<i64, PlaylistTrackSortMethod> {
    HashMap::new()
}

fn default_lyrics_fraction() -> f32 {
    f32::from(DEFAULT_LYRICS_FRACTION)
}

fn default_show_queue() -> bool {
    true
}

fn default_controls_left_width() -> f32 {
    f32::from(DEFAULT_CONTROLS_LEFT_WIDTH)
}

fn default_controls_right_width() -> f32 {
    f32::from(DEFAULT_CONTROLS_RIGHT_WIDTH)
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TableViewModeSetting {
    #[default]
    List,
    Grid,
}

/// 表格用户上次点选的排序，列以稳定键（`Column::ident`）存储。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableSortSetting {
    #[serde(default)]
    pub column: String,
    /// 缺省升序。
    #[serde(default = "default_sort_ascending")]
    pub ascending: bool,
}

fn default_sort_ascending() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TableSettings {
    #[serde(default)]
    pub column_widths: HashMap<String, f32>,
    /// 按显示顺序排列的可见列。缺失的列视为隐藏。条目是列稳定键
    /// （`Column::ident`），不是本地化显示名。
    #[serde(default)]
    pub column_order: Vec<String>,
    /// 用于迁移旧设置文件的遗留字段。
    #[serde(default, skip_serializing)]
    pub hidden_columns: Vec<String>,
    #[serde(default = "default_table_view_mode")]
    pub view_mode: TableViewModeSetting,
    /// 用户最后一次点选的排序；None = 从未点过，走各表默认行为。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<TableSortSetting>,
}

fn default_split_fractions() -> HashMap<String, f32> {
    HashMap::new()
}

/// 拥有各自独立分隔比例的五个视图键。
pub const SPLIT_FRACTION_KEYS: [&str; 5] = ["albums", "tracks", "artists", "playlist", "files"];

/// 退出应用时要存储的数据
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageData {
    pub current_track: Option<CurrentTrack>,
    #[serde(default = "default_volume")]
    pub volume: f64,
    /// 音乐库侧栏宽度，单位像素
    #[serde(default = "default_sidebar_width")]
    pub sidebar_width: f32,
    /// 队列面板宽度，单位像素
    #[serde(default = "default_queue_width")]
    pub queue_width: f32,
    #[serde(default = "default_show_queue")]
    pub show_queue: bool,
    #[serde(default)]
    pub show_lyrics: bool,
    /// 遗留的单一分隔比例——为了读旧配置文件时的向后兼容而保留。新的保存一律写
    /// `split_fractions`。
    #[serde(default = "default_split_fraction")]
    pub split_fraction: f32,
    /// 按视图名分键的每视图分隔比例（albums、tracks、artists、playlist、files）。
    #[serde(default = "default_split_fractions")]
    pub split_fractions: HashMap<String, f32>,
    #[serde(default = "default_table_settings")]
    pub table_settings: HashMap<String, TableSettings>,
    #[serde(default = "default_liked_tracks_sort_method")]
    pub liked_tracks_sort_method: LikedTrackSortMethod,
    #[serde(default = "default_playlist_sort_methods")]
    pub playlist_sort_methods: HashMap<i64, PlaylistTrackSortMethod>,
    #[serde(default)]
    pub sidebar_collapsed: bool,
    /// 歌词面板高度的比例（0..1）
    #[serde(default = "default_lyrics_fraction")]
    pub lyrics_fraction: f32,
    /// 播放栏左段（信息区）宽度，单位像素
    #[serde(default = "default_controls_left_width")]
    pub controls_left_width: f32,
    /// 播放栏右段（次级控件）宽度，单位像素
    #[serde(default = "default_controls_right_width")]
    pub controls_right_width: f32,
    #[serde(default)]
    pub window_information: Option<WindowInformation>,
}

impl StorageData {
    pub fn sidebar_width(&self) -> Pixels {
        px(self.sidebar_width)
    }

    pub fn queue_width(&self) -> Pixels {
        px(self.queue_width)
    }

    /// 取某个视图键（如 "albums"）的分隔比例。回退到遗留的 `split_fraction` 字段，
    /// 再回退到编译期默认值。
    pub fn split_fraction_for(&self, key: &str) -> Pixels {
        if let Some(&f) = self.split_fractions.get(key)
            && f > 0.0
        {
            return px(f);
        }
        // 遗留 / 迁移路径
        if self.split_fraction > 0.0 {
            px(self.split_fraction)
        } else {
            DEFAULT_SPLIT_FRACTION
        }
    }

    pub fn lyrics_fraction(&self) -> Pixels {
        px(self.lyrics_fraction)
    }

    pub fn controls_left_width(&self) -> Pixels {
        px(self.controls_left_width)
    }

    pub fn controls_right_width(&self) -> Pixels {
        px(self.controls_right_width)
    }
}

impl Default for StorageData {
    fn default() -> Self {
        Self {
            current_track: None,
            volume: default_volume(),
            sidebar_width: default_sidebar_width(),
            queue_width: default_queue_width(),
            show_queue: default_show_queue(),
            show_lyrics: false,
            split_fraction: default_split_fraction(),
            split_fractions: default_split_fractions(),
            table_settings: default_table_settings(),
            liked_tracks_sort_method: default_liked_tracks_sort_method(),
            playlist_sort_methods: default_playlist_sort_methods(),
            sidebar_collapsed: false,
            lyrics_fraction: default_lyrics_fraction(),
            controls_left_width: default_controls_left_width(),
            controls_right_width: default_controls_right_width(),
            window_information: None,
        }
    }
}
