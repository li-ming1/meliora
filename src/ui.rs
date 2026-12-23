mod about;
mod actions;
pub mod app;
mod artist_picker;
pub use meliora_ui_core::assets;
pub use meliora_ui_core::availability;
pub use meliora_ui_core::caching;
mod command_palette;
pub use meliora_ui_core::components;
pub use meliora_ui_core::constants;
mod controls;
pub use meliora_ui_core::design;
pub mod desktop_lyrics;
mod equalizer;
mod global_actions;
mod header;
mod immersive;
pub use meliora_ui_core::keymap;
#[cfg(feature = "kugou")]
mod kugou;
pub mod library;
pub use meliora_ui_core::library_access;
pub mod library_table;
mod lyrics;
mod main_window;
pub use meliora_ui_core::models;
pub use meliora_ui_core::navigation;
#[cfg(feature = "kugou")]
mod online_common;
#[cfg(feature = "kugou")]
mod online_track_row;
mod playback_bridge;
mod queue;
pub use meliora_ui_core::queue_actions;
pub use meliora_ui_core::queue_metadata;
mod right_sidebar;
pub use meliora_ui_core::scroll_follow;
mod search;
pub mod storage;
// crate 内可见（非 pub）：托盘菜单需要打开设置窗口（tray.rs 在 crate 根，
// 私有模块对它不可见）。
pub(crate) mod settings;
pub use meliora_ui_core::theme;
mod toasts;
mod troubleshooting;
pub use meliora_ui_core::util;
mod view_handle;
