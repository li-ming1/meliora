use gpui::{
    AnyElement, App, ClickEvent, FontWeight, InteractiveElement, IntoElement, ParentElement,
    RenderOnce, Rgba, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px, rgba,
};

use crate::{
    components::{
        button::{ButtonIntent, ButtonSize, ButtonStyle, button},
        checkbox::checkbox,
        icons::{ALERT_CIRCLE, FOLDER_X, icon},
        modal,
    },
    design::{ICON_LG, ICON_MD, ICON_XL},
    theme::Theme,
};

type OnClickHandler = dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static;

/// Windows 扩展长度路径前缀（`\\?\`），从详情条目里剥掉，免得它在对话框里成噪声。
const WINDOWS_EXTENDED_PATH_PREFIX: &str = "\\\\?\\";

/// 对话框图标徽章的视觉严重级别。决定默认图标选择与图标圆圈的着色。等主题长出配套调色板后再
/// 扩展 `Info`/`Success`。
#[derive(Clone, Copy, Default)]
pub enum Severity {
    #[default]
    Warning,
    Danger,
}

impl Severity {
    fn circle_colors(self, theme: &Theme) -> (Rgba, Rgba, Rgba) {
        match self {
            Severity::Warning => (
                theme.callout_background,
                theme.callout_border,
                theme.callout_text,
            ),
            Severity::Danger => (
                theme.button_danger_active,
                theme.button_danger_border,
                theme.button_danger_text,
            ),
        }
    }

    fn default_icon(self) -> &'static str {
        match self {
            Severity::Warning | Severity::Danger => ALERT_CIRCLE,
        }
    }
}

/// [`ActionDialog`] 竖排动作列表中的一个按钮。
pub struct ActionDialogAction {
    id: &'static str,
    icon: &'static str,
    title: SharedString,
    subtitle: Option<SharedString>,
    intent: ButtonIntent,
    on_click: Box<OnClickHandler>,
}

impl ActionDialogAction {
    pub fn new(
        id: &'static str,
        icon: &'static str,
        title: impl Into<SharedString>,
        intent: ButtonIntent,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id,
            icon,
            title: title.into(),
            subtitle: None,
            intent,
            on_click: Box::new(on_click),
        }
    }

    pub fn subtitle(mut self, subtitle: impl Into<SharedString>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }
}

/// 出现在正文与动作按钮之间的内容块。通常用来列文件路径，但任何短标签列表都适用。
pub struct ActionDialogDetails {
    item_icon: Option<&'static str>,
    items: Vec<SharedString>,
}

impl ActionDialogDetails {
    pub fn new<I, S>(items: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<SharedString>,
    {
        Self {
            item_icon: None,
            items: items.into_iter().map(Into::into).collect(),
        }
    }

    pub fn item_icon(mut self, icon: &'static str) -> Self {
        self.item_icon = Some(icon);
        self
    }
}

/// 预置的复选框式页脚（"不再询问" + 可选提示）。
#[derive(IntoElement)]
pub struct CheckboxFooter {
    id: &'static str,
    checked: bool,
    label: SharedString,
    hint: Option<SharedString>,
    on_toggle: Box<OnClickHandler>,
}

impl CheckboxFooter {
    pub fn new(
        id: &'static str,
        checked: bool,
        label: impl Into<SharedString>,
        on_toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id,
            checked,
            label: label.into(),
            hint: None,
            on_toggle: Box::new(on_toggle),
        }
    }

    pub fn hint(mut self, hint: impl Into<SharedString>) -> Self {
        self.hint = Some(hint.into());
        self
    }
}

impl RenderOnce for CheckboxFooter {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.global::<Theme>();
        let Self {
            id,
            checked,
            label,
            hint,
            on_toggle,
        } = self;

        div()
            .flex()
            .justify_between()
            .items_center()
            .child(
                div()
                    .id(id)
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .on_click(move |event, window, cx| on_toggle(event, window, cx))
                    .child(checkbox(SharedString::from(format!("{id}-check")), checked))
                    .child(div().text_sm().child(label)),
            )
            .when_some(hint, |this, hint| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(theme.text_secondary)
                        .pl(px(28.0))
                        .child(hint),
                )
            })
    }
}

/// 一个模态确认对话框：按严重级别着色的图标、标题、正文、可选详情列表、竖排动作按钮与可选页脚。
#[derive(IntoElement)]
pub struct ActionDialog {
    severity: Severity,
    title: SharedString,
    body: SharedString,
    details: Option<ActionDialogDetails>,
    actions: Vec<ActionDialogAction>,
    footer: Option<AnyElement>,
}

impl ActionDialog {
    pub fn new(title: impl Into<SharedString>, body: impl Into<SharedString>) -> Self {
        Self {
            severity: Severity::default(),
            title: title.into(),
            body: body.into(),
            details: None,
            actions: Vec::new(),
            footer: None,
        }
    }

    pub fn severity(mut self, severity: Severity) -> Self {
        self.severity = severity;
        self
    }

    pub fn details(mut self, details: ActionDialogDetails) -> Self {
        self.details = Some(details);
        self
    }

    pub fn paths<I, S>(self, paths: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<SharedString>,
    {
        // 剥掉 Windows 扩展长度前缀，让过长的路径也能读得干净。
        let items = paths.into_iter().map(|p| {
            let s: SharedString = p.into();
            match s.strip_prefix(WINDOWS_EXTENDED_PATH_PREFIX) {
                Some(rest) => SharedString::from(rest),
                None => s,
            }
        });
        self.details(ActionDialogDetails::new(items).item_icon(FOLDER_X))
    }

    pub fn action(mut self, action: ActionDialogAction) -> Self {
        self.actions.push(action);
        self
    }

    pub fn footer(mut self, footer: impl IntoElement) -> Self {
        self.footer = Some(footer.into_any_element());
        self
    }
}

fn render_action(action: ActionDialogAction) -> impl IntoElement {
    let ActionDialogAction {
        id,
        icon: icon_path,
        title,
        subtitle,
        intent,
        on_click,
    } = action;

    button()
        .id(id)
        .style(ButtonStyle::Regular)
        .size(ButtonSize::Large)
        .intent(intent)
        .w_full()
        .py(px(10.0))
        .px(px(16.0))
        .rounded(px(10.0))
        .shadow_sm()
        .overflow_x_hidden()
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .overflow_x_hidden()
                .gap(px(12.0))
                .child(icon(icon_path).size(ICON_LG).flex_shrink_0())
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .overflow_x_hidden()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(title),
                        )
                        .when_some(subtitle, |this, subtitle| {
                            this.child(
                                div()
                                    .overflow_x_hidden()
                                    .text_xs()
                                    .opacity(0.7)
                                    .child(subtitle),
                            )
                        }),
                ),
        )
        .on_click(move |event, window, cx| on_click(event, window, cx))
}

fn render_details(details: ActionDialogDetails, theme: &Theme) -> impl IntoElement {
    let ActionDialogDetails { item_icon, items } = details;

    div().flex().flex_col().gap(px(6.0)).child(
        div()
            .id("action-dialog-details")
            .max_h(px(140.0))
            // 超出 140px 的清单（如缺失文件夹对话框的多目录路径）必须可滚达：
            // 只裁剪不滚动会让第 ~5 条之后的条目静默消失且无任何「还有更多」
            // 提示（dropdown 弹层同款形态：带 id + max_h + overflow_y_scroll，
            // gpui 自管滚动 offset，RenderOnce 无句柄也能滚）。
            .overflow_y_scroll()
            .rounded(px(theme.radius_md))
            .bg(rgba(0x00000033))
            .border_1()
            .border_color(rgba(0xFFFFFF0A))
            .p(px(8.0))
            .flex()
            .flex_col()
            .gap(px(4.0))
            .children(items.into_iter().enumerate().map(move |(idx, item)| {
                div()
                    .id(("action-dialog-item", idx))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .py(px(4.0))
                    .px(px(6.0))
                    .rounded(px(theme.radius_sm))
                    .when_some(item_icon, |this, icon_path| {
                        this.child(icon(icon_path).size(ICON_MD).flex_shrink_0())
                    })
                    .child(
                        div()
                            .text_xs()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(item),
                    )
            })),
    )
}

impl RenderOnce for ActionDialog {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.global::<Theme>();
        let (circle_bg, circle_border, icon_color) = self.severity.circle_colors(theme);
        let resolved_icon = self.severity.default_icon();

        let has_actions = !self.actions.is_empty();
        let show_divider = self.details.is_some() && has_actions;

        let dialog = modal::modal();

        dialog.child(
            div()
                .w(px(520.0))
                .p(px(26.0))
                .max_w_full()
                .flex()
                .flex_col()
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(14.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_center()
                                .size(px(64.0))
                                .rounded_full()
                                .bg(circle_bg)
                                .border_1()
                                .border_color(circle_border)
                                .shadow_md()
                                .child(icon(resolved_icon).size(ICON_XL).text_color(icon_color)),
                        )
                        .child(
                            div()
                                .w_full()
                                .text_size(px(19.0))
                                .text_center()
                                .font_weight(FontWeight::BOLD)
                                .line_height(px(26.0))
                                .child(self.title),
                        ),
                )
                .child(
                    div()
                        .pt(px(6.0))
                        .flex()
                        .flex_col()
                        .gap(px(14.0))
                        .child(
                            div()
                                .text_sm()
                                .text_center()
                                .line_height(px(20.0))
                                .opacity(0.75)
                                .child(self.body),
                        )
                        .when_some(self.details, |this, details| {
                            this.child(render_details(details, theme))
                        }),
                )
                .when(show_divider, |this| {
                    this.child(
                        div()
                            .my(px(12.0))
                            .border_b_1()
                            .border_color(theme.border_color),
                    )
                })
                .when(has_actions, |this| {
                    this.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .children(self.actions.into_iter().map(render_action)),
                    )
                })
                .when_some(self.footer, |this, footer| {
                    this.child(div().pt(px(12.0)).child(footer))
                }),
        )
    }
}
