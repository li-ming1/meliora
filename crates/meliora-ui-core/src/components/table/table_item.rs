use std::sync::Arc;

use gpui::{prelude::FluentBuilder, *};
use indexmap::IndexMap;
use rustc_hash::FxBuildHasher;

use super::table_data::{
    Column, GridContext, MIN_COLUMN_WIDTH, OnSelectHandler, TABLE_IMAGE_COLUMN_WIDTH, TableData,
    TableDragData, apply_row_selection, with_drag_handlers, wrap_with_context_menu,
};
use crate::components::icons::{DISC, icon};
use crate::components::tooltip::title_with_tooltip;
use crate::design::{ICON_SM, SPACE_MD};
use crate::models::PlaybackInfo;
use crate::theme::Theme;

/// 每个行单元格的固定高度；与表头高度一致。也是外壳在缓存本行视图时传进来的外部高度
/// （缓存路径从不测量内容）。
pub const ROW_HEIGHT: f32 = 36.0;

#[derive(Clone)]
pub struct TableItem<T, C>
where
    T: TableData<C> + 'static,
    C: Column + 'static,
{
    context_menu_context: T::ContextMenuContext,
    data: Option<Vec<Option<SharedString>>>,
    columns: Arc<IndexMap<C, f32, FxBuildHasher>>,
    on_select: Option<OnSelectHandler<T, C>>,
    row: Option<Arc<T>>,
    id: Option<ElementId>,
    image_path: Option<SharedString>,
    is_available: bool,
    is_current: bool,
    /// 预先构建一次；`on_drag` 每帧按值取走载荷，所以 render 里克隆这份而不是重跑
    /// `get_drag_data`。
    drag_data: Option<TableDragData>,
}

impl<T, C> TableItem<T, C>
where
    T: TableData<C> + 'static,
    C: Column + 'static,
{
    pub fn new(
        cx: &mut App,
        id: T::Identifier,
        columns: &Entity<Arc<IndexMap<C, f32, FxBuildHasher>>>,
        on_select: Option<OnSelectHandler<T, C>>,
        context_menu_context: T::ContextMenuContext,
    ) -> Entity<Self> {
        let row = T::get_row(cx, id).ok().flatten();

        let id = row.as_ref().map(|row| row.get_element_id().into());

        let columns_read = columns.read(cx).clone();

        let data = row
            .clone()
            .map(|row| Self::snapshot_cells(&row, &columns_read, cx));

        let image_path = row.as_ref().and_then(|row| row.get_image_path());
        let is_available = row.as_ref().is_some_and(|row| row.is_available(cx));
        let drag_data = row.as_ref().and_then(|row| row.get_drag_data());
        cx.new(|cx| {
            let mut is_current = false;
            if let Some(path) = row.as_ref().and_then(|row| row.track_path()) {
                let current = cx.global::<PlaybackInfo>().current_track.clone();
                is_current = current
                    .read(cx)
                    .as_ref()
                    .is_some_and(|t| t.matches_path(path));
                // 行视图会缓存，切歌仅让旧行和新行重绘。停止事件将 current 置空。
                cx.observe(&current, |this: &mut Self, current, cx| {
                    let active = current.read(cx).as_ref().is_some_and(|t| {
                        this.row
                            .as_ref()
                            .and_then(|row| row.track_path())
                            .is_some_and(|path| t.matches_path(path))
                    });
                    if this.is_current != active {
                        this.is_current = active;
                        cx.notify();
                    }
                })
                .detach();
            }
            cx.observe(columns, |this: &mut TableItem<T, C>, m, cx| {
                // 列宽通知（拖拽）远多于结构变化；get_column 取值只依赖列
                // 身份，仅结构变化（hide/show/reorder）才重快照单元格，
                // 镜像 Table 侧观察者的 structural 判定
                let new = m.read(cx).clone();
                let structural = new.len() != this.columns.len()
                    || new.keys().zip(this.columns.keys()).any(|(a, b)| a != b);

                this.columns = new;

                if structural {
                    this.data = this
                        .row
                        .clone()
                        .map(|row| Self::snapshot_cells(&row, &this.columns, cx));
                }

                cx.notify();
            })
            .detach();

            Self {
                context_menu_context,
                data,
                image_path,
                columns: columns_read,
                on_select,
                id,
                row,
                is_available,
                is_current,
                drag_data,
            }
        })
    }

    /// 按列顺序快照 `row` 在可见列上的单元格值。列集变化时重算（见 `new` 里的观察者）。
    fn snapshot_cells(
        row: &Arc<T>,
        columns: &IndexMap<C, f32, FxBuildHasher>,
        cx: &mut App,
    ) -> Vec<Option<SharedString>> {
        columns
            .keys()
            .map(|column| row.get_column(cx, *column))
            .collect()
    }
}

impl<T, C> Render for TableItem<T, C>
where
    T: TableData<C> + 'static,
    C: Column + 'static,
{
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _render = meliora_core::render_tally::tally_render(
            meliora_core::render_tally::RenderedView::TableItem,
        );
        let row_data = self.row.clone();
        let is_available = self.is_available;
        let context_menu = self.row.as_ref().and_then(|row| {
            // 共享行变体：菜单构建器只持有一份 `Arc` 引用计数，只在菜单打开时才深拷贝整行，
            // 不是每帧
            T::get_context_menu_shared(
                row,
                window,
                cx,
                &self.context_menu_context,
                GridContext::Table,
                is_available,
            )
        });
        let theme = cx.global::<Theme>();
        let drag_data = if is_available {
            self.drag_data.clone()
        } else {
            None
        };

        let row = div()
            .w_full()
            .flex()
            .when(self.is_current, |row| row.bg(theme.queue_item_current))
            .id(self.id.clone().unwrap_or("bad".into()));

        let mut row =
            apply_row_selection(row, self.on_select.clone(), row_data, is_available, theme);

        row = with_drag_handlers(row, drag_data);

        if T::has_images() {
            row = row.child(
                div()
                    .w(px(TABLE_IMAGE_COLUMN_WIDTH))
                    .h(px(ROW_HEIGHT))
                    .text_sm()
                    .pl(px(11.0))
                    .when(self.is_current, |cell| {
                        cell.relative().child(
                            div()
                                .absolute()
                                .left_0()
                                .top_0()
                                .h_full()
                                .w(px(3.0))
                                .bg(theme.button_primary),
                        )
                    })
                    .flex_shrink_0()
                    .text_ellipsis()
                    .border_b_1()
                    .border_color(theme.border_color)
                    .flex()
                    .child(
                        div()
                            .m_auto()
                            .relative()
                            .w(px(22.0))
                            .h(px(22.0))
                            .rounded(px(theme.radius_sm))
                            .bg(theme.album_art_background)
                            // 扫描器写入不透明 RGB 缩略图，缺图时资产层返回透明占位图。
                            .child(
                                icon(DISC)
                                    .absolute()
                                    .top(px(4.0))
                                    .left(px(4.0))
                                    .size(ICON_SM)
                                    .text_color(theme.text_secondary),
                            )
                            .when_some(self.image_path.clone(), |div, image| {
                                div.child(
                                    img(image)
                                        .w(px(22.0))
                                        .h(px(22.0))
                                        .rounded(px(theme.radius_sm)),
                                )
                            }),
                    ),
            );
        }

        if let Some(data) = self.data.as_ref() {
            for (i, column_data) in data.iter().enumerate() {
                // 列可能在数据快照与本次渲染之间变少；跳过过期列，
                // 而不是让这一帧 panic
                let Some((column, width)) = self.columns.get_index(i) else {
                    continue;
                };
                row = row.child(
                    div()
                        // 流动列，与表头的 grow 权重一致
                        .flex_grow(width.max(1.0))
                        .flex_basis(px(0.0))
                        .min_w(px(MIN_COLUMN_WIDTH))
                        .h(px(ROW_HEIGHT))
                        .px(SPACE_MD)
                        .py(px(6.0))
                        .when(!T::has_images() && i == 0, |div| div.pl(px(17.0)))
                        .when(T::column_monospace(*column), |div| {
                            div.font_family("Roboto Mono")
                        })
                        .text_sm()
                        .overflow_hidden()
                        .text_ellipsis()
                        .border_b_1()
                        .border_color(theme.border_color)
                        .when_some(column_data.as_ref(), |div, string| {
                            if column.ident() == "title" {
                                div.when(self.is_current, |cell| {
                                    cell.font_weight(FontWeight::SEMIBOLD)
                                })
                                .child(title_with_tooltip("table-title", string.clone()))
                            } else {
                                div.child(string.clone())
                            }
                        }),
                );
            }
        }

        // 表格行保持自身宽度：context 元素不带尺寸，overlay 包装是 w_full
        wrap_with_context_menu(
            self.id.clone().unwrap_or("bad-context".into()),
            row,
            context_menu,
            false,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use meliora_test_support::alloc_guard::count_allocations;

    #[core::prelude::v1::test]
    fn table_item_cell_borrow_avoids_unnecessary_option_allocation() {
        let sample_cells: Vec<Option<SharedString>> = (0..5)
            .map(|i| {
                if i % 2 == 0 {
                    Some(SharedString::from(format!("Cell {i}")))
                } else {
                    None
                }
            })
            .collect();

        // 验证对 Option<&SharedString> 的借用不会产生新的堆分配
        let (_, allocs) = count_allocations(|| {
            let mut total_len = 0usize;
            for _ in 0..100 {
                for cell in &sample_cells {
                    if let Some(s) = cell.as_ref() {
                        total_len += s.len();
                    }
                }
            }
            total_len
        });

        assert_eq!(allocs, 0, "单元格借用访问必须为 0 次堆分配");
    }
}
