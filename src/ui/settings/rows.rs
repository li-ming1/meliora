//! 各分区共用的设置行。具体更新与额外副作用由分区提供。
use gpui::{
    Action, App, Context, InteractiveElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window,
};

use crate::ui::components::{
    button::{ButtonIntent, ButtonStyle, button},
    checkbox::checkbox,
    label::{Label, label},
};

/// 勾选行的版式唯一实现：标签 + 可选副文本 + 整行可点（指针光标）+ 右侧勾选框。
pub(super) fn toggling_row(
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
pub(super) fn action_row<V: 'static, A: Action + Clone>(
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
