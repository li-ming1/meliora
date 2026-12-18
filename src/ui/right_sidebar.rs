use cntp_i18n::tr;
use gpui::*;
use prelude::FluentBuilder;

use crate::ui::design::SPACE_SM;
use crate::ui::storage::{DEFAULT_LYRICS_FRACTION, DEFAULT_QUEUE_WIDTH};
use crate::ui::{
    components::{
        icons::CROSS,
        nav_button::nav_button,
        resizable::{ResizeEdge, resizable},
        tooltip::build_tooltip,
    },
    lyrics::Lyrics,
    models::Models,
    queue::Queue,
    theme::Theme,
};

// ─── RightSidebar 组件 ─────────────────────────────────────────────────

/// 队列面板的宽度上下限（px），由左边缘的拖拽手柄做钳位。
const QUEUE_MIN_WIDTH: f32 = 225.0;
const QUEUE_MAX_WIDTH: f32 = 800.0;

/// 队列 + 歌词这一列：队列面板可从其左边缘拖宽；歌词面板贴在底部，
/// 队列显示时可从其顶边缘拖高。
pub struct RightSidebar {
    queue: Entity<Queue>,
    lyrics: Entity<Lyrics>,
}

impl RightSidebar {
    pub fn new(cx: &mut App) -> Self {
        let queue = Queue::new(cx, cx.global::<Models>().show_queue.clone());
        let lyrics = Lyrics::new(cx, crate::ui::desktop_lyrics::is_open);

        Self { queue, lyrics }
    }

    /// 共享的歌词模型：沉浸视图镜像它的已解析状态（含在线抓取），而不是二次加载
    /// 歌词。
    pub(crate) fn lyrics(&self) -> Entity<Lyrics> {
        self.lyrics.clone()
    }

    pub fn render(&self, cx: &App, show_queue: bool, show_lyrics: bool) -> impl IntoElement {
        let models = cx.global::<Models>();
        let theme = cx.global::<Theme>();
        let active = (show_queue, show_lyrics);
        let header = div()
            .w_full()
            .h(px(42.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_between()
            .px(SPACE_SM)
            .border_b_1()
            .border_color(theme.border_color)
            .child(
                div()
                    .flex()
                    .min_w(px(0.0))
                    .items_center()
                    .p(px(2.0))
                    .rounded_full()
                    .bg(theme.elevated_background)
                    .border_1()
                    .border_color(theme.elevated_border_color)
                    .child(sidebar_tab(
                        "right-sidebar-queue-tab",
                        tr!("QUEUE_TITLE", "Queue").into(),
                        (true, false),
                        active,
                        theme,
                    ))
                    .child(sidebar_tab(
                        "right-sidebar-lyrics-tab",
                        tr!("LYRICS", "Lyrics").into(),
                        (false, true),
                        active,
                        theme,
                    ))
                    .child(sidebar_tab(
                        "right-sidebar-both-tab",
                        tr!("SIDEBAR_BOTH", "Both").into(),
                        (true, true),
                        active,
                        theme,
                    )),
            )
            .child(
                nav_button("close-sidebar", CROSS)
                    .flex_shrink_0()
                    .on_click(|_, _, cx| set_panels(cx, false, false))
                    .tooltip(build_tooltip(tr!("CLOSE", "Close"))),
            );

        // 百分比高度以去掉工具栏后的内容区为基准，两个视图共用原有的实体与滚动位置。
        let content = div()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .when(show_queue, |body| {
                let queue = AnyView::from(self.queue.clone())
                    .cached(StyleRefinement::default().size_full());
                body.child(div().flex_1().min_h(px(0.0)).overflow_hidden().child(queue))
            })
            .when(show_lyrics, |body| {
                let lyrics = AnyView::from(self.lyrics.clone())
                    .cached(StyleRefinement::default().size_full());
                let pane = div().size_full().overflow_hidden().child(lyrics);
                if show_queue {
                    body.child(
                        resizable(
                            "lyrics-resizable",
                            models.lyrics_height.clone(),
                            ResizeEdge::Top,
                        )
                        .percent_mode()
                        .min_size(px(0.15))
                        .max_size(px(0.80))
                        .border_width(px(2.0))
                        .default_size(DEFAULT_LYRICS_FRACTION)
                        .w_full()
                        .child(pane),
                    )
                } else {
                    body.child(pane)
                }
            });

        resizable(
            "queue-resizable",
            models.queue_width.clone(),
            ResizeEdge::Left,
        )
        .min_size(px(QUEUE_MIN_WIDTH))
        .max_size(px(QUEUE_MAX_WIDTH))
        .default_size(DEFAULT_QUEUE_WIDTH)
        .h_full()
        .child(
            div()
                .size_full()
                .flex()
                .flex_col()
                .child(header)
                .child(content),
        )
    }
}

fn sidebar_tab(
    id: &'static str,
    label: SharedString,
    panels: (bool, bool),
    active: (bool, bool),
    theme: &Theme,
) -> impl IntoElement {
    div()
        .id(id)
        .min_w(px(0.0))
        .px(SPACE_SM)
        .py(px(4.0))
        .rounded_full()
        .text_xs()
        .text_ellipsis()
        .overflow_hidden()
        .when_else(
            panels == active,
            |tab| {
                tab.bg(theme.button_primary)
                    .text_color(theme.button_primary_text)
                    .font_weight(FontWeight::SEMIBOLD)
            },
            |tab| {
                tab.cursor_pointer()
                    .text_color(theme.text_secondary)
                    .hover(|s| s.text_color(theme.text))
                    .on_click(move |_, _, cx| set_panels(cx, panels.0, panels.1))
            },
        )
        .child(label)
}

/// 统一顶部切换、底栏开关和关闭动作。只通知变化的面板，避免重复触发歌词加载。
pub(super) fn set_panels(cx: &mut App, queue: bool, lyrics: bool) {
    let models = cx.global::<Models>();
    for (flag, visible) in [
        (models.show_queue.clone(), queue),
        (models.show_lyrics.clone(), lyrics),
    ] {
        if *flag.read(cx) != visible {
            flag.update(cx, |v, cx| {
                *v = visible;
                cx.notify();
            });
        }
    }
}
