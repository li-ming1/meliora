//! `app_data.json` 的数据模型（Phase B4c 自 bin storage.rs 迁入）。
//!
//! 拥有各自独立分隔比例的五个视图键见 [`SPLIT_FRACTION_KEYS`]；表格设置按
//! 稳定键（`Column::ident`）存储。bin 侧的 I/O 包装（`Storage`）与
//! `capture_storage_data` 留在根 crate——后者读根侧 `Models`/`PlaybackInfo`
//! 两个 Global，且固有方法无法在类型定义 crate 之外补写（孤儿规则）。

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use gpui::{Pixels, Size, px, size};
use serde::{Deserialize, Serialize};

use meliora_library::db::{LikedTrackSortMethod, PlaylistTrackSortMethod};

/// 无持久化窗口几何时的默认宽高（逻辑像素）。只此一处：反序列化缺省、
/// `WindowInformation::default` 与 bin 侧 `main_window_bounds` 的回退共用。
const DEFAULT_WINDOW_WIDTH: f32 = 1024.0;
const DEFAULT_WINDOW_HEIGHT: f32 = 700.0;

/// 窗口几何镜像（退出时随 `StorageData` 持久化）。
///
/// `#[serde(default)]` 不是可选项：`app_data.json` 里只要有旧版本写下的**部分对象**
/// （例如将来给本结构加字段），缺省保护缺失就会让整个文件反序列化失败，
/// `load_or_default` 静默回退默认值——用户丢掉音量、列宽、窗口尺寸全部 UI 状态。
#[derive(Clone, Serialize, Deserialize, Debug, PartialEq)]
#[serde(default)]
pub struct WindowInformation {
    pub maximized: bool,
    pub size: Size<Pixels>,
}

impl Default for WindowInformation {
    fn default() -> Self {
        Self {
            maximized: false,
            size: Self::default_size(),
        }
    }
}

impl WindowInformation {
    /// 无持久化几何时的默认窗口尺寸。
    pub fn default_size() -> Size<Pixels> {
        size(px(DEFAULT_WINDOW_WIDTH), px(DEFAULT_WINDOW_HEIGHT))
    }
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

    /// 扫描器可能存入 Windows 扩展路径，恢复播放时则拿到普通路径。
    /// 只在内存中比较，不在列表渲染时访问文件系统。
    pub fn matches_path(&self, path: &Path) -> bool {
        if self.0 == path {
            return true;
        }
        #[cfg(windows)]
        {
            use meliora_core::paths::{strip_verbatim_prefix, strip_verbatim_prefix_path};
            if let (Some(current), Some(candidate)) = (self.0.to_str(), path.to_str()) {
                return Path::new(strip_verbatim_prefix(current).as_ref())
                    == Path::new(strip_verbatim_prefix(candidate).as_ref());
            }
            strip_verbatim_prefix_path(&self.0) == strip_verbatim_prefix_path(path)
        }
        #[cfg(not(windows))]
        false
    }
}

impl PartialEq<std::path::PathBuf> for CurrentTrack {
    fn eq(&self, other: &std::path::PathBuf) -> bool {
        self.matches_path(other)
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

/// `app_data.json` 的载入属性：新增字段必须带缺省保护，否则旧文件载入失败
/// （`load_or_default` 会静默回退默认值，用户丢掉音量/列宽/窗口尺寸全部 UI 状态）。
#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn restored_track_matches_scanned_drive_and_unc_paths() {
        for (plain, scanned) in [
            (r"C:\Music\晚风.wav", r"\\?\C:\Music\晚风.wav"),
            (r"\\server\share\晚风.wav", r"\\?\UNC\server\share\晚风.wav"),
        ] {
            let restored = CurrentTrack::new(plain.into());
            assert_eq!(restored, PathBuf::from(scanned));
            assert_ne!(restored, PathBuf::from(r"C:\Other\晚风.wav"));
        }
    }

    /// 属性一：`{}` 能载入且等于默认值 ⇔ `StorageData` 每个字段都有 `#[serde(default…)]`。
    #[test]
    fn empty_object_loads_as_defaults() {
        let loaded: StorageData = serde_json::from_str("{}").expect("空对象必须能载入");
        assert_eq!(
            serde_json::to_value(&loaded).unwrap(),
            serde_json::to_value(StorageData::default()).unwrap()
        );
    }

    /// 属性二：嵌套对象缺字段只补缺省，不丢同层其它字段（旧版本写下的部分对象）。
    /// 这正是 `WindowInformation` 原本缺失的那层保护：几何对象少一个字段，
    /// 整个 `app_data.json` 都会被丢弃。
    #[test]
    fn partial_nested_objects_keep_other_fields() {
        let loaded: StorageData = serde_json::from_str(
            r#"{"volume":0.25,"window_information":{"maximized":true},
                "table_settings":{"albums":{"column_widths":{"title":240.0}}}}"#,
        )
        .expect("部分对象必须能载入");

        assert!((loaded.volume - 0.25).abs() < f64::EPSILON);
        let window = loaded.window_information.expect("窗口几何应保留");
        assert!(window.maximized);
        assert_eq!(window.size, WindowInformation::default_size());
        let albums = &loaded.table_settings["albums"];
        assert_eq!(albums.column_widths.get("title"), Some(&240.0));
        assert!(albums.column_order.is_empty(), "缺省列序应降级而非载入失败");
    }
}
