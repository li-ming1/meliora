//! 装配根：启动序列、主窗口构建与还原、设置副作用注册、退出刷写。
//!
//! 本文件是 bin 侧的组装点（AGENTS.md §B6+：装配层永远留在 bin），成员不得反向引用它。
//! 退出路径必须经 `wait_for_exit_flush`（`EXIT_FLUSH_ARMED`/`EXIT_FLUSH_DONE` 两枚原子量）：
//! storage 保存、统计刷写、日志 flush 都丢在后台执行器上，`run()` 返回后进程就不再等。
//! `main_window_bounds` 按主显示器**工作区**钳位（2026-12-03）：持久化的整屏尺寸会把
//! 播放栏顶到任务栏下方、按钮点不到。
use std::{
    ffi::OsString,
    fs,
    path::PathBuf,
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
    },
};

use cntp_i18n::{I18N_MANAGER, Locale, tr};
use gpui::*;
use gpui_platform::current_platform;
use prelude::FluentBuilder;
use tracing::{debug, error, info};

use crate::ui::storage::{Storage, capture_storage_data};
use crate::{
    controllers::{init_pbc_task, register_pbc_event_handlers},
    power::PowerManager,
    ui::{
        assets::MelioraAssetSource,
        caching::MelioraImageCache,
        command_palette::{CommandPalette, CommandPaletteHolder},
        library::missing_folder_dialog::MissingFolderDialog,
        models::WindowInformation,
        settings::corrupt_settings_dialog::CorruptSettingsDialog,
        toasts::ToastLayer,
    },
};
use meliora_core::sync::RecoveredRwLock;
use meliora_core::{paths, toasts};
use meliora_library::{
    Pool,
    db::create_pool,
    scan::{ScanInterface, start_scanner},
};
use meliora_playback::{
    interface::PlaybackInterface, queue::QueueItemData,
    session_storage::PlaybackSessionStorageWorker, thread::PlaybackThread,
};
use meliora_settings::{Settings, SettingsGlobal, SettingsHealth, setup_settings_with_outcome};

use super::{
    about::about_dialog,
    artist_picker::ArtistPickerView,
    components::{
        modal::{self, ModalActive},
        window_chrome::window_chrome,
    },
    controls::{Controls, InfoSection},
    global_actions::register_actions,
    header::Header,
    immersive::ImmersiveView,
    library::{
        Library,
        add_to_playlist::{AddToPlaylist, AddToPlaylistHost},
        sidebar::Sidebar,
    },
    main_window::MainWindowHost,
    models::{self, CurrentTrack, Models, PlaybackInfo, build_models},
    queue_actions::QueueIntent,
    right_sidebar::RightSidebar,
    search::SearchView,
    settings::close_settings_windows,
    theme::setup_theme_with_options,
};

pub(crate) struct MainWindow {
    pub controls: Entity<Controls>,
    pub sidebar: Entity<Sidebar>,
    pub right_sidebar: RightSidebar,
    pub library: Entity<Library>,
    pub header: Entity<Header>,
    pub search: Entity<SearchView>,
    pub artist_picker: Entity<ArtistPickerView>,
    pub show_queue: Entity<bool>,
    pub show_lyrics: Entity<bool>,
    pub show_about: Entity<bool>,
    pub immersive: Entity<bool>,
    immersive_change: Option<ImmersiveWindowChange>,
    pub immersive_view: Entity<ImmersiveView>,
    pub about_focus: FocusHandle,
    pub missing_folder_dialog: Entity<MissingFolderDialog>,
    pub corrupt_settings_dialog: Entity<CorruptSettingsDialog>,
    pub palette: Entity<CommandPalette>,
    pub add_to_playlist: Entity<AddToPlaylist>,
    pub image_cache: Entity<MelioraImageCache>,
    pub toast_layer: Entity<ToastLayer>,
}

impl Render for MainWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _render = crate::tally_render(crate::RenderedView::MainWindow);
        // 启动可观测性：首帧落地的时刻直接读日志行的前缀（logging.rs 用的是
        // `fmt::time::uptime()`，即进程年龄），所以这里不需要自带耗时字段。
        // 代价 = 每次重绘一次 `Once` 的原子读。
        static FIRST_FRAME: std::sync::Once = std::sync::Once::new();
        FIRST_FRAME.call_once(|| tracing::info!("[startup] first frame"));
        // 先清掉本窗上一帧的模态标记；本帧若有 modal，子树 render 会重新标记。
        // 其它窗口的标记不受影响（设置窗的扫码框不该让主窗快捷键失效）。
        cx.global::<ModalActive>()
            .clear(window.window_handle().window_id());

        let show_about = *self.show_about.read(cx);
        let immersive = *self.immersive.read(cx);
        if immersive {
            // 两种沉浸模式都隐藏应用标题栏，保留通知层。
            return div()
                .image_cache(self.image_cache.clone())
                .key_context("app")
                .size_full()
                .child(self.immersive_view.clone())
                .child(self.toast_layer.clone());
        }
        let show_queue = *self.show_queue.read(cx);
        let show_lyrics = *self.show_lyrics.read(cx);
        let show_sidebar = show_queue || show_lyrics;

        div()
            .image_cache(self.image_cache.clone())
            .key_context("app")
            .size_full()
            .child(window_chrome(
                div()
                    .cursor(CursorStyle::Arrow)
                    .on_drop(|ev: &ExternalPaths, _, cx| {
                        let items = ev
                            .paths()
                            .iter()
                            .filter(|path| droppable_audio_path(path))
                            .map(|path| QueueItemData::new(path.clone(), None, None))
                            .collect();

                        QueueIntent::Add.run(cx, move |cx| {
                            cx.global::<PlaybackInterface>().queue_list(items);
                        });
                    })
                    .overflow_hidden()
                    .size_full()
                    .flex()
                    // 否则整个应用都得翻转过来，不然侧栏图标会压住菜单栏的菜单
                    .flex_col_reverse()
                    .max_w_full()
                    .max_h_full()
                    .child(
                        // 侧边栏占满全高（贴到窗口最底部），播放栏只在其右侧
                        div()
                            .flex()
                            .flex_grow(1.0)
                            .min_h(px(0.0))
                            .w_full()
                            .child(self.sidebar.clone())
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .min_h(px(0.0))
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .w_full()
                                            .flex_grow(1.0)
                                            .min_h(px(0.0))
                                            .flex()
                                            .max_w_full()
                                            .max_h_full()
                                            .overflow_hidden()
                                            .child(
                                                AnyView::from(self.library.clone()).cached(
                                                    StyleRefinement::default()
                                                        .flex_1()
                                                        .min_w(px(0.0))
                                                        .h_full()
                                                        .max_w_full()
                                                        .max_h_full(),
                                                ),
                                            )
                                            .when(show_sidebar, |this| {
                                                this.child(self.right_sidebar.render(
                                                    cx,
                                                    show_queue,
                                                    show_lyrics,
                                                ))
                                            }),
                                    )
                                    .child(div().flex().w_full().h(px(68.0)).child(
                                        AnyView::from(self.controls.clone()).cached(
                                            StyleRefinement::default().flex_1().w_full().h_full(),
                                        ),
                                    )),
                            ),
                    )
                    .child(self.header.clone())
                    .child(self.search.clone())
                    .child(self.artist_picker.clone())
                    .child(self.palette.clone())
                    .child(self.add_to_playlist.clone())
                    .when(show_about, |this| {
                        this.child(about_dialog(self.about_focus.clone(), &|_, cx| {
                            let show_about = cx.global::<Models>().show_about.clone();
                            show_about.write(cx, false);
                        }))
                    })
                    // 两个对话框都保持挂载，由它们自己的 render 内部隐藏（空 div）。
                    // 在这里用 `scan_state` / `settings_health` 的读值来门控挂载，
                    // 会让根视图按扫描进度频率重渲染（扫描期间 250 ms 一次），
                    // 只为两个几乎永远为 false 的值——每 tick 整个窗口外壳都重建、
                    // 毫无收益。两种情况下实体都在树里，所以可见性与之前逐字节相同。
                    .child(self.missing_folder_dialog.clone())
                    .child(self.corrupt_settings_dialog.clone())
                    .child(self.toast_layer.clone()),
            ))
    }
}

pub fn find_fonts(cx: &mut App) -> gpui::Result<()> {
    let paths = cx.asset_source().list("!bundled:fonts")?;
    let mut fonts = vec![];
    for path in paths {
        if (path.ends_with(".ttf") || path.ends_with(".otf"))
            && let Some(v) = cx.asset_source().load(&path)?
        {
            fonts.push(v);
        }
    }

    let results = cx.text_system().add_fonts(fonts);
    debug!("loaded fonts: {:?}", cx.text_system().all_font_names());
    results
}

fn find_main_window(cx: &App) -> Option<WindowHandle<MainWindow>> {
    cx.windows()
        .into_iter()
        .find_map(|window| window.downcast::<MainWindow>())
}

/// 系统重开与托盘唤回共用入口。启动尚未安装宿主时由正常开窗流程接手。
fn restore_main_window(cx: &mut App) {
    if let Some(host) = cx.try_global::<MainWindowHost>() {
        let layer = host.toast_layer.clone();
        let _ = ensure_main_window(cx, layer);
    }
}

/// 托盘访问主窗口：在主窗口上执行一次操作（不存在返回 false）。
#[cfg(any(windows, target_os = "macos"))]
fn with_main_window(cx: &mut App, f: &mut dyn FnMut(&mut Window)) -> bool {
    let Some(handle) = find_main_window(cx) else {
        return false;
    };
    handle.update(cx, |_, window, _| f(window)).is_ok()
}

/// 托盘访问主窗口：给定句柄是否为主窗口。
#[cfg(any(windows, target_os = "macos"))]
fn is_main_window(cx: &App, handle: AnyWindowHandle) -> bool {
    find_main_window(cx)
        .is_some_and(|main| AnyWindowHandle::from(main).window_id() == handle.window_id())
}

/// 只撤销本次进入时做过的窗口操作。期间改变偏好，下次进入才生效。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ImmersiveWindowChange {
    Maximize,
    Fullscreen { was_maximized: bool },
}

impl ImmersiveWindowChange {
    fn on_entry(windowed: bool, maximized: bool, fullscreen: bool) -> Option<Self> {
        if fullscreen {
            return None;
        }
        if windowed {
            return (!maximized).then_some(Self::Maximize);
        }
        Some(Self::Fullscreen {
            was_maximized: maximized,
        })
    }
}

/// 退出尾笔（storage 落盘 + 统计写行 + 日志 flush）跑在 gpui 后台执行器上，
/// `app::run()` 返回后进程随时退出——不等待就会丢掉最后一笔（音量与窗口尺寸
/// 只存在于 app_data.json）。两个原子量区分「没安排尾笔」（非干净退出，立即返回）
/// 与「已安排未完成」（限时等待）：只有一个原子量的话，没走尾笔阴合的分支
/// 也要白白等满超时。
static EXIT_FLUSH_ARMED: AtomicBool = AtomicBool::new(false);
static EXIT_FLUSH_DONE: AtomicBool = AtomicBool::new(false);

/// 在 `app::run()` 之后调用：等退出尾笔落地，上限 500ms。
/// 自旋步进 5ms——尾笔是本地写盘，正常几毫秒；超时即放弃，宁可丢尾笔也不卡退出。
pub fn wait_for_exit_flush() {
    if !EXIT_FLUSH_ARMED.load(Ordering::Acquire) {
        return;
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
    while !EXIT_FLUSH_DONE.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// 主窗口拥有这次沉浸会话的还原信息。窗口内模式只用系统工作区，
/// 只有真实的 OS 全屏切换才会触发内存探针的瞬态窗口。
fn update_immersive_window(entering: bool, cx: &mut App) {
    let Some(handle) = find_main_window(cx) else {
        error!(entering, "immersive: main window not found");
        return;
    };
    let update = handle.update(cx, |main, window, cx| {
        if *main.immersive.read(cx) != entering {
            return;
        }
        let change = if entering {
            let windowed = cx
                .global::<SettingsGlobal>()
                .model
                .read(cx)
                .interface
                .windowed_immersive;
            main.immersive_change = ImmersiveWindowChange::on_entry(
                windowed,
                window.is_maximized(),
                window.is_fullscreen(),
            );
            main.immersive_change
        } else {
            main.immersive_change.take()
        };
        info!(entering, ?change, "immersive: window transition");
        match change {
            None => {}
            Some(ImmersiveWindowChange::Maximize) => {
                if !window.is_fullscreen() && window.is_maximized() != entering {
                    window.zoom_window();
                }
            }
            Some(ImmersiveWindowChange::Fullscreen { was_maximized }) => {
                if entering && was_maximized {
                    // Windows 必须先还原最大化窗口，等异步 SW_RESTORE 落地才能切全屏。
                    window.zoom_window();
                    enter_fullscreen_when_restored(window, cx, 16);
                    return;
                }
                if window.is_fullscreen() != entering {
                    crate::note_immersive_transition();
                    window.toggle_fullscreen();
                }
                if !entering && was_maximized {
                    // GPUI 异步还原样式和窗口矩形，之后才能重新最大化。
                    cx.on_next_frame(window, |main, window, cx| {
                        if !*main.immersive.read(cx)
                            && !window.is_fullscreen()
                            && !window.is_maximized()
                        {
                            window.zoom_window();
                        }
                    });
                }
            }
        }
    });
    if let Err(err) = update {
        error!(entering, %err, "immersive: window update failed");
    }
}

/// 退出沉浸页后，排队的还原回调也必须停止，避免把曲库页切到全屏。
fn enter_fullscreen_when_restored(window: &mut Window, cx: &Context<MainWindow>, remaining: u8) {
    if remaining == 0 {
        return;
    }
    cx.on_next_frame(window, move |main, window, cx| {
        if !matches!(
            main.immersive_change,
            Some(ImmersiveWindowChange::Fullscreen { .. })
        ) || !*main.immersive.read(cx)
            || window.is_fullscreen()
        {
            return;
        }
        if window.is_maximized() {
            enter_fullscreen_when_restored(window, cx, remaining - 1);
        } else {
            crate::note_immersive_transition();
            window.toggle_fullscreen();
        }
    });
}

/// 拖入路径只收音频文件：目录与非音频（拖一个文件夹、一张截图）以前会被当成曲目
/// 进队列，播放到就占一个 `UnsupportedFormat` 错误再跳。扩展名表与扫描共用
/// `SUPPORTED_EXTENSIONS`，额外放行 `mp4`（isomp4 解码器能读纯音轨 `.mp4`，
/// 但扫描白名单不含它）；这里只看字符串不 stat（拖入事件跑在 UI 线程，网络路径的
/// stat 会卡帧）。
fn droppable_audio_path(path: &std::path::Path) -> bool {
    path.extension().is_some_and(|extension| {
        extension.eq_ignore_ascii_case("mp4")
            || meliora_core::media::SUPPORTED_EXTENSIONS
                .iter()
                .any(|supported| extension.eq_ignore_ascii_case(supported))
    })
}

fn focus_main_window(window: WindowHandle<MainWindow>, cx: &mut App) {
    cx.activate(true);
    cx.defer(move |cx| {
        let _ = window.update(cx, |_, window, _| {
            window.activate_window();
        });
    });
}

fn main_window_bounds(cx: &mut App) -> WindowBounds {
    let Some(window_information) = cx.global::<Models>().window_information.read(cx).clone() else {
        return WindowBounds::Maximized(Bounds::centered(
            None,
            WindowInformation::default_size(),
            cx,
        ));
    };

    // 持久化尺寸可能来自更大的显示器。按整屏中心放置工作区大小的窗口，
    // 仍会把底部播放栏压到任务栏下，位置和尺寸都要以同一工作区为准。
    let bounds = cx
        .primary_display()
        .map(|display| {
            let area = display.visible_bounds();
            #[cfg(windows)]
            let area = {
                use windows::Win32::UI::WindowsAndMessaging::{
                    GetSystemMetrics, SM_CXPADDEDBORDER, SM_CYSCREEN, SM_CYSIZEFRAME,
                };
                // SAFETY: 只读主屏的尺寸和边框度量。整屏高度仅用于物理像素换算。
                let (height, frame) = unsafe {
                    (
                        GetSystemMetrics(SM_CYSCREEN),
                        GetSystemMetrics(SM_CYSIZEFRAME) + GetSystemMetrics(SM_CXPADDEDBORDER),
                    )
                };
                windows_placement_area(area, display.bounds(), height, frame)
            };
            window_bounds_in_visible_area(window_information.size, area)
        })
        .unwrap_or_else(|| Bounds::centered(None, window_information.size, cx));
    if window_information.maximized {
        WindowBounds::Maximized(bounds)
    } else {
        WindowBounds::Windowed(bounds)
    }
}

/// Win32 的普通窗口位置相对工作区。GPUI 的 calculate_window_rect 把边框高度
/// 平分到上下两侧，自绘标题栏的 WM_NCCALCSIZE 却只在底部留边，故需补回上移量。
#[cfg(windows)]
fn windows_placement_area(
    work: Bounds<Pixels>,
    screen: Bounds<Pixels>,
    physical_height: i32,
    frame: i32,
) -> Bounds<Pixels> {
    let mut area = Bounds::new(screen.origin, work.size);
    if physical_height > 0 {
        area.origin.y += screen.size.height * ((frame / 2) as f32 / physical_height as f32);
    }
    area
}

/// 让普通窗口完整留在可见工作区内，包括显示器本身不从原点开始的情况。
fn window_bounds_in_visible_area(
    requested_size: Size<Pixels>,
    visible_bounds: Bounds<Pixels>,
) -> Bounds<Pixels> {
    let size = requested_size.min(&visible_bounds.size);
    Bounds::centered_at(visible_bounds.center(), size)
}

fn main_window_options(window_bounds: WindowBounds) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(window_bounds),
        window_background: WindowBackgroundAppearance::Opaque,
        window_decorations: Some(WindowDecorations::Client),
        window_min_size: Some(size(px(800.0), px(600.0))),
        titlebar: Some(TitlebarOptions {
            title: Some(tr!("APP_NAME").into()),
            appears_transparent: true,
            traffic_light_position: Some(Point {
                x: px(12.0),
                y: px(11.0),
            }),
        }),
        app_id: Some("org.li-ming1.meliora".to_string()),
        kind: WindowKind::Normal,
        ..Default::default()
    }
}

/// 启动打点（2026-10-20 实测定案）：构造 `build()` 并把耗时记进 `costs`，
/// 由 `[startup] view tree breakdown` 一行输出各子视图的构造分账。首次测量
/// 证明 11 个子视图合计仅 ~2.3ms（controls/library 各 ~0.5-1ms，其余微秒级）
/// ——"惰性化首屏视图树”的方案因此被数据否决，287ms 的建窗大头在 gpui 的
/// open_window 平台路径里。保留这份分账作为常驻观测：将来若有人给某个子视图
/// 的构造加上重活，这里会立刻显形。
fn timed_build<T>(
    label: &'static str,
    costs: &mut Vec<(&'static str, u128)>,
    build: impl FnOnce() -> T,
) -> T {
    let started = std::time::Instant::now();
    let value = build();
    costs.push((label, started.elapsed().as_micros()));
    value
}

fn build_main_window(
    window: &mut Window,
    cx: &mut App,
    toast_layer: Entity<ToastLayer>,
) -> Entity<MainWindow> {
    let window_title = tr!("APP_NAME");
    window.set_window_title(&window_title);

    // 视图树构造分解打点（2026-10-20）：`[startup] main window created` 实测
    // ~303ms，惰性化改造之前先知道时间花在哪个子视图上（教义 §1/§39：先量
    // 后改）。这是测量脚手架：拿到分账数据、惰性化落地后一并清理。
    let palette_started = std::time::Instant::now();
    let palette = CommandPalette::new(cx);
    tracing::info!(
        elapsed_us = palette_started.elapsed().as_micros() as u64,
        "[startup] view command_palette"
    );
    cx.set_global(CommandPaletteHolder::new(palette.clone()));
    let add_to_playlist = AddToPlaylist::new_shared(cx);
    cx.set_global(AddToPlaylistHost(add_to_playlist.clone()));

    // B5 反转：主窗 ✕ 按钮在 member（window_header 经 TrayCloseHook 调用），
    // 托盘关闭决策本体在 bin——启动期注册钩子。Linux 无托盘，不注册，
    // member 侧就地回退为退出。
    #[cfg(any(windows, target_os = "macos"))]
    cx.set_global(meliora_ui_core::TrayCloseHook(Some(
        crate::tray::request_close,
    )));

    // 各子视图构造耗时累加在这里，闭包末尾汇总成一行（见下面的
    // `[startup] view tree breakdown`）。
    let mut view_build_us: Vec<(&'static str, u128)> = Vec::new();

    let window_root = cx.new(|cx| {
        cx.observe_window_activation(window, |_, window, cx| {
            // 33ms 档的 OR 条件：桌面歌词悬浮窗开着时，主窗口失焦也不降档
            // （其主场景恰是主窗失焦的逐字扫色）。
            let broadcast_active =
                window.is_window_active() || crate::ui::desktop_lyrics::is_open(cx);
            cx.global::<PlaybackInterface>()
                .set_position_broadcast_active(broadcast_active);
        })
        .detach();

        cx.observe_window_bounds(window, |this: &mut MainWindow, window, cx| {
            // 全屏（沉浸页）不是「窗口尺寸」：把屏幕尺寸当成窗口化尺寸存下来，
            // 下次启动就会还原出比工作区还高的窗口（见 main_window_bounds 的钳位）。
            if window.is_fullscreen() || *this.immersive.read(cx) {
                return;
            }
            let window_information = cx.global::<Models>().window_information.clone();

            let maximized = window.is_maximized();
            let size = if maximized {
                window_information.read(cx).clone()
            } else {
                None
            }
            .map(|v| v.size)
            .unwrap_or(window.bounds().size);

            // 与所有其他 Models 写入一样的 `!=` 守卫：拖动窗口边框会按 OS 频率
            // 触发这里，而一次值没变的写入仍要为没有任何观察者的值付一个
            // notify effect。
            let next = WindowInformation { maximized, size };
            let changed = window_information.read(cx).as_ref() != Some(&next);
            if changed {
                window_information.write(cx, Some(next));
            }
        })
        .detach();

        cx.observe_window_appearance(window, |_, _, cx| {
            cx.refresh_windows();
        })
        .detach();

        let show_queue = cx.global::<Models>().show_queue.clone();
        let show_lyrics = cx.global::<Models>().show_lyrics.clone();
        let show_about = cx.global::<Models>().show_about.clone();
        let immersive = cx.global::<Models>().immersive.clone();
        let about_focus = cx.focus_handle();

        cx.observe(&show_queue, |_, _, cx| {
            cx.notify();
        })
        .detach();
        cx.observe(&show_lyrics, |_, _, cx| {
            cx.notify();
        })
        .detach();
        cx.observe(&show_about, |_, _, cx| {
            cx.notify();
        })
        .detach();
        cx.observe(&immersive, |_, _, cx| {
            cx.notify();
        })
        .detach();

        // 侧边栏宽度/折叠状态不在这里观察：真正的消费者（Sidebar、Header）各自
        // observe 这些实体，MainWindow 级观察只会在折叠动画期间引发整窗逐帧重建。

        // 右侧栏是内联渲染（非实体），布局跟随分栏宽度/歌词高度变化，必须在此观察
        let queue_width = cx.global::<Models>().queue_width.clone();
        cx.observe(&queue_width, |_, _, cx| cx.notify()).detach();
        let lyrics_height = cx.global::<Models>().lyrics_height.clone();
        cx.observe(&lyrics_height, |_, _, cx| cx.notify()).detach();

        let right_sidebar_started = std::time::Instant::now();
        let right_sidebar = RightSidebar::new(cx);
        view_build_us.push(("right_sidebar", right_sidebar_started.elapsed().as_micros()));
        let lyrics_model = right_sidebar.lyrics();

        // 桌面歌词悬浮窗的全局宿主：controls 开关、启动恢复、主窗关闭联动。
        // 主窗口同步登记 [frame] 探针的按窗口归因标签。
        let main_handle = window.window_handle();
        crate::register_frame_window_label(main_handle, "main");
        cx.set_global(crate::ui::desktop_lyrics::DesktopLyricsState::new(
            lyrics_model.clone(),
            main_handle,
        ));

        // 主窗口关闭 → 联动关闭悬浮窗：避免"只剩悬浮窗"的孤儿会话（应用
        // 无托盘，悬浮窗自身无法重建主窗口），随后全部窗口关闭自然退出。
        // 退出兜底：防抖窗口内最后一笔设置（含悬浮窗位置）同步落盘。
        cx.on_release(|_: &mut MainWindow, cx| {
            crate::ui::desktop_lyrics::close(cx);
            meliora_settings::flush_pending_settings();
        })
        .detach();

        // OS 关闭路径（Alt+F4 / 系统菜单）拦截：永远返回 false，关闭语义
        // 由托盘模块按"关闭到托盘"设置决定（隐藏或退出）——与 ✕ 按钮
        // （window_header.rs）收敛到同一决策。Linux 无托盘，不装拦截。
        #[cfg(any(windows, target_os = "macos"))]
        window.on_window_should_close(cx, |window, cx| {
            crate::tray::handle_close_request(window, cx)
        });

        let info_section = timed_build("info_section", &mut view_build_us, || InfoSection::new(cx));
        MainWindow {
            controls: timed_build("controls", &mut view_build_us, || {
                Controls::new(
                    cx,
                    info_section.clone(),
                    show_queue.clone(),
                    show_lyrics.clone(),
                )
            }),
            sidebar: timed_build("sidebar", &mut view_build_us, || {
                let nav_model = cx.global::<Models>().switcher_model.clone();
                Sidebar::new(cx, nav_model)
            }),
            right_sidebar,
            library: timed_build("library", &mut view_build_us, || Library::new(cx)),
            header: timed_build("header", &mut view_build_us, || Header::new(cx)),
            search: timed_build("search", &mut view_build_us, || SearchView::new(cx)),
            artist_picker: timed_build("artist_picker", &mut view_build_us, || {
                ArtistPickerView::new(cx)
            }),
            show_queue,
            show_lyrics,
            show_about,
            immersive,
            immersive_change: None,
            immersive_view: timed_build("immersive_view", &mut view_build_us, || {
                ImmersiveView::new(cx, lyrics_model, info_section)
            }),
            about_focus,
            missing_folder_dialog: timed_build("missing_folder_dialog", &mut view_build_us, || {
                MissingFolderDialog::new(cx)
            }),
            corrupt_settings_dialog: timed_build(
                "corrupt_settings_dialog",
                &mut view_build_us,
                || CorruptSettingsDialog::new(cx),
            ),
            palette,
            add_to_playlist,
            // 用一个非常小的全局图片缓存
            // 这纯粹是为了保证图片*迟早*都会从内存里被移除
            //
            // 如果你的视图用了很多图片，你需要有自己的图片
            // 缓存
            image_cache: timed_build("image_cache", &mut view_build_us, || {
                MelioraImageCache::new(12, cx)
            }),
            toast_layer,
        }
    });

    // 视图树分账汇总：一行看完全部子视图的构造耗时（相邻 `[startup]` 行的
    // 时间差减去这里的各项，剩余即平台建窗开销）。惰性化对象的决策数据。
    let breakdown = view_build_us
        .iter()
        .map(|(label, us)| format!("{label}={us}us"))
        .collect::<Vec<_>>()
        .join(" ");
    tracing::info!(breakdown = %breakdown, "[startup] view tree breakdown");

    window_root
}

fn ensure_main_window(
    cx: &mut App,
    toast_layer: Entity<ToastLayer>,
) -> gpui::Result<WindowHandle<MainWindow>> {
    if let Some(window) = find_main_window(cx) {
        focus_main_window(window, cx);
        return Ok(window);
    }

    let bounds = main_window_bounds(cx);
    let options = main_window_options(bounds);
    let window = cx.open_window(options, |window, cx| {
        build_main_window(window, cx, toast_layer)
    })?;
    focus_main_window(window, cx);
    Ok(window)
}

pub fn run() -> anyhow::Result<()> {
    let toast_receiver = toasts::init();
    let data_dir = paths::data_dir();
    fs::create_dir_all(&data_dir).inspect_err(|error| {
        tracing::error!(
            ?error,
            "couldn't create data directory '{}'",
            data_dir.display(),
        )
    })?;

    // 启动预取：建窗前只有 pool 是硬依赖（MelioraAssetSource 要用它），而
    // app_data / playback_session / settings 三个 JSON 与主题目录枚举和
    // "连接 + 迁移"互不依赖——在 create_pool 的 block_on 期间并行读，首帧前
    // 的串行磁盘读从四次降到一次（pool 自己）。句柄带进下面的 run() 闭包
    // 收敛；正常情况下收敛点只是 join，磁盘 IO 已并行做完。
    // 预取与后续保存共用同一份存储定位，避免启动恢复与写回指向不同文件。
    let storage = Storage::new(data_dir.join("app_data.json"));
    let session_file = data_dir.join("playback_session.json");
    let settings_path = data_dir.join(meliora_settings::SETTINGS_FILE_NAME);
    let preload_app_data = {
        let storage = storage.clone();
        // 旧版本地化表键的迁移在载入后执行：持久化层不反向依赖表格 UI。
        meliora_core::RUNTIME.spawn_blocking(move || {
            let mut data = storage.load_or_default();
            crate::ui::library_table::migrate_legacy_table_settings(&mut data.table_settings);
            data
        })
    };
    let preload_session = {
        let path = session_file.clone();
        meliora_core::RUNTIME.spawn_blocking(move || PlaybackSessionStorageWorker::load(&path))
    };
    let preload_settings = {
        let path = settings_path.clone();
        meliora_core::RUNTIME.spawn_blocking(move || meliora_settings::create_settings(&path))
    };
    let preload_theme_options = {
        let path = data_dir.clone();
        meliora_core::RUNTIME
            .spawn_blocking(move || crate::ui::theme::discover_theme_options(&path))
    };

    // 一次性启动打点：create_pool（连接 + 迁移）的耗时决定它是否值得异步化
    // （MelioraAssetSource 在窗口创建前就需要 pool，异步化是大手术）。数据
    // 说话——日志里 elapsed_ms 长期小于几十毫秒就不动（教义 §1/§39）。
    // 连接池的建立与 gpui 平台初始化（D3D 设备 + DirectWrite + 字体系统，
    // 实测百毫秒级）互不依赖：先把建池任务丢到 runtime 上，再同步建平台，
    // 两者重叠——原先"建池 21ms → 建平台 ~195ms"的串行等待缩短为较长的一段。
    // 四个启动预取任务同样在这段平台初始化期间并行完成。
    let pool_create_started_at = std::time::Instant::now();
    let pool_task = meliora_core::RUNTIME.spawn(create_pool(data_dir.join("library.db")));

    let platform_started_at = std::time::Instant::now();
    let application = Application::with_platform(current_platform(false));
    // 平台创建的耗时（D3D 设备 + DirectWrite + 字体系统）：gpui 在
    // `Application::run` 之前同步建好这些，之后 run() 只是直通调用闭包。
    // 与 "[startup] fonts registered" 的时间差即 run() prologue 的缺口。
    tracing::info!(
        elapsed_ms = platform_started_at.elapsed().as_millis() as u64,
        "[startup] platform created"
    );

    let pool = meliora_core::RUNTIME
        .block_on(pool_task)
        .expect("database pool task panicked")
        .inspect_err(|error| {
            tracing::error!(?error, "fatal: unable to create database pool");
        })?;
    tracing::info!(
        elapsed_ms = pool_create_started_at.elapsed().as_millis() as u64,
        "[startup] database pool ready"
    );
    let application = application.with_assets(MelioraAssetSource::new(pool.clone()));
    application.on_reopen(restore_main_window);
    application.run(move |cx: &mut App| {
        // 目前并不读 Fontconfig，所以退到最「尚可」的字体渲染选项——
        // 肯定有人不同意这么选，但 Grayscale 字体渲染至少能保证文本在所有屏幕上
        // 都显示正确，亚像素 AA 做不到这点
        #[cfg(target_os = "linux")]
        cx.set_text_rendering_mode(TextRenderingMode::Grayscale);

        let fonts_started_at = std::time::Instant::now();
        find_fonts(cx).expect("unable to load fonts");
        // 启动关键路径上的同步工作：全部内嵌字体（子集化后实测 0.68MB / 7 个
        // 文件，e15da5d868 SIZE-1；此前的 2.75MB/10 文件是子集化前口径）在主
        // 线程注册。此前 `[startup]` 只有数据库池一个标记，"打开到能听/
        // 看得见"这段时间完全不可测（轮转日志也取不到启动行，见 §44 第十五轮）。
        tracing::info!(
            elapsed_ms = fonts_started_at.elapsed().as_millis() as u64,
            "[startup] fonts registered"
        );

        // 字体注册之后到首帧之间曾是一段**从未被拆开过的静默等待**。2026-11-28
        // 用下面几档对 13 个会话完成归因：app 侧五档合计 ≤9ms（视图树
        // 0.1-2.9ms），静默段落在 `pre-window wiring done` 与首行视图构建之间
        // = gpui `open_window` 的平台初始化（窗口创建 + D3D/DirectWrite），
        // 12 次 233-380ms、1 次 51ms 双峰仍在；`first frame` 之后 open_window
        // 返回还差 ~32ms（show/surface 配置）。差额全在平台侧，app 侧无杠杆
        // ——打点保留作复发监控，勿为这段立项。
        // 下面按步打点，把"我们的这段"分成 存储恢复 / 会话恢复 /
        // 建窗 / 托盘与媒体键 / 桌面歌词窗口 五档，剩下的差额就归首绘
        // （`[startup] first frame`）。
        // 出数只需一次常规构建；本段任何耗时结论都必须来自这几档，不许猜。
        // 打点记的是**距字体注册的累计毫秒**（相邻两行相减即得每档耗时）：这样
        // 锚点只读不写，也不会有"最后一次赋值没人读"的告警。
        let startup_anchor = std::time::Instant::now();
        macro_rules! startup_step {
            ($label:literal) => {
                tracing::info!(
                    since_fonts_ms = startup_anchor.elapsed().as_millis() as u64,
                    concat!("[startup] ", $label)
                );
            };
        }

        // 启动预取的收敛点（spawn 见 run() 外）：pool 建立期间这些任务已在
        // tokio blocking 池上并行跑完，正常情况这里只是 join。任务 panic 只
        // 可能是启动期缺陷，与原先同步调用 panic 等价，直接带上下文退出。
        let storage_data = meliora_core::RUNTIME
            .block_on(preload_app_data)
            .expect("startup preload: app data task failed");
        startup_step!("app data restored");

        let playback_session = meliora_core::RUNTIME
            .block_on(preload_session)
            .expect("startup preload: playback session task failed");
        startup_step!("session restored");
        let initial_position = playback_session
            .queue_position
            .filter(|position| *position < playback_session.queue.len());
        let initial_track = initial_position
            .and_then(|position| playback_session.queue.get(position))
            .map(|item| CurrentTrack::new(item.get_path().clone()));

        let queue: Arc<RwLock<Arc<Vec<QueueItemData>>>> =
            Arc::new(RwLock::new(Arc::clone(&playback_session.queue)));

        let (queue_tx, queue_rx) = tokio::sync::watch::channel(playback_session.clone());
        meliora_core::RUNTIME
            .spawn(PlaybackSessionStorageWorker::new(session_file, queue_rx).run());

        // settings watcher/save 的上层副作用派发（Phase B1 拆分反转）：member
        // 无法命名上层 Global，启动时注册一次；watcher 应用 outcome 与
        // save_settings 的实时推送都会回调。
        meliora_settings::register_side_effects(meliora_settings::SettingsSideEffects {
            on_outcome_applied: apply_settings_side_effects,
            on_saved: push_settings_live,
        });
        setup_settings_with_outcome(
            cx,
            settings_path,
            meliora_core::RUNTIME
                .block_on(preload_settings)
                .expect("startup preload: settings task failed"),
        );
        setup_theme_with_options(
            cx,
            data_dir.clone(),
            meliora_core::RUNTIME
                .block_on(preload_theme_options)
                .expect("startup preload: theme options task failed"),
        );
        startup_step!("settings and theme ready");
        cx.set_global(Pool(pool.clone()));

        let settings = cx.global::<SettingsGlobal>().model.read(cx);
        let language = settings.interface.language.clone();
        let playback_settings = settings.playback.clone();
        let scanning_settings = settings.scanning.clone();
        let initial_repeat = if playback_settings.always_repeat
            && playback_session.repeat == meliora_playback::events::RepeatState::NotRepeating
        {
            meliora_playback::events::RepeatState::Repeating
        } else {
            playback_session.repeat
        };
        build_models(
            cx,
            models::Queue {
                data: queue.clone(),
                position: initial_position.unwrap_or(0),
                content_epoch: 0,
            },
            &storage_data,
            initial_track,
            playback_session.shuffle,
            initial_repeat,
        );
        startup_step!("models built");

        // 唤醒恢复出来的在线队列条目：签名流 URL 在应用关闭期间过期了，
        // 就在后台重新取一个新 URL，并让当前曲目/信息区都以新 URL 为键。
        #[cfg(feature = "online_sources")]
        refresh_restored_online_urls(cx, &queue, &playback_settings);

        super::keymap::load_default_keymap(cx);

        cx.set_global(modal::ModalActive::default());

        let settings_model = cx.global::<SettingsGlobal>().model.clone();
        // 定向 refresh 第一批（2026-09-26 审计 A-4）：观察回调做内容级 diff，
        // 内容未变的后台写入不再触发整窗重建（内容相等 ⇒ 渲染结果逐字节等
        // 价）。这里直接比较 `Settings` 的克隆而不是 serde_json::Value：
        // 结构体没有 skip/自定义序列化字段，两种判据等价，但克隆省掉每次
        // 通知（滑条拖动可达 60Hz）建一整棵 JSON AST 的分配。
        let mut rendered_settings = settings_model.read(cx).clone();
        cx.observe(&settings_model, move |model, cx| {
            let current = model.read(cx);
            if *current == rendered_settings {
                return;
            }
            rendered_settings = current.clone();
            cx.refresh_windows();
        })
        .detach();

        if !language.is_empty() {
            I18N_MANAGER.write_recovered().locale = Locale::new_from_locale_identifier(language);
        }

        let (scan_interface, scan_events) = start_scanner(pool.clone(), scanning_settings);
        let initial_health = cx.global::<Models>().settings_health.read(cx).clone();
        if matches!(initial_health, models::SettingsHealth::Ok) {
            // 把首次扫描推到启动之后：增量遍历会对每个音频文件做 stat，
            // 那趟磁盘 IO 过去会与首帧以及启动期的 DB 读取抢跑。扫描器本就
            // 是后台的，所以让行 1 s 毫无代价。
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(1))
                    .await;
                cx.update(|cx| {
                    if cx.has_global::<ScanInterface>() {
                        cx.global::<ScanInterface>().scan();
                    }
                });
            })
            .detach();
        } else {
            tracing::warn!("Settings file is corrupt; holding scanner until resolved");
        }
        // 扫描事件桥的镜像实体由 UI 侧传入（架构审计：library::scan 不再
        // 反向 import ui::models），取实体的时机与原先桥内取用完全一致。
        let scan_state = cx.global::<Models>().scan_state.clone();
        let playlist_tracker = cx.global::<Models>().playlist_tracker.clone();
        scan_interface.start_broadcast(scan_events, scan_state, playlist_tracker, cx);

        cx.set_global(scan_interface);
        startup_step!("scanner started");

        let settings_health = cx.global::<Models>().settings_health.clone();
        cx.observe(&settings_health, |health, cx| {
            if matches!(health.read(cx), models::SettingsHealth::Ok) {
                let scanning = cx
                    .global::<SettingsGlobal>()
                    .model
                    .read(cx)
                    .scanning
                    .clone();
                let scanner = cx.global::<ScanInterface>();
                scanner.update_settings(scanning);
                scanner.scan();
            }
        })
        .detach();

        let power_manager = PowerManager::new(cx, playback_settings.prevent_idle);
        cx.set_global(power_manager);

        register_actions(cx);

        let last_volume = *cx.global::<PlaybackInfo>().volume.read(cx);

        // 收听统计记录器：由播放事件循环喂数据，退出时刷进 SQLite。
        let stats_handle = crate::stats::StatsHandle::new();
        // 硬 cap 阀门的 exit(70) 是裸进程退出，不走 gpui 退出路径——下面的
        // on_app_quit 排空不会执行。把记录器与连接池登记给探针线程
        // （main.rs 的 EXIT_STATS_FLUSH），阀门退出前照 on_app_quit 的同一
        // 写法补落未满 60s 的半行（见 main.rs exit(70) 分支）。
        crate::register_exit_stats_flush(stats_handle.clone(), cx.global::<Pool>().0.clone());
        cx.set_global(stats_handle);

        // 被动重启（硬阀门/更新重启的 MELIORA_RESTART_HANDOFF 交接）且会话
        // 保存时正在播放：恢复分支续播而不是暂停——阀门强杀不该顺带把歌停了。
        // 主动退出再打开维持暂停不变。须在 playback_session 被 move 前读出。
        let resume_playback =
            std::env::var_os(crate::RESTART_HANDOFF_ENV).is_some() && playback_session.playing;

        let mut playback_interface: PlaybackInterface = PlaybackThread::start(
            queue.clone(),
            playback_settings,
            last_volume,
            playback_session,
            queue_tx,
        );
        // 事件消费循环在 UI 层（ui::playback_bridge）：图集回收漏斗的帧间
        // drain 是 UI 职责，playback 层只保留纯命令发送端。
        super::playback_bridge::start_broadcast(&mut playback_interface, cx);

        // 被动重启的子进程原样继承 argv：不再重排 CLI 文件参数——否则会话恢复
        // 的队列之上会重复排入启动时的同一批文件（R30 main.rs 深审 handoff 缺口）。
        // 主动启动照旧解析；没有 CLI 文件时走 initial_position 的恢复跳转。
        let cli_queued = std::env::var_os(crate::RESTART_HANDOFF_ENV).is_none()
            && parse_args_and_prepare(&playback_interface);
        if !cli_queued && let Some(pos) = initial_position {
            playback_interface.jump(pos);
            if !resume_playback {
                playback_interface.pause();
            }
        }
        cx.set_global(playback_interface);
        startup_step!("playback started");

        let toast_layer_entity = ToastLayer::new(cx, toast_receiver);
        cx.set_global(MainWindowHost {
            toast_layer: toast_layer_entity.clone(),
            window_id: |cx| find_main_window(cx).map(|main| main.window_id()),
            update_immersive_window,
        });

        // 启动时发起每日免费 VIP 领取，让已登录的账号不必打开设置页也能拿到
        // 今天的奖励。领取本身由持久化的「今日已领」标记守卫，所以每个自然日
        // 这里只会是空操作（零请求）。
        #[cfg(feature = "kugou")]
        crate::ui::kugou::claim_daily_vip_async();

        // 自动更新：发布更新器状态、清理上一次更新重启留下的残余，并在启动
        // 高峰平息后检查一次 GitHub Releases。没有新版本时是空操作；
        // 下载/安装管线住在 updater.rs。
        #[cfg(feature = "online")]
        crate::updater::init(cx);
        #[cfg(feature = "online")]
        crate::updater::schedule_startup_check(cx);

        // app_data 的周期性自动落盘：正常退出只覆盖干净退出这一条路径，
        // 硬上限阀门（exit(70)）、崩溃与强杀都会丢音量/窗口尺寸等（音量只存在
        // 这个文件）。5 分钟一笔 ~2KB，读的是同一组实体；序列化与落盘移到
        // 阻塞池，避免磁盘抖动时 fsync 卡住 UI 线程。快照序号在捕获现场登记，
        // 与退出保存保持新旧顺序。
        {
            let storage = storage.clone();
            cx.spawn(async move |cx| {
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(300))
                        .await;
                    let data = cx.update(|cx| capture_storage_data(cx));
                    let pending_save = storage.prepare_save(data);
                    meliora_core::RUNTIME.spawn_blocking(move || pending_save.commit());
                }
            })
            .detach();
        }

        // 退出应用时更新 `StorageData` 并把它保存到文件系统。
        cx.on_app_quit({
            move |cx| {
                // 桌面歌词位置必须先于一切落盘动作注册：gpui 退出序列先跑
                // on_app_quit 观察者、后 windows.clear() 释放窗口，而主窗
                // （SlotMap 序在前）on_release 里的 flush_pending_settings
                // 早于悬浮窗 on_release 的位置注册——那份 pending 只剩
                // 500ms 防抖，会被 ~200ms 的退出窗口掐死。这里同步把最后
                // 已知位置写进设置（注册 pending），随后主窗释放时的 flush
                // 就能看到并同步补写它。EQ 尾笔（equalizer/view.rs 的释放
                // 守卫）有同样的时序缺口——其 pending 同样注册在主窗 flush
                // 之后，只能赌防抖任务在退出竞速中落地；已知限制，本次不动
                // （改它需要把守卫逻辑挪进本闭包，超出最小改动）。
                crate::ui::desktop_lyrics::persist_now(cx);
                let pending_save = storage.prepare_save(capture_storage_data(cx));

                // 退出路径的收听统计收口经 StatsHandle 处理：先等在途 flush 清零，
                // 再停止记录器并取半行，避免早先 spawn 的批次随进程退出无声丢失。
                // SQLite 写入仍交给后台任务，主线程只负责登记退出尾笔。
                crate::stats::drain_inflight_flushes_for_exit();
                let pending_rows = cx.global::<crate::stats::StatsHandle>().finish_for_exit();
                let stats_pool = cx.global::<Pool>().0.clone();

                EXIT_FLUSH_ARMED.store(true, Ordering::Release);
                cx.background_executor().spawn(async move {
                    pending_save.commit();
                    if !pending_rows.is_empty() {
                        meliora_core::RUNTIME
                            .block_on(crate::stats::queries::write_rows(&stats_pool, pending_rows));
                    }
                    crate::logging::flush();
                    EXIT_FLUSH_DONE.store(true, Ordering::Release);
                })
            }
        })
        .detach();

        cx.on_window_closed(|cx, _window_id| {
            if find_main_window(cx).is_none() {
                close_settings_windows(cx);
            }
        })
        .detach();
        startup_step!("shell wired");

        if let Some(window_information) = storage_data.window_information {
            // 这个中间绑定让 `cx` 的共享借用先结束，`write` 才能拿到可变借用——
            // 把 global() 直接串进 write() 是编译不过的。
            let window_information_entity = cx.global::<Models>().window_information.clone();
            window_information_entity.write(cx, Some(window_information));
        }

        startup_step!("pre-window wiring done");
        let main_window = ensure_main_window(cx, toast_layer_entity).unwrap();
        startup_step!("main window created");

        // 可用性快照的启动首跑放在这里，而不是 models 构建时：首帧正是在
        // `ensure_main_window` 里画出来的，而这一趟要付连接池首次建连与首查
        // 准备的冷启动成本（实测本机 67 曲 480ms，同一份数据的暖趟只有
        // 1.7ms）。放在首帧之后，用户已经看到界面，冷启动成本落在"已经在看
        // 界面"的时间里，而不是抢在首帧前面。扫描完成事件触发的重跑照旧
        // （那时连接已暖，约 2ms）。
        models::reload_availability(cx);

        // 桌面集成（SMTC + 托盘壳）与首帧无依赖：元数据由随后的播放事件经
        // PbcHandle 推送，托盘壳只在用户交互时才被需要。整段挪出启动关键路径
        // ——用 0ms 定时器任务而不是 on_next_frame：后者依赖帧回调，而
        // start_minimized / 全遮挡下没有帧产生，桌面集成将永远装不上。
        // 定时器不依赖帧，且失败处理与原先同步调用完全一致（退化为"无桌面
        // 集成"）；PbcHandle 的全局与事件观察者在同一个 cx.update 块里装配，
        // 不存在"观察者先于全局存在"的窗口。
        // 托盘需要主窗口的三项能力（在其上执行操作/重建/判主窗）——由这里
        // 登记，tray 不反向依赖 ui::app（模块环 2026-12-14 收尾）。
        #[cfg(any(windows, target_os = "macos"))]
        crate::tray::install_main_window_access(crate::tray::MainWindowAccess {
            with_window: with_main_window,
            restore: restore_main_window,
            is_main_window,
        });

        let main_window_for_integrations = main_window;
        cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(0))
                .await;
            cx.update(|cx| {
                let _ = main_window_for_integrations.update(cx, |_, window, cx| {
                    init_pbc_task(cx, window);
                });
                register_pbc_event_handlers(cx);

                // 系统托盘（Windows/macOS）：壳事件经 mpsc 编组回 GPUI drain 任务；
                // init 内部登记主窗口句柄，start_minimized 时以隐藏状态启动。
                // Linux 无托盘模块，不建壳（关闭行为由 window_header 就地回退）。
                #[cfg(any(windows, target_os = "macos"))]
                crate::tray::init(cx);
                startup_step!("tray and media keys wired");
            });
        })
        .detach();

        // 桌面歌词悬浮窗：设置开启即随主窗口恢复（句柄与歌词实体已在主
        // 窗口构建时注入 Global）。
        if cx
            .global::<SettingsGlobal>()
            .model
            .read(cx)
            .interface
            .desktop_lyrics
        {
            crate::ui::desktop_lyrics::open(cx);
        }
        startup_step!("desktop lyrics window opened");
    });

    Ok(())
}

/// 恢复出来的在线队列条目带的是签名流 URL，应用在关闭期间它们会过期；给每一条
/// 重新取一个新 URL，长时间闲置后的会话就还能播。若刷新后的条目正是当前播放的
/// 那首，当前曲目路径会同步更新，让信息区（封面/曲名/艺人）始终以新 URL 为键。
/// 网络调用都会跳到 Tokio 运行时上。
#[cfg(feature = "online_sources")]
fn refresh_restored_online_urls(
    cx: &mut App,
    queue: &Arc<RwLock<Arc<Vec<QueueItemData>>>>,
    _playback: &meliora_settings::playback::PlaybackSettings,
) {
    use meliora_playback::queue::OnlineIdentity;

    let mut stale: Vec<(usize, OnlineIdentity)> = queue
        .read_recovered()
        .iter()
        .enumerate()
        .filter_map(|(idx, item)| {
            meliora_core::media::is_http_path(item.get_path())
                .then(|| item.online_identity().cloned())
                .flatten()
                .map(|identity| (idx, identity))
        })
        .collect();
    if stale.is_empty() {
        return;
    }

    // 取所有权，好让派生出的任务活得比本作用域更久；`as_str` 是 feature 门控的。
    #[cfg(feature = "kugou")]
    let kugou_quality = _playback.online_quality.as_str().to_string();

    let queue = Arc::clone(queue);
    let current_track = cx.global::<PlaybackInfo>().current_track.clone();
    let current_track_path = current_track
        .read(cx)
        .as_ref()
        .map(|track| track.get_path().clone());

    // 此刻只有当前曲目必须有一个有效 URL；恢复出的队列里其余条目等真要被播放时
    // 由播放线程按需刷新（`PlaybackThread::refresh_expired_online_url`）。
    // 先刷当前这一条，给启动期的高峰封顶，让兜底路径去处理尾巴，而不是为队列里
    // 每一首曲目都烧掉一次串行的 HTTP 往返。
    const STARTUP_REFRESH_CAP: usize = 8;
    // 单次拿锁完成全部位置匹配：闭包里逐元素重锁在长队列下是 O(n) 次
    // 获取，且两次持有之间纯同步、无 await，合并安全。
    if let Some(current) = current_track_path.as_ref() {
        let q = queue.read_recovered();
        if let Some(pos) = stale
            .iter()
            .position(|(idx, _)| q.get(*idx).is_some_and(|item| item.get_path() == current))
        {
            stale.swap(0, pos);
        }
    }
    stale.truncate(STARTUP_REFRESH_CAP);

    cx.spawn(async move |cx| {
        for (idx, identity) in stale {
            let display = queue
                .read_recovered()
                .get(idx)
                // 读 display 的同时校验身份：自快照以来 idx 若已换成别的歌，
                // 它的展示元数据会随 refresh_online_url 污染 identity 的注册
                // 表条目——下方的写回守卫拦得住路径覆盖、拦不住已发生的登
                // 记（第五轮 5A-4）。身份不符即跳过本条，快照里少刷一条的
                // 代价由播放线程的按需刷新兜底。
                .filter(|item| item.online_identity() == Some(&identity))
                .and_then(|item| item.persisted_display())
                .unwrap_or((None, None, None, None));

            // 共用的刷新：取一个新 URL 并把它重新登记进该音源的流注册表
            // （歌词 / 收藏 / 下载都按这张注册表解析，所以刷新过的 URL 必须
            // 重新登记，否则轮到刷新后的流播起来时这些功能就断）。
            let ctx = meliora_core::online_sources::RefreshContext::new(display);
            #[cfg(feature = "kugou")]
            let ctx = ctx.with_kugou_quality(kugou_quality.as_str());
            let url = meliora_core::online_sources::refresh_online_url(&identity, &ctx).await;

            let Some(url) = url else { continue };

            let was_current = {
                let Ok(mut guard) = queue.write() else {
                    continue;
                };
                let Some(item) = Arc::make_mut(&mut guard).get_mut(idx) else {
                    continue;
                };
                // 自快照以来队列可能已经移位；绝不用来覆盖另一个条目
                if item.online_identity() != Some(&identity) {
                    continue;
                }
                let was_current = current_track_path
                    .as_ref()
                    .is_some_and(|path| path == item.get_path());
                item.replace_path(PathBuf::from(url.clone()));
                was_current
            };

            if was_current {
                current_track.update(cx, |track, cx| {
                    *track = Some(CurrentTrack::new(PathBuf::from(url)));
                    cx.notify();
                });
            }
        }
    })
    .detach();
}

/// `save_settings` 的实时推送段（Phase B1 拆分反转，从 member 的
/// save_settings 逐字随迁）：无条件推给播放线程与扫描器——设置一翻就要
/// 同时生效，不 diff 不等待。
fn push_settings_live(cx: &mut App, settings: &Settings) {
    let playback = cx.global::<PlaybackInterface>();
    playback.update_settings(settings.playback.clone());

    let scan = cx.global::<ScanInterface>();
    scan.update_settings(settings.scanning.clone());
}

/// settings watcher 应用 outcome 时的上层副作用派发（Phase B1 拆分反转，从
/// settings::apply_settings_outcome 逐字随迁）。全部块都在读上层 Global——
/// member 无法直接命名，启动时经 `register_side_effects` 注册进来。
/// 手编 settings.json 的各 diff 派发不都在播放线程的 SettingsChanged 消费
/// 路径里（prevent_idle / desktop_lyrics / 音频缓存），需要自己那条推送，
/// 否则要等重启才生效。
fn apply_settings_side_effects(
    cx: &mut App,
    current: &Settings,
    settings: &Settings,
    health: SettingsHealth,
) {
    // 把外部编辑派发给播放线程与扫描器；save_settings 自己会推送，
    // 且它的 reload diff 是空的
    if current.playback != settings.playback && cx.has_global::<PlaybackInterface>() {
        cx.global::<PlaybackInterface>()
            .update_settings(settings.playback.clone());
    }
    if current.scanning != settings.scanning && cx.has_global::<ScanInterface>() {
        cx.global::<ScanInterface>()
            .update_settings(settings.scanning.clone());
    }
    // prevent_idle 不在播放线程的 SettingsChanged 消费路径里：
    // 电源管理器需要自己那条 diff 推送，否则手工改的
    // settings.json 要等到重启才生效。
    if current.playback.prevent_idle != settings.playback.prevent_idle
        && cx.has_global::<crate::power::PowerManager>()
    {
        let power = cx.global::<crate::power::PowerManager>().clone();
        power.set_prevent_idle(cx, settings.playback.prevent_idle);
    }
    // desktop_lyrics 同样不在播放线程的 SettingsChanged 消费路径里：
    // 悬浮窗实态由 desktop_lyrics 模块自持，手编设置位后若不推送，
    // 开关按钮与窗口实态各执一词（位=true 而窗不存在）。设置位与
    // 位置都由调用方带入——本函数跑在 Settings 实体自身的 update
    // 闭包内，被调函数里不得再 read/update 该实体（重入 panic）。
    // 注意 pos 只在开关位翻转触发 open 时被消费：窗口开着时其自身
    // 位置即权威，手编仅改 pos 不会重定位已开的悬浮窗（重启或关开
    // 生效）——有意取舍，不是接线遗漏。
    if current.interface.desktop_lyrics != settings.interface.desktop_lyrics
        && cx.has_global::<crate::ui::desktop_lyrics::DesktopLyricsState>()
    {
        let on = settings.interface.desktop_lyrics;
        let pos = settings.interface.desktop_lyrics_pos;
        crate::ui::desktop_lyrics::apply_enabled(cx, on, pos);
    }
    // 设置健康度镜像：Models 持一份 `SettingsHealth` 供 UI 消费（损坏横幅等），
    // watcher 的每次应用（含 Corrupt 分支）都要同步翻色。
    if cx.has_global::<Models>() {
        let mirror = cx.global::<Models>().settings_health.clone();
        mirror.update(cx, |h, cx| {
            if *h != health {
                *h = health;
                cx.notify();
            }
        });
    }
}

/// 命令行参数的解析结果。特殊参数在扫描中先遇到谁就是谁。
#[derive(Debug, PartialEq)]
enum CliOutcome {
    /// 没有特殊参数：文件按出现顺序收下。`-` 与非 UTF-8 参数都按路径算。
    Files(Vec<PathBuf>),
    Help,
    Version,
    Unrecognized(String),
}

/// 解析跳过程序名之后的参数。纯函数：不读环境、不退出进程，语义由测试钉住。
fn parse_cli<I: IntoIterator<Item = OsString>>(args: I) -> CliOutcome {
    let mut files = Vec::new();
    let mut options_ended = false;
    for arg in args {
        if !options_ended {
            match arg.to_str() {
                // 短旗标可连写，第一个字母就决定了打印什么（clap 认 `-hV`、`-hx`、`-h=x`）
                Some(s) if s == "--help" || s.starts_with("-h") => return CliOutcome::Help,
                Some(s) if s == "--version" || s.starts_with("-V") => return CliOutcome::Version,
                // `--` 是选项终止符：其后一律按路径收，哪怕以 `-` 开头
                Some("--") => {
                    options_ended = true;
                    continue;
                }
                // 空串与未知参数同样报错（clap 不接受空的路径值）
                Some(s) if s.is_empty() || (s.starts_with('-') && s != "-") => {
                    return CliOutcome::Unrecognized(s.to_string());
                }
                _ => {}
            }
        }
        files.push(PathBuf::from(arg));
    }
    CliOutcome::Files(files)
}

/// 解析用户给出的命令行参数并处理它们。如果命令行里提供了用于播放的文件，
/// 返回 true。
///
/// 唯一的 CLI 面是可选的位置文件列表（资源管理器"打开方式"传路径）加
/// -h/--help 与 -V/--version。手写解析取代 clap：map 实测 clap 全家
/// 129,277B 代码段只为解析这一个参数（2026-11-28 体积解剖）。语义对齐
/// 旧 clap：-h/--help 与 -V/--version 打印后以退出码 0 终止（clap 的
/// parse() 在此直接 exit 进程，GUI 不启动），短旗标可连写；未知 `-` 开头
/// 参数与空串报错并以退出码 2 终止；`-` 视为路径值；非 UTF-8 参数原样进
/// PathBuf（args_os，不做 lossy 转换）；`--` 是选项终止符，其后的参数一律
/// 按路径收。判定在 `parse_cli`，这里只管打印与退出。
fn parse_args_and_prepare(interface: &PlaybackInterface) -> bool {
    let files = match parse_cli(std::env::args_os().skip(1)) {
        CliOutcome::Help => {
            println!("Usage: meliora [FILES]...  Queue the given audio files.");
            std::process::exit(0);
        }
        CliOutcome::Version => {
            println!("meliora {}", env!("CARGO_PKG_VERSION"));
            std::process::exit(0);
        }
        CliOutcome::Unrecognized(s) => {
            eprintln!("error: unrecognized argument '{s}'");
            std::process::exit(2);
        }
        CliOutcome::Files(files) => files,
    };

    if !files.is_empty() {
        info!("Queueing files found in arguments: {:?}", files);

        interface.queue_list(
            files
                .iter()
                .map(|path| QueueItemData::new(path.clone(), None, None))
                .collect(),
        );
    }

    !files.is_empty()
}

#[cfg(test)]
mod tests {
    use std::{
        ffi::OsString,
        path::PathBuf,
        sync::atomic::Ordering,
        time::{Duration, Instant},
    };

    use super::{CliOutcome, EXIT_FLUSH_ARMED, EXIT_FLUSH_DONE, parse_cli, wait_for_exit_flush};

    #[test]
    fn immersive_restores_only_window_changes_it_owns() {
        use super::ImmersiveWindowChange::{self, Fullscreen, Maximize};

        let enter = ImmersiveWindowChange::on_entry;
        assert_eq!(enter(true, false, false), Some(Maximize));
        assert_eq!(enter(true, true, false), None);
        for maximized in [false, true] {
            assert_eq!(
                enter(false, maximized, false),
                Some(Fullscreen {
                    was_maximized: maximized
                })
            );
            assert_eq!(enter(false, maximized, true), None);
            assert_eq!(enter(true, maximized, true), None);
        }
    }

    #[test]
    #[cfg(windows)]
    fn windows_placement_keeps_the_client_inside_the_work_area() {
        use gpui::{Bounds, point, px, size};

        let screen = Bounds::new(point(px(0.0), px(0.0)), size(px(1536.0), px(864.0)));
        for (left, top, w, h) in [
            (0.0, 0.0, 1536.0, 816.0),
            (0.0, 48.0, 1536.0, 816.0),
            (48.0, 0.0, 1488.0, 864.0),
        ] {
            let work = Bounds::new(point(px(left), px(top)), size(px(w), px(h)));
            let area = super::windows_placement_area(work, screen, 1080, 9);
            let placement = super::window_bounds_in_visible_area(screen.size, area);
            let actual = placement.to_device_pixels(1.25);
            let expected = work.to_device_pixels(1.25);
            // 还原 GPUI 平分 9px 边框和 Win32 工作区坐标平移后的实际客户区。
            assert_eq!(actual.origin.x.0, 0);
            assert_eq!(actual.origin.y.0 - 4, 0);
            assert_eq!(actual.size, expected.size);
        }
    }

    #[test]
    fn stored_window_bounds_are_centered_within_display_work_area() {
        use gpui::{Bounds, point, px, size};

        use super::window_bounds_in_visible_area;

        let work_area = Bounds::new(point(px(-1600.0), px(40.0)), size(px(1536.0), px(816.0)));

        assert_eq!(
            window_bounds_in_visible_area(work_area.size, work_area),
            work_area
        );

        let requested = size(px(1200.0), px(700.0));
        let centered = window_bounds_in_visible_area(requested, work_area);
        assert_eq!(centered.origin, point(px(-1432.0), px(98.0)));
        assert_eq!(centered.size, requested);

        let oversized = size(px(2000.0), px(1000.0));
        assert_eq!(
            window_bounds_in_visible_area(oversized, work_area),
            work_area
        );
    }

    /// 拖入过滤只认扩展名，不 stat：目录/截图/文本文件以前会以曲目身份进队列，
    /// 停在停止态时还会被当成「首个可播项」去打开，报 `UnsupportedFormat` 再跳。
    #[test]
    fn dropped_paths_keep_only_audio_files() {
        use super::droppable_audio_path as ok;

        assert!(ok(PathBuf::from(r"D:\music\song.mp3").as_path()));
        assert!(ok(PathBuf::from(r"D:\music\TRACK.FLAC").as_path()));
        assert!(ok(PathBuf::from(r"D:\music\a.b.c.m4a").as_path()));
        // isomp4 能解码的纯音轨 .mp4（扫描白名单不含它，否则拖入就变死水）
        assert!(ok(PathBuf::from(r"D:\music\audio.MP4").as_path()));
        // 目录、无扩展名、非音频一律拦下
        assert!(!ok(PathBuf::from(r"D:\music").as_path()));
        assert!(!ok(PathBuf::from(r"D:\music\Playlists").as_path()));
        assert!(!ok(PathBuf::from(r"D:\music\cover.png").as_path()));
        assert!(!ok(PathBuf::from(r"D:\music\list.m3u8").as_path()));
        assert!(!ok(PathBuf::from("README").as_path()));
    }

    /// 退出尾笔交接的三种情形：没安排尾笔 → 立即返回（非干净退出不白等）；已安排且
    /// 尾笔落地 → 落地的第一时间返回，不等满上限；已安排但尾笔迟迟不落 → 到上限
    /// （500ms）就放弃，退出不被卡死。旧缺陷是「`run()` 返回后完全不等」，最后一笔
    /// app_data/统计全靠运气落地。
    ///
    /// 两枚原子量是进程级的：本二进制里只有这一个测试碰它们，新增同类断言必须并进
    /// 这里，不能另起测试并行改。时间界都相对上限留了余量。
    #[test]
    fn exit_flush_wait_follows_the_handshake() {
        const BUDGET: Duration = Duration::from_millis(500);

        EXIT_FLUSH_ARMED.store(false, Ordering::Release);
        EXIT_FLUSH_DONE.store(false, Ordering::Release);
        let start = Instant::now();
        wait_for_exit_flush();
        assert!(
            start.elapsed() < BUDGET / 2,
            "没安排尾笔时不该等：{:?}",
            start.elapsed()
        );

        EXIT_FLUSH_ARMED.store(true, Ordering::Release);
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(60));
            EXIT_FLUSH_DONE.store(true, Ordering::Release);
        });
        let start = Instant::now();
        wait_for_exit_flush();
        let elapsed = start.elapsed();
        assert!(
            Duration::from_millis(60) <= elapsed && elapsed < BUDGET - Duration::from_millis(100),
            "尾笔落地后应立即返回：{elapsed:?}"
        );

        EXIT_FLUSH_DONE.store(false, Ordering::Release);
        let start = Instant::now();
        wait_for_exit_flush();
        assert!(
            start.elapsed() >= BUDGET,
            "尾笔不落地也必须在上限处放弃：{:?}",
            start.elapsed()
        );

        EXIT_FLUSH_ARMED.store(false, Ordering::Release);
    }

    /// 命令行语义与旧 clap 对齐（用同一份 clap 定义逐组实测过）：特殊参数先遇到谁就是
    /// 谁；短旗标可连写，第一个字母决定打印什么；`-` 是路径值；非 UTF-8 参数原样进
    /// `PathBuf`（不做 lossy 转换）；`--` 之后的参数一律按路径收；空串以未知参数报错。
    ///
    /// `--` 与连写短旗标是修过的缺陷：手写解析刚取代 clap 时把 `--` 当成了未知参数
    /// （退出码 2），而旧 clap 把它当选项终止符——文件名以 `-` 开头时只有借它才能传
    /// 进来；`-hV` 这类连写同样被拒。
    #[test]
    fn cli_parsing_keeps_the_clap_semantics() {
        fn parse(list: &[&str]) -> CliOutcome {
            parse_cli(list.iter().map(|arg| OsString::from(*arg)))
        }
        fn files(list: &[&str]) -> CliOutcome {
            CliOutcome::Files(list.iter().map(|arg| PathBuf::from(*arg)).collect())
        }

        assert_eq!(parse(&[]), files(&[]));
        assert_eq!(parse(&["a.flac", "b.flac"]), files(&["a.flac", "b.flac"]));
        // 单个 `-` 是路径值；其余 `-` 开头的参数都是未知参数，立即终止扫描
        assert_eq!(parse(&["-"]), files(&["-"]));
        assert_eq!(
            parse(&["-", "-x.flac"]),
            CliOutcome::Unrecognized("-x.flac".to_string())
        );
        assert_eq!(parse(&["-h"]), CliOutcome::Help);
        assert_eq!(parse(&["a.flac", "--help"]), CliOutcome::Help);
        assert_eq!(parse(&["-V"]), CliOutcome::Version);
        assert_eq!(parse(&["--version"]), CliOutcome::Version);
        assert_eq!(
            parse(&["--version", "--help", "--bogus"]),
            CliOutcome::Version
        );

        // `--` 之后不再认选项：以 `-` 开头的路径、帮助与版本旗标都按路径收
        assert_eq!(
            parse(&["--", "-x.flac", "--help"]),
            files(&["-x.flac", "--help"])
        );
        assert_eq!(parse(&["a.flac", "--", "-h"]), files(&["a.flac", "-h"]));
        assert_eq!(parse(&["--"]), files(&[]));

        // 短旗标可连写，第一个字母就决定了打印什么
        assert_eq!(parse(&["-hV"]), CliOutcome::Help);
        assert_eq!(parse(&["-hx"]), CliOutcome::Help);
        assert_eq!(parse(&["-Vh", "--bogus"]), CliOutcome::Version);
        // `--help=x`、`--he`、空串都不是合法输入，以未知参数报错
        assert_eq!(
            parse(&["--help=x"]),
            CliOutcome::Unrecognized("--help=x".to_string())
        );
        assert_eq!(
            parse(&["--he"]),
            CliOutcome::Unrecognized("--he".to_string())
        );
        assert_eq!(
            parse(&["a.flac", ""]),
            CliOutcome::Unrecognized(String::new())
        );

        // 非 UTF-8 参数不可能是特殊参数，原样进 PathBuf
        #[cfg(windows)]
        let lone = {
            use std::os::windows::ffi::OsStringExt;
            OsString::from_wide(&[0xD800])
        };
        #[cfg(unix)]
        let lone = {
            use std::os::unix::ffi::OsStringExt;
            OsString::from_vec(vec![0xFF, b'a'])
        };
        assert!(lone.to_str().is_none(), "夹具本身必须是非法 UTF-8/UTF-16");
        assert_eq!(
            parse_cli(vec![lone.clone()]),
            CliOutcome::Files(vec![PathBuf::from(lone)])
        );
    }
}
