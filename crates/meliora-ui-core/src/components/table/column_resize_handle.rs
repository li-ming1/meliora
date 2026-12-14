use std::{cell::RefCell, rc::Rc, sync::Arc};

use gpui::*;
use indexmap::IndexMap;
use rustc_hash::FxBuildHasher;

use super::table_data::{
    COLUMN_MIN_WIDTH, COLUMN_RESIZE_HANDLE_WIDTH, Column, DEFAULT_COLUMN_WIDTH, TABLE_HEADER_GROUP,
    TABLE_HEADER_HEIGHT,
};
use crate::theme::Theme;

#[derive(Default)]
struct ResizeState {
    is_dragging: bool,
    start_x: Pixels,
    start_width: f32,
    last_width: f32,
}

pub struct ColumnResizeHandle<C>
where
    C: Column + 'static,
{
    id: ElementId,
    column_index: usize,
    columns: Entity<Arc<IndexMap<C, f32, FxBuildHasher>>>,
    default_width: f32,
    /// 拖拽结束（MouseUp）与双击复位后回调，持久化最终列宽
    persist: Rc<dyn Fn(&mut App)>,
}

impl<C> ColumnResizeHandle<C>
where
    C: Column + 'static,
{
    pub fn new(
        column_index: usize,
        columns: Entity<Arc<IndexMap<C, f32, FxBuildHasher>>>,
        default_width: f32,
        persist: Rc<dyn Fn(&mut App)>,
    ) -> Self {
        Self {
            // 复合 (名称, 索引) id：零每帧分配。本把手在每一帧表格渲染时按每个可 resize 列
            // 各建一次（见 `Table::render` 的表头循环），所以这里用 `format!` 做 id
            // 会按列贡献一次每帧字符串分配。
            id: ElementId::named_usize("column-resize-handle", column_index),
            column_index,
            columns,
            default_width,
            persist,
        }
    }
}

impl<C> IntoElement for ColumnResizeHandle<C>
where
    C: Column + 'static,
{
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl<C> Element for ColumnResizeHandle<C>
where
    C: Column + 'static,
{
    type RequestLayoutState = AnyElement;
    type PrepaintState = ();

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
        let border_color = cx.global::<Theme>().border_color;

        let mut element = div()
            .id(self.id.clone())
            .w(px(COLUMN_RESIZE_HANDLE_WIDTH))
            .h(px(TABLE_HEADER_HEIGHT))
            .flex_shrink_0()
            .cursor_col_resize()
            .ml(px(-COLUMN_RESIZE_HANDLE_WIDTH / 2.0))
            .mr(px(-COLUMN_RESIZE_HANDLE_WIDTH / 2.0))
            .flex()
            .justify_center()
            .child(
                div()
                    .w(px(1.0))
                    .h_full()
                    .bg(border_color)
                    .invisible()
                    .group_hover(SharedString::from(TABLE_HEADER_GROUP), |this| {
                        this.visible()
                    }),
            )
            .into_any_element();

        let layout_id = element.request_layout(window, cx);
        (layout_id, element)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        element: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        element.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        element: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        element.paint(window, cx);

        let columns_entity = self.columns.clone();
        let column_index = self.column_index;
        let default_width = self.default_width;
        let persist = self.persist.clone();

        window.with_optional_element_state(
            id,
            move |state: Option<Option<Rc<RefCell<ResizeState>>>>, cx| {
                let state = state
                    .flatten()
                    .unwrap_or_else(|| Rc::new(RefCell::new(ResizeState::default())));

                // 按下即开始拖动
                let state_down = state.clone();
                let columns_down = columns_entity.clone();
                let persist_down = persist.clone();
                cx.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                    if phase != gpui::DispatchPhase::Bubble {
                        return;
                    }
                    if ev.button != MouseButton::Left {
                        return;
                    }

                    if !bounds.contains(&ev.position) {
                        return;
                    }

                    window.prevent_default();
                    cx.stop_propagation();

                    if ev.click_count == 2 {
                        // 双击复位为默认宽度
                        columns_down.update(cx, |columns, cx| {
                            // 应当很廉价
                            let mut new_columns = (**columns).clone();
                            if let Some((_, width)) = new_columns.get_index_mut(column_index) {
                                *width = default_width;
                            }
                            *columns = Arc::new(new_columns);
                            cx.notify();
                        });
                        window.refresh();
                        // 复位后的宽度在此持久化（宽度变化不再经过 columns 观察者）
                        persist_down(cx);
                        return;
                    }

                    let current_width = columns_down
                        .read(cx)
                        .get_index(column_index)
                        .map(|(_, w)| *w)
                        .unwrap_or(DEFAULT_COLUMN_WIDTH);

                    let mut state = state_down.borrow_mut();
                    state.is_dragging = true;
                    state.start_x = ev.position.x;
                    state.start_width = current_width;
                    state.last_width = current_width;
                });

                // 拖动时改宽度
                let state_move = state.clone();
                let columns_move = columns_entity.clone();
                let persist_move = persist.clone();
                cx.on_mouse_event(move |ev: &MouseMoveEvent, phase, _window, cx| {
                    if phase != gpui::DispatchPhase::Bubble {
                        return;
                    }
                    let state_ref = state_move.borrow();
                    if !state_ref.is_dragging {
                        return;
                    }
                    // 防御粘滞拖拽：在窗口外松手收不到 MouseUp，此后不按键的
                    // 移动仍会持续改列宽。`pressed_button` 如实报告当前键态，
                    // 据此结束拖拽并补一次持久化（与 resizable / slider 同款）。
                    if ev.pressed_button != Some(MouseButton::Left) {
                        drop(state_ref);
                        state_move.borrow_mut().is_dragging = false;
                        persist_move(cx);
                        return;
                    }

                    let delta_x: f32 = (ev.position.x - state_ref.start_x).into();
                    let new_width = (state_ref.start_width + delta_x).max(COLUMN_MIN_WIDTH);

                    // 真变化才 clone+notify：x 未变或向左过冲被 clamp 到最小
                    // 宽度后宽度恒定，每个鼠标事件重快照全部可见行并整表
                    // 重渲染纯属浪费
                    if new_width == state_ref.last_width {
                        return;
                    }

                    drop(state_ref);

                    state_move.borrow_mut().last_width = new_width;

                    columns_move.update(cx, |columns, cx| {
                        // 应当很廉价
                        let mut new_columns = (**columns).clone();
                        if let Some((_, width)) = new_columns.get_index_mut(column_index) {
                            *width = new_width;
                        }
                        *columns = Arc::new(new_columns);
                        cx.notify();
                    });

                    // 上面的 notify 已经排定了这一帧；这里再来一次全局刷新会按鼠标移动频率
                    // 绕过所有视图缓存
                });

                // 松开鼠标，结束拖动
                let state_up = state.clone();
                let persist_up = persist.clone();
                cx.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
                    if phase != gpui::DispatchPhase::Bubble {
                        return;
                    }
                    if ev.button != MouseButton::Left {
                        return;
                    }

                    let was_dragging = {
                        let mut state = state_up.borrow_mut();
                        std::mem::replace(&mut state.is_dragging, false)
                    };

                    // 拖拽结束才持久化最终列宽；非拖拽的普通点击在此原样返回
                    if was_dragging {
                        persist_up(cx);
                    }
                });

                ((), Some(state))
            },
        );
    }
}

pub fn column_resize_handle<C>(
    column_index: usize,
    columns: Entity<Arc<IndexMap<C, f32, FxBuildHasher>>>,
    default_width: f32,
    persist: Rc<dyn Fn(&mut App)>,
) -> ColumnResizeHandle<C>
where
    C: Column + 'static,
{
    ColumnResizeHandle::new(column_index, columns, default_width, persist)
}
