//! 文件浏览状态：按“扫描根目录 + 子目录”层级浏览磁盘上的媒体文件，选中后可播放/入队。
//!
//! `list` 负责虚拟化（`set_scroll_top` 是唯一恢复滚动的入口）；选择模型
//! 在本实体（`toggle` / `toggle_selection` / `select_range` / `selection_contains`，多选批由
//! `selected_batch_items` 统一导出）——不要在行组件里各自算选区。目录内容由 `loader` 异步拉，
//! `cache` 按目录缓存条目；先改缓存失效语义再改渲染。
mod cache;
mod file_context_menu;
mod file_row;
pub(super) mod list;
mod loader;
mod model;
mod tree;

use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use gpui::*;
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use meliora_library::Pool;

use crate::ui::availability::{BATCH_ACTION_TICKET, available_paths};
use meliora_playback::interface::PlaybackInterface;
use meliora_settings::SettingsGlobal;

use loader::{collect_audio_recursive, load_dir_entries, queue_items_from_entries};
use model::{FlatRow, RawEntry, TrackRef};
use tree::{ChildState, FileNode, FileTree, collect_expanded_paths};

/// 一次右键菜单的选区快照。只有菜单和它的播放、入队、收藏动作持有这些数据。
type BatchItems = (Rc<Vec<(Arc<Path>, Option<TrackRef>)>>, Rc<Vec<i64>>);

/// 设置里当前配置的扫描根路径。
fn configured_root_paths(cx: &App) -> Vec<PathBuf> {
    cx.global::<SettingsGlobal>()
        .model
        .read(cx)
        .scanning
        .paths
        .iter()
        .map(|p| p.as_std_path().to_path_buf())
        .collect()
}

/// 滚动 uniform list，使其顶部落在列表起点下方 `top` 像素处
/// （滚动句柄把这个编码成负的 y 偏移）。
fn set_scroll_top(handle: &UniformListScrollHandle, top: f32) {
    handle.0.borrow().base_handle.set_offset(Point {
        x: px(0.0),
        y: px(-top),
    });
}

/// 当前浏览会话。行、菜单和列表都通过这个实体读写同一棵目录树和选区。
struct FileBrowser {
    tree: FileTree,
    flat: Arc<Vec<FlatRow>>,
    /// 在途目录加载：路径 → 加载令牌。令牌让「刷新后旧任务迟到落地」被丢弃
    /// ——只用集合判断的话，刷新清空集合、新展开又把同路径插回，旧任务落地时
    /// 仍能通过 contains，装上刷新前的条目并清掉新任务的标记。
    pending: FxHashMap<PathBuf, u64>,
    /// [`FileBrowser::pending`] 的单调令牌源。
    load_token: u64,
    selected: FxHashSet<PathBuf>,
    anchor: Option<PathBuf>,
    scroll_handle: UniformListScrollHandle,
    loaded_dirs: VecDeque<PathBuf>,
    dir_child_counts: FxHashMap<PathBuf, usize>,
    cached_node_count: usize,
    restore_expanded: FxHashSet<PathBuf>,
    pending_scroll: Option<f32>,
}

impl FileBrowser {
    fn new(
        root_paths: Vec<PathBuf>,
        restore_expanded: Vec<PathBuf>,
        initial_scroll: Option<f32>,
    ) -> Self {
        let tree = FileTree::new(root_paths);
        let flat = tree.flatten();
        let restore_set: FxHashSet<PathBuf> = restore_expanded.into_iter().collect();

        let scroll_handle = UniformListScrollHandle::new();

        let pending_scroll = if restore_set.is_empty() {
            if let Some(offset) = initial_scroll {
                set_scroll_top(&scroll_handle, offset);
            }
            None
        } else {
            initial_scroll
        };

        FileBrowser {
            tree,
            flat,
            pending: FxHashMap::default(),
            load_token: 0,
            selected: FxHashSet::default(),
            anchor: None,
            scroll_handle,
            loaded_dirs: VecDeque::new(),
            dir_child_counts: FxHashMap::default(),
            cached_node_count: 0,
            restore_expanded: restore_set,
            pending_scroll,
        }
    }

    fn toggle(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let Some(node) = self.tree.find_node_mut(&path) else {
            return;
        };

        match &node.children {
            ChildState::Unloaded => {
                self.start_loading(path, cx);
                self.rebuild_flat(cx);
            }
            ChildState::Loading => {}
            ChildState::Loaded(_) => {
                node.expanded = !node.expanded;
                if node.expanded {
                    self.touch_lru(path);
                }
                self.rebuild_flat(cx);
            }
        }
    }

    fn select(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.selected.len() == 1 && self.selected.contains(&path) {
            return;
        }
        self.selected.clear();
        self.selected.insert(path.clone());
        self.anchor = Some(path);
        cx.notify();
    }

    fn toggle_selection(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.selected.remove(&path) {
            if self.anchor.as_ref() == Some(&path) {
                // 锚点被移除时选“离它最近的仍在选中集里的行”；
                // `FxHashSet::iter().next()` 的顺序随实现而变，shift 区间会不可预测。
                let new_anchor = self
                    .flat
                    .iter()
                    .position(|r| r.path.as_ref() == path.as_path())
                    .and_then(|removed_idx| {
                        self.flat
                            .iter()
                            .enumerate()
                            .filter(|(_, row)| self.selected.contains(row.path.as_ref()))
                            .min_by_key(|(idx, _)| idx.abs_diff(removed_idx))
                            .map(|(_, row)| row.path.to_path_buf())
                    });
                self.anchor = new_anchor;
            }
        } else {
            self.selected.insert(path.clone());
            self.anchor = Some(path);
        }
        cx.notify();
    }

    fn select_range(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let Some(target_idx) = self
            .flat
            .iter()
            .position(|r| r.path.as_ref() == path.as_path())
        else {
            return;
        };
        let anchor_idx = self
            .anchor
            .as_ref()
            .and_then(|a| {
                self.flat
                    .iter()
                    .position(|r| r.path.as_ref() == a.as_path())
            })
            .unwrap_or(target_idx);
        self.anchor = Some(self.flat[anchor_idx].path.to_path_buf());

        let (start, end) = (anchor_idx.min(target_idx), anchor_idx.max(target_idx));
        self.selected.clear();
        self.selected
            .extend(self.flat[start..=end].iter().map(|r| r.path.to_path_buf()));
        cx.notify();
    }

    fn selection_contains(&self, path: &Path) -> bool {
        self.selected.contains(path)
    }

    /// 在打开菜单时读取当前选区。按可见目录顺序入队，右键落在选区外时只操作该行。
    fn selected_batch_items(&self, target: &Path) -> Option<BatchItems> {
        if self.selected.len() < 2 || !self.selection_contains(target) {
            return None;
        }
        let mut audio_items = Vec::with_capacity(self.selected.len());
        let mut track_ids = Vec::with_capacity(self.selected.len());

        for row in self
            .flat
            .iter()
            .filter(|r| self.selected.contains(r.path.as_ref()))
        {
            if row.is_audio {
                audio_items.push((row.path.clone(), row.track.clone()));
            }
            if let Some(track) = &row.track {
                track_ids.push(track.id);
            }
        }

        (!audio_items.is_empty()).then(|| (Rc::new(audio_items), Rc::new(track_ids)))
    }

    fn play_folder(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let Some(parent) = path.parent() else {
            return;
        };

        let Some(parent_node) = self.tree.find_node(parent) else {
            return;
        };

        let ChildState::Loaded(entries) = &parent_node.children else {
            return;
        };

        let audio_entries: SmallVec<[(PathBuf, Option<TrackRef>); 16]> = entries
            .iter()
            .filter(|entry| entry.entry.is_audio)
            .map(|entry| (entry.entry.path.to_path_buf(), entry.entry.track.clone()))
            .collect();

        if audio_entries.is_empty() {
            return;
        }

        // 逐项可用性 stat 改在阻塞池上跑（见 available_paths），而不是在 UI 线程上
        // 每个同级项 stat 一次；队列交换随后照旧发生，只是晚一个任务跳转。
        let paths: Vec<PathBuf> = audio_entries
            .iter()
            .map(|(entry_path, _)| entry_path.clone())
            .collect();
        let ticket = BATCH_ACTION_TICKET.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        cx.spawn(async move |_this, cx| {
            let available = meliora_core::RUNTIME
                .spawn_blocking(move || available_paths(paths))
                .await
                .unwrap_or_default();
            // 更新的点击已取代这一次（后点击优先，见 BATCH_ACTION_TICKET）
            if ticket != BATCH_ACTION_TICKET.load(std::sync::atomic::Ordering::Relaxed) {
                return;
            }

            cx.update(|cx| {
                let audio_entries: Vec<(PathBuf, Option<TrackRef>)> = audio_entries
                    .into_iter()
                    .filter(|(entry_path, _)| available.contains(entry_path.as_path()))
                    .collect();

                if audio_entries.is_empty() {
                    return;
                }

                let items = queue_items_from_entries(&audio_entries);

                let playback = cx.global::<PlaybackInterface>();
                if let Some(idx) = audio_entries.iter().position(|(p, _)| *p == path) {
                    playback.replace_queue_with_index(items, idx);
                } else {
                    playback.replace_queue(items);
                }
            });
        })
        .detach();
    }

    fn play_folder_recursive(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        Self::collect_folder_then(path, true, cx);
    }

    fn queue_folder_recursive(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        Self::collect_folder_then(path, false, cx);
    }

    fn collect_folder_then(path: PathBuf, replace: bool, cx: &mut Context<Self>) {
        let pool = cx.global::<Pool>().0.clone();
        let ticket = BATCH_ACTION_TICKET.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        cx.spawn(async move |_this, cx| {
            let collected = meliora_core::RUNTIME
                .spawn(collect_audio_recursive(path, pool))
                .await
                .unwrap_or_default();
            // 与 `play_folder` 同一纪律：更新的文件夹点击已取代这一次，
            // 慢速递归的最后完成者不得覆盖用户后点的队列。
            if ticket != BATCH_ACTION_TICKET.load(std::sync::atomic::Ordering::Relaxed) {
                return;
            }
            if collected.is_empty() {
                return;
            }
            cx.update(|cx| {
                let items = queue_items_from_entries(&collected);
                let playback = cx.global::<PlaybackInterface>();
                if replace {
                    playback.replace_queue(items);
                } else {
                    playback.queue_list(items);
                }
            });
        })
        .detach();
    }

    fn collapse_all(&mut self, cx: &mut Context<Self>) {
        // 用户主动收起优先于导航恢复。仍在加载的结果可以缓存，但不能再次展开目录或跳转滚动。
        self.restore_expanded.clear();
        self.pending_scroll = None;
        self.tree.collapse_all();
        self.evict_lru();
        self.rebuild_flat(cx);
    }

    fn refresh_all(&mut self, cx: &mut Context<Self>) {
        let root_paths = configured_root_paths(cx);

        self.tree = FileTree::new(root_paths);
        self.pending.clear();
        self.loaded_dirs.clear();
        self.dir_child_counts.clear();
        self.cached_node_count = 0;
        self.restore_expanded.clear();
        self.pending_scroll = None;
        self.rebuild_flat(cx);
    }

    fn refresh_dir(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if let Some(node) = self.tree.find_node(&path)
            && matches!(node.children, ChildState::Loading)
        {
            return;
        }
        self.unload_subtree(&path);
        self.start_loading(path, cx);
        self.rebuild_flat(cx);
    }

    fn get_scroll_offset(&self) -> f32 {
        let offset = self.scroll_handle.0.borrow().base_handle.offset();
        (-offset.y).into()
    }

    fn expanded_paths(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for root in &self.tree.roots {
            collect_expanded_paths(root, &mut out);
        }
        out
    }

    /// 只登记并发起请求。恢复时一次可发起多个同级请求，由调用方在批末重建列表。
    fn start_loading(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let Some(node) = self.tree.find_node_mut(&path) else {
            return;
        };
        node.children = ChildState::Loading;
        node.expanded = true;

        let pool = cx.global::<Pool>().0.clone();

        let handle = meliora_core::RUNTIME.spawn({
            let path = path.clone();
            async move { load_dir_entries(path, pool).await }
        });

        self.load_token = self.load_token.wrapping_add(1);
        let token = self.load_token;
        self.pending.insert(path.clone(), token);

        cx.spawn(async move |this, cx| {
            let entries = handle.await.unwrap_or_default();
            this.update(cx, |view: &mut FileBrowser, cx| {
                if view.pending.get(&path) == Some(&token) {
                    view.install_entries(path, entries, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn install_entries(&mut self, path: PathBuf, entries: Vec<RawEntry>, cx: &mut Context<Self>) {
        self.pending.remove(&path);

        let children: Vec<FileNode> = entries.into_iter().map(FileNode::from_raw).collect();
        let count = children.len();

        let Some(node) = self.tree.find_node_mut(&path) else {
            return;
        };
        node.children = ChildState::Loaded(children);

        self.touch_lru(path.clone());
        self.dir_child_counts.insert(path.clone(), count);
        self.cached_node_count += count;

        self.continue_restore_cascade(&path, cx);
        self.finish_restore_if_done();

        if self.restore_expanded.is_empty() {
            self.evict_lru();
            if let Some(offset) = self.pending_scroll.take() {
                set_scroll_top(&self.scroll_handle, offset);
            }
        }

        self.rebuild_flat(cx);
    }

    fn finish_restore_if_done(&mut self) {
        if !self.restore_expanded.is_empty() && self.pending.is_empty() {
            self.restore_expanded.clear();
            if let Some(offset) = self.pending_scroll.take() {
                set_scroll_top(&self.scroll_handle, offset);
            }
        }
    }

    fn continue_restore_cascade(&mut self, path: &Path, cx: &mut Context<Self>) {
        if !self.restore_expanded.remove(path) {
            return;
        }

        let Some(node) = self.tree.find_node(path) else {
            return;
        };

        let ChildState::Loaded(children) = &node.children else {
            return;
        };
        let children_to_load: SmallVec<[PathBuf; 8]> = children
            .iter()
            .filter(|c| {
                c.entry.is_dir
                    && self.restore_expanded.contains(c.entry.path.as_ref())
                    && matches!(c.children, ChildState::Unloaded)
            })
            .map(|c| c.entry.path.to_path_buf())
            .collect();

        for child_path in children_to_load {
            self.start_loading(child_path, cx);
        }
    }

    fn rebuild_flat(&mut self, cx: &mut Context<Self>) {
        self.flat = self.tree.flatten();

        if !self.selected.is_empty() {
            let visible: FxHashSet<&Path> = self.flat.iter().map(|r| r.path.as_ref()).collect();
            self.selected.retain(|p| visible.contains(p.as_path()));
            if let Some(anchor) = &self.anchor
                && !self.selected.contains(anchor)
            {
                self.anchor = self.selected.iter().next().cloned();
            }
        }

        cx.notify();
    }

    fn process_restore(&mut self, cx: &mut Context<Self>) {
        if self.restore_expanded.is_empty() {
            return;
        }
        let roots_to_load: SmallVec<[PathBuf; 8]> = self
            .tree
            .roots
            .iter()
            .filter(|r| {
                self.restore_expanded.contains(r.entry.path.as_ref())
                    && matches!(r.children, ChildState::Unloaded)
            })
            .map(|r| r.entry.path.to_path_buf())
            .collect();
        if !roots_to_load.is_empty() {
            for path in roots_to_load {
                self.start_loading(path, cx);
            }
            self.rebuild_flat(cx);
        }
        self.finish_restore_if_done();
    }

    fn prepare_rows(&mut self, cx: &mut Context<Self>) -> Arc<Vec<FlatRow>> {
        self.process_restore(cx);
        self.flat.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::{ChildState, FileBrowser, FileNode, FlatRow, RawEntry, TrackRef};
    use std::{
        path::{Path, PathBuf},
        sync::Arc,
    };

    #[test]
    fn unloading_parent_invalidates_pending_children_but_not_siblings() {
        let dir = meliora_test_support::TestDir::new("files-refresh");
        let root = dir.path();
        let album = root.join("album");
        let disc = album.join("disc");
        let sibling = root.join("album-other");
        let loading = |path: &Path| FileNode {
            entry: RawEntry {
                path: Arc::from(path),
                name: "folder".into(),
                is_dir: true,
                is_audio: false,
                track: None,
            },
            expanded: true,
            children: ChildState::Loading,
        };
        let mut browser = FileBrowser::new(vec![root.to_path_buf()], vec![], None);
        let mut parent = loading(&album);
        parent.children = ChildState::Loaded(vec![loading(&disc)]);
        browser.tree.roots[0].children = ChildState::Loaded(vec![parent, loading(&sibling)]);
        browser.pending.insert(disc.clone(), 1);
        browser.pending.insert(sibling.clone(), 2);
        browser.touch_lru(album.clone());
        browser.dir_child_counts.insert(album.clone(), 1);
        browser.cached_node_count = 1;

        browser.unload_subtree(&album);
        assert!(!browser.pending.contains_key(&disc));
        assert_eq!(browser.pending.get(&sibling), Some(&2));
        assert_eq!(browser.cached_node_count, 0);
        assert!(browser.loaded_dirs.is_empty());
        assert!(matches!(
            browser.tree.find_node(&album).unwrap().children,
            ChildState::Unloaded
        ));
    }

    #[test]
    fn batch_menu_uses_visible_order_and_only_selected_audio() {
        let row = |name: &'static str, id: Option<i64>| FlatRow {
            path: Arc::from(Path::new(name)),
            name: name.into(),
            depth: 0,
            is_dir: false,
            is_audio: name.ends_with(".flac"),
            expanded: false,
            loading: false,
            has_children: false,
            track: id.map(|id| TrackRef {
                id,
                album_id: None,
                liked: None,
            }),
        };
        let mut browser = FileBrowser::new(vec![], vec![], None);
        browser.flat = Arc::new(vec![
            row("b.flac", Some(9)),
            row("cover.jpg", None),
            row("outside.flac", Some(8)),
            row("loose.flac", None),
            row("a.flac", Some(3)),
        ]);
        let target = Path::new("a.flac");
        browser.selected.insert(target.into());
        assert!(browser.selected_batch_items(target).is_none());
        browser
            .selected
            .extend(["missing.flac", "cover.jpg", "loose.flac", "b.flac"].map(PathBuf::from));
        assert!(
            browser
                .selected_batch_items(Path::new("outside.flac"))
                .is_none()
        );
        let (audio, ids) = browser.selected_batch_items(target).unwrap();
        browser.selected.clear();
        assert_eq!(&*ids, &[9, 3]);
        assert_eq!(
            audio
                .iter()
                .map(|(path, _)| path.as_ref())
                .collect::<Vec<_>>(),
            ["b.flac", "loose.flac", "a.flac"].map(Path::new)
        );
    }
}
