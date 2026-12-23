use std::rc::Rc;

use crate::design::{ICON_MD, SPACE_SM, SPACE_XS};
use cntp_i18n::tr;
use gpui::{
    Anchor, App, Div, ElementId, InteractiveElement, IntoElement, MouseButton, ParentElement,
    RenderOnce, SharedString, StatefulInteractiveElement, StyleRefinement, Styled, Window, actions,
    anchored, deferred, div, prelude::FluentBuilder, px,
};
use smallvec::SmallVec;

use crate::{
    components::{
        icons::{CHECK, CHEVRON_DOWN, icon},
        segmented_control::ChangeHandler,
    },
    theme::Theme,
};

actions!(
    dropdown,
    [
        Close,
        SelectNext,
        SelectPrev,
        Confirm,
        SelectFirst,
        SelectLast
    ]
);

/// 主题化的类 select 下拉框：一个按钮，打开可键盘导航的锚定选项列表，并通过 `on_change`
/// 上报选择结果。
#[derive(IntoElement)]
pub struct Dropdown<T: PartialEq + 'static> {
    id: ElementId,
    options: DropdownOptions<T>,
    selected: Option<T>,
    div: Div,
}

struct DropdownOptions<T> {
    entries: SmallVec<[(T, SharedString); 10]>,
    on_change: Option<Box<ChangeHandler<T>>>,
}

/// 只有查找和回调需要值类型。键盘、鼠标与绘制共用同一份按下标访问的选项。
trait MenuOptions {
    fn len(&self) -> usize;
    fn label(&self, index: usize) -> SharedString;
    fn select(&self, index: usize, window: &mut Window, cx: &mut App) -> bool;
}

impl<T> MenuOptions for DropdownOptions<T> {
    fn len(&self) -> usize {
        self.entries.len()
    }

    fn label(&self, index: usize) -> SharedString {
        self.entries[index].1.clone()
    }

    fn select(&self, index: usize, window: &mut Window, cx: &mut App) -> bool {
        // 弹层打开期间选项可能缩短，回车时重新核对高亮下标。
        let (Some((value, _)), Some(on_change)) = (self.entries.get(index), &self.on_change) else {
            return false;
        };
        on_change(value, window, cx);
        true
    }
}

impl<T: PartialEq + 'static> Dropdown<T> {
    pub fn selected(mut self, selected: T) -> Self {
        self.selected = Some(selected);
        self
    }

    pub fn option(mut self, value: T, label: impl Into<SharedString>) -> Self {
        self.options.entries.push((value, label.into()));
        self
    }

    pub fn on_change(mut self, on_change: impl Fn(&T, &mut Window, &mut App) + 'static) -> Self {
        self.options.on_change = Some(Box::new(on_change));
        self
    }

    fn into_menu(self) -> DropdownMenu {
        let selected_index = self.selected.as_ref().and_then(|selected| {
            self.options
                .entries
                .iter()
                .position(|(value, _)| value == selected)
        });
        DropdownMenu {
            id: self.id,
            div: self.div,
            options: Rc::new(self.options),
            selected_index,
        }
    }
}

impl<T: PartialEq + 'static> Styled for Dropdown<T> {
    fn style(&mut self) -> &mut StyleRefinement {
        self.div.style()
    }
}

/// 高亮选项的键盘导航：前后一步并环绕；`None`（尚未高亮任何东西）时从列表对应的一端进入。
fn cycled_highlight(current: Option<usize>, option_count: usize, forward: bool) -> Option<usize> {
    let last = option_count.saturating_sub(1);
    match (current, forward) {
        (Some(index), true) => Some(if index < last { index + 1 } else { 0 }),
        (Some(index), false) => Some(if index > 0 { index - 1 } else { last }),
        (None, true) => Some(0),
        (None, false) => Some(last),
    }
}

impl<T: PartialEq + 'static> RenderOnce for Dropdown<T> {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        self.into_menu().render(window, cx)
    }
}

struct DropdownMenu {
    id: ElementId,
    div: Div,
    options: Rc<dyn MenuOptions>,
    selected_index: Option<usize>,
}

impl DropdownMenu {
    #[inline(never)]
    fn render(mut self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let is_open = window.use_keyed_state((self.id.clone(), "open"), cx, |_, _| false);
        let highlighted_index =
            window.use_keyed_state((self.id.clone(), "highlighted"), cx, |_, _| None::<usize>);
        let focus_handle = window
            .use_keyed_state((self.id.clone(), "focus"), cx, |_, cx| cx.focus_handle())
            .read(cx);

        let theme = cx.global::<Theme>();

        let options = self.options;
        let option_count = options.len();
        let selected_index = self.selected_index;
        let display_text = selected_index
            .map(|index| options.label(index))
            .unwrap_or_else(|| tr!("DROPDOWN_PLACEHOLDER", "Select...").into());

        let width = self.div.style().size.width;

        let button = self
            .div
            .bg(theme.button_secondary)
            .border_color(theme.button_secondary_border)
            .id(self.id)
            .child(
                div()
                    .flex_grow(1.0)
                    .flex_shrink(1.0)
                    .text_sm()
                    .line_height(px(14.0))
                    .text_color(theme.text)
                    .overflow_hidden()
                    .text_ellipsis()
                    .child(display_text),
            )
            .child(
                icon(CHEVRON_DOWN)
                    .size(ICON_MD)
                    .flex_shrink_0()
                    .text_color(theme.text_secondary),
            )
            .hover(|this| {
                this.bg(theme.button_secondary_hover)
                    .border_color(theme.button_secondary_border_hover)
            })
            .active(|this| {
                this.bg(theme.button_secondary_active)
                    .border_color(theme.button_secondary_border_active)
            })
            .on_mouse_down(MouseButton::Left, {
                let was_open = *is_open.read(cx);
                let is_open = is_open.clone();
                let highlighted = highlighted_index.clone();
                let focus_handle = focus_handle.clone();

                move |_, window, cx| {
                    cx.stop_propagation();
                    window.prevent_default();

                    is_open.write(cx, !was_open);
                    if !was_open {
                        highlighted.write(cx, selected_index);
                        focus_handle.focus(window, cx);
                    }
                }
            });

        let popup = if *is_open.read(cx) {
            let highlighted = *highlighted_index.read(cx);

            let popup_content = div()
                .id("dropdown-popup")
                .occlude()
                .w(width.unwrap_or(px(150.0).into()))
                .max_h(px(300.0))
                .overflow_y_scroll()
                .bg(theme.elevated_background)
                .border_1()
                .border_color(theme.elevated_border_color)
                .rounded(px(theme.radius_md))
                .shadow_md()
                .p(px(3.0))
                .mt(SPACE_XS)
                .track_focus(focus_handle)
                // 弹层是"从固定集合里选一个值"的选项列表，不是命令菜单。
                .role(gpui::Role::ListBox)
                .key_context("Dropdown")
                .on_action({
                    let is_open = is_open.clone();
                    move |_: &Close, _, cx| {
                        is_open.write(cx, false);
                    }
                })
                .on_action({
                    let highlighted = highlighted_index.clone();
                    move |_: &SelectNext, _, cx| {
                        highlighted.update(cx, |v, cx| {
                            *v = cycled_highlight(*v, option_count, true);
                            cx.notify();
                        });
                    }
                })
                .on_action({
                    let highlighted = highlighted_index.clone();
                    move |_: &SelectPrev, _, cx| {
                        highlighted.update(cx, |v, cx| {
                            *v = cycled_highlight(*v, option_count, false);
                            cx.notify();
                        });
                    }
                })
                .on_action({
                    let highlighted = highlighted_index.clone();
                    move |_: &SelectFirst, _, cx| {
                        highlighted.write(cx, Some(0));
                    }
                })
                .on_action({
                    let highlighted = highlighted_index.clone();
                    move |_: &SelectLast, _, cx| {
                        highlighted.write(cx, Some(option_count.saturating_sub(1)));
                    }
                })
                .on_action({
                    let is_open = is_open.clone();
                    let highlighted = highlighted_index.clone();
                    let options = options.clone();
                    move |_: &Confirm, window, cx| {
                        if let Some(index) = *highlighted.read(cx)
                            && options.select(index, window, cx)
                        {
                            is_open.write(cx, false);
                        }
                    }
                })
                .on_mouse_down_out({
                    let is_open = is_open.clone();
                    move |_, _, cx| {
                        is_open.write(cx, false);
                    }
                })
                .children((0..option_count).map(|idx| {
                    let is_selected = selected_index.is_some_and(|v| v == idx);
                    let is_highlighted = highlighted.is_some_and(|v| v == idx);
                    let label = options.label(idx);

                    div()
                        .id(idx)
                        .px(px(6.0))
                        .py(px(5.0))
                        .rounded(px(theme.radius_sm))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(7.0))
                        .text_sm()
                        .border_1()
                        .when(is_highlighted, |this| {
                            this.bg(theme.menu_item_hover)
                                .border_color(theme.menu_item_border_hover)
                        })
                        .child(
                            div()
                                .w(px(18.0))
                                .h(px(18.0))
                                .pt(px(0.5))
                                .flex()
                                .items_center()
                                .justify_center()
                                .when(is_selected, |this| {
                                    this.child(
                                        icon(CHECK).size(ICON_MD).text_color(theme.text_secondary),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex_grow(1.0)
                                .overflow_hidden()
                                .text_ellipsis()
                                .text_color(theme.text)
                                .child(label),
                        )
                        .on_click({
                            let highlighted = highlighted_index.clone();
                            let options = options.clone();
                            let is_open = is_open.clone();

                            move |_, window, cx| {
                                highlighted.write(cx, Some(idx));
                                options.select(idx, window, cx);
                                is_open.write(cx, false);
                            }
                        })
                }));

            Some(
                anchored()
                    .anchor(Anchor::TopLeft)
                    .child(deferred(popup_content)),
            )
        } else {
            None
        };

        div()
            .id("dropdown-container")
            .relative()
            .child(button)
            .children(popup)
    }
}

pub fn dropdown<T: PartialEq + 'static>(id: impl Into<ElementId>) -> Dropdown<T> {
    Dropdown {
        id: id.into(),
        options: DropdownOptions {
            entries: SmallVec::new(),
            on_change: None,
        },
        selected: None,
        div: div()
            .px(px(10.0))
            .py(SPACE_SM)
            .text_sm()
            .border_1()
            .rounded(px(4.0))
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_between()
            .gap(SPACE_SM)
            .w(px(150.0)),
    }
}

#[cfg(test)]
mod tests {
    use super::dropdown;

    #[test]
    fn default_theme_is_a_selectable_value_and_missing_themes_have_no_selection() {
        let themes = || {
            dropdown::<Option<String>>("theme")
                .option(Some("dark".into()), "Dark")
                .option(None, "Default")
        };
        let menu = themes().selected(None).into_menu();
        assert_eq!(menu.selected_index, Some(1));
        assert_eq!(menu.options.label(1).as_ref(), "Default");
        assert_eq!(themes().into_menu().selected_index, None);
        assert_eq!(
            themes()
                .selected(Some("missing".into()))
                .into_menu()
                .selected_index,
            None
        );
    }
}
