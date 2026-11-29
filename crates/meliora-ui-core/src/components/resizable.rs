use std::{cell::RefCell, rc::Rc};

use gpui::*;
use smallvec::SmallVec;

use crate::theme::Theme;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ResizeEdge {
    Left,
    Right,
    Top,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum SizeMode {
    #[default]
    Pixels,
    Percent,
}

const HANDLE_SIZE: Pixels = px(6.0);
/// 构建器默认值：停靠面板的可用边界。
const DEFAULT_MIN_SIZE: Pixels = px(150.0);
const DEFAULT_MAX_SIZE: Pixels = px(500.0);
const DEFAULT_START_SIZE: Pixels = px(225.0);

pub struct Resizable {
    id: ElementId,
    style: StyleRefinement,
    children: SmallVec<[AnyElement; 2]>,
    size: Entity<Pixels>,
    edge: ResizeEdge,
    min_size: Pixels,
    max_size: Pixels,
    default_size: Pixels,
    border_width: Pixels,
    size_mode: SizeMode,
}

impl Resizable {
    pub fn new(id: impl Into<ElementId>, size: Entity<Pixels>, edge: ResizeEdge) -> Self {
        Self {
            id: id.into(),
            style: StyleRefinement::default(),
            children: SmallVec::new(),
            size,
            edge,
            min_size: DEFAULT_MIN_SIZE,
            max_size: DEFAULT_MAX_SIZE,
            default_size: DEFAULT_START_SIZE,
            border_width: px(1.0),
            size_mode: SizeMode::default(),
        }
    }

    pub fn min_size(mut self, min: Pixels) -> Self {
        self.min_size = min;
        self
    }

    pub fn max_size(mut self, max: Pixels) -> Self {
        self.max_size = max;
        self
    }

    pub fn default_size(mut self, default: Pixels) -> Self {
        self.default_size = default;
        self
    }

    pub fn border_width(mut self, width: Pixels) -> Self {
        self.border_width = width;
        self
    }

    /// 切换到百分比模式：`min_size` / `max_size` / `default_size` 三值在此模式下
    /// 语义变为 **0.0..1.0 的容器占比**（`Pixels` 类型承载分数），而结构体默认
    /// 值（150/500/225 px）是像素模式的——切换后三个 setter **必须全部改传分数**
    /// （唯一调用点 library.rs 双栏分割传 0.10/0.80/DEFAULT_SPLIT_FRACTION），
    /// 沿用任一像素默认都会得到 150 倍容器宽的钳位。
    pub fn percent_mode(mut self) -> Self {
        self.size_mode = SizeMode::Percent;
        self
    }

    fn is_horizontal(&self) -> bool {
        matches!(self.edge, ResizeEdge::Left | ResizeEdge::Right)
    }
}

impl Styled for Resizable {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl ParentElement for Resizable {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl IntoElement for Resizable {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

struct ResizeState {
    is_dragging: bool,
    start_position: Pixels,
    start_size: Pixels,
    container_size: Pixels,
}

impl Default for ResizeState {
    fn default() -> Self {
        Self {
            is_dragging: false,
            start_position: Pixels::default(),
            start_size: Pixels::default(),
            // 1.0 是为了在首次绘制记录到真实容器尺寸之前，避免百分比模式算术里出现零除数。
            container_size: px(1.0),
        }
    }
}

impl Element for Resizable {
    type RequestLayoutState = ();
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.refine(&self.style);

        let size = *self.size.read(cx);
        match self.size_mode {
            SizeMode::Pixels => {
                if self.is_horizontal() {
                    style.size.width = size.into();
                } else {
                    style.size.height = size.into();
                }
            }
            SizeMode::Percent => {
                let frac = f32::from(size);
                if self.is_horizontal() {
                    style.size.width = relative(frac).into();
                } else {
                    style.size.height = relative(frac).into();
                }
            }
        }
        style.flex_shrink = 0.0;
        style.display = Display::Flex;
        style.flex_direction = FlexDirection::Column;

        let child_layout_ids: SmallVec<[LayoutId; 2]> = self
            .children
            .iter_mut()
            .map(|child| child.request_layout(window, cx))
            .collect();

        let layout_id = window.request_layout(style, child_layout_ids, cx);
        (layout_id, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        for child in &mut self.children {
            child.prepaint(window, cx);
        }

        window.insert_hitbox(
            edge_strip_bounds(bounds, self.edge, HANDLE_SIZE),
            HitboxBehavior::Normal,
        )
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        handle_hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let border_color = cx.global::<Theme>().border_color;

        for child in &mut self.children {
            child.paint(window, cx);
        }

        let cursor_style = if self.is_horizontal() {
            CursorStyle::ResizeLeftRight
        } else {
            CursorStyle::ResizeUpDown
        };
        window.set_cursor_style(cursor_style, handle_hitbox);

        let size_entity = self.size.clone();
        let min_size = self.min_size;
        let max_size = self.max_size;
        let default_size = self.default_size;
        let edge = self.edge;
        let size_mode = self.size_mode;

        // 用真实渲染边界与当前比例预先算出百分比模式所需的 container_size。
        let container_size_for_paint = if size_mode == SizeMode::Percent {
            let frac = f32::from(*self.size.read(cx));
            let elem_size = if self.is_horizontal() {
                bounds.size.width
            } else {
                bounds.size.height
            };
            Some(if frac > 0.0 {
                px(f32::from(elem_size) / frac)
            } else {
                px(1.0)
            })
        } else {
            None
        };

        window.with_optional_element_state(
            id,
            move |state: Option<Option<Rc<RefCell<ResizeState>>>>, cx| {
                let state = state
                    .flatten()
                    .unwrap_or_else(|| Rc::new(RefCell::new(ResizeState::default())));

                if let Some(cs) = container_size_for_paint {
                    state.borrow_mut().container_size = cs;
                }

                let is_dragging = state.borrow().is_dragging;
                let line_width = if is_dragging {
                    self.border_width * 2.0
                } else {
                    self.border_width
                };
                let line_bounds = edge_strip_bounds(bounds, edge, line_width);
                cx.paint_quad(quad(
                    line_bounds,
                    Corners::default(),
                    border_color,
                    Edges::default(),
                    transparent_black(),
                    BorderStyle::Solid,
                ));

                let state_down = state.clone();
                let size_entity_down = size_entity.clone();
                cx.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                    if phase != gpui::DispatchPhase::Bubble {
                        return;
                    }
                    if ev.button != MouseButton::Left {
                        return;
                    }

                    if !edge_strip_bounds(bounds, edge, HANDLE_SIZE).contains(&ev.position) {
                        return;
                    }

                    window.prevent_default();
                    cx.stop_propagation();

                    if ev.click_count == 2 {
                        size_entity_down.update(cx, |size, cx| {
                            *size = default_size;
                            cx.notify();
                        });
                        window.refresh();
                        return;
                    }

                    let mut drag_state = state_down.borrow_mut();
                    drag_state.is_dragging = true;
                    drag_state.start_position = axis_position(edge, ev.position);
                    drag_state.start_size = *size_entity_down.read(cx);
                });

                let state_move = state.clone();
                let size_entity_move = size_entity.clone();
                cx.on_mouse_event(move |ev: &MouseMoveEvent, phase, _window, cx| {
                    if phase != gpui::DispatchPhase::Bubble {
                        return;
                    }
                    let drag_state = state_move.borrow();
                    if !drag_state.is_dragging {
                        return;
                    }
                    // 在窗口外松手时收不到 MouseUp：左键已抬起的移动事件就是
                    // 缺失的释放信号，先清拖拽闩，否则不按键移动鼠标仍继续改宽
                    if ev.pressed_button != Some(MouseButton::Left) {
                        drop(drag_state);
                        state_move.borrow_mut().is_dragging = false;
                        return;
                    }

                    // 左/上边缘要反转指针位移：在那里指针向外移动时面板是增大的。
                    let delta = axis_position(edge, ev.position) - drag_state.start_position;
                    let signed_delta = match edge {
                        ResizeEdge::Right => delta,
                        ResizeEdge::Left | ResizeEdge::Top => -delta,
                    };
                    let new_size = match size_mode {
                        SizeMode::Pixels => drag_state.start_size + signed_delta,
                        SizeMode::Percent => {
                            let container = f32::from(drag_state.container_size);
                            drag_state.start_size + px(f32::from(signed_delta) / container)
                        }
                    };
                    let clamped_size = new_size.clamp(min_size, max_size);

                    drop(drag_state);

                    // 只在真的变化时 update+notify：指针没动、或位移被钳位吞掉时，否则每次鼠标
                    // 移动都要付一次 entity 通知与整窗重绘。
                    if clamped_size == *size_entity_move.read(cx) {
                        return;
                    }

                    size_entity_move.update(cx, |size, cx| {
                        *size = clamped_size;
                        cx.notify();
                    });

                    // 上面的 notify 已经排定了这一帧；这里再来一次全局刷新会按鼠标移动频率
                    // 绕过所有视图缓存
                });

                let state_up = state.clone();
                cx.on_mouse_event(move |ev: &MouseUpEvent, phase, _, _| {
                    if phase != gpui::DispatchPhase::Bubble {
                        return;
                    }
                    if ev.button != MouseButton::Left {
                        return;
                    }

                    state_up.borrow_mut().is_dragging = false;
                });

                ((), Some(state))
            },
        );
    }
}

fn axis_position(edge: ResizeEdge, position: Point<Pixels>) -> Pixels {
    match edge {
        ResizeEdge::Left | ResizeEdge::Right => position.x,
        ResizeEdge::Top => position.y,
    }
}

/// 沿 `bounds` 的 `edge` 剥出一条给定厚度、贴合对应边缘的条带。同时用于抓取把手的命中区与
/// 绘制出来的分隔线。
fn edge_strip_bounds(
    bounds: Bounds<Pixels>,
    edge: ResizeEdge,
    thickness: Pixels,
) -> Bounds<Pixels> {
    match edge {
        ResizeEdge::Left => Bounds {
            origin: bounds.origin,
            size: Size {
                width: thickness,
                height: bounds.size.height,
            },
        },
        ResizeEdge::Right => Bounds {
            origin: Point {
                x: bounds.origin.x + bounds.size.width - thickness,
                y: bounds.origin.y,
            },
            size: Size {
                width: thickness,
                height: bounds.size.height,
            },
        },
        ResizeEdge::Top => Bounds {
            origin: bounds.origin,
            size: Size {
                width: bounds.size.width,
                height: thickness,
            },
        },
    }
}

pub fn resizable(id: impl Into<ElementId>, size: Entity<Pixels>, edge: ResizeEdge) -> Resizable {
    Resizable::new(id, size, edge)
}
