//! 滑杆组件：拖拽/点击/滚轮三路取值归一，`on_change` 是唯一改值回调。
//!
//! 拖动结束后填充条仍绘制被拖值 `ECHO_GRACE`（600ms），直到引擎回显落在目标 `ECHO_EPSILON`
//! （0.5%）以内——不这样做，松手瞬间滑块会倒跳回旧位置。拖动期间的发射经 `DragPushGate`
//! 合并：未设置 `change_interval` 时用 `DEFAULT_CHANGE_INTERVAL`（1ms），播放命令类用法应改传
//! `DRAG_PUSH_INTERVAL`（33ms）：不节流的话每次鼠标移动都会往播放通道发一条 SetVolume/跳转。
//! `HITBOX_VERTICAL_PAD`（4px）是细滑杆的命中容差。
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::*;
use palette::IntoColor;

use crate::{components::drag_push_gate::DragPushGate, theme::Theme};

type ClickHandler = dyn FnMut(f32, &mut Window, &mut App);
type DoubleClickHandler = dyn FnMut(&mut Window, &mut App);
type PreviewFormatter = dyn Fn(f32) -> SharedString;

/// 每个滑条的拖动记账，作为 keyed element state 保存。
#[derive(Clone)]
struct SliderDragState {
    dragging: bool,
    /// 拖动发射的合并闸（规则见 `drag_push_gate`）；发射间隔是逐帧属性，每次决策时传入。
    push_gate: DragPushGate<f32>,
    drag_value: f32,
    /// 拖动结束的时刻。在 prop（引擎回显）追上 `drag_value` 或这段宽限期过期之前，填充条继续
    /// 按 `drag_value` 绘制，因此回显缓慢的（在线）音源上滑块绝不会弹回过期位置。
    released_at: Option<Instant>,
    hover_ratio: Option<f32>,
    last_hover_emit: Instant,
}

impl SliderDragState {
    fn new() -> Self {
        Self {
            dragging: false,
            push_gate: DragPushGate::new(),
            drag_value: 0.0,
            released_at: None,
            hover_ratio: None,
            last_hover_emit: Instant::now(),
        }
    }
}

/// 松开之后等待引擎回显落地期间，填充条还可以继续绘制被拖动值的时长。
const ECHO_GRACE: Duration = Duration::from_millis(600);
/// 回显落在拖动目标这个比例内就算追上（0.5% 的进度条 ≈ 5 分钟曲目上的 1.5 s）。
const ECHO_EPSILON: f32 = 0.005;
/// 未设置 `change_interval` 时使用的发射间隔：拖动期间每毫秒至多一次 `on_change`。
const DEFAULT_CHANGE_INTERVAL: Duration = Duration::from_millis(1);
/// 进度条上下的命中区留白，于是光标偏离细轨道几个像素时拖动仍然有效。
const HITBOX_VERTICAL_PAD: Pixels = px(4.0);

/// 给定 `bounds` 内鼠标位置的归一化 `[0, 1]` 滑条值。
fn normalized_value(position: Point<Pixels>, bounds: Bounds<Pixels>) -> f32 {
    let x: f32 = (position - bounds.origin).x.into();
    let width: f32 = bounds.size.width.into();
    (x / width).clamp(0.0, 1.0)
}

pub struct Slider {
    pub(self) id: Option<ElementId>,
    pub(self) style: StyleRefinement,
    pub(self) value: f32,
    pub(self) on_change: Option<Rc<RefCell<ClickHandler>>>,
    pub(self) on_double_click: Option<Rc<RefCell<DoubleClickHandler>>>,
    pub(self) change_interval: Option<Duration>,
    pub(self) preview_formatter: Option<Rc<PreviewFormatter>>,
}

impl Slider {
    /// 设置元素 id。**交互必需**：拖动状态以此 id 为键（`use_keyed_state`）；没有它时每个鼠标
    /// 处理器都被静默跳过（绘制与光标仍然正常，所以这个故障看不见）。无处理器的滑条
    /// （纯展示条）可以省略。
    pub fn id(mut self, id: impl Into<ElementId>) -> Self {
        self.id = Some(id.into());
        self
    }

    pub fn value(mut self, value: f32) -> Self {
        self.value = value;
        self
    }

    pub fn on_change(mut self, func: impl FnMut(f32, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(RefCell::new(func)));
        self
    }

    pub fn on_double_click(mut self, func: impl FnMut(&mut Window, &mut App) + 'static) -> Self {
        self.on_double_click = Some(Rc::new(RefCell::new(func)));
        self
    }

    pub fn preview_formatter(mut self, formatter: impl Fn(f32) -> SharedString + 'static) -> Self {
        self.preview_formatter = Some(Rc::new(formatter));
        self
    }

    /// 开启悬停时间预知气泡（展示格式例如 `02:35` 或 `1:05:12`）。
    pub fn time_preview(self, duration_ms: u64) -> Self {
        if duration_ms > 0 {
            self.preview_formatter(move |ratio: f32| {
                let ms = (ratio as f64 * duration_ms as f64) as u64;
                // 格式规则归 `meliora_core::duration` 唯一所有（同一规则在沉浸页、
                // 播放栏、队列面板都用它）；这里只要补零版的 mm:ss / h:mm:ss。
                meliora_core::duration::format((ms / 1000) as i64, true).into()
            })
        } else {
            self
        }
    }

    pub fn change_interval(mut self, interval: Duration) -> Self {
        self.change_interval = Some(interval);
        self
    }
}

impl Styled for Slider {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl IntoElement for Slider {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for Slider {
    type RequestLayoutState = ();

    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        self.id.clone()
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.refine(&self.style);
        (window.request_layout(style, [], cx), ())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        _: &mut App,
    ) -> Self::PrepaintState {
        let hitbox_bounds = bounds.extend(Edges {
            top: HITBOX_VERTICAL_PAD,
            bottom: HITBOX_VERTICAL_PAD,
            ..Default::default()
        });

        window.insert_hitbox(hitbox_bounds, HitboxBehavior::Normal)
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let theme = cx.global::<Theme>();
        let default_background = theme.slider_background;
        let default_foreground = theme.slider_foreground;

        let mut corners = Corners::default();
        corners.refine(&self.style.corner_radii);
        // 绘制前先钳位到轨道的半高/半宽：调用方用 `rounded_full` 做药丸形进度条，其相对半径
        // 解析成一个巨大哨兵值，不钳位时会让 DirectX quad SDF 在整个 quad 上退化成 alpha 0，
        // 也就是滑条完全看不见（沉浸页，2026-09-28）。
        let corner_radii = corners
            .to_pixels(window.rem_size())
            .clamp_radii_for_quad_size(bounds.size);

        let mut borders = Edges::default();
        borders.refine(&self.style.border_widths);
        let border_widths = borders.to_pixels(window.rem_size());
        let border_color = self.style.border_color.unwrap_or_default();
        let foreground = self
            .style
            .text
            .color
            .unwrap_or(default_foreground.into_color());
        let prop_value = self.value;

        let paint_fill = move |value: f32, window: &mut Window| {
            let mut inner_bounds = bounds;
            inner_bounds.size.width = bounds.size.width * value;
            window.paint_quad(quad(
                inner_bounds,
                corner_radii,
                foreground,
                border_widths,
                border_color,
                BorderStyle::Solid,
            ));
        };

        window.set_cursor_style(CursorStyle::PointingHand, hitbox);

        window.paint_quad(quad(
            bounds,
            corner_radii,
            self.style
                .background
                .clone()
                .and_then(|v| v.color())
                .unwrap_or(default_background.into()),
            Edges::all(px(0.0)),
            rgb(0x000000),
            BorderStyle::Solid,
        ));

        // 拖动状态，在本次绘制阶段（填充位置）与下面的鼠标处理器之间共享。以滑条 id 为键。
        // 重绘双驱动：拖动/按下期间由鼠标事件路径自 notify（值变化才发，gpui 按帧合并，
        // knob 以显示刷新率跟手——上层的位置量子守卫不拦指针路径），松开后的宽限窗口仍由
        // `on_change` 回调的副作用（引擎回显、设置写入）驱动。空闲播放节奏不受影响：
        // 不拖动时这里零 notify，不重建任何帧泵。
        let drag_entity = self
            .id
            .clone()
            .map(|id| window.use_keyed_state(id, cx, |_, _| SliderDragState::new()));

        // 拖动期间（以及松开后直到引擎回显落地）填充必须来自指尖位置——在线曲目上回显滞后，
        // 否则滑块会在拖动中与松开后往回跳。
        let fill = match drag_entity.as_ref() {
            Some(state) => {
                let state = state.read(cx);
                let echo_pending = state.released_at.is_some_and(|at| {
                    at.elapsed() < ECHO_GRACE
                        && (prop_value - state.drag_value).abs() > ECHO_EPSILON
                });
                if state.dragging || echo_pending {
                    state.drag_value
                } else {
                    prop_value
                }
            }
            None => prop_value,
        };
        paint_fill(fill, window);

        // 绘制悬停时间预知气泡与当前位置指示刻度针
        let preview_ratio = if let Some(state_rc) = drag_entity.as_ref() {
            let state = state_rc.read(cx);
            if state.dragging {
                Some(state.drag_value)
            } else if hitbox.is_hovered(window) {
                state.hover_ratio
            } else {
                None
            }
        } else {
            None
        };

        if let (Some(ratio), Some(formatter)) = (preview_ratio, self.preview_formatter.as_ref()) {
            let preview_text = formatter(ratio);
            let font = window.text_style().font();
            let text_color = hsla(0.6, 0.05, 0.98, 0.96);
            let run = TextRun {
                len: preview_text.len(),
                font,
                color: text_color,
                background_color: None,
                underline: None,
                strikethrough: None,
                letter_spacing: None,
            };
            let shaped = window
                .text_system()
                .shape_line(preview_text, px(11.0), &[run], None);

            let bubble_pad_h = px(8.0);
            let bubble_w = shaped.width + bubble_pad_h * 2.0;
            let bubble_h = px(21.0);
            let cursor_x = bounds.origin.x + bounds.size.width * ratio;
            let bubble_x = (cursor_x - bubble_w / 2.0)
                .max(bounds.origin.x)
                .min(bounds.origin.x + bounds.size.width - bubble_w);
            let bubble_y = bounds.origin.y - bubble_h - px(6.0);

            // 绘制微透暗色磨砂圆角胶囊
            window.paint_quad(quad(
                Bounds {
                    origin: point(bubble_x, bubble_y),
                    size: size(bubble_w, bubble_h),
                },
                Corners::all(px(6.0)),
                Rgba::new(0.06, 0.06, 0.09, 0.94),
                Edges::all(px(1.0)),
                Rgba::new(1.0, 0.85, 0.45, 0.32),
                BorderStyle::Solid,
            ));

            // 绘制气泡中的时间文本
            let text_origin = point(bubble_x + bubble_pad_h, bubble_y + px(3.0));
            let _ = shaped.paint(text_origin, px(15.0), TextAlign::Left, None, window, cx);

            // 绘制轨道上的高亮指示刻度针
            let tick_w = px(1.5);
            let tick_x = (cursor_x - tick_w / 2.0)
                .max(bounds.origin.x)
                .min(bounds.origin.x + bounds.size.width - tick_w);
            window.paint_quad(quad(
                Bounds {
                    origin: point(tick_x, bounds.origin.y - px(2.0)),
                    size: size(tick_w, bounds.size.height + px(4.0)),
                },
                Corners::all(px(0.75)),
                Rgba::new(1.0, 0.90, 0.50, 0.85),
                Edges::all(px(0.0)),
                rgb(0x000000),
                BorderStyle::Solid,
            ));
        }

        // 裸 `assert!`：本仓只有 release 构建，`debug_assert!` 永不触发，而「交互控件
        // 没 `.id()`」的后果是鼠标处理全部静默失效（无 panic、无日志）。
        assert!(
            self.id.is_some() || (self.on_change.is_none() && self.on_double_click.is_none()),
            "Slider: on_change/on_double_click set without .id() — keyed drag state cannot \
             be created and all mouse handling (click, drag, double-click) silently no-ops; \
             call .id(...) on interactive sliders"
        );
        assert!(
            self.on_double_click.is_none() || self.on_change.is_some(),
            "Slider: on_double_click without on_change is never registered"
        );

        let (Some(func), Some(drag_entity)) = (self.on_change.as_ref(), drag_entity) else {
            return;
        };

        let on_double_click = self.on_double_click.clone();
        let change_interval = self.change_interval;
        let min_interval = change_interval.unwrap_or(DEFAULT_CHANGE_INTERVAL);

        let drag_state_down = drag_entity.clone();
        let hitbox_down = hitbox.clone();
        let func_down = func.clone();

        window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
            if phase != gpui::DispatchPhase::Bubble {
                return;
            }
            if ev.button != MouseButton::Left {
                return;
            }
            if !hitbox_down.is_hovered(window) {
                return;
            }

            window.prevent_default();
            cx.stop_propagation();

            if ev.click_count == 2 {
                if let Some(on_double_click) = on_double_click.as_ref() {
                    (on_double_click.borrow_mut())(window, cx);
                }
                drag_state_down.update(cx, |state, _| state.dragging = false);
                return;
            }

            let value = normalized_value(ev.position, bounds);

            (func_down.borrow_mut())(value, window, cx);
            drag_state_down.update(cx, |state, cx_state| {
                state.dragging = true;
                state.released_at = None;
                // 按下这一发已经在上面直接发出：记进闸里，之后的移动按它计时与去重
                let now = Instant::now();
                state.push_gate.reset();
                state.push_gate.record(now, &value);
                state.drag_value = value;
                // 同档内点跳：emit 已发出 seek，但回显要跨过上层量子档才回 notify——
                // 不补这一下，填充在 250ms 内停在旧位置（2026-11-08 修）。
                cx_state.notify();
            });
        });

        let drag_state_move = drag_entity.clone();
        let func_move = func.clone();
        let has_preview = self.preview_formatter.is_some();
        let hitbox_move = hitbox.clone();

        window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
            if phase != gpui::DispatchPhase::Bubble {
                return;
            }
            let is_hovered = hitbox_move.is_hovered(window);
            let emit = drag_state_move.update(cx, |state, cx_state| {
                let now = Instant::now();
                let mut emit_val = None;
                let mut hover_changed = false;

                if state.dragging {
                    // 防御粘滞拖拽：拖拽期间鼠标捕获被第三方抢走时 WM_CAPTURE
                    // CHANGED 不被处理、MouseUpEvent 永远不到，dragging 会卡在
                    // true——此后松开按钮的普通移动仍持续改音量/跳转定位。OS 的
                    // pressed_button 在捕获丢失后如实报告"无按下键"，据此提前
                    // 结束拖拽（根治需上游处理 WM_CAPTURECHANGED）。
                    if ev.pressed_button.is_none() {
                        state.dragging = false;
                        state.hover_ratio = None;
                        cx_state.notify();
                        return None;
                    }
                    let value = normalized_value(ev.position, bounds);
                    let value_changed = state.drag_value != value;
                    state.drag_value = value;
                    state.hover_ratio = Some(value);

                    if state.push_gate.admit(now, min_interval, &value) {
                        emit_val = Some(value);
                    }
                    // 拖动期自供帧：不依赖引擎回显穿透上层位置守卫（慢拖/微调时回显
                    // 被量子档吞掉，knob 会冻结成 4Hz 跳步）。值变化才 notify，纯纵向
                    // 移动零开销；gpui 按帧合并，无事件风暴。
                    if value_changed {
                        cx_state.notify();
                    }
                } else if has_preview {
                    if is_hovered {
                        let value = normalized_value(ev.position, bounds);
                        let ratio_diff = state.hover_ratio.map_or(1.0, |old| (old - value).abs());
                        if ratio_diff > 0.001
                            && now.duration_since(state.last_hover_emit)
                                >= Duration::from_millis(20)
                        {
                            state.hover_ratio = Some(value);
                            state.last_hover_emit = now;
                            hover_changed = true;
                        }
                    } else if state.hover_ratio.is_some() {
                        state.hover_ratio = None;
                        hover_changed = true;
                    }
                }

                if hover_changed {
                    cx_state.notify();
                }

                emit_val
            });

            if let Some(value) = emit {
                (func_move.borrow_mut())(value, window, cx);
            }
        });

        let drag_state_up = drag_entity;
        let func_release = func.clone();
        let flush_on_release = change_interval.is_some();
        let hitbox_up = hitbox.clone();

        window.on_mouse_event(move |ev: &MouseUpEvent, phase, window, cx| {
            if phase != gpui::DispatchPhase::Bubble {
                return;
            }
            if ev.button != MouseButton::Left {
                return;
            }
            let flushed = drag_state_up.update(cx, |state, cx_state| {
                if !state.dragging {
                    return None;
                }
                let now = Instant::now();
                state.released_at = Some(now);
                state.dragging = false;
                if !hitbox_up.is_hovered(window) {
                    state.hover_ratio = None;
                }
                cx_state.notify();
                // 松手补尾（闸内去重）：间隔内被合并掉的最后一次移动要发出去；
                // 尾值与上次发射相同则不补
                state
                    .push_gate
                    .flush(now, &state.drag_value)
                    .then_some(state.drag_value)
            });

            if flush_on_release && let Some(value) = flushed {
                (func_release.borrow_mut())(value, window, cx);
            }
        });
    }
}

pub fn slider() -> Slider {
    Slider {
        id: None,
        style: StyleRefinement::default(),
        value: 0.0,
        on_change: None,
        on_double_click: None,
        change_interval: None,
        preview_formatter: None,
    }
}
