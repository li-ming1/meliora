use serde::{Deserialize, Serialize};

pub const DEFAULT_GRID_MIN_ITEM_WIDTH: f32 = 192.0;
pub const MIN_GRID_MIN_ITEM_WIDTH: f32 = 128.0;
pub const MAX_GRID_MIN_ITEM_WIDTH: f32 = 384.0;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "snake_case")]
pub enum StartupLibraryView {
    #[default]
    Albums,
    Artists,
    Tracks,
    LikedSongs,
    Files,
}

fn default_grid_min_item_width() -> f32 {
    DEFAULT_GRID_MIN_ITEM_WIDTH
}

fn default_slim_scrollbars() -> bool {
    true
}

fn default_queue_select_on_click() -> bool {
    true
}

fn default_close_to_tray() -> bool {
    true
}

pub fn clamp_grid_min_item_width(value: f32) -> f32 {
    if !value.is_finite() {
        return DEFAULT_GRID_MIN_ITEM_WIDTH;
    }

    value.clamp(MIN_GRID_MIN_ITEM_WIDTH, MAX_GRID_MIN_ITEM_WIDTH)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InterfaceSettings {
    #[serde(default)]
    pub language: String,
    #[serde(default)]
    pub theme: Option<String>,
    #[serde(default)]
    pub full_width_library: bool,
    #[serde(default)]
    pub two_column_library: bool,
    #[serde(default, deserialize_with = "crate::deserialize_lenient")]
    pub startup_library_view: StartupLibraryView,
    #[serde(default = "default_grid_min_item_width")]
    pub grid_min_item_width: f32,
    #[serde(default)]
    pub reduced_motion: bool,
    /// 沉浸页在最大化窗口内显示，保留系统任务栏。旧设置继续进入系统全屏。
    #[serde(default)]
    pub windowed_immersive: bool,
    #[serde(default)]
    pub always_show_scrollbars: bool,
    #[serde(default = "default_slim_scrollbars")]
    pub slim_scrollbars: bool,
    #[serde(default = "default_queue_select_on_click")]
    pub queue_select_on_click: bool,
    #[serde(default)]
    pub desktop_lyrics: bool,
    /// 桌面歌词窗口拖动后的屏幕坐标（逻辑 px）；None = 默认主屏底部居中。
    #[serde(default)]
    pub desktop_lyrics_pos: Option<[f64; 2]>,
    /// 关闭主窗口时隐藏到托盘而不是退出（需托盘壳可用；Linux 无托盘，
    /// 该设置在那里无效）。
    #[serde(default = "default_close_to_tray")]
    pub close_to_tray: bool,
    /// 启动时直接以托盘隐藏状态启动。
    #[serde(default)]
    pub start_minimized: bool,
}

impl InterfaceSettings {
    pub fn normalized_grid_min_item_width(&self) -> f32 {
        clamp_grid_min_item_width(self.grid_min_item_width)
    }

    pub fn effective_full_width(&self) -> bool {
        self.full_width_library || self.two_column_library
    }
}

impl Default for InterfaceSettings {
    fn default() -> Self {
        Self {
            language: String::new(),
            theme: None,
            full_width_library: false,
            two_column_library: false,
            startup_library_view: StartupLibraryView::default(),
            grid_min_item_width: default_grid_min_item_width(),
            reduced_motion: false,
            windowed_immersive: false,
            always_show_scrollbars: false,
            slim_scrollbars: true,
            queue_select_on_click: true,
            desktop_lyrics: false,
            desktop_lyrics_pos: None,
            close_to_tray: true,
            start_minimized: false,
        }
    }
}
