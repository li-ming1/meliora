use crate::design::SPACE_SM;
use std::{cell::RefCell, rc::Rc, sync::Arc};

use gpui::{
    App, AppContext, Context, Entity, FocusHandle, InteractiveElement, ParentElement, Refineable,
    Render, SharedString, StyleRefinement, Styled, WeakEntity, Window, div, px,
};

use crate::{
    components::input::{EnrichedInputAction, TextInput},
    theme::Theme,
};

/// 包裹 [`TextInput`] 的主题化单行文本输入框。
pub struct Textbox {
    input: Entity<TextInput>,
    handle: FocusHandle,
    style: StyleRefinement,
}

impl Textbox {
    /// 创建一个在用户接受输入（回车）时调用 `on_submit` 的文本框，不把文本交出去。
    pub fn new_with_submit(
        cx: &mut App,
        style: StyleRefinement,
        on_submit: impl Fn(&mut App) + 'static,
    ) -> Entity<Self> {
        cx.new(|cx| {
            let handle = cx.focus_handle();
            let on_submit = Arc::new(on_submit);
            let handler = Box::new(
                move |action: EnrichedInputAction, _window: &mut Window, cx: &mut App| {
                    if let EnrichedInputAction::Accept = action {
                        let on_submit = on_submit.clone();
                        cx.defer(move |cx| on_submit(cx));
                    }
                },
            );

            Self {
                style,
                handle: handle.clone(),
                input: TextInput::new(cx, handle, None, None, Some(handler)),
            }
        })
    }

    /// 创建一个在用户接受输入（回车）时以当前输入内容调用 `on_submit` 的文本框。
    pub fn new_with_value_submit(
        cx: &mut App,
        style: StyleRefinement,
        on_submit: impl Fn(SharedString, &mut App) + 'static,
    ) -> Entity<Self> {
        cx.new(|cx| {
            let handle = cx.focus_handle();
            let input_cell: Rc<RefCell<Option<WeakEntity<TextInput>>>> =
                Rc::new(RefCell::new(None));
            let handler_input = input_cell.clone();
            let on_submit = Rc::new(on_submit);
            let handler = Box::new(
                move |action: EnrichedInputAction, _window: &mut Window, cx: &mut App| {
                    if let EnrichedInputAction::Accept = action {
                        let Some(input) = handler_input
                            .borrow()
                            .as_ref()
                            .and_then(WeakEntity::upgrade)
                        else {
                            return;
                        };
                        let on_submit = on_submit.clone();
                        cx.defer(move |cx| {
                            let value = input.read(cx).content.clone();
                            on_submit(value, cx);
                        });
                    }
                },
            );
            let input = TextInput::new(cx, handle.clone(), None, None, Some(handler));
            input_cell.replace(Some(input.downgrade()));

            Self {
                style,
                handle,
                input,
            }
        })
    }

    /// 取输入框的焦点句柄。
    pub fn focus_handle(&self) -> FocusHandle {
        self.handle.clone()
    }

    /// 清空输入框的内容与选区状态。
    pub fn reset(&self, cx: &mut App) {
        self.input.update(cx, |input, _| input.reset());
    }

    /// 取当前文本内容。
    pub fn value(&self, cx: &App) -> SharedString {
        self.input.read(cx).content.clone()
    }

    /// 用 `value` 替换内容并把光标移到末尾。
    pub fn set_value(&self, cx: &mut App, value: SharedString) {
        self.input.update(cx, |input, cx| {
            input.set_value(cx, value);
            cx.notify();
        });
    }

    /// 全选内容。
    pub fn select_all(&self, cx: &mut App) {
        self.input.update(cx, |input, cx| input.select_all_text(cx));
    }
}

impl Render for Textbox {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        let theme = cx.global::<Theme>();
        let mut main = div();

        main.style().refine(&self.style);

        // 本容器**刻意不声明 a11y role**：真正的可编辑元素是下面的 `self.input`
        // （TextInput 自己声明 `Role::TextInput`），这里再套一层输入角色会让辅助
        // 技术读到"多行输入里套一个输入"。它带 focus 只为了点边框也能取焦。
        main.track_focus(&self.handle)
            .border_1()
            .text_sm()
            .border_color(theme.textbox_border)
            .rounded(px(theme.radius_sm))
            .bg(theme.textbox_background)
            .px(SPACE_SM)
            .py(px(6.0))
            .line_height(px(14.0))
            .child(self.input.clone())
    }
}
