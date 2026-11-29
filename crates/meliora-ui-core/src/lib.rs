//! UI 基础设施 member（Phase B4 安全集 + B4b-d + B5 增量迁入）。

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
