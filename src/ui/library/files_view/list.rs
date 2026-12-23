//! 文件浏览的虚拟列表和行缓存。目录、选区、异步加载归 FileBrowser 所有。
use std::{
    path::PathBuf,
    sync::{Arc, Weak},
};

use cntp_i18n::tr;
use gpui::*;
use meliora_settings::SettingsGlobal;
use rustc_hash::FxHashMap;

use super::{
    FileBrowser, FlatRow,
    file_row::{FileRowItem, ROW_HEIGHT},
};
use crate::ui::{
    components::{
        icons::{MINIMIZE, REFRESH},
        nav_button::nav_button,
        table::is_uniform_list_template,
        tooltip::build_tooltip,
    },
    design::SPACE_XS,
    library::{table_shell::library_setup, view_header::view_header},
    util::{create_or_retrieve_view, prune_views},
};

pub(in crate::ui::library) struct FilesView {
    browser: Entity<FileBrowser>,
    rendered_rows: Weak<Vec<FlatRow>>,
    row_views: Entity<FxHashMap<usize, Entity<FileRowItem>>>,
    render_counter: Entity<usize>,
}

impl FilesView {
    pub(in crate::ui::library) fn new(
        cx: &mut App,
        restore_expanded: Vec<PathBuf>,
        initial_scroll: Option<f32>,
    ) -> Entity<Self> {
        let roots = super::configured_root_paths(cx);
        let settings = cx.global::<SettingsGlobal>().model.clone();
        let browser = cx.new(|cx| {
            let mut previous = roots.clone();
            cx.observe(&settings, move |browser: &mut FileBrowser, settings, cx| {
                let paths = &settings.read(cx).scanning.paths;
                if previous
                    .iter()
                    .map(PathBuf::as_path)
                    .ne(paths.iter().map(|path| path.as_std_path()))
                {
                    previous = super::configured_root_paths(cx);
                    browser.refresh_all(cx);
                }
            })
            .detach();
            FileBrowser::new(roots, restore_expanded, initial_scroll)
        });
        cx.new(|cx| {
            cx.observe(&browser, |_, _, cx| cx.notify()).detach();
            Self {
                browser,
                rendered_rows: Weak::new(),
                row_views: cx.new(|_| FxHashMap::default()),
                render_counter: cx.new(|_| 0_usize),
            }
        })
    }

    pub(in crate::ui::library) fn scroll_state(&self, cx: &App) -> (Vec<PathBuf>, f32) {
        let browser = self.browser.read(cx);
        (browser.expanded_paths(), browser.get_scroll_offset())
    }
}

impl Render for FilesView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let flat = self.browser.update(cx, FileBrowser::prepare_rows);
        // 行以索引缓存。目录重排后索引失效，单独改选区则继续复用原行。
        // 弱引用只标识快照，旧目录树可以立即释放。
        let rows = Arc::downgrade(&flat);
        if !self.rendered_rows.ptr_eq(&rows) {
            self.row_views.update(cx, |views, _| views.clear());
            self.render_counter.update(cx, |counter, _| *counter = 0);
            self.rendered_rows = rows;
        }
        if flat.is_empty()
            && cx
                .global::<SettingsGlobal>()
                .model
                .read(cx)
                .scanning
                .paths
                .is_empty()
        {
            return library_setup(tr!("FILES"), cx);
        }
        let row_views = self.row_views.clone();
        let render_counter = self.render_counter.clone();
        let scroll_handle = self.browser.read(cx).scroll_handle.clone();
        let browser = self.browser.clone();

        let collapse_entity = self.browser.clone();
        let refresh_entity = self.browser.clone();

        let header = view_header(tr!("FILES")).right(
            div()
                .flex()
                .items_center()
                .gap(SPACE_XS)
                .child(
                    nav_button("files-collapse-all", MINIMIZE)
                        .tooltip(build_tooltip(tr!("FILES_COLLAPSE_ALL", "Collapse all")))
                        .on_click(move |_, _, cx| {
                            collapse_entity.update(cx, |view, cx| view.collapse_all(cx));
                        }),
                )
                .child(
                    nav_button("files-refresh", REFRESH)
                        .tooltip(build_tooltip(tr!("FILES_REFRESH", "Refresh")))
                        .on_click(move |_, _, cx| {
                            refresh_entity.update(cx, |view, cx| view.refresh_all(cx));
                        }),
                ),
        );

        div()
            .flex()
            .flex_col()
            .h_full()
            .w_full()
            .child(header)
            .child(
                uniform_list(
                    "files-view",
                    flat.len(),
                    move |range: std::ops::Range<usize>, _window, cx| {
                        // 每次窗口重建只做一次 prune（与 `ui/components/table.rs` 的
                        // `render` 同一修法）：逐行
                        // 调用是 O(可见行数×缓存键数) 的键迭代，且每次调用各自分配
                        // `to_remove` Vec。`0..1` 是 uniform_list 的模板测量渲染，
                        // 不是可见窗口；按它 prune 只会把 center 钉在 0。
                        if !is_uniform_list_template(&range) {
                            let center = range.start + (range.end - range.start) / 2;
                            prune_views(&row_views, &render_counter, center, cx);
                        }

                        range
                            .map(|idx| {
                                let row = flat[idx].clone();
                                let fv = browser.clone();

                                div()
                                    .h(px(ROW_HEIGHT))
                                    .w_full()
                                    .child(create_or_retrieve_view(
                                        &row_views,
                                        idx,
                                        move |cx| FileRowItem::new(cx, row, fv),
                                        cx,
                                    ))
                                    .into_any_element()
                            })
                            .collect()
                    },
                )
                .h_full()
                .w_full()
                .track_scroll(&scroll_handle),
            )
            .into_any_element()
    }
}
