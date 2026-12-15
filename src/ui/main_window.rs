//! 主窗重建、模态互斥与沉浸切换。具体的主窗类型和平台操作由装配层提供。
use gpui::{App, Entity, Global, WindowId};

use super::{artist_picker, components::modal::ModalActive, models::Models, toasts::ToastLayer};

/// 系统重开和托盘唤回共用原来的通知层。窗口可能已经重建，动作触发时再查询 ID。
pub(super) struct MainWindowHost {
    pub toast_layer: Entity<ToastLayer>,
    pub window_id: fn(&App) -> Option<WindowId>,
    pub set_fullscreen: fn(bool, &mut App),
}

impl Global for MainWindowHost {}

/// 仅主窗已有模态框时拒绝打开。允许打开时先收起艺人浮层。
pub(super) fn prepare_modal(cx: &mut App) -> bool {
    let window_id = (cx.global::<MainWindowHost>().window_id)(cx);
    if window_id.is_some_and(|id| cx.global::<ModalActive>().active_in(id)) {
        return false;
    }
    artist_picker::close(cx);
    true
}

/// 进入或离开沉浸模式：翻转 [`Models::immersive`] 并同步切换主窗口的 OS 全屏
/// 状态。所有入口（快捷键、侧栏开关、信息区双击、退出按钮）都汇入这里。
pub(super) fn set_immersive(entering: bool, cx: &mut App) {
    let immersive = cx.global::<Models>().immersive.clone();
    if *immersive.read(cx) == entering {
        return;
    }
    immersive.write(cx, entering);
    // 这里运行在点击/按键处理器的窗口更新上下文里，同步调 window.update 是
    // 重入、会被静默吞掉（进入分支的日志从不出现）——推到本轮 effect 之后，
    // 与 focus_main_window 的 defer 模式一致。
    let set_fullscreen = cx.global::<MainWindowHost>().set_fullscreen;
    cx.defer(move |cx| set_fullscreen(entering, cx));
}
