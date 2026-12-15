//! 播放栏方形开关。音量和 ReplayGain 自带图标状态，侧栏开关共用选中着色。
use gpui::*;

use crate::ui::{components::icons::icon, design::ICON_SM, theme::Theme};

pub(super) fn playback_toggle_button(id: &'static str, theme: &Theme) -> Stateful<Div> {
    div()
        .id(id)
        .rounded(px(theme.radius_sm))
        .w(px(25.0))
        .h(px(25.0))
        .mt(px(2.0))
        .flex()
        .items_center()
        .justify_center()
        .border_color(theme.playback_button_border)
        .bg(theme.playback_button)
        .cursor_pointer()
        .hover(|this| this.bg(theme.playback_button_hover))
        .active(|this| this.bg(theme.playback_button_active))
}

pub(super) fn sidebar_toggle_button(
    id: &'static str,
    icon_path: &'static str,
    active: bool,
    theme: &Theme,
) -> Stateful<Div> {
    let icon_color = if active {
        theme.playback_button_toggled
    } else {
        theme.text
    };
    playback_toggle_button(id, theme).child(icon(icon_path).size(ICON_SM).text_color(icon_color))
}
