use std::sync::Arc;

use crate::design::SPACE_SM;
use gpui::{prelude::FluentBuilder, *};

use super::{
    OnSelectHandler,
    table_data::{
        Column, GridContext, TableData, TableDragData, apply_row_selection, with_drag_handlers,
        wrap_with_context_menu,
    },
};
use crate::{
    components::{
        icons::{DISC, icon},
        managed_image::{ManagedImageKey, managed_image},
    },
    theme::Theme,
};

#[derive(Clone)]
pub struct GridItem<T, C>
where
    T: TableData<C> + 'static,
    C: Column + 'static,
{
    context_menu_context: T::ContextMenuContext,
    grid_context: GridContext,
    row: Arc<T>,
    id: ElementId,
    image_key: Option<ManagedImageKey>,
    primary_text: SharedString,
    secondary_text: Option<SharedString>,
    on_select: Option<OnSelectHandler<T, C>>,
    is_available: bool,
    /// 预先构建一次；`on_drag` 每帧按值取走载荷，所以 render 里克隆这份而不是重跑
    /// `get_drag_data`。
    drag_data: Option<TableDragData>,
}

impl<T, C> GridItem<T, C>
where
    T: TableData<C> + 'static,
    C: Column + 'static,
{
    pub fn new(
        cx: &mut App,
        id: T::Identifier,
        on_select: Option<OnSelectHandler<T, C>>,
        context_menu_context: T::ContextMenuContext,
        context: GridContext,
    ) -> Option<Entity<Self>> {
        let row = T::get_row(cx, id).ok().flatten()?;

        let element_id = row.get_element_id().into();
        let image_key = row.get_full_image_key();
        let is_available = row.is_available(cx);
        let drag_data = row.get_drag_data();
        let grid_content = row.get_grid_content_for(cx, context);
        let (primary_text, secondary_text) = grid_content.unwrap_or(("".into(), None));

        Some(cx.new(|_| Self {
            context_menu_context,
            grid_context: context,
            row,
            id: element_id,
            image_key,
            primary_text,
            secondary_text,
            on_select,
            is_available,
            drag_data,
        }))
    }
}

impl<T, C> Render for GridItem<T, C>
where
    T: TableData<C> + 'static,
    C: Column + 'static,
{
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _render = meliora_core::render_tally::tally_render(
            meliora_core::render_tally::RenderedView::GridItem,
        );
        let is_available = self.is_available;
        // 共享行变体：菜单构建器只持有一份 `Arc` 引用计数，只在菜单打开时才深拷贝整行，
        // 不是每帧
        let context_menu = T::get_context_menu_shared(
            &self.row,
            window,
            cx,
            &self.context_menu_context,
            self.grid_context,
            is_available,
        );
        let theme = cx.global::<Theme>();

        let drag_data = if is_available {
            self.drag_data.clone()
        } else {
            None
        };

        let container = div()
            .w_full()
            .h_full()
            .flex()
            .flex_col()
            .p(SPACE_SM)
            .rounded_lg()
            .id(self.id.clone());

        let mut container = apply_row_selection(
            container,
            self.on_select.clone(),
            Some(self.row.clone()),
            is_available,
            theme,
        );

        container = with_drag_handlers(container, drag_data);

        let mut img_container = div()
            .w_full()
            .flex_1()
            .rounded(px(theme.radius_md))
            .shadow_md()
            .border_1()
            .border_color(theme.border_color)
            .bg(theme.album_art_background)
            .overflow_hidden();

        if let Some(image) = self.image_key.clone() {
            img_container = img_container.child(
                managed_image((self.id.clone(), "grid_image"), image)
                    .thumb_max(256)
                    .w_full()
                    .h_full()
                    .aspect_square()
                    .rounded(px(theme.radius_md))
                    .object_fit(ObjectFit::Fill),
            );
        } else {
            // 无封面或占位态：优雅的黑胶唱片浮雕与同心环光晕
            img_container = img_container.child(
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(Rgba::new(0.08, 0.09, 0.12, 1.0))
                    .child(
                        div()
                            .size(px(72.0))
                            .rounded_full()
                            .border_1()
                            .border_color(Rgba::new(1.0, 1.0, 1.0, 0.08))
                            .bg(Rgba::new(1.0, 1.0, 1.0, 0.03))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                icon(DISC)
                                    .size(px(32.0))
                                    .text_color(Rgba::new(1.0, 1.0, 1.0, 0.22)),
                            ),
                    ),
            );
        }

        let content = container
            .child(img_container)
            .child(
                div()
                    .mt(px(9.0))
                    .w_full()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.text)
                    .text_ellipsis()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(self.primary_text.clone()),
            )
            .when_some(self.secondary_text.clone(), |this, secondary| {
                this.child(
                    gpui::div()
                        .mt(px(2.0))
                        .w_full()
                        .text_xs()
                        .text_color(theme.text_secondary)
                        .text_ellipsis()
                        .overflow_hidden()
                        .child(secondary),
                )
            });

        // 网格瓦片把 context 元素与 overlay 包装一起拉伸到整个单元格
        wrap_with_context_menu(self.id.clone(), content, context_menu, true)
    }
}
