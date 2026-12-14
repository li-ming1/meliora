//! 设置窗口壳：分区枚举 + 开关/焦点 + 分栏布局。`SettingsSectionKind` 是全部设置页的闭合集合，
//! 每个变量的 `id`（持久化/日志用的稳定键）、`icon`、`label`（tr! 显示名）、`index`（与
//! `from_index` 对称）必须成组维护——`id` 是持久化键，`label` 只能给人看。
//!
//! 首次打开才建窗口，之后只调焦点（`open_or_focus_settings_window`）；`fills_height` 决定该页是
//! 祛自适应高还是固定高，`cacheable` 决定切分区时是保留实体还是丢弃重建（含大列表/在线请求的
//! 页面不应 cacheable）。写盘防抖在 `debounced_save`。
use crate::ui::design::{SPACE_LG, SPACE_SM};
mod about;
pub mod corrupt_settings_dialog;
pub(crate) mod debounced_save;
mod equalizer;
mod interface;
#[cfg(feature = "kugou")]
mod kugou;
#[cfg(feature = "kugou")]
mod online_common;
#[cfg(feature = "kugou")]
use crate::ui::components::icons::KUGOU;
mod library;
mod playback;
mod stats;

use std::collections::HashMap;

use cntp_i18n::tr;
use gpui::{
    Action, App, AppContext, Context, Entity, FocusHandle, InteractiveElement, IntoElement,
    ParentElement, Render, ScrollHandle, SharedString, StatefulInteractiveElement, Styled,
    TitlebarOptions, Window, WindowBackgroundAppearance, WindowBounds, WindowDecorations,
    WindowHandle, WindowKind, WindowOptions, div, prelude::FluentBuilder, px,
};

use crate::ui::storage::DEFAULT_SIDEBAR_WIDTH;
use crate::ui::{
    components::{
        button::{ButtonIntent, ButtonStyle, button},
        checkbox::checkbox,
        icons::{ADJUSTMENTS, ALERT_CIRCLE, BOOKS, PLAY, RANKING, WORLD},
        label::{Label, label},
        scrollbar::{ScrollableHandle, floating_scrollbar},
        sidebar::{sidebar, sidebar_item},
        window_chrome::window_chrome,
        window_header::header,
    },
    settings::{
        about::AboutSettings, equalizer::EqualizerSettings, interface::InterfaceSettings,
        library::LibrarySettings, playback::PlaybackSettings, stats::StatsSettings,
    },
    theme::Theme,
};
use meliora_settings::{Settings, SettingsGlobal, save_settings};

#[cfg(feature = "kugou")]
use crate::ui::settings::kugou::KugouSettings;

pub fn open_settings_window(cx: &mut App) {
    open_or_focus_settings_window(cx, None);
}

fn find_settings_window(cx: &App) -> Option<WindowHandle<SettingsWindow>> {
    cx.windows()
        .into_iter()
        .find_map(|window| window.downcast::<SettingsWindow>())
}

pub fn open_settings_window_with_section(cx: &mut App, section: SettingsSectionKind) {
    open_or_focus_settings_window(cx, Some(section));
}

fn open_or_focus_settings_window(cx: &mut App, section: Option<SettingsSectionKind>) {
    if let Some(window) = find_settings_window(cx) {
        cx.activate(true);
        cx.defer(move |cx| {
            let _ = window.update(cx, |settings, window, cx| {
                if let Some(section) = section {
                    settings.switch_section(section, cx);
                }
                window.activate_window();
            });
        });
        return;
    }

    let section = section.unwrap_or(SettingsSectionKind::Interface);
    let bounds = WindowBounds::Windowed(gpui::Bounds::centered(
        None,
        gpui::size(px(900.0), px(600.0)),
        cx,
    ));

    let handle = cx
        .open_window(
            WindowOptions {
                window_bounds: Some(bounds),
                window_background: WindowBackgroundAppearance::Opaque,
                window_decorations: Some(WindowDecorations::Client),
                window_min_size: Some(gpui::size(px(640.0), px(420.0))),
                titlebar: Some(TitlebarOptions {
                    title: Some(SharedString::from(tr!("SETTINGS", "Settings"))),
                    appears_transparent: true,
                    traffic_light_position: Some(gpui::Point {
                        x: px(12.0),
                        y: px(11.0),
                    }),
                }),
                kind: WindowKind::Normal,
                ..Default::default()
            },
            move |window, cx| {
                let title = tr!("SETTINGS");
                window.set_window_title(&title);
                SettingsWindow::new(section, cx)
            },
        )
        // 失败不向调用方上抛（全局动作 / 侧栏 / 托盘「设置…」都没有失败通道），
        // 但至少留一行错误日志——口径同 desktop-lyrics 悬浮窗的开窗失败。
        .map_err(|error| tracing::error!(?error, "settings: failed to open window"))
        .ok();
    // 登记 `[frame]` 探针的按窗口归因标签。均衡器与统计页都在这扇窗里，而它此前只能以
    // `win-<id>` 出现（2026-10-17 真机实测：该窗 frames 186-214/30s、draw_p50 5235µs、
    // p99 24.8ms，比主窗的 2.5-3.2ms 贵近一倍），帧成本无法与主窗分开判读。
    // 同标签重开会覆盖，与 desktop-lyrics 同一套约定。
    if let Some(handle) = handle {
        crate::register_frame_window_label(handle.into(), "settings");
    }
}

pub(super) fn close_orphaned_settings_windows(cx: &mut App) {
    if super::app::has_main_window(cx) {
        return;
    }

    let settings_windows = cx
        .windows()
        .into_iter()
        .filter_map(|window| window.downcast::<SettingsWindow>())
        .collect::<Vec<_>>();

    for settings_window in settings_windows {
        cx.update_window(*settings_window, |_, window, _| {
            window.remove_window();
        })
        .ok();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SettingsSectionKind {
    Interface,
    Library,
    Playback,
    Equalizer,
    Stats,
    #[cfg(feature = "kugou")]
    Kugou,
    About,
}

impl SettingsSectionKind {
    fn id(self) -> &'static str {
        match self {
            Self::Interface => "interface",
            Self::Library => "library",
            Self::Playback => "playback",
            Self::Equalizer => "equalizer",
            Self::Stats => "stats",
            #[cfg(feature = "kugou")]
            Self::Kugou => "kugou",
            Self::About => "about",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::Interface => WORLD,
            Self::Library => BOOKS,
            Self::Playback => PLAY,
            Self::Equalizer => ADJUSTMENTS,
            Self::Stats => RANKING,
            #[cfg(feature = "kugou")]
            Self::Kugou => KUGOU,
            Self::About => ALERT_CIRCLE,
        }
    }

    fn label(self) -> SharedString {
        match self {
            Self::Interface => tr!("INTERFACE", "Interface").into(),
            Self::Library => tr!("LIBRARY", "Library").into(),
            Self::Playback => tr!("PLAYBACK", "Playback").into(),
            Self::Equalizer => tr!("EQUALIZER", "Equalizer").into(),
            Self::Stats => tr!("STATS_SECTION", "Listening Stats").into(),
            #[cfg(feature = "kugou")]
            Self::Kugou => tr!("KUGOU_SECTION", "KuGou Music").into(),
            Self::About => tr!("ABOUT_SECTION", "About and Help").into(),
        }
    }

    /// `[frame] section=` 字段用的稳定序号（与 [`SETTINGS_ACTIVE_SECTION_INDEX`]
    /// 的取值口径一致；kugou 缺席时 5 号空缺，不重排后续分区）。
    fn index(self) -> u8 {
        match self {
            Self::Interface => 0,
            Self::Library => 1,
            Self::Playback => 2,
            Self::Equalizer => 3,
            Self::Stats => 4,
            #[cfg(feature = "kugou")]
            Self::Kugou => 5,
            Self::About => 6,
        }
    }

    // 唯一调用点在 settings_active_section_label 里，而后者只被 main.rs 的 `[frame]`
    // 探针消费（log_frame_aggregate 整体 cfg(not(test))）——测试构建会把这条链编译掉，
    // 本函数随之报死代码。告警是 test 趟伪影，release 趟链路活着（`[frame] periodic
    // win=settings section=` 分页帧归因），绝不能按死代码删除。
    #[cfg_attr(test, allow(dead_code))]
    fn from_index(index: u8) -> Option<Self> {
        match index {
            0 => Some(Self::Interface),
            1 => Some(Self::Library),
            2 => Some(Self::Playback),
            3 => Some(Self::Equalizer),
            4 => Some(Self::Stats),
            #[cfg(feature = "kugou")]
            5 => Some(Self::Kugou),
            6 => Some(Self::About),
            _ => None,
        }
    }

    // 在竖直方向填满内容区、而不是滚动的那些分区
    fn fills_height(self) -> bool {
        matches!(self, Self::Equalizer)
    }

    /// 分区实体能否跨切换缓存。均衡器例外：频谱抽头按视图生命周期门控
    /// （`equalizer/view.rs` 的 `on_release` 递减 `spectrum_viewers`），常驻会让
    /// FFT 抽头在整个会话保持开启，所以它每次切回都新建。
    fn cacheable(self) -> bool {
        !matches!(self, Self::Equalizer)
    }
}

#[derive(Clone, PartialEq)]
enum SettingsSection {
    Interface(Entity<InterfaceSettings>),
    Library(Entity<LibrarySettings>),
    Playback(Entity<PlaybackSettings>),
    Equalizer(Entity<EqualizerSettings>),
    Stats(Entity<StatsSettings>),
    #[cfg(feature = "kugou")]
    Kugou(Entity<KugouSettings>),
    About(Entity<AboutSettings>),
}

/// 当前激活的设置分区序号：`[frame] periodic win=settings` 行 `section=`
/// 字段的数据源。设置窗一次只渲染一个分区，窗口级 draw 成本落在哪个分区
/// 上靠这个字段归因（2026-11-11 分页帧归因探针）。多窗并存时以后开/后切
/// 者为准；窗关闭后值保持，但该窗不再产帧、不会被读到。
static SETTINGS_ACTIVE_SECTION_INDEX: std::sync::atomic::AtomicU8 =
    std::sync::atomic::AtomicU8::new(0);

/// 供 main.rs 的 `[frame]` 探针读取：当前激活分区的稳定 id（interface /
/// library / playback / equalizer / stats / kugou / about）。
// 唯一调用点在 main.rs log_frame_aggregate 的 `win == "settings"` 分支里，而该
// 函数整体 cfg(not(test))——测试构建报的死代码是 test 趟伪影，release 趟支撑
// `[frame] periodic win=settings section=` 分页帧归因，不能删。
#[cfg_attr(test, allow(dead_code))]
pub(crate) fn settings_active_section_label() -> &'static str {
    let index = SETTINGS_ACTIVE_SECTION_INDEX.load(std::sync::atomic::Ordering::Relaxed);
    SettingsSectionKind::from_index(index).map_or("closed", |kind| kind.id())
}

impl SettingsSection {
    fn new(section: SettingsSectionKind, cx: &mut App) -> Self {
        match section {
            SettingsSectionKind::Interface => Self::Interface(InterfaceSettings::new(cx)),
            SettingsSectionKind::Library => Self::Library(LibrarySettings::new(cx)),
            SettingsSectionKind::Playback => Self::Playback(PlaybackSettings::new(cx)),
            SettingsSectionKind::Equalizer => Self::Equalizer(EqualizerSettings::new(cx)),
            SettingsSectionKind::Stats => Self::Stats(StatsSettings::new(cx)),
            #[cfg(feature = "kugou")]
            SettingsSectionKind::Kugou => Self::Kugou(KugouSettings::new(cx)),
            SettingsSectionKind::About => Self::About(AboutSettings::new(cx)),
        }
    }

    fn kind(&self) -> SettingsSectionKind {
        match self {
            Self::Interface(_) => SettingsSectionKind::Interface,
            Self::Library(_) => SettingsSectionKind::Library,
            Self::Playback(_) => SettingsSectionKind::Playback,
            Self::Equalizer(_) => SettingsSectionKind::Equalizer,
            Self::Stats(_) => SettingsSectionKind::Stats,
            #[cfg(feature = "kugou")]
            Self::Kugou(_) => SettingsSectionKind::Kugou,
            Self::About(_) => SettingsSectionKind::About,
        }
    }

    fn element(&self) -> gpui::AnyElement {
        match self {
            Self::Interface(interface) => interface.clone().into_any_element(),
            Self::Library(library) => library.clone().into_any_element(),
            Self::Playback(playback) => playback.clone().into_any_element(),
            Self::Equalizer(equalizer) => equalizer.clone().into_any_element(),
            Self::Stats(stats) => stats.clone().into_any_element(),
            #[cfg(feature = "kugou")]
            Self::Kugou(kugou) => kugou.clone().into_any_element(),
            Self::About(about) => about.clone().into_any_element(),
        }
    }

    /// 只对持有后台刷新循环的分区（当前是 Stats）转发激活态。
    fn set_active<C: gpui::AppContext>(&self, active: bool, cx: &mut C) {
        if let Self::Stats(stats) = self {
            stats.update(cx, |stats, cx| stats.set_active(active, cx));
        }
    }
}

struct SettingsWindow {
    active: SettingsSection,
    /// 已创建过的分区实体（键 = [`SettingsSectionKind::index`]）。切走的分区不再
    /// 随渲染销毁：扫码轮询、未提交的下载目录输入、统计页 30s 刷新循环都必须跨
    /// 切换存活。均衡器不入缓存，见 [`SettingsSectionKind::cacheable`]。
    cache: HashMap<u8, SettingsSection>,
    scroll_handle: ScrollHandle,
    focus_handle: FocusHandle,
    first_render: bool,
    redraw: bool,
}

impl SettingsWindow {
    fn new(initial_section: SettingsSectionKind, cx: &mut App) -> gpui::Entity<Self> {
        let focus_handle = cx.focus_handle();
        let active = SettingsSection::new(initial_section, cx);
        active.set_active(true, cx);
        let mut cache = HashMap::new();
        if initial_section.cacheable() {
            cache.insert(initial_section.index(), active.clone());
        }
        SETTINGS_ACTIVE_SECTION_INDEX.store(
            initial_section.index(),
            std::sync::atomic::Ordering::Relaxed,
        );
        cx.new(|_| Self {
            active,
            cache,
            scroll_handle: ScrollHandle::new(),
            first_render: true,
            focus_handle,
            redraw: false,
        })
    }

    /// 取分区实体：缓存命中直接复用，未命中才创建并入缓存。
    fn cached_section(
        &mut self,
        section: SettingsSectionKind,
        cx: &mut Context<Self>,
    ) -> SettingsSection {
        if !section.cacheable() {
            return SettingsSection::new(section, cx);
        }
        self.cache
            .entry(section.index())
            .or_insert_with(|| SettingsSection::new(section, cx))
            .clone()
    }

    fn switch_section(&mut self, section: SettingsSectionKind, cx: &mut Context<Self>) {
        if self.active.kind() == section {
            return;
        }

        let from = self.active.kind();
        self.active.set_active(false, cx);
        self.active = self.cached_section(section, cx);
        self.active.set_active(true, cx);
        SETTINGS_ACTIVE_SECTION_INDEX.store(section.index(), std::sync::atomic::Ordering::Relaxed);
        // 分页帧归因的关联锚点：30s 聚合窗若跨了切换，靠这行把每段 draw
        // 成本对回当时的分区。
        tracing::info!(
            from = from.id(),
            to = section.id(),
            "settings section switch"
        );
        self.scroll_handle.scroll_to_top_of_item(0);
        cx.notify();

        // 强制重绘，确保滚动条与内边距被正确更新。
        self.redraw = true;
    }

    fn render_section_item(
        &self,
        section: SettingsSectionKind,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        sidebar_item(section.id())
            .icon(section.icon())
            .child(section.label())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.switch_section(section, cx);
            }))
            .when(self.active.kind() == section, |this| this.active())
    }
}

impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.first_render {
            self.first_render = false;
            self.focus_handle.focus(window, cx);
        }

        if self.redraw {
            self.redraw = false;
            window.request_animation_frame();
        }

        let theme = cx.global::<Theme>();
        let active = &self.active;
        let scroll_handle = self.scroll_handle.clone();
        let scrollbar_always_visible = {
            let settings = cx.global::<SettingsGlobal>();
            let scroll_handle: ScrollableHandle = scroll_handle.clone().into();

            // 首次绘制时 total_content_height 返回 0。这种情况下我们永远要画出
            // 内边距，以防出现明显的抖动。
            settings.model.read(cx).interface.always_show_scrollbars
                && (scroll_handle.total_content_height() <= 0.0
                    || scroll_handle.should_draw_vertical_scrollbar())
        };

        let content = active.element();
        let fills_height = active.kind().fills_height();
        let body = if fills_height {
            div()
                .size_full()
                .overflow_hidden()
                .child(content)
                .into_any_element()
        } else {
            div()
                .id("settings-content-scroll")
                .w_full()
                .overflow_y_scroll()
                .track_scroll(&scroll_handle)
                .flex_shrink(1.0)
                .overflow_x_hidden()
                .child(
                    div()
                        .w_full()
                        .p(SPACE_LG)
                        .when(scrollbar_always_visible, |div| {
                            // 16px 内边距 + 10px 余量
                            div.pr(px(26.0))
                        })
                        .child(content),
                )
                .into_any_element()
        };
        let sidebar = sidebar()
            .width(DEFAULT_SIDEBAR_WIDTH)
            .h_full()
            .pt(SPACE_SM)
            .pb(SPACE_SM)
            .pl(SPACE_SM)
            .pr(SPACE_SM)
            .border_r_1()
            .border_color(theme.border_color)
            .overflow_hidden()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .child(self.render_section_item(SettingsSectionKind::Interface, cx))
            .child(self.render_section_item(SettingsSectionKind::Library, cx))
            .child(self.render_section_item(SettingsSectionKind::Playback, cx))
            .child(self.render_section_item(SettingsSectionKind::Equalizer, cx))
            .child(self.render_section_item(SettingsSectionKind::Stats, cx));

        #[cfg(feature = "kugou")]
        let sidebar = sidebar.child(self.render_section_item(SettingsSectionKind::Kugou, cx));

        let sidebar = sidebar.child(self.render_section_item(SettingsSectionKind::About, cx));

        window_chrome(
            div()
                .id("settings-window")
                .track_focus(&self.focus_handle)
                .role(gpui::Role::Region)
                .key_context("SettingsWindow")
                .size_full()
                .flex()
                .flex_col()
                .child(header())
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_shrink(1.0)
                        .flex_grow(1.0)
                        .min_h(px(0.0))
                        .child(sidebar)
                        .child(
                            div()
                                .relative()
                                .flex()
                                .flex_grow(1.0)
                                .flex_shrink(1.0)
                                .min_h(px(0.0))
                                .overflow_hidden()
                                .child(body)
                                .when(!fills_height, |this| {
                                    this.child(
                                        floating_scrollbar("settings-scrollbar", scroll_handle)
                                            .right(px(4.0)),
                                    )
                                }),
                        ),
                ),
        )
    }
}

/// 播放与酷狗设置页共用：改动 `settings.playback`、持久化并重绘。
pub(crate) fn update_playback_settings(
    settings: &Entity<Settings>,
    cx: &mut App,
    update: impl FnOnce(&mut meliora_settings::playback::PlaybackSettings),
) {
    settings.update(cx, move |settings, cx| {
        update(&mut settings.playback);
        save_settings(cx, settings);
        cx.notify();
    });
}

/// 勾选行的版式唯一实现：标签 + 可选副文本 + 整行可点（指针光标）+ 右侧勾选框。
///
/// 各设置页只负责把 `on_click` 绑到自己的更新方法上（interface / playback / about
/// 三页各有一层同名薄包装）；扫描页两个“点击不止翻字段”的行也走它，
/// 此前它们的行没有指针光标，与其它页的勾选行不一致。
pub(crate) fn toggling_row(
    label_id: &'static str,
    check_id: &'static str,
    title: impl Into<SharedString>,
    subtext: Option<SharedString>,
    checked: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> Label {
    let mut row = label(label_id, title);
    if let Some(subtext) = subtext {
        row = row.subtext(subtext);
    }
    row.cursor_pointer()
        .w_full()
        .on_click(on_click)
        .child(checkbox(check_id, checked))
}

/// 设置页共用的一行动作：标题 + 副文本，加一个整宽的次级按钮，点击时分发 `action`
/// （延迟执行，好让它跑在点击处理之外）。泛型过视图类型，因此 about 与 library
/// 两页共用同一份——此前 about 页私有一份，library 页又手写了三遍同形展开。
pub(crate) fn action_row<V: 'static, A: Action + Clone>(
    cx: &Context<V>,
    label_id: &'static str,
    title: impl Into<SharedString>,
    subtext: impl Into<SharedString>,
    button_id: &'static str,
    button_label: impl Into<SharedString>,
    action: A,
) -> Label {
    label(label_id, title).subtext(subtext).w_full().child(
        button()
            .style(ButtonStyle::Regular)
            .intent(ButtonIntent::Secondary)
            .child(Into::<SharedString>::into(button_label))
            .id(button_id)
            .on_click(cx.listener(move |_, _, _, cx| {
                let action = action.clone();
                cx.defer(move |cx| cx.dispatch_action(&action));
            })),
    )
}
