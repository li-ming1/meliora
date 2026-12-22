//! UI 基础设施 member：设计令牌、主题、组件库、`Models` 运行时镜像、导航、
//! 图片缓存与回收漏斗、输入映射。
//!
//! 边界：本层不认识 bin 的页面/控制器，只通过 `library_access::LibraryAccess`
//! 这类 trait 拿库能力（实现由 bin 注册）；平台壳（托盘、窗口控件）与页面装配
//! 留在 bin。本层完工靠 bin 的 re-export 保持既有路径不变（`pub use
//! meliora_ui_core::X;`），新增模块时沿用同一形态。回收漏斗的年龄门与图集
//! 契约见 `AGENTS.md`「内存」各节，动 `managed_image` 前先读。

pub mod assets;
pub mod availability;
pub mod caching;
pub mod components;
pub mod constants;
pub mod design;
pub mod keymap;
pub mod library_access;
pub mod models;
pub mod navigation;
pub mod queue_actions;
pub mod queue_metadata;
pub mod scroll_follow;
pub mod storage_data;
pub mod theme;
pub mod util;

#[cfg(test)]
#[global_allocator]
static COUNTING_ALLOCATOR: meliora_test_support::alloc_guard::CountingAllocator =
    meliora_test_support::alloc_guard::CountingAllocator;

/// 托盘关闭决策的注册钩子（B5 反转：窗口关闭按钮在 member，托盘决策在 bin）。
/// bin 启动期在 Windows/macOS 注册 `tray::request_close`；未注册（Linux 无托盘）
/// 时就地回退为退出——与原 window_header 的 cfg 回退语义一致。
pub struct TrayCloseHook(pub Option<fn(&mut gpui::Window, &mut gpui::App)>);

impl gpui::Global for TrayCloseHook {}

/// 主窗 ✕ 按钮的统一入口：有钩子走钩子（托盘隐藏/退出决策），无钩子退出。
pub fn request_tray_close(window: &mut gpui::Window, cx: &mut gpui::App) {
    match cx.try_global::<TrayCloseHook>().and_then(|h| h.0) {
        Some(f) => f(window, cx),
        None => cx.quit(),
    }
}
