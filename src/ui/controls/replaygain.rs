use crate::ui::components::{
    icons::{ADJUSTMENTS, icon},
    labeled_slider::labeled_slider,
    popover::{PopoverPosition, popover},
    segmented_control::segmented_control,
    tooltip::build_tooltip,
};
use cntp_i18n::tr;
use gpui::{prelude::FluentBuilder, *};
use meliora_settings::{
    Settings, SettingsGlobal,
    replaygain::{MAX_PREAMP_DB, ReplayGainMode},
    save_settings,
};

use super::toggle_button::playback_toggle_button;
use crate::ui::design::{ICON_SM, SPACE_MD};
use crate::ui::settings::debounced_save::DebouncedSave;
use crate::ui::theme::Theme;

pub struct ReplayGainButton {
    settings: Entity<Settings>,
    show_popover: bool,
    /// Pre-amp 拖动的尾沿保存：与设置页滑块共用的同一套防抖（页面被 drop 也会
    /// 把最后一笔值送到 `save_settings`）。
    save_debounce: DebouncedSave,
}

impl ReplayGainButton {
    pub fn new(cx: &mut App) -> Entity<Self> {
        cx.new(|cx| {
            let settings = cx.global::<SettingsGlobal>().model.clone();
            cx.observe(&settings, |_, _, cx| cx.notify()).detach();

            Self {
                settings,
                show_popover: false,
                save_debounce: DebouncedSave::new(),
            }
        })
    }

    fn close_popover(&mut self, cx: &mut Context<Self>) {
        self.show_popover = false;
        cx.notify();
    }

    /// Pre-amp 拖动的尾沿保存：静默 300ms 后执行一次 save_settings（推播放线程 +
    /// 磁盘写），拖动期不再逐 mouse-move 推送。
    fn schedule_save(&mut self, cx: &mut Context<Self>) {
        self.save_debounce.schedule(&self.settings, cx);
    }
}

impl Render for ReplayGainButton {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<Theme>();
        let rg_settings = self.settings.read(cx).playback.replaygain;
        let rg_mode = rg_settings.mode;
        let settings = self.settings.clone();
        let show_popover = self.show_popover;

        div()
            .relative()
            .child(
                playback_toggle_button("rg-button", theme)
                    .tooltip(build_tooltip(tr!("REPLAY_GAIN", "ReplayGain")))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            window.prevent_default();

                            this.show_popover = !show_popover;
                            cx.notify();
                        }),
                    )
                    .child(
                        icon(ADJUSTMENTS)
                            .size(ICON_SM)
                            .when(rg_mode != ReplayGainMode::Off, |this| {
                                this.text_color(theme.playback_button_toggled)
                            }),
                    ),
            )
            .when(show_popover, |this| {
                let entity = cx.entity().downgrade();
                let click_away_entity = entity.clone();
                let button_entity = entity.clone();
                this.child(
                    popover()
                        .position(PopoverPosition::TopRight)
                        .edge_offset(px(10.0))
                        .min_w(px(220.0))
                        .on_dismiss(move |_, cx| {
                            entity.update(cx, |this, cx| this.close_popover(cx)).ok();
                        })
                        .on_mouse_down_out(move |_, _, cx| {
                            click_away_entity
                                .update(cx, |this, cx| this.close_popover(cx))
                                .ok();
                        })
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(SPACE_MD)
                                .p(px(6.0))
                                .pb(px(6.0))
                                .child(replaygain_mode_section(settings.clone(), rg_mode, theme))
                                .when(rg_mode != ReplayGainMode::Off, |this| {
                                    this.child(replaygain_preamp_section(
                                        settings.clone(),
                                        button_entity,
                                        rg_settings.preamp_db,
                                        theme,
                                    ))
                                }),
                        ),
                )
            })
    }
}

/// "ReplayGain Mode" 标签与分段控件；选中的模式直接写进设置。
fn replaygain_mode_section(settings: Entity<Settings>, mode: ReplayGainMode, theme: &Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .child(
            div()
                .mb(px(5.0))
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text_secondary)
                .child(tr!("RG_MODE_LABEL", "ReplayGain Mode")),
        )
        .child(
            segmented_control("rg-mode")
                .fit_content()
                .option(ReplayGainMode::Off, tr!("RG_OFF", "Off"))
                .option(ReplayGainMode::Auto, tr!("RG_AUTO", "Auto"))
                .option(ReplayGainMode::Track, tr!("RG_TRACK", "Track"))
                .option(ReplayGainMode::Album, tr!("RG_ALBUM", "Album"))
                .selected(mode)
                .on_change(move |mode, _, cx| {
                    settings.update(cx, |settings, cx| {
                        settings.playback.replaygain.mode = *mode;
                        save_settings(cx, settings);
                        cx.notify();
                    });
                }),
        )
}

/// Pre-amp 标签与滑杆：实时值写入 settings 模型但不 notify 它——每次
/// mouse-move 的模型 notify 会级联到 app 级 refresh_windows 观察者，拖动期
/// 全窗口逐帧重绘。改为 notify 按钮实体使 dB 读数跟随拖动；尾沿防抖保存
/// 在拖动静默后才把 preamp 推给播放线程与磁盘。
fn replaygain_preamp_section(
    settings: Entity<Settings>,
    button: WeakEntity<ReplayGainButton>,
    preamp_db: f64,
    theme: &Theme,
) -> Div {
    div()
        .flex()
        .flex_col()
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text_secondary)
                .mb(px(1.0))
                .child(tr!("RG_PREAMP_LABEL", "Pre-amp")),
        )
        .child(
            labeled_slider("rg-preamp")
                .slider_id("rg-preamp-track")
                .min(-MAX_PREAMP_DB as f32)
                .max(MAX_PREAMP_DB as f32)
                .value(preamp_db as f32)
                .default_value(0.0)
                .format_value(|v| format!("{:+.1} dB", v).into())
                .on_change(move |v, _, cx| {
                    settings.update(cx, |settings, _| {
                        settings.playback.replaygain.preamp_db = v as f64;
                    });
                    if let Some(this) = button.upgrade() {
                        this.update(cx, |this, cx| {
                            cx.notify();
                            this.schedule_save(cx);
                        });
                    }
                }),
        )
}
