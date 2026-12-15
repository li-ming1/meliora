//! 每个顶层视图共享的页面头部：最小 48px 的一行加底部细发丝线，左侧粗体标题（可带
//! 副标题），右侧可选的操作条。专辑/曲目/艺术家、文件树与酷狗云歌单页都经它渲染，
//! 于是各处头部读起来像同一套体系。
use cntp_i18n::tr;
use gpui::*;
use prelude::FluentBuilder;

use crate::ui::actions::EscapeBack;
use crate::ui::design::{SPACE_MD, SPACE_SM};
use crate::ui::theme::Theme;

/// 钉在详情视图宿主（专辑/发行版）上的绝对定位关闭按钮。
pub(super) fn detail_close_button(id: impl Into<ElementId>) -> impl IntoElement {
    crate::ui::components::nav_button::nav_button(id, crate::ui::components::icons::CROSS)
        .absolute()
        .top(px(12.0))
        .right(px(18.0))
        .on_click(|_, window, cx| {
            window.dispatch_action(Box::new(EscapeBack), cx);
        })
        .tooltip(crate::ui::components::tooltip::build_tooltip(tr!(
            "CLOSE_RELEASE_DETAIL",
            "Close"
        )))
}

#[derive(IntoElement)]
pub struct ViewHeader {
    title: SharedString,
    subtitle: Option<SharedString>,
    left: Option<AnyElement>,
    right: Option<AnyElement>,
}

impl ViewHeader {
    /// 渲染在标题下方的次要行（例如「5 首曲目 · 23 分钟」）。
    #[cfg_attr(not(feature = "online_sources"), allow(dead_code))]
    pub fn subtitle(mut self, subtitle: impl Into<SharedString>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    /// 放在标题之前的元素（例如返回按钮）。
    #[cfg_attr(not(feature = "online_sources"), allow(dead_code))]
    pub fn left(mut self, left: impl IntoElement) -> Self {
        self.left = Some(left.into_any_element());
        self
    }

    /// 放在尾侧的元素（例如视图模式切换）。
    pub fn right(mut self, right: impl IntoElement) -> Self {
        self.right = Some(right.into_any_element());
        self
    }
}

impl RenderOnce for ViewHeader {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.global::<Theme>();
        let title = self.title;

        div()
            .flex()
            .border_b_1()
            .border_color(theme.border_color)
            .w_full()
            .child(
                div()
                    .min_h(px(48.0))
                    .w_full()
                    .py(SPACE_MD)
                    .pl(px(18.0))
                    .pr(SPACE_MD)
                    .flex()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(SPACE_SM)
                            .min_w(px(0.0))
                            .when_some(self.left, |d, el| d.child(el))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .line_height(rems(1.05))
                                    .min_w(px(0.0))
                                    .child(
                                        div()
                                            .line_height(px(26.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_size(px(22.0))
                                            .child(title),
                                    )
                                    .when_some(self.subtitle, |d, subtitle| {
                                        d.child(
                                            div()
                                                .text_sm()
                                                .text_color(theme.text_secondary)
                                                .overflow_x_hidden()
                                                .text_ellipsis()
                                                .child(subtitle),
                                        )
                                    }),
                            ),
                    )
                    .when_some(self.right, |d, el| d.child(el)),
            )
    }
}

pub fn view_header(title: impl Into<SharedString>) -> ViewHeader {
    ViewHeader {
        title: title.into(),
        subtitle: None,
        left: None,
        right: None,
    }
}
