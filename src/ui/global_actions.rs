#[cfg(debug_assertions)]
use std::sync::atomic::{AtomicUsize, Ordering};

use cntp_i18n::tr;
use gpui::{Action, App, AppContext, Menu, MenuItem, SharedString, actions};
#[cfg(debug_assertions)]
use tracing::error;
use tracing::{debug, info, warn};

use crate::ui::{
    app::Pool,
    settings::{SettingsSectionKind, open_settings_window, open_settings_window_with_section},
    troubleshooting::{copy_troubleshooting_info, open_log},
};
#[cfg(debug_assertions)]
use meliora_core::toasts::{Toast, emit_toast};
use meliora_library::{db, scan::ScanInterface};
use meliora_playback::{interface::PlaybackInterface, queue::QueueItemData, thread::PlaybackState};

use super::models::{Models, PlaybackInfo};

actions!(
    meliora,
    [Quit, About, CloseWindow, Search, Settings, OpenEqualizer]
);
actions!(meliora, [OpenThemeFolder]);

// PlayPause 的类型声明迁 meliora-ui-core（B5，input.rs 的 space 处理器需要）。
// 此 re-export 保持既有 crate::global_actions::PlayPause 路径全部可用。
pub use meliora_ui_core::components::input::PlayPause;
actions!(
    player,
    [
        Next,
        Previous,
        ShuffleAll,
        StopAfterCurrent,
        ToggleImmersive
    ]
);
actions!(scan, [ForceScan, Scan]);
// 调试演示动作只在 debug 构建注册：keybinds.json 的 alt-shift-t 绑定在
// release 下落到无处理器的动作名上（空操作），普通用户不再可能按出测试 toast
#[cfg(debug_assertions)]
actions!(debug, [TestToast]);
actions!(meliora, [HideSelf, HideOthers, ShowAll]);
actions!(help, [Issues]);
actions!(queue, [Undo]);

pub fn register_actions(cx: &mut App) {
    debug!("registering actions");
    cx.on_action(quit);
    cx.on_action(close_window);
    cx.on_action(play_pause);
    cx.on_action(next);
    cx.on_action(previous);
    cx.on_action(toggle_immersive);
    cx.on_action(hide_self);
    cx.on_action(hide_others);
    cx.on_action(show_all);
    cx.on_action(about);
    cx.on_action(force_scan);
    cx.on_action(open_settings);
    cx.on_action(open_equalizer);
    cx.on_action(undo);
    cx.on_action(issues);
    cx.on_action(shuffle_all);
    cx.on_action(stop_after_current);
    cx.on_action(scan);
    cx.on_action(open_log);
    cx.on_action(copy_troubleshooting_info);
    cx.on_action(open_theme_folder);
    #[cfg(debug_assertions)]
    cx.on_action(test_toast);

    debug!("actions: {:?}", cx.all_action_names());
    debug!("action available: {:?}", cx.is_action_available(&Quit));

    let mut app_menu = MenuBuilder::new(tr!("APP_NAME"))
        .add_item(menu_item(
            tr!("ABOUT", "About Meliora"),
            About,
            MenuPlatform::All,
        ))
        .add_item(menu_separator(MenuPlatform::All))
        .add_item(menu_item(tr!("SETTINGS"), Settings, MenuPlatform::All));

    app_menu = app_menu
        .platform(MenuPlatform::MacOS)
        .add_item(menu_separator(MenuPlatform::MacOS))
        .add_item(Some(MenuItem::os_submenu(
            "Services",
            gpui::SystemMenuType::Services,
        )))
        .add_item(menu_separator(MenuPlatform::MacOS))
        .add_item(menu_item(
            tr!("HIDE", "Hide Meliora"),
            HideSelf,
            MenuPlatform::MacOS,
        ))
        .add_item(menu_item(
            tr!("HIDE_OTHERS", "Hide Others"),
            HideOthers,
            MenuPlatform::MacOS,
        ))
        .add_item(menu_item(
            tr!("SHOW_ALL", "Show All"),
            ShowAll,
            MenuPlatform::MacOS,
        ))
        .add_item(menu_separator(MenuPlatform::All))
        .add_item(menu_item(
            tr!("QUIT", "Quit Meliora"),
            Quit,
            MenuPlatform::All,
        ));

    let window_menu = MenuBuilder::new(tr!(
        "WINDOW",
        "Window",
        #description = "The Window menu. Must *exactly* match the text required by macOS."
    ))
    .platform(MenuPlatform::MacOS)
    .build();

    let menus = [app_menu.build(), window_menu]
        .into_iter()
        .flatten()
        .collect::<Vec<Menu>>();
    cx.set_menus(menus);
}

fn quit(_: &Quit, cx: &mut App) {
    info!("Quitting...");
    cx.quit();
}

fn close_window(_: &CloseWindow, cx: &mut App) {
    cx.defer(|cx| {
        let Some(window_id) = cx.active_window() else {
            warn!("No active window to close");
            return;
        };
        _ = cx.update_window(window_id, |_, window, cx| {
            // 主窗走托盘关闭决策（close_to_tray 隐藏/退出），与 ✕ / Alt+F4
            // 收敛同一决策；直接 remove_window 会绕过它真销毁主窗。
            // Linux 没有托盘（main.rs 的 mod tray 被 cfg 门控）、也无 close_to_tray
            // 语义，回退到直接移除——即本改动之前的行为。
            #[cfg(any(windows, target_os = "macos"))]
            crate::tray::close_for_shortcut(window, cx);
            #[cfg(not(any(windows, target_os = "macos")))]
            window.remove_window();
            #[cfg(not(any(windows, target_os = "macos")))]
            let _ = cx;
        })
    });
}

fn play_pause(_: &PlayPause, cx: &mut App) {
    let state = cx.global::<PlaybackInfo>().playback_state.read(cx);
    let interface = cx.global::<PlaybackInterface>();
    match state {
        PlaybackState::Playing => interface.pause(),
        PlaybackState::Stopped | PlaybackState::Paused => interface.play(),
    }
}

fn next(_: &Next, cx: &mut App) {
    let interface = cx.global::<PlaybackInterface>();
    interface.next();
}

fn previous(_: &Previous, cx: &mut App) {
    let interface = cx.global::<PlaybackInterface>();
    interface.previous();
}

fn toggle_immersive(_: &ToggleImmersive, cx: &mut App) {
    let entering = !*cx.global::<Models>().immersive.read(cx);
    super::immersive::set_immersive(entering, cx);
}

fn hide_self(_: &HideSelf, cx: &mut App) {
    cx.hide();
}

fn hide_others(_: &HideOthers, cx: &mut App) {
    cx.hide_other_apps();
}

fn show_all(_: &ShowAll, cx: &mut App) {
    cx.unhide_other_apps();
}

fn about(_: &About, cx: &mut App) {
    let show_about = cx.global::<Models>().show_about.clone();
    show_about.write(cx, true);
}

fn force_scan(_: &ForceScan, cx: &mut App) {
    let scanner = cx.global::<ScanInterface>();
    scanner.force_scan();
}

fn scan(_: &Scan, cx: &mut App) {
    let scanner = cx.global::<ScanInterface>();
    scanner.scan();
}

#[cfg(debug_assertions)]
fn test_toast(_: &TestToast, _cx: &mut App) {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);

    match n % 5 {
        0 => emit_toast(Toast::info(tr!(
            "TEST_TOAST_INFO",
            "Info toast #{{n}}",
            n = n
        ))),
        1 => emit_toast(Toast::success(tr!(
            "TEST_TOAST_SUCCESS",
            "Success toast #{{n}}",
            n = n
        ))),
        2 => emit_toast(Toast::warning(tr!(
            "TEST_TOAST_WARNING",
            "Warning toast #{{n}}",
            n = n
        ))),
        3 => emit_toast(
            Toast::error(tr!(
                "TEST_TOAST_ERROR",
                "Error toast #{{n}} (with action)",
                n = n
            ))
            .with_action(tr!("TEST_TOAST_RETRY", "Retry"), |_cx| {
                info!("test toast action clicked");
            }),
        ),
        // 原先是：define_error!(TestError{..}) + emit_error
        _ => {
            error!("test emit_error, n={n}");
            emit_toast(Toast::error(tr!(
                "TEST_TOAST_EMIT_ERROR",
                "Error via emit_error (n={{n}})",
                n = n
            )));
        }
    }
}

fn open_settings(_: &Settings, cx: &mut App) {
    open_settings_window(cx);
}

fn open_equalizer(_: &OpenEqualizer, cx: &mut App) {
    open_settings_window_with_section(cx, SettingsSectionKind::Equalizer);
}

fn issues(_: &Issues, cx: &mut App) {
    cx.open_url("https://github.com/li-ming1/meliora/issues");
}

fn shuffle_all(_: &ShuffleAll, cx: &mut App) {
    // 全库查询与逐曲目的条目构建过去跑在 UI 线程上；10 万曲目的库里那会把主线程
    // 冻住几百 ms。条目携带的是纯数据——逐行的 UI 元数据住在 queue_metadata 旁表里，
    // 首次使用时才在 UI 线程上解析——所以线程外不会构建任何 GPUI 拥有的东西。
    let pool = cx.global::<Pool>().0.clone();
    cx.spawn(async move |cx| {
        // 失败保留旧队列（"失败保留旧快照"惯例）：查询失败若吞错为空表，下面
        // 会 replace_queue(空) 把队列直接清空。空库（Ok(空 vec)）是合法状态，
        // 维持"替换为空"的现有行为。
        let tracks = match meliora_core::RUNTIME
            .spawn(async move { db::list_all_tracks(&pool).await })
            .await
        {
            // JoinError：RUNTIME 任务级失败（阻塞池关闭/任务 panic）
            Err(join_err) => {
                warn!("shuffle all: track list task failed: {join_err}, keeping previous queue");
                return;
            }
            // DB 错误：不开 shuffle、不 replace，保留旧队列
            Ok(Err(db_err)) => {
                warn!("shuffle all: could not load tracks: {db_err}, keeping previous queue");
                return;
            }
            Ok(Ok(tracks)) => tracks,
        };

        let items: Vec<QueueItemData> = tracks
            .into_iter()
            .map(|(path, id, album_id)| QueueItemData::new(path.into(), Some(id), Some(album_id)))
            .collect();

        cx.update(|cx| {
            let interface = cx.global::<PlaybackInterface>();

            if !(*cx.global::<PlaybackInfo>().shuffling.read(cx)) {
                interface.toggle_shuffle();
            }
            interface.replace_queue(items);
        });
    })
    .detach();
}

fn undo(_: &Undo, cx: &mut App) {
    let interface = cx.global::<PlaybackInterface>();
    interface.undo();
}

fn stop_after_current(_: &StopAfterCurrent, cx: &mut App) {
    let interface = cx.global::<PlaybackInterface>();
    interface.toggle_stop_after_current();
}

fn open_theme_folder(_: &OpenThemeFolder, cx: &mut App) {
    let themes_dir = meliora_core::paths::data_dir().join(crate::ui::theme::THEMES_DIR_NAME);
    let _ = std::fs::create_dir_all(&themes_dir);
    cx.open_with_system(&themes_dir);
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MenuPlatform {
    MacOS,
    All,
}

impl MenuPlatform {
    fn is_active(self) -> bool {
        match self {
            Self::MacOS => cfg!(target_os = "macos"),
            Self::All => true,
        }
    }
}

/// 为应用菜单栏构建单个 GPUI `Menu`。
pub struct MenuBuilder {
    name: SharedString,
    items: Vec<MenuItem>,
    platform: MenuPlatform,
    disabled: bool,
}

impl MenuBuilder {
    pub fn new(name: impl Into<SharedString>) -> Self {
        Self {
            name: name.into(),
            items: Vec::new(),
            platform: MenuPlatform::All,
            disabled: false,
        }
    }

    pub fn platform(mut self, platform: MenuPlatform) -> Self {
        self.platform = platform;
        self
    }

    pub fn add_item(mut self, item: impl Into<Option<MenuItem>>) -> Self {
        if let Some(item) = item.into() {
            self.items.push(item);
        }
        self
    }

    pub fn build(self) -> Option<Menu> {
        if !self.platform.is_active() {
            return None;
        }

        Some(Menu {
            name: self.name,
            items: self.items,
            disabled: self.disabled,
        })
    }
}

/// 创建一个 GPUI `MenuItem`，除非平台检查不通过。
pub fn menu_item<A: Action>(
    name: impl Into<SharedString>,
    action: A,
    platform: MenuPlatform,
) -> Option<MenuItem> {
    if !platform.is_active() {
        return None;
    }

    Some(MenuItem::action(name, action))
}

/// 创建一个 GPUI `MenuItem` 分隔线，除非平台检查不通过。
pub fn menu_separator(platform: MenuPlatform) -> Option<MenuItem> {
    if !platform.is_active() {
        return None;
    }

    Some(MenuItem::separator())
}
