use super::{
    library::{NavigationHistory, ViewSwitchMessage},
    models::Models,
    theme::Theme,
};
use crate::ui::design::{ICON_SM, SPACE_MD, SPACE_SM, SPACE_XS};
use crate::ui::{
    components::{
        icons::{ARROW_LEFT, ARROW_RIGHT, FOLDER_BOLT, FOLDER_SEARCH, SEARCH, icon},
        nav_button::{NavButton, nav_button},
        tooltip::build_complex_tooltip,
        window_header::header,
    },
    constants::{TITLEBAR_LEFT_PAD_BOTTOM, TITLEBAR_LEFT_PAD_TOP, TITLEBAR_LEFT_PAD_X},
    global_actions::Search,
};
use cntp_i18n::tr;
use gpui::{prelude::FluentBuilder, *};
use meliora_library::scan::ScanEvent;

// ─── 导航按钮（后退/前进） ───────────────────────────────────────────────

/// 一个前进/后退箭头，接线为把它的消息发进导航历史。
fn nav_switch_button(
    id: &'static str,
    icon: &'static str,
    message: ViewSwitchMessage,
    can_go: bool,
    vsm: &Entity<NavigationHistory>,
) -> NavButton {
    nav_button(id, icon)
        .disabled(!can_go)
        .when(!can_go, |btn| btn.opacity(0.35))
        .on_click({
            let vsm = vsm.clone();
            move |_, _, cx| {
                vsm.update(cx, |_, cx| cx.emit(message));
            }
        })
}

#[derive(IntoElement)]
pub struct NavButtons {}

impl RenderOnce for NavButtons {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let vsm = cx.global::<Models>().switcher_model.clone();
        let can_go_back = vsm.read(cx).can_go_back();
        let can_go_forward = vsm.read(cx).can_go_forward();

        div()
            .flex()
            .occlude()
            .mt(px(1.0))
            .mr(px(6.0))
            .gap(px(2.0))
            .child(nav_switch_button(
                "back",
                ARROW_LEFT,
                ViewSwitchMessage::Back,
                can_go_back,
                &vsm,
            ))
            .child(nav_switch_button(
                "forward",
                ARROW_RIGHT,
                ViewSwitchMessage::Forward,
                can_go_forward,
                &vsm,
            ))
    }
}

pub fn nav_buttons() -> impl IntoElement {
    NavButtons {}
}

pub struct Header {
    scan_status: Entity<ScanStatus>,
}

impl Header {
    pub fn new(cx: &mut App) -> Entity<Self> {
        cx.new(|cx| {
            // 只观察 render 真正读的两个宽度：拖拽期 sidebar_width 的变化由
            // Sidebar 自己的逐帧同步（`sidebar.rs` 里带 `!=` 守卫的那处）搬进
            // animated_sidebar_width 后再传到这里，settings 变更由 app.rs 的
            // `run()` 里那段对 settings 模型的内容级 diff → refresh_windows
            // 兜底，两个旧观察者只会让整条
            // 标题栏（~40 元素 + tr! + logo 资源查找）在拖拽/改设置时白重建。
            let animated_sidebar_width = cx.global::<Models>().animated_sidebar_width.clone();
            cx.observe(&animated_sidebar_width, |_, _, cx| cx.notify())
                .detach();

            let sidebar_collapsed = cx.global::<Models>().sidebar_collapsed.clone();
            cx.observe(&sidebar_collapsed, |_, _, cx| cx.notify())
                .detach();

            Self {
                scan_status: ScanStatus::new(cx),
            }
        })
    }
}

impl Render for Header {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _render = crate::tally_render(crate::RenderedView::Header);
        let mut header = header().main_window(true);

        // 侧边栏视觉延伸块：与侧边栏同宽同背景，占满顶栏左侧高度，
        // 使侧边栏看起来一直延伸到顶栏。左右箭头随后放在其右侧。
        // macOS 顶栏由系统的应用菜单占位，不参与此视觉延伸。
        #[cfg(not(target_os = "macos"))]
        {
            let collapsed = *cx.global::<Models>().sidebar_collapsed.read(cx);
            let sidebar_width = *cx.global::<Models>().animated_sidebar_width.read(cx);
            let theme = cx.global::<Theme>();
            header = header.left(
                div()
                    .w(sidebar_width)
                    .h(px(37.0))
                    .ml(-TITLEBAR_LEFT_PAD_X)
                    .mt(-TITLEBAR_LEFT_PAD_TOP)
                    .mb(-TITLEBAR_LEFT_PAD_BOTTOM)
                    .flex_shrink_0()
                    .bg(theme.background_primary)
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(collapsed, |this| this.pl(SPACE_SM))
                    // 不是图标：品牌标识，尺寸独立于 ICON_*。
                    .child(img("!bundled:images/logo.png").size(px(20.0)).rounded_sm())
                    .when(!collapsed, |this| {
                        this.gap(SPACE_SM).pl(px(14.0)).child(
                            div()
                                .text_color(theme.text)
                                .font_weight(FontWeight::BOLD)
                                .text_size(px(15.0))
                                .child("Meliora"),
                        )
                    }),
            );
        }

        // macOS 顶栏由系统应用菜单占位，补一个等宽占位保持搜索框居中
        #[cfg(target_os = "macos")]
        {
            header = header.left(div().w(px(200.0)));
        }

        // 三区顶栏：左=品牌；中=弹性定位的居中搜索框；右=箭头+扫描状态。
        // 空菜单栏已移除（命令已迁移到设置页与命令面板），顶栏只留高频项。
        header = header.left(div().flex_1().min_w(px(8.0)));

        header = header.left(search_bar(cx));

        header = header.left(div().flex_1().min_w(px(8.0)));

        header = header.left(
            div()
                .flex()
                .items_center()
                .gap(SPACE_XS)
                .child(nav_buttons())
                .child(self.scan_status.clone()),
        );

        header
    }
}

pub struct ScanStatus {
    scan_model: Entity<ScanEvent>,
}

impl ScanStatus {
    pub fn new(cx: &mut App) -> Entity<Self> {
        let scan_model = cx.global::<Models>().scan_state.clone();

        cx.new(|cx| {
            cx.observe(&scan_model, |_, _, cx| {
                cx.notify();
            })
            .detach();

            Self { scan_model }
        })
    }
}

impl Render for ScanStatus {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<Theme>();
        let status = self.scan_model.read(cx);
        // 空闲时大致为 None，这样只有扫描真在干活时图标才渲染
        let scan_icon = match status {
            ScanEvent::Cleaning
            | ScanEvent::PlaylistsUpdated(_)
            | ScanEvent::ScanProgress { .. }
            | ScanEvent::WaitingForMissingFolderDecision { .. } => Some(FOLDER_SEARCH),
            ScanEvent::ScanCompleteWatching { .. } => Some(FOLDER_BOLT),
            ScanEvent::ScanCompleteIdle { .. } | ScanEvent::TargetedRescanComplete { .. } => None,
        };
        // “Watching for changes”只对驻留监视态成立；扫描中/空闲态挂同一个 tooltip 会误导。
        let show_watching_tooltip = matches!(status, ScanEvent::ScanCompleteWatching { .. });

        div()
            .id("scan-status")
            .flex()
            .text_sm()
            .when_some(scan_icon, |this, scan_icon| {
                this.child(
                    div()
                        .mr(SPACE_SM)
                        .pt(px(5.0))
                        .h_full()
                        .child(icon(scan_icon).size(ICON_SM)),
                )
            })
            .when(show_watching_tooltip, |this| {
                this.tooltip(build_complex_tooltip(|_, cx| {
                    let theme = cx.global::<Theme>();
                    div()
                        .max_w(px(350.))
                        .text_color(theme.text)
                        .child(
                            div()
                                .mb(px(2.0))
                                .font_weight(FontWeight::BOLD)
                                .child(tr!("SCAN_WATCHING_TOOLTIP_HEADER", "Watching for changes")),
                        )
                        .child(div().child(tr!(
                            "SCAN_WATCHING_TOOLTIP_BODY",
                            "Meliora is watching your files for updates and will automatically \
                             update the library when changes are made."
                        )))
                        .child(
                            div()
                                .mt(px(2.0))
                                .text_xs()
                                .text_color(theme.text_secondary)
                                .child(tr!(
                                    "SCAN_WATCHING_TOOLTIP_DISABLE_HINT",
                                    "You can disable this functionality in the library settings."
                                )),
                        )
                }))
            })
            .text_color(theme.text_secondary)
            .child(match status {
                ScanEvent::ScanCompleteIdle { .. }
                | ScanEvent::ScanCompleteWatching { .. }
                | ScanEvent::TargetedRescanComplete { .. }
                | ScanEvent::Cleaning
                | ScanEvent::PlaylistsUpdated(_) => SharedString::from(""),
                ScanEvent::ScanProgress { current, total } => {
                    if *total == u64::MAX {
                        // Total unknown (discovery still ongoing). 变量取值
                        // 参与 i18n 缓存键：每个新值一次 cache miss，且
                        // KEY_HASHES 每个新值永久 +8B（cntp_i18n
                        // lookup_cached 只在 locale 重载时清空）。发现期的
                        // current 单调递增，按 100 个文件取整显示——进度
                        // 粒度不可感知，海量扫描不再每进度值一个键。
                        let quantized = current / 100 * 100;
                        tr!(
                            "SCAN_PROGRESS_DISCOVERING",
                            "Scanning {{current}} files...",
                            current = quantized
                        )
                        .into()
                    } else {
                        // 已知总数（发现阶段完成）
                        tr!(
                            "SCAN_PROGRESS_SCANNING",
                            "Scanning {{percentage}}%",
                            percentage = (*current as f64 / *total as f64 * 100.0).round()
                        )
                        .into()
                    }
                }
                ScanEvent::WaitingForMissingFolderDecision { .. } => {
                    tr!("SCANNING_MISSING_DIALOG_TITLE").into()
                }
            })
    }
}

/// 顶栏搜索框：样式与常规搜索框一致，点击后打开搜索调色板
/// （复用原侧边栏搜索按钮的 Search action）。
pub fn search_bar(cx: &App) -> impl IntoElement {
    let theme = cx.global::<Theme>();

    div()
        .id("search-bar")
        .occlude()
        .flex()
        .items_center()
        .justify_between()
        .w(px(310.0))
        .h(px(32.0))
        .px(SPACE_MD)
        .rounded_full()
        .border_1()
        .border_color(theme.border_color)
        .bg(theme.background_secondary)
        .cursor(CursorStyle::PointingHand)
        .hover(|style: StyleRefinement| {
            style
                .bg(theme.elevated_background)
                .border_color(theme.button_primary_border)
        })
        .on_click(|_, window, cx| {
            window.dispatch_action(Box::new(Search), cx);
        })
        .child(
            div()
                .flex()
                .items_center()
                .gap(SPACE_SM)
                .child(icon(SEARCH).size(ICON_SM).text_color(theme.text_secondary))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.text_secondary)
                        .child(tr!("SEARCH_PLACEHOLDER", "Search songs, artists or lyrics")),
                ),
        )
        .child(
            div()
                .px(px(6.0))
                .py(px(1.5))
                .rounded_sm()
                .border_1()
                .border_color(theme.border_color)
                .bg(theme.background_primary)
                .text_color(theme.text_secondary)
                .text_size(px(10.0))
                .font_weight(FontWeight::MEDIUM)
                // keybinds.json 用 `secondary-f`：macOS 解析为 Cmd，其余平台为 Ctrl。
                .child(if cfg!(target_os = "macos") {
                    "⌘F"
                } else {
                    "Ctrl+F"
                }),
        )
}
