//! 平台托盘与应用共享的菜单命令及翻译。
use cntp_i18n::tr;

/// 平台壳（图标/菜单/tooltip）事件 → 应用侧命令。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    /// 左键单击托盘图标 / 菜单的显隐项。
    ToggleWindow,
    /// 第二次启动实例发来的唤回请求（Windows）。
    ShowWindow,
    /// 打开设置窗口（托盘是窗口隐藏后的唯一入口，菜单里必须能到达设置）。
    OpenSettings,
    Quit,
    PlayPause,
    Next,
    Previous,
}

/// 两平台共用的菜单标签。集中在此保证 i18n 生成器的"单一定义点"约束
/// （同一 tr! 键只允许在一个源码位置定义）；平台专属标签
/// （TRAY_SHOW/TRAY_HIDE、TRAY_TOGGLE）留在各自平台模块。
pub(super) fn play_pause_label() -> String {
    tr!("TRAY_PLAY_PAUSE", "Play/Pause").to_string()
}

pub(super) fn previous_label() -> String {
    tr!("TRAY_PREVIOUS", "Previous").to_string()
}

pub(super) fn next_label() -> String {
    tr!("TRAY_NEXT", "Next").to_string()
}

pub(super) fn quit_label() -> String {
    tr!("TRAY_QUIT", "Quit").to_string()
}

pub(super) fn settings_label() -> String {
    tr!("TRAY_SETTINGS", "Settings…").to_string()
}

pub(super) fn app_name_label() -> String {
    tr!("APP_NAME").to_string()
}
