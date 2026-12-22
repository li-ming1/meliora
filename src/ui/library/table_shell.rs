use cntp_i18n::tr;
use gpui::{prelude::FluentBuilder, *};
use meliora_settings::SettingsGlobal;

use crate::ui::{
    components::{
        button::{ButtonIntent, button},
        icons::{DISC, FOLDER_SEARCH, MUSIC, SETTINGS, USERS, icon},
        table::{
            OnSelectHandler, Table, TableEvent,
            table_data::{Column, TableData, capped_table_width},
        },
    },
    design::{ICON_MD, ICON_XL, SPACE_LG, SPACE_XL},
    library::{table_view_header::TableViewHeader, view_header::view_header},
    models::Models,
    navigation::ViewSwitchMessage,
    settings::{SettingsSectionKind, open_settings_window_with_section},
    theme::Theme,
};

/// 首次使用时从空白库页直接进入现有的扫描目录设置。查询中或目录暂时离线时保留原视图。
pub(super) fn library_setup(title: impl Into<SharedString>, cx: &App) -> AnyElement {
    empty_library_page(
        title,
        FOLDER_SEARCH,
        tr!("SCANNING_NO_FOLDERS"),
        button()
            .intent(ButtonIntent::Primary)
            .child(icon(SETTINGS).size(ICON_MD))
            .child(tr!("SETTINGS"))
            .id("open-library-settings")
            .on_click(|_, _, cx| {
                open_settings_window_with_section(cx, SettingsSectionKind::Library);
            }),
        cx,
    )
}

fn empty_library_page(
    title: impl Into<SharedString>,
    symbol: &'static str,
    message: impl IntoElement,
    action: impl IntoElement,
    cx: &App,
) -> AnyElement {
    let theme = cx.global::<Theme>();
    div()
        .size_full()
        .flex()
        .flex_col()
        .child(view_header(title))
        .child(
            div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .p(SPACE_XL)
                .gap(SPACE_LG)
                .child(
                    div()
                        .size(px(64.0))
                        .rounded_full()
                        .bg(theme.background_secondary)
                        .border_1()
                        .border_color(theme.border_color)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(icon(symbol).size(ICON_XL).text_color(theme.text_secondary)),
                )
                .child(div().text_color(theme.text).child(message))
                .child(action),
        )
        .into_any_element()
}

/// 三个顶层库表格（专辑 / 艺术家 / 曲目）共享的骨架。持有表格实体及其视图模式头部，
/// 恢复初始滚动偏移，接上扫描完成的刷新，并渲染标准的全宽/最大宽度页面列。
pub struct TableShell<T, C>
where
    T: TableData<C> + 'static,
    C: Column + 'static,
{
    table: Entity<Table<T, C>>,
    header: Entity<TableViewHeader<T, C>>,
}

impl<T, C> TableShell<T, C>
where
    T: TableData<C> + 'static,
    C: Column + 'static,
{
    pub fn new(
        cx: &mut App,
        on_open_row: OnSelectHandler<T, C>,
        context_menu_context: T::ContextMenuContext,
        initial_scroll_offset: Option<f32>,
    ) -> Entity<Self> {
        cx.new(|cx| {
            let table_settings = cx.global::<Models>().table_settings.clone();
            let initial_settings = table_settings
                .read(cx)
                .get(Table::<T, C>::get_table_key())
                .cloned();

            let table = Table::new(
                cx,
                Some(on_open_row),
                context_menu_context,
                initial_scroll_offset,
                initial_settings.as_ref(),
            );

            Self::observe_refresh(cx, table.clone());
            cx.observe(&table, |_, _, cx| cx.notify()).detach();
            // 初次扫描时空表和曲目可用性快照可能以任意顺序到达。
            let tracks = cx.global::<Models>().available_tracks.clone();
            cx.observe(&tracks, |_, _, cx| cx.notify()).detach();
            let settings = cx.global::<SettingsGlobal>().model.clone();
            cx.observe(&settings, |_, _, cx| cx.notify()).detach();

            Self {
                header: TableViewHeader::new(cx, table.clone()),
                table,
            }
        })
    }

    /// 三张顶层表只在扫描完成且有变更、或初始可用性快照就绪时刷新。
    fn observe_refresh(cx: &mut Context<Self>, table: Entity<Table<T, C>>) {
        let state = cx.global::<Models>().scan_state.clone();
        let table_for_availability = table.clone();
        cx.observe(&state, move |_, e, cx| {
            // 只在扫描完成时刷新：TableEvent::NewRows 走 `Table::reload_rows`，
            // 它带代际守卫地在运行时上派生重查询（UI 线程只换行 Arc；见
            // `table rows loaded` 的 elapsed_ms 日志）。*进度*上刷新仍然保持禁用：
            // 扫描中途行集频繁变动，每次换 Arc 都会清空所有缓存的行视图。
            // ScanProgress 仍通过它自己的订阅者喂进度 UI。
            let should_refresh = e.read(cx).is_complete_with_changes();
            if should_refresh {
                table.update(cx, |_, cx| cx.emit(TableEvent::NewRows));
            }
        })
        .detach();

        // 在可用性快照落地（启动）之前构建的行会报「不可用」；等最后一份到达时
        // 精确刷新一次。之后的落地都与上面那次扫描完成刷新重合。
        let album_snapshot = cx.global::<Models>().available_albums.clone();
        let artist_snapshot = cx.global::<Models>().available_artists.clone();
        let announced = std::rc::Rc::new(std::cell::Cell::new(false));
        for slot in [album_snapshot.clone(), artist_snapshot.clone()] {
            let announced = announced.clone();
            let album_snapshot = album_snapshot.clone();
            let artist_snapshot = artist_snapshot.clone();
            let table = table_for_availability.clone();
            cx.observe(&slot, move |_, _, cx| {
                if announced.get()
                    || album_snapshot.read(cx).is_none()
                    || artist_snapshot.read(cx).is_none()
                {
                    return;
                }
                announced.set(true);
                table.update(cx, |table, cx| table.invalidate_row_views(cx));
            })
            .detach();
        }
    }

    fn empty_page(&self, cx: &App) -> Option<AnyElement> {
        if !self.table.read(cx).get_items()?.is_empty() {
            return None;
        }
        if cx
            .global::<SettingsGlobal>()
            .model
            .read(cx)
            .scanning
            .paths
            .is_empty()
        {
            return Some(library_setup(T::get_table_name(), cx));
        }

        let models = cx.global::<Models>();
        if models.available_tracks.read(cx).as_ref()?.is_empty() {
            return None;
        }
        let (symbol, message) = match T::get_table_key() {
            "albums" => (DISC, tr!("LIBRARY_NO_ALBUMS", "No album information found")),
            "artists" => (
                USERS,
                tr!("LIBRARY_NO_ARTISTS", "No artist information found"),
            ),
            _ => return None,
        };
        let navigation = models.switcher_model.clone();
        Some(empty_library_page(
            T::get_table_name(),
            symbol,
            message,
            button()
                .intent(ButtonIntent::Primary)
                .child(
                    icon(MUSIC)
                        .size(ICON_MD)
                        .text_color(cx.global::<Theme>().button_primary_text),
                )
                .child(tr!("LIBRARY_VIEW_TRACKS", "View tracks"))
                .id("view-library-tracks")
                .on_click(move |_, _, cx| {
                    navigation.update(cx, |_, cx| cx.emit(ViewSwitchMessage::Tracks));
                }),
            cx,
        ))
    }

    pub fn get_scroll_offset(&self, cx: &App) -> f32 {
        self.table.read(cx).get_scroll_offset(cx)
    }

    /// 被包装的表格实体。曲目表视图需要它在构造完成后立刻给自己的自引用队列构建器
    /// 递一个弱句柄。
    pub fn table(&self) -> &Entity<Table<T, C>> {
        &self.table
    }
}

impl<T, C> Render for TableShell<T, C>
where
    T: TableData<C> + 'static,
    C: Column + 'static,
{
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let full_width = crate::ui::util::full_width_enabled(cx);

        let page = div()
            .flex()
            .flex_col()
            .w_full()
            .h_full()
            .when(!full_width, capped_table_width);
        if let Some(empty_page) = self.empty_page(cx) {
            return page.child(empty_page);
        }
        page.child(self.header.clone()).child(self.table.clone())
    }
}
