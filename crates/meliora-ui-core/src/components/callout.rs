//! Callout：主题化的高亮提示框，可选图标、标题与
//! 尾部子元素（例如一个动作按钮）。

use gpui::{
    AnyElement, App, Div, FontWeight, IntoElement, ParentElement, RenderOnce, SharedString,
    StyleRefinement, Styled, Window, div, prelude::FluentBuilder, px,
};
use smallvec::SmallVec;

use crate::design::{ICON_LG, SPACE_MD, SPACE_SM};
use crate::{components::icons::icon, theme::Theme};

#[derive(IntoElement)]
pub struct Callout {
    pub title: Option<SharedString>,
    pub caption: SharedString,
    pub icon: Option<&'static str>,
    pub children: SmallVec<[AnyElement; 2]>,
    pub parent_div: Div,
}

impl Callout {
    pub fn title(mut self, title: impl Into<SharedString>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn icon(mut self, icon: &'static str) -> Self {
        self.icon = Some(icon);
        self
    }
}

impl Styled for Callout {
    fn style(&mut self) -> &mut StyleRefinement {
        self.parent_div.style()
    }
}

impl ParentElement for Callout {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for Callout {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.global::<Theme>();

        self.parent_div
            .rounded(px(theme.radius_md))
            .bg(theme.callout_background)
            .border_1()
            .border_color(theme.callout_border)
            .text_color(theme.callout_text)
            .overflow_hidden()
            .flex()
            .when_some(self.icon, |this, the_icon| {
                this.child(
                    div()
                        .flex()
                        .h_full()
                        .border_r_1()
                        .p(SPACE_SM)
                        .border_color(theme.callout_border)
                        .child(icon(the_icon).size(ICON_LG)),
                )
            })
            .child(
                div()
                    .flex_col()
                    .flex()
                    .w_full()
                    .flex_shrink(1.0)
                    .pt(px(6.0))
                    .pl(SPACE_MD)
                    .pb(px(9.0))
                    .gap(px(3.0))
                    .overflow_hidden()
                    .when_some(self.title, |this, title| {
                        this.child(
                            div()
                                .flex_shrink(1.0)
                                .overflow_hidden()
                                .text_size(px(16.0))
                                .font_weight(FontWeight::BOLD)
                                .child(title),
                        )
                    })
                    .child(
                        div()
                            .flex_shrink(1.0)
                            .text_sm()
                            .overflow_hidden()
                            .child(self.caption),
                    ),
            )
            .when(!self.children.is_empty(), |this| {
                this.child(
                    div()
                        .flex()
                        .ml_auto()
                        .items_end()
                        .p(SPACE_MD)
                        .children(self.children),
                )
            })
    }
}

pub fn callout(caption: impl Into<SharedString>) -> Callout {
    Callout {
        title: None,
        caption: caption.into(),
        icon: None,
        children: SmallVec::new(),
        parent_div: div(),
    }
}
