use gpui::*;

use crate::design::{SPACE_MD, SPACE_SM, SPACE_XS};
use crate::theme::Theme;

/// [`Styled`] 元素的扩展 trait：对已有背景填充的 alpha 通道做乘法
/// （`background_opacity(0.5)` 把它减半）。没有背景填充的元素保持不变。
pub trait AdditionalStyleUtil {
    fn background_opacity(self, opacity: f32) -> Self;
}

impl<T> AdditionalStyleUtil for T
where
    T: Styled,
{
    fn background_opacity(mut self, opacity: f32) -> Self {
        if let Some(v) = &mut self.style().background {
            match v {
                Fill::Color(hsla) => {
                    *v = Fill::Color(hsla.opacity(opacity));
                }
            }
        }

        self
    }
}

#[derive(Clone, Copy)]
pub enum ButtonSize {
    Small,
    Regular,
    Large,
}

#[derive(Clone, Copy)]
pub enum ButtonIntent {
    Primary,
    Secondary,
    Warning,
    Danger,
}

/// 视觉处理：`Regular` 画带边框的浮起表面；`Minimal` 在 hover 或按下之前完全透明。
#[derive(Clone, Copy)]
pub enum ButtonStyle {
    Regular,
    Minimal,
}

impl ButtonStyle {
    fn base<T>(&self, dest: T, radius: f32) -> T
    where
        T: Styled,
    {
        let div = dest.cursor_pointer().flex();

        match self {
            ButtonStyle::Regular => div.shadow_md().rounded(px(radius)).border_1(),
            ButtonStyle::Minimal => div.background_opacity(0.0).rounded(px(radius)),
        }
    }

    fn hover<T>(&self, dest: T) -> T
    where
        T: Styled,
    {
        match self {
            ButtonStyle::Regular => dest,
            ButtonStyle::Minimal => dest.background_opacity(0.5),
        }
    }

    fn active<T>(&self, dest: T) -> T
    where
        T: Styled,
    {
        self.hover(dest)
    }
}

impl ButtonSize {
    fn base<T>(&self, dest: T) -> T
    where
        T: Styled,
    {
        match self {
            ButtonSize::Small => dest
                .px(px(6.0))
                .py(SPACE_XS)
                .text_xs()
                .gap(px(6.0))
                .line_height(px(12.0)),
            ButtonSize::Regular => dest
                .px(px(10.0))
                .py(SPACE_SM)
                .text_sm()
                .gap(SPACE_SM)
                .line_height(px(14.0)),
            ButtonSize::Large => dest
                .px(SPACE_MD)
                .py(px(7.0))
                .text_sm()
                .line_height(px(14.0))
                .gap(SPACE_SM),
        }
    }
}

impl ButtonIntent {
    fn base<T>(&self, dest: T, cx: &mut App) -> T
    where
        T: Styled,
    {
        let theme = cx.global::<Theme>();

        match self {
            ButtonIntent::Primary => dest
                .bg(theme.button_primary)
                .text_color(theme.button_primary_text)
                .border_color(theme.button_primary_border),
            ButtonIntent::Secondary => dest
                .bg(theme.button_secondary)
                .text_color(theme.button_secondary_text)
                .border_color(theme.button_secondary_border),
            ButtonIntent::Warning => dest
                .bg(theme.button_warning)
                .text_color(theme.button_warning_text)
                .border_color(theme.button_warning_border),
            ButtonIntent::Danger => dest
                .bg(theme.button_danger)
                .text_color(theme.button_danger_text)
                .border_color(theme.button_danger_border),
        }
    }
    fn hover<T>(&self, dest: T, cx: &mut App) -> T
    where
        T: Styled,
    {
        let theme = cx.global::<Theme>();

        match self {
            ButtonIntent::Primary => dest
                .bg(theme.button_primary_hover)
                .border_color(theme.button_primary_border_hover),
            ButtonIntent::Secondary => dest
                .bg(theme.button_secondary_hover)
                .border_color(theme.button_secondary_border_hover),
            ButtonIntent::Warning => dest
                .bg(theme.button_warning_hover)
                .border_color(theme.button_warning_border_hover),
            ButtonIntent::Danger => dest
                .bg(theme.button_danger_hover)
                .border_color(theme.button_danger_border_hover),
        }
    }
    fn active<T>(&self, dest: T, cx: &mut App) -> T
    where
        T: Styled,
    {
        let theme = cx.global::<Theme>();

        match self {
            ButtonIntent::Primary => dest
                .bg(theme.button_primary_active)
                .border_color(theme.button_primary_border_active),
            ButtonIntent::Secondary => dest
                .bg(theme.button_secondary_active)
                .border_color(theme.button_secondary_border_active),
            ButtonIntent::Warning => dest
                .bg(theme.button_warning_active)
                .border_color(theme.button_warning_border_active),
            ButtonIntent::Danger => dest
                .bg(theme.button_danger_active)
                .border_color(theme.button_danger_border_active),
        }
    }
}

/// 一个非交互按钮：只承载样式与子元素。调用 [`Button::id`] 得到 [`InteractiveButton`]，
/// 后者可挂点击、鼠标按下与 tooltip 处理器。
#[derive(IntoElement)]
pub struct Button {
    pub(self) div: Div,
    pub(self) style: ButtonStyle,
    pub(self) size: ButtonSize,
    pub(self) intent: ButtonIntent,
    pub(self) refinement: StyleRefinement,
}

impl Button {
    pub fn size(mut self, size: ButtonSize) -> Self {
        self.size = size;
        self
    }

    pub fn intent(mut self, intent: ButtonIntent) -> Self {
        self.intent = intent;
        self
    }

    pub fn style(mut self, style: ButtonStyle) -> Self {
        self.style = style;
        self
    }

    pub fn id(self, id: impl Into<ElementId>) -> InteractiveButton {
        InteractiveButton {
            div: self.div.id(id),
            size: self.size,
            style: self.style,
            intent: self.intent,
            refinement: self.refinement,
        }
    }
}

impl Styled for Button {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.refinement
    }
}

impl ParentElement for Button {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.div.extend(elements);
    }
}

impl RenderOnce for Button {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let style = self.style;
        let size = self.size;
        let intent = self.intent;
        let radius = cx.global::<Theme>().radius_sm;

        let mut div = style.base(
            size.base(intent.base(self.div.hover(|v| style.hover(intent.hover(v, cx))), cx)),
            radius,
        );
        div.style().refine(&self.refinement);
        div
    }
}

/// [`Button::id`] 产出的有状态变体：带 ID、支持指针处理器与 tooltip 的元素。
#[derive(IntoElement)]
pub struct InteractiveButton {
    pub(self) div: Stateful<Div>,
    pub(self) style: ButtonStyle,
    pub(self) size: ButtonSize,
    pub(self) intent: ButtonIntent,
    pub(self) refinement: StyleRefinement,
}

impl InteractiveButton {
    pub fn size(mut self, size: ButtonSize) -> Self {
        self.size = size;
        self
    }

    pub fn intent(mut self, intent: ButtonIntent) -> Self {
        self.intent = intent;
        self
    }

    pub fn style(mut self, style: ButtonStyle) -> Self {
        self.style = style;
        self
    }

    pub fn on_click(mut self, fun: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.div = self.div.on_click(fun);
        self
    }

    pub fn on_mouse_down(
        mut self,
        button: gpui::MouseButton,
        fun: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.div = self.div.on_mouse_down(button, fun);
        self
    }

    pub fn tooltip(mut self, build: impl Fn(&mut Window, &mut App) -> AnyView + 'static) -> Self {
        self.div = self.div.tooltip(build);
        self
    }
}

impl Styled for InteractiveButton {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.refinement
    }
}

impl ParentElement for InteractiveButton {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.div.extend(elements);
    }
}

impl RenderOnce for InteractiveButton {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let style = self.style;
        let size = self.size;
        let intent = self.intent;
        let radius = cx.global::<Theme>().radius_sm;

        let mut div = style.base(
            size.base(
                intent.base(
                    self.div
                        .hover(|v| style.hover(intent.hover(v, cx)))
                        .active(|v| style.active(intent.active(v, cx))),
                    cx,
                ),
            ),
            radius,
        );

        div.style().refine(&self.refinement);
        div
    }
}

pub fn button() -> Button {
    Button {
        div: div().flex().items_center(),
        style: ButtonStyle::Regular,
        size: ButtonSize::Regular,
        intent: ButtonIntent::Secondary,
        refinement: StyleRefinement::default(),
    }
}
