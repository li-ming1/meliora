//! 命令面板 / 搜索列表的通用基座：nucleo 匹配、分组渲染与键盘导航。
//!
//! 契约：项类型由 `PaletteItem` 提供（实现与 trait 同 crate，孤儿规则）；列表一律虚拟化。
//! 具体业务面板（命令、歌单、榜单）只提供数据和动作，不自行实现匹配与滚动。
use std::{any::Any, cell::Cell, rc::Rc, sync::Arc, time::Duration};

use crate::design::{SPACE_SM, SPACE_XS};
use cntp_i18n::{I18nString, tr, trn};
use gpui::{
    AnyElement, App, AppContext, Context, Div, ElementId, Entity, EventEmitter, FontWeight,
    InteractiveElement, IntoElement, ListAlignment, ListState, ParentElement, Render, Rgba,
    SharedString, Stateful, StatefulInteractiveElement, Styled, WeakEntity, Window, div, img, list,
    prelude::FluentBuilder, px,
};
use nucleo::{
    Config, Injector, Matcher, Nucleo, Utf32String,
    pattern::{CaseMatching, Normalization},
};
use rustc_hash::FxHashMap;
use tokio::sync::mpsc::{Receiver, channel};
use tracing::{debug, trace};

use crate::{
    components::{context::ContextMenuBuilder, context::context, input::EnrichedInputAction},
    theme::Theme,
};

const MAX_VISIBLE_PER_CATEGORY: usize = 5;
/// 每次查询刷新（`get_matches`）收集到的匹配命中数上限。
const MAX_MATCHES: usize = 100;
/// 稳定条目变化超过这个规模才走分帧注入；小集合（命令面板 ~30 条）一次推完
/// 更简单，也免得首帧出现半份列表。
const INJECTION_SYNC_MAX: usize = 1024;
/// 分帧注入每帧推入的条目数：按搜索文本构造 + injector.push ~1µs/条估，
/// 4096 条约 4ms，留在帧预算内。
const INJECTION_CHUNK: usize = 4096;
/// 分帧注入的帧间隔：与 25ms 的轮询循环错开，让匹配与展示刷新跟上。
const INJECTION_FRAME_MS: u64 = 16;

/// 各面板共用一种匹配器载荷。restart(false) 期间旧快照仍持有原条目，
/// 按新列表的下标回查会把旧命中映射到另一条记录。
type IndexedItem = Arc<dyn Any + Send + Sync>;

/// 各面板独立持有索引与通知通道，初始化代码只生成一份。
#[inline(never)]
fn new_matchers() -> (Nucleo<IndexedItem>, Matcher, Receiver<()>) {
    let (sender, receiver) = channel(10);
    let notify = Arc::new(move || {
        // 通道满时已有刷新通知排队。
        _ = sender.try_send(());
    });
    let config = Config::DEFAULT;
    let dynamic_matcher = Matcher::new(config.clone());
    let matcher = Nucleo::new(config, notify, None, 1);
    (matcher, dynamic_matcher, receiver)
}

#[inline(never)]
fn inject_item(injector: &Injector<IndexedItem>, item: IndexedItem, text: Utf32String) {
    injector.push(item, move |_, columns| columns[0] = text);
}

/// 条目列表的指针相等判定：同样的 `Arc` 同样的顺序就是同样的条目，从而避免每 25ms 一次
/// matcher 轮询上做深 `PartialEq` 遍历（逐项 String 比较）。
fn same_items<T>(a: &[Arc<T>], b: &[Arc<T>]) -> bool {
    a.len() == b.len() && a.iter().zip(b.iter()).all(|(a, b)| Arc::ptr_eq(a, b))
}

#[derive(Debug, PartialEq, Eq)]
enum IndexUpdate {
    Unchanged,
    Append,
    Restart,
}

/// 在线更新沿用整个稳定段，保留正在运行的注入任务。换段时只核对已注入的前缀，
/// 尚未注入的尾部可以直接换成新列表里的内容。
fn index_update<T>(
    current: &Arc<Vec<Arc<T>>>,
    next: &Arc<Vec<Arc<T>>>,
    injected: usize,
) -> IndexUpdate {
    if Arc::ptr_eq(current, next) {
        IndexUpdate::Unchanged
    } else if next.len() >= injected && same_items(&current[..injected], &next[..injected]) {
        IndexUpdate::Append
    } else {
        IndexUpdate::Restart
    }
}

fn stable_matches<T: Send + Sync + 'static>(matcher: &Nucleo<IndexedItem>) -> Vec<Arc<T>> {
    let snapshot = matcher.snapshot();
    let limit = snapshot.matched_item_count().min(MAX_MATCHES as u32);
    snapshot
        .matched_items(..limit)
        // 初始列表与后续追加都只写入本面板的 Arc<T>。
        .map(|item| item.data.clone().downcast::<T>().expect("Finder item type"))
        .collect()
}

pub trait PaletteItem {
    fn left_content(&self, cx: &mut App) -> Option<FinderItemLeft>;
    fn middle_content(&self, cx: &mut App) -> SharedString;
    fn right_content(&self, cx: &mut App) -> Option<SharedString>;
    fn is_enabled(&self, _cx: &App) -> bool {
        true
    }
    /// 本条目是否属于"每次查询变化都整体替换"的集合（例如在线搜索结果）。易变条目不进 nucleo
    /// 索引——注入它们会让整个索引在每次刷新时重建——而是在收集命中时
    /// （`Finder::get_matches`）直接与当前查询比对。
    fn is_volatile(&self) -> bool {
        false
    }
    fn category(&self) -> Option<I18nString> {
        None
    }
    fn on_middle_click(&self, _cx: &mut App) {}
    /// 右键菜单构建器：这一行每次渲染都会被调用，无论菜单是否真的打开；返回的构建器只在菜单
    /// 真正打开时运行。两者都只能读缓存与快照——绝不发起阻塞查询或系统调用。
    fn context_menu(&self, _window: &mut Window, _cx: &mut App) -> Option<ContextMenuBuilder> {
        None
    }
}

/// 拆成两段的条目列表更新：稳定段（作为一份 `Arc` 共享，只在真正变化时重建——例如库检索索引）
/// 与易变尾段（每次更新整体替换，例如在线搜索结果）。Finder 按稳定段的 Arc 身份判断
/// 是否要更新索引，整个转发过程都保留这两段。
pub struct SplitItems<T> {
    pub stable: Arc<Vec<Arc<T>>>,
    pub volatile: Vec<Arc<T>>,
}

// 手写 impl 避免 T: Clone 约束。只有易变尾段逐项克隆。
impl<T> Clone for SplitItems<T> {
    fn clone(&self) -> Self {
        SplitItems {
            stable: self.stable.clone(),
            volatile: self.volatile.clone(),
        }
    }
}

impl<T: PaletteItem> SplitItems<T> {
    pub(super) fn from_flat(items: Vec<Arc<T>>) -> Self {
        // 命令和歌单都是稳定条目，直接复用传入的缓冲区。
        let (stable, volatile) = if items.iter().any(|item| item.is_volatile()) {
            items.into_iter().partition(|item| !item.is_volatile())
        } else {
            (items, Vec::new())
        };
        Self {
            stable: Arc::new(stable),
            volatile,
        }
    }
}

#[derive(Clone)]
pub struct ExtraItem {
    pub left: Option<FinderItemLeft>,
    pub middle: SharedString,
    pub right: Option<SharedString>,
    /// 主线程专用回调：调用点全部在 gpui 的 UI 线程闭包内，与
    /// `ExtraItemProvider` 及全仓 `Rc<dyn Fn(&mut App)>` 同一无 `Send` 约定，
    /// 允许捕获 `Rc` 等主线程状态（如 add_to_playlist 的共享选集）。
    pub on_accept: Arc<dyn Fn(&mut App)>,
}

pub type ExtraItemProvider = Arc<dyn Fn(&str) -> Vec<ExtraItem> + 'static>;

#[allow(type_alias_bounds)]
type ViewsModel<T, MatcherFunc, OnAccept>
where
    T: Send + Sync + PartialEq + PaletteItem + 'static,
    MatcherFunc: Fn(&Arc<T>, &mut App) -> Utf32String + 'static,
    OnAccept: Fn(&Arc<T>, &mut App) + 'static,
= Entity<FxHashMap<usize, Entity<FinderItem<T, MatcherFunc, OnAccept>>>>;

pub(crate) enum DisplayEntry<T> {
    Header(I18nString),
    Item(Arc<T>),
    ShowMore(I18nString, usize),
}

/// 分类展示规则（纯函数，与 `Finder` 的三个泛型参数解耦以便测试）：未分类条
/// 目前置、按首次出现序分组、每组折叠到 [`MAX_VISIBLE_PER_CATEGORY`] 并尾随
/// ShowMore（`expand_all` 或该组已在 `expanded_categories` 里时全展开）。
/// 本函数在匹配集每次变化时都跑（连打字符即每秒数次）。
fn build_display_list<T: PaletteItem>(
    matches: &[Arc<T>],
    expanded_categories: &[I18nString],
    expand_all: bool,
) -> Vec<DisplayEntry<T>> {
    let mut category_order: Vec<I18nString> = Vec::new();
    let mut category_counts: Vec<usize> = Vec::new();
    let mut has_uncategorized = false;

    // 分类只查一次并缓存：`category()` 内部是 `tr!`（全局 RwLock 读 + 哈希
    // 查表 + I18nString 构造），而下面共有三趟全量扫描——各自重取就是
    // n×(2+k) 次（n ≤ MAX_MATCHES=100、k≈4-5 ≈ 700 次/重建）。
    let cats: Vec<Option<I18nString>> = matches.iter().map(|item| item.category()).collect();

    for cat in cats.iter() {
        if let Some(cat) = cat {
            if let Some(pos) = category_order.iter().position(|c| c == cat) {
                category_counts[pos] += 1;
            } else {
                category_order.push(cat.clone());
                category_counts.push(1);
            }
        } else {
            has_uncategorized = true;
        }
    }

    if category_order.is_empty() {
        return matches
            .iter()
            .map(|item| DisplayEntry::Item(item.clone()))
            .collect();
    }

    let mut display_list = Vec::with_capacity(matches.len() + category_order.len());

    if has_uncategorized {
        for (item, cat) in matches.iter().zip(cats.iter()) {
            if cat.is_none() {
                display_list.push(DisplayEntry::Item(item.clone()));
            }
        }
    }

    for (cat_idx, cat) in category_order.iter().enumerate() {
        display_list.push(DisplayEntry::Header(cat.clone()));
        let total = category_counts[cat_idx];
        let is_expanded = expand_all || expanded_categories.iter().any(|c| c == cat);
        let limit = if is_expanded || total <= MAX_VISIBLE_PER_CATEGORY {
            total
        } else {
            MAX_VISIBLE_PER_CATEGORY
        };

        let mut emitted = 0;
        for (item, item_cat) in matches.iter().zip(cats.iter()) {
            if item_cat.as_ref() == Some(cat) {
                if emitted < limit {
                    display_list.push(DisplayEntry::Item(item.clone()));
                }
                emitted += 1;

                if emitted >= total {
                    break;
                }
            }
        }

        if !is_expanded && total > MAX_VISIBLE_PER_CATEGORY {
            display_list.push(DisplayEntry::ShowMore(cat.clone(), total));
        }
    }

    display_list
}

pub struct Finder<T, MatcherFunc, OnAccept>
where
    T: Send + Sync + PartialEq + PaletteItem + 'static,
    MatcherFunc: Fn(&Arc<T>, &mut App) -> Utf32String + 'static,
    OnAccept: Fn(&Arc<T>, &mut App) + 'static,
{
    query: String,
    matcher: Nucleo<IndexedItem>,
    views_model: ViewsModel<T, MatcherFunc, OnAccept>,
    render_counter: Entity<usize>,
    last_match: Vec<Arc<T>>,
    /// 首次加载、增量更新与分帧注入共用相同的搜索文本构造器。
    item_display: Arc<MatcherFunc>,
    /// 与面板共享整段。只有 UI 线程写入索引，注入器的条目数就是下一批的起点。
    stable_items: Arc<Vec<Arc<T>>>,
    injection_generation: u64,
    /// 易变条目（`PaletteItem::is_volatile`，例如在线搜索结果）连同其搜索文本：不进 matcher
    /// 索引，而是在 `get_matches` 里与当前查询比对，因此刷新结果永远不会重启索引。
    dynamic_items: Vec<(Arc<T>, Utf32String)>,
    /// 针对 `dynamic_items` 的打分 matcher，之所以留着是因为 `Matcher::new` 会急切地分配一大块
    /// slab。
    dynamic_matcher: Matcher,
    // 用 Arc 包好，让每帧的 render 克隆只是一次引用计数自增；只在
    // `rebuild_display_list` / `recompute_extra_items` 里重建。
    display_list: Arc<Vec<DisplayEntry<T>>>,
    extra_providers: Vec<ExtraItemProvider>,
    // `ExtraItem` 回调非 `Send`（主线程专用），容器相应走 `Rc`。
    extra_items: Rc<Vec<ExtraItem>>,
    list_state: ListState,
    current_selection: Entity<usize>,
    expanded_categories: Vec<I18nString>,
    on_accept: Arc<OnAccept>,
}

impl<T, MatcherFunc, OnAccept> Finder<T, MatcherFunc, OnAccept>
where
    T: Send + Sync + PartialEq + PaletteItem + 'static,
    MatcherFunc: Fn(&Arc<T>, &mut App) -> Utf32String + 'static,
    OnAccept: Fn(&Arc<T>, &mut App) + 'static,
{
    pub fn new(
        cx: &mut App,
        items: &SplitItems<T>,
        get_item_display: Arc<MatcherFunc>,
        on_accept: Arc<OnAccept>,
    ) -> Entity<Self> {
        cx.new(|cx| {
            let views_model = cx.new(|_| FxHashMap::default());
            let render_counter = cx.new(|_| 0);
            let (matcher, dynamic_matcher, mut receiver) = new_matchers();
            let injector = matcher.injector();

            for item in items.stable.iter() {
                let search_text = (get_item_display)(item, cx);
                trace!("Injecting item with search text: '{search_text}'");
                inject_item(&injector, item.clone(), search_text);
            }
            let dynamic_items = items
                .volatile
                .iter()
                .map(|item| (item.clone(), (get_item_display)(item, cx)))
                .collect();

            let weak_self = cx.weak_entity();
            cx.spawn(async move |_, cx| {
                // 通道通知驱动 + 收敛后深空闲：平时挂起在 `receiver.recv().await`（0Hz 唤醒，
                // 消除首次打开搜索后的 40Hz 常驻空转），仅当 `matcher.tick` 报告后台仍在
                // 匹配时才以 25ms 节拍推进，收敛后即回到阻塞等待。
                let mut still_running = false;
                loop {
                    if still_running {
                        cx.background_executor()
                            .timer(Duration::from_millis(25))
                            .await;
                    } else if receiver.recv().await.is_none() {
                        return;
                    }

                    // 把所有更新通知取空，万一一次收到多条
                    while receiver.try_recv().is_ok() {}

                    let Some(entity) = weak_self.upgrade() else {
                        return;
                    };

                    still_running = entity.update(cx, |this: &mut Self, cx| {
                        let status = this.matcher.tick(10);

                        let matches: Vec<Arc<T>> = this.get_matches();
                        if !same_items(&matches, &this.last_match) {
                            this.rebuild_display_list(&matches, cx);
                            this.last_match = matches;
                            cx.notify();
                        }
                        status.running
                    });
                }
            })
            .detach();

            // 查询更新时刷新
            cx.subscribe(&cx.entity(), |this, _, ev: &SharedString, cx| {
                this.set_query(ev.to_string(), cx);
            })
            .detach();

            // 处理键盘导航
            let on_accept_clone = on_accept.clone();
            cx.subscribe(
                &cx.entity(),
                move |this, _, ev: &EnrichedInputAction, cx| match ev {
                    EnrichedInputAction::Previous => {
                        let idx = *this.current_selection.read(cx);
                        this.move_selection(this.prev_enabled_index(idx, cx), cx);
                    }
                    EnrichedInputAction::Next => {
                        let idx = *this.current_selection.read(cx);
                        this.move_selection(this.next_enabled_index(idx, cx), cx);
                    }
                    EnrichedInputAction::Accept => {
                        let idx = *this.current_selection.read(cx);
                        if !this.index_is_enabled(idx, cx) {
                            return;
                        }

                        if idx < this.extra_items.len() {
                            (this.extra_items[idx].on_accept)(cx);
                        } else {
                            let display_idx = idx - this.extra_items.len();
                            match this.display_list.get(display_idx) {
                                Some(DisplayEntry::Item(item)) => {
                                    on_accept_clone(item, cx);
                                }
                                Some(DisplayEntry::ShowMore(cat, _)) => {
                                    this.expand_category(cat.clone(), cx);
                                }
                                _ => {}
                            }
                        }
                    }
                },
            )
            .detach();

            let current_selection = cx.new(|_| 0);

            Self {
                query: String::new(),
                matcher,
                views_model,
                last_match: Vec::new(),
                item_display: get_item_display,
                stable_items: items.stable.clone(),
                injection_generation: 0,
                dynamic_items,
                dynamic_matcher,
                display_list: Arc::new(Vec::new()),
                extra_providers: Vec::new(),
                extra_items: Rc::new(Vec::new()),
                render_counter,
                current_selection,
                expanded_categories: Vec::new(),
                list_state: Self::make_list_state(None),
                on_accept,
            }
        })
    }

    pub fn register_extra_provider(&mut self, provider: ExtraItemProvider, cx: &mut Context<Self>) {
        self.extra_providers.push(provider);
        self.recompute_extra_items();
        self.regenerate_list_state(cx);
    }

    fn build_display_list(
        matches: &[Arc<T>],
        expanded_categories: &[I18nString],
        expand_all: bool,
    ) -> Vec<DisplayEntry<T>> {
        build_display_list(matches, expanded_categories, expand_all)
    }

    fn total_items(&self) -> usize {
        self.extra_items.len() + self.display_list.len()
    }

    fn index_is_enabled(&self, idx: usize, cx: &App) -> bool {
        if idx < self.extra_items.len() {
            return true;
        }
        match self.display_list.get(idx - self.extra_items.len()) {
            Some(DisplayEntry::Item(item)) => item.is_enabled(cx),
            Some(DisplayEntry::ShowMore(..)) => true,
            Some(DisplayEntry::Header(_)) | None => false,
        }
    }

    fn next_enabled_index(&self, current: usize, cx: &App) -> Option<usize> {
        ((current + 1)..self.total_items()).find(|idx| self.index_is_enabled(*idx, cx))
    }

    fn prev_enabled_index(&self, current: usize, cx: &App) -> Option<usize> {
        (0..current)
            .rev()
            .find(|idx| self.index_is_enabled(*idx, cx))
    }

    fn first_enabled_index(&self, cx: &App) -> Option<usize> {
        (0..self.total_items()).find(|idx| self.index_is_enabled(*idx, cx))
    }

    /// 有 `target` 时把选择移过去，然后让列表保持在（可能没变的）选中项上。
    fn move_selection(&mut self, target: Option<usize>, cx: &mut Context<Self>) {
        if let Some(idx) = target {
            self.current_selection.update(cx, |sel, cx| {
                *sel = idx;
                cx.notify();
            });
        }

        let idx = *self.current_selection.read(cx);
        self.list_state.scroll_to_reveal_item(idx);
    }

    fn recompute_extra_items(&mut self) {
        self.extra_items = Rc::new(
            self.extra_providers
                .iter()
                .flat_map(|provider| (provider)(&self.query))
                .collect(),
        );
    }

    pub fn set_query(&mut self, query: String, cx: &mut Context<Self>) {
        debug!("Setting query: '{}' (previous: '{}')", query, self.query);
        self.expanded_categories.clear();

        self.matcher
            .pattern
            .reparse(0, &query, CaseMatching::Smart, Normalization::Smart, false);

        self.query = query;

        // 依据查询重算动态附加条目
        self.recompute_extra_items();

        // 先立刻备好一批匹配
        self.tick(20);

        let matches = self.get_matches();

        // 有附加项、或条目变了，就重新生成列表状态
        if !same_items(&matches, &self.last_match) || !self.extra_items.is_empty() {
            self.rebuild_display_list(&matches, cx);
            self.last_match = matches;
        }

        self.current_selection.update(cx, |sel, cx| {
            *sel = self.first_enabled_index(cx).unwrap_or(0);
            cx.notify();
        });
        self.list_state
            .scroll_to_reveal_item(*self.current_selection.read(cx));

        cx.notify();
    }

    fn tick(&mut self, iterations: u32) {
        self.matcher.tick(iterations as u64);
    }

    /// 回到刚构造好的空展示态：查询、分类展开、匹配集、行视图缓存、选中与
    /// 滚动全部清空——但**保留** nucleo 索引与已注入条目（跨面板开合复用的
    /// 关键，见 `Palette` 的 show 观察者）。面板关闭期间到达的条目更新由
    /// 轮询循环在后台合入索引，下次打开直接可用；这里只重置"给人看"的部分，
    /// 于是打开时的观感与旧行为（关闭即销毁、重开重建）逐像素一致。
    pub fn clear_display(&mut self, cx: &mut Context<Self>) {
        self.query.clear();
        self.expanded_categories.clear();
        self.matcher
            .pattern
            .reparse(0, "", CaseMatching::Smart, Normalization::Smart, false);
        // 附加条目按当前查询重算：与 `set_query("")` 同一口径，空查询下
        // providers 返回的就是"无查询"那一批。
        self.recompute_extra_items();
        self.last_match = Vec::new();
        self.display_list = Arc::new(Vec::new());
        self.views_model = cx.new(|_| FxHashMap::default());
        self.render_counter = cx.new(|_| 0);
        self.list_state = Self::make_list_state(None);
        self.current_selection.update(cx, |sel, cx| {
            *sel = 0;
            cx.notify();
        });
        cx.notify();
    }

    /// 条目集变化后刷新展示列表。在线（易变）结果不进 nucleo 索引，纯在线
    /// 更新不会触发 matcher 的 notify，轮询循环因此不会重建列表；只
    /// `cx.notify()` 重绘会一直停在旧的空结果，直到下一次击键走 `set_query`。
    fn refresh_matches(&mut self, cx: &mut Context<Self>) {
        let matches = self.get_matches();
        if !same_items(&matches, &self.last_match) {
            self.rebuild_display_list(&matches, cx);
            self.last_match = matches;
        }
    }

    pub(super) fn set_items(&mut self, items: &SplitItems<T>, cx: &mut Context<Self>) {
        self.dynamic_items.clear();
        self.dynamic_items.extend(
            items
                .volatile
                .iter()
                .map(|item| (item.clone(), (self.item_display)(item, cx))),
        );

        let injected = self.matcher.injector().injected_items() as usize;
        let update = index_update(&self.stable_items, &items.stable, injected);
        if update != IndexUpdate::Unchanged {
            let start = if update == IndexUpdate::Restart {
                self.matcher.restart(false);
                0
            } else {
                injected
            };
            self.injection_generation = self.injection_generation.wrapping_add(1);
            self.stable_items = items.stable.clone();
            if self.stable_items.len() - start > INJECTION_SYNC_MAX {
                self.spawn_injection(cx);
            } else {
                self.inject_chunk(cx);
            }
        }
        self.refresh_matches(cx);
        cx.notify();
    }

    /// 每个任务记住启动时的世代，旧任务醒来时不能推进新列表的下一批。
    fn spawn_injection(&mut self, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        let generation = self.injection_generation;
        cx.spawn(async move |_, cx| {
            loop {
                let finished = weak
                    .update(cx, |this, cx| {
                        generation != this.injection_generation || this.inject_chunk(cx)
                    })
                    .unwrap_or(true);
                if finished {
                    return;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(INJECTION_FRAME_MS))
                    .await;
            }
        })
        .detach();
    }

    /// 每帧最多推进一批，直接从共享列表读取。
    fn inject_chunk(&mut self, cx: &mut Context<Self>) -> bool {
        let injector = self.matcher.injector();
        let start = injector.injected_items() as usize;
        let end = (start + INJECTION_CHUNK).min(self.stable_items.len());
        for item in &self.stable_items[start..end] {
            let search_text = (self.item_display)(item, cx);
            inject_item(&injector, item.clone(), search_text);
        }
        end == self.stable_items.len()
    }

    fn get_matches(&mut self) -> Vec<Arc<T>> {
        let mut matches = stable_matches::<T>(&self.matcher);

        if self.dynamic_items.is_empty() {
            return matches;
        }

        // 易变条目从未进入 matcher 索引，所以在这里与当前查询打分。它们的数量是"每个音源一页
        // 结果"，因此即使索引本身还在后台重新匹配，这里也保持微秒级。
        // `set_query` 让索引的 pattern 与 `self.query` 保持同步（reparse 走的是与
        // `Pattern::parse` 相同的原子管线），所以直接复用它，而不是每个轮询 tick 重解析一次查询。
        let pattern = self.matcher.pattern.column_pattern(0);
        let mut dynamic: Vec<(u32, Arc<T>)> = Vec::with_capacity(self.dynamic_items.len());
        for (item, text) in &self.dynamic_items {
            // 在线结果由服务端按关键词返回，客户端打分只用于排序、不能用于淘汰：
            // fuzzy 对 CJK 完整词可能给出 None，把它们全过滤掉就是「搜晴天没结果」。
            let score = pattern
                .score(text.slice(..), &mut self.dynamic_matcher)
                .unwrap_or(0);
            dynamic.push((score, item.clone()));
        }
        // 稳定排序：分数相同时保持音源自带的结果顺序。
        dynamic.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        matches.extend(dynamic.into_iter().map(|(_, item)| item));

        matches
    }

    /// `Palette::reset`（palette.rs，本域外）仍调用此入口；finder 内部调用点
    /// 一律把已有匹配集直接传给 `rebuild_display_list`，避免同一批匹配被
    /// 二次 snapshot+collect。
    pub fn regenerate_list_state(&mut self, cx: &mut Context<Self>) {
        let matches = self.get_matches();
        // 回写 last_match：display_list 必须是 last_match 的函数，否则
        // expand_category（按 last_match 重建）会把列表回退到陈旧匹配集，
        // 直到 25ms 轮询对账自愈。此前不回写时唯一调用点
        // register_extra_provider 在面板构造期，窗口近乎不可达，属潜伏
        // 一致性缺口。
        self.last_match = matches.clone();
        self.rebuild_display_list(&matches, cx);
    }

    /// 由调用方提供匹配集重建展示列表与滚动状态；`matches` 通常就是
    /// `last_match`，借切片免二次收集。
    fn rebuild_display_list(&mut self, matches: &[Arc<T>], cx: &mut Context<Self>) {
        let display_list =
            Self::build_display_list(matches, &self.expanded_categories, self.query.is_empty());
        self.apply_display_list(display_list, cx);
    }

    /// 安装构建好的展示列表并重置滚动/视图状态。计算与安装分开，调用方
    /// （如 `expand_category`）才能用 `&self` 只读借用先算出列表、再整体
    /// 突变 `self`，免去克隆整份匹配集。
    fn apply_display_list(&mut self, display_list: Vec<DisplayEntry<T>>, cx: &mut Context<Self>) {
        let curr_scroll = self.list_state.logical_scroll_top();

        self.display_list = Arc::new(display_list);

        self.views_model = cx.new(|_| FxHashMap::default());
        self.render_counter = cx.new(|_| 0);

        let total = self.total_items();
        self.list_state = Self::make_list_state(Some(total));
        self.list_state.scroll_to(curr_scroll);
    }

    fn expand_category(&mut self, category: I18nString, cx: &mut Context<Self>) {
        if !self.expanded_categories.iter().any(|c| c == &category) {
            self.expanded_categories.push(category);
        }
        // 展开分类不改匹配集，直接复用 `last_match`，不重新 snapshot。
        let display_list = Self::build_display_list(
            &self.last_match,
            &self.expanded_categories,
            self.query.is_empty(),
        );
        self.apply_display_list(display_list, cx);
        cx.notify();
    }

    fn make_list_state(total_count: Option<usize>) -> ListState {
        match total_count {
            Some(count) => ListState::new(count, ListAlignment::Top, px(300.0)),
            None => ListState::new(0, ListAlignment::Top, px(64.0)),
        }
    }
}

impl<T, MatcherFunc, OnAccept> EventEmitter<SharedString> for Finder<T, MatcherFunc, OnAccept>
where
    T: Send + Sync + PartialEq + PaletteItem + 'static,
    MatcherFunc: Fn(&Arc<T>, &mut App) -> Utf32String + 'static,
    OnAccept: Fn(&Arc<T>, &mut App) + 'static,
{
}

impl<T, MatcherFunc, OnAccept> EventEmitter<EnrichedInputAction>
    for Finder<T, MatcherFunc, OnAccept>
where
    T: Send + Sync + PartialEq + PaletteItem + 'static,
    MatcherFunc: Fn(&Arc<T>, &mut App) -> Utf32String + 'static,
    OnAccept: Fn(&Arc<T>, &mut App) + 'static,
{
}

impl<T, MatcherFunc, OnAccept> Render for Finder<T, MatcherFunc, OnAccept>
where
    T: Send + Sync + PartialEq + PaletteItem + 'static,
    MatcherFunc: Fn(&Arc<T>, &mut App) -> Utf32String + 'static,
    OnAccept: Fn(&Arc<T>, &mut App) + 'static,
{
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::caching::meliora_cache;

        let display_list = self.display_list.clone();
        let extra_items = self.extra_items.clone();
        let views_model = self.views_model.clone();
        let render_counter = self.render_counter.clone();
        let current_selection = self.current_selection.clone();
        let weak_finder = cx.weak_entity();

        use crate::util::prune_views;

        // 每次渲染只 prune 一次（首行触发；闭包随渲染每帧重建，Cell 天然
        // 逐帧复位），render_counter 仍逐行推进，band 演化与原逐行调用一致，
        // 删除集合与现状一致（同 table.rs 的 prune_gate）
        let prune_gate = Cell::new(false);

        let total_items = extra_items.len() + display_list.len();
        let query_text = &self.query;

        div()
            .w_full()
            .h_full()
            .image_cache(meliora_cache("finder-cache", 50))
            .id("finder")
            .flex()
            .p(SPACE_XS)
            .when(total_items == 0, |el| {
                el.child(empty_search(query_text, cx))
            })
            .when(total_items > 0, move |el| {
                el.child(
                    list(self.list_state.clone(), move |idx, _, cx| {
                        if prune_gate.replace(true) {
                            render_counter.update(cx, |m, _| *m = idx);
                        } else {
                            prune_views(&views_model, &render_counter, idx, cx);
                        }

                        let extras_len = extra_items.len();
                        if idx < extras_len {
                            render_extra_item(
                                &extra_items[idx],
                                idx,
                                &views_model,
                                &current_selection,
                                &weak_finder,
                                cx,
                            )
                        } else {
                            let display_idx = idx - extras_len;
                            match display_list.get(display_idx) {
                                Some(DisplayEntry::Header(header)) => render_header(header, cx),
                                Some(DisplayEntry::Item(item)) => render_item(
                                    item,
                                    idx,
                                    &views_model,
                                    &current_selection,
                                    &weak_finder,
                                    cx,
                                ),
                                Some(DisplayEntry::ShowMore(_, count)) => render_show_more(
                                    idx,
                                    *count,
                                    extras_len,
                                    &current_selection,
                                    &weak_finder,
                                    cx,
                                ),
                                None => div().into_any_element(),
                            }
                        }
                    })
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .w_full()
                    .h_full(),
                )
            })
    }
}

#[inline(never)]
fn empty_search(query_text: &str, cx: &App) -> Div {
    let theme = cx.global::<Theme>();
    let is_searching = !query_text.trim().is_empty();
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(14.0))
        .py(px(40.0))
        .child(
            div()
                .size(px(52.0))
                .rounded_full()
                .bg(Rgba::new(1.0, 1.0, 1.0, 0.04))
                .border_1()
                .border_color(Rgba::new(1.0, 1.0, 1.0, 0.08))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    crate::components::icons::icon(crate::components::icons::SEARCH)
                        .size(px(24.0))
                        .text_color(theme.text_secondary),
                ),
        )
        .child(
            div()
                .text_sm()
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(theme.text)
                .child(if is_searching {
                    tr!(
                        "SEARCH_NO_RESULTS_FOR_QUERY",
                        "No results for \"{{query}}\"",
                        query = query_text
                    )
                } else {
                    tr!(
                        "SEARCH_EMPTY_HINT",
                        "Type a song, album, or artist to search the library and online music"
                    )
                }),
        )
        .child(
            div()
                .text_xs()
                .text_color(theme.text_secondary)
                .child(if is_searching {
                    tr!(
                        "SEARCH_NO_RESULTS_HINT",
                        "Try a shorter keyword, or check for typos"
                    )
                } else {
                    tr!(
                        "SEARCH_EMPTY_HINT_SECONDARY",
                        "Pinyin initial search and instant online matching supported"
                    )
                }),
        )
}

fn render_header(header: &I18nString, cx: &mut App) -> AnyElement {
    let theme = cx.global::<Theme>();
    div()
        .w_full()
        .px(px(10.0))
        .py(SPACE_XS)
        .text_xs()
        .font_weight(FontWeight::BOLD)
        .text_color(theme.text_secondary)
        .child(SharedString::from(header.clone()))
        .into_any_element()
}

fn render_extra_item<T, MatcherFunc, OnAccept>(
    extra: &ExtraItem,
    idx: usize,
    views_model: &ViewsModel<T, MatcherFunc, OnAccept>,
    current_selection: &Entity<usize>,
    weak_finder: &WeakEntity<Finder<T, MatcherFunc, OnAccept>>,
    cx: &mut App,
) -> AnyElement
where
    T: Send + Sync + PartialEq + PaletteItem + 'static,
    MatcherFunc: Fn(&Arc<T>, &mut App) -> Utf32String + 'static,
    OnAccept: Fn(&Arc<T>, &mut App) + 'static,
{
    use crate::util::create_or_retrieve_view;

    let current_selection = current_selection.clone();
    let weak_finder = weak_finder.clone();
    let extra = extra.clone();

    div()
        .w_full()
        .child(create_or_retrieve_view(
            views_model,
            idx,
            move |cx| {
                FinderItem::new_extra(
                    cx,
                    ("finder-extra-item", idx),
                    idx,
                    &current_selection,
                    weak_finder.clone(),
                    extra.clone(),
                )
            },
            cx,
        ))
        .into_any_element()
}

fn render_item<T, MatcherFunc, OnAccept>(
    item: &Arc<T>,
    idx: usize,
    views_model: &ViewsModel<T, MatcherFunc, OnAccept>,
    current_selection: &Entity<usize>,
    weak_finder: &WeakEntity<Finder<T, MatcherFunc, OnAccept>>,
    cx: &mut App,
) -> AnyElement
where
    T: Send + Sync + PartialEq + PaletteItem + 'static,
    MatcherFunc: Fn(&Arc<T>, &mut App) -> Utf32String + 'static,
    OnAccept: Fn(&Arc<T>, &mut App) + 'static,
{
    use crate::util::create_or_retrieve_view;

    let item: Arc<T> = item.clone();
    let current_selection = current_selection.clone();
    let weak_finder = weak_finder.clone();

    div()
        .w_full()
        .child(create_or_retrieve_view(
            views_model,
            idx,
            move |cx| {
                FinderItem::new(
                    cx,
                    ("finder-item", idx),
                    &item,
                    idx,
                    &current_selection,
                    weak_finder.clone(),
                    item.clone(),
                )
            },
            cx,
        ))
        .into_any_element()
}

fn render_show_more<T, MatcherFunc, OnAccept>(
    idx: usize,
    count: usize,
    extras_len: usize,
    current_selection: &Entity<usize>,
    weak_finder: &WeakEntity<Finder<T, MatcherFunc, OnAccept>>,
    cx: &mut App,
) -> AnyElement
where
    T: Send + Sync + PartialEq + PaletteItem + 'static,
    MatcherFunc: Fn(&Arc<T>, &mut App) -> Utf32String + 'static,
    OnAccept: Fn(&Arc<T>, &mut App) + 'static,
{
    let weak = weak_finder.clone();
    let is_selected = *current_selection.read(cx) == idx;
    show_more_row(idx, count, is_selected, cx.global::<Theme>())
        .on_click(move |_, _, cx| {
            // 行可能比 finder 实体活得久（面板销毁后的末帧点击）：死弱引用
            // 按 no-op 处理——release 是 panic=abort，任何 panic 都是全进程终止。
            _ = weak.update(cx, |finder, cx| {
                let display_idx = idx.saturating_sub(extras_len);
                if let Some(DisplayEntry::ShowMore(cat, _)) = finder.display_list.get(display_idx) {
                    finder.expand_category(cat.clone(), cx);
                }
            });
        })
        .into_any_element()
}

#[inline(never)]
fn show_more_row(idx: usize, count: usize, is_selected: bool, theme: &Theme) -> Stateful<Div> {
    let remaining = count.saturating_sub(MAX_VISIBLE_PER_CATEGORY);
    div()
        .w_full()
        .px(px(10.0))
        .py(px(6.0))
        .text_xs()
        .text_color(theme.text_secondary)
        .cursor_pointer()
        .id(("finder-show-more", idx))
        .border_1()
        .hover(|this| {
            this.bg(theme.palette_item_hover)
                .border_color(theme.palette_item_border_hover)
        })
        .when(is_selected, |this| {
            this.bg(theme.palette_item_hover)
                .border_color(theme.palette_item_border_hover)
        })
        .rounded(px(theme.radius_md))
        .child(trn!(
            "PALETTE_SHOW_MORE",
            "Show {{count}} more...",
            "Show {{count}} more...",
            count = remaining
        ))
}

type OnAcceptOverride = Option<Arc<dyn Fn(&mut App)>>;

pub(crate) struct FinderItem<T, MatcherFunc, OnAccept>
where
    T: Send + Sync + PartialEq + PaletteItem + 'static,
    MatcherFunc: Fn(&Arc<T>, &mut App) -> Utf32String + 'static,
    OnAccept: Fn(&Arc<T>, &mut App) + 'static,
{
    id: ElementId,
    left: Option<FinderItemLeft>,
    middle: SharedString,
    right: Option<SharedString>,
    idx: usize,
    current_selection: usize,
    is_enabled: bool,
    weak_parent: WeakEntity<Finder<T, MatcherFunc, OnAccept>>,
    item_data: Option<Arc<T>>,
    on_accept_override: OnAcceptOverride,
}

#[derive(Clone)]
pub enum FinderItemLeft {
    Text(SharedString),
    Icon(SharedString),
    Image(SharedString),
}

impl<T, MatcherFunc, OnAccept> FinderItem<T, MatcherFunc, OnAccept>
where
    T: Send + Sync + PartialEq + PaletteItem + 'static,
    MatcherFunc: Fn(&Arc<T>, &mut App) -> Utf32String + 'static,
    OnAccept: Fn(&Arc<T>, &mut App) + 'static,
{
    /// 两个构造器共享的选择观察者：一行的渲染输出只取决于 "selected"，所以只有这个谓词翻转时
    /// 才需要重绘；方向键移动会广播给每一行，若不这样就有 N-2 行为毫无视觉变化的东西重渲染。
    fn observe_selection_flip(cx: &mut Context<Self>, current_selection: &Entity<usize>) {
        cx.observe(
            current_selection,
            |this: &mut Self, selection_model, cx: &mut Context<Self>| {
                let sel = *selection_model.read(cx);
                let was_selected = this.current_selection == this.idx;
                let is_selected = sel == this.idx;
                this.current_selection = sel;
                if was_selected != is_selected {
                    cx.notify();
                }
            },
        )
        .detach();
    }

    pub fn new(
        cx: &mut App,
        id: impl Into<ElementId>,
        item: &Arc<T>,
        idx: usize,
        current_selection: &Entity<usize>,
        weak_parent: WeakEntity<Finder<T, MatcherFunc, OnAccept>>,
        item_data: Arc<T>,
    ) -> Entity<Self> {
        cx.new(|cx| {
            Self::observe_selection_flip(cx, current_selection);

            let left = item.left_content(cx);
            let middle = item.middle_content(cx);
            let right = item.right_content(cx);
            let is_enabled = item.is_enabled(cx);

            Self {
                id: id.into(),
                left,
                middle,
                right,
                idx,
                current_selection: *current_selection.read(cx),
                is_enabled,
                weak_parent,
                item_data: Some(item_data),
                on_accept_override: None,
            }
        })
    }

    pub fn new_extra(
        cx: &mut App,
        id: impl Into<ElementId>,
        idx: usize,
        current_selection: &Entity<usize>,
        weak_parent: WeakEntity<Finder<T, MatcherFunc, OnAccept>>,
        extra: ExtraItem,
    ) -> Entity<Self> {
        cx.new(|cx| {
            Self::observe_selection_flip(cx, current_selection);

            Self {
                id: id.into(),
                left: extra.left.clone(),
                middle: extra.middle.clone(),
                right: extra.right.clone(),
                idx,
                current_selection: *current_selection.read(cx),
                is_enabled: true,
                weak_parent,
                item_data: None,
                on_accept_override: Some(extra.on_accept.clone()),
            }
        })
    }
}

/// 四种面板共用同一份行布局，点击和右键回调继续使用各自的条目类型。
#[inline(never)]
fn finder_row(
    id: ElementId,
    left: Option<FinderItemLeft>,
    middle: SharedString,
    right: Option<SharedString>,
    is_enabled: bool,
    is_selected: bool,
    theme: &Theme,
) -> Stateful<Div> {
    div()
        .px(px(10.0))
        .py(px(6.0))
        .flex()
        .flex_row()
        .items_center()
        .when(is_enabled, |this| this.cursor_pointer())
        .when(!is_enabled, |this| this.cursor_default().opacity(0.5))
        .id(id)
        .border_1()
        .when(is_enabled, |this| {
            this.hover(|this| {
                this.bg(theme.palette_item_hover)
                    .border_color(theme.palette_item_border_hover)
            })
            .active(|this| {
                this.bg(theme.palette_item_active)
                    .border_color(theme.palette_item_border_active)
            })
        })
        .when(is_selected && is_enabled, |this| {
            this.bg(theme.palette_item_hover)
                .border_color(theme.palette_item_border_hover)
        })
        .rounded(px(theme.radius_md))
        .when_some(left, |div_outer, left| {
            div_outer.child(match left {
                FinderItemLeft::Text(text) => div()
                    .px(px(6.0))
                    .py(px(1.5))
                    .rounded_sm()
                    .bg(theme.background_secondary)
                    .border_1()
                    .border_color(theme.border_color)
                    .text_ellipsis()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.text_secondary)
                    .mr(SPACE_SM)
                    .child(text),
                FinderItemLeft::Icon(icon_name) => {
                    use crate::components::icons::icon_shared;
                    div()
                        .child(icon_shared(icon_name).w(px(16.0)).h(px(16.0)))
                        .mr(SPACE_SM)
                }
                FinderItemLeft::Image(image_path) => div()
                    .rounded(px(2.0))
                    .bg(theme.album_art_background)
                    .shadow_sm()
                    .w(px(16.0))
                    .h(px(16.0))
                    .flex_shrink_0()
                    .mr(SPACE_SM)
                    .child(img(image_path).w(px(16.0)).h(px(16.0)).rounded(px(2.0))),
            })
        })
        .child(
            div()
                .flex_shrink(1.0)
                .font_weight(FontWeight::BOLD)
                .text_sm()
                .overflow_hidden()
                .text_ellipsis()
                .child(middle),
        )
        .when_some(right, |div_outer, right| {
            div_outer.child(
                div()
                    .ml_auto()
                    .px(SPACE_SM)
                    .py(px(2.0))
                    .rounded(px(5.0))
                    .border_1()
                    .border_color(theme.elevated_border_color)
                    .bg(theme.elevated_background)
                    .shadow_sm()
                    .text_size(px(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.text_secondary)
                    .child(right),
            )
        })
}

impl<T, MatcherFunc, OnAccept> Render for FinderItem<T, MatcherFunc, OnAccept>
where
    T: Send + Sync + PartialEq + PaletteItem + 'static,
    MatcherFunc: Fn(&Arc<T>, &mut App) -> Utf32String + 'static,
    OnAccept: Fn(&Arc<T>, &mut App) + 'static,
{
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<Theme>();

        let weak_parent = self.weak_parent.clone();
        let item_data = self.item_data.clone();
        let on_accept_override = self.on_accept_override.clone();
        let is_enabled = self.is_enabled;

        let item = finder_row(
            self.id.clone(),
            self.left.clone(),
            self.middle.clone(),
            self.right.clone(),
            is_enabled,
            self.current_selection == self.idx,
            theme,
        )
        .on_click(cx.listener({
            let item_data = item_data.clone();
            move |_, _, _, cx| {
                if !is_enabled {
                    return;
                }

                if let Some(override_fn) = on_accept_override.as_deref() {
                    override_fn(cx);
                } else if let Some(parent) = weak_parent.upgrade()
                    && let Some(item) = item_data.as_ref()
                {
                    parent.update(cx, |finder, cx| {
                        (finder.on_accept)(item, cx);
                    });
                }
            }
        }))
        .on_aux_click(move |ev, _, cx| {
            if ev.is_middle_click()
                && let Some(item) = item_data.as_ref()
            {
                item.on_middle_click(cx);
            }
        });

        let context_menu = self
            .item_data
            .as_ref()
            .and_then(|v| v.context_menu(window, cx));

        if let Some(menu_builder) = context_menu {
            context((self.id.clone(), "context_menu"))
                .with(item)
                .menu_on_open(move |window, cx| menu_builder(window, cx))
                .into_any_element()
        } else {
            item.into_any_element()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DisplayEntry, FinderItemLeft, IndexUpdate, IndexedItem, MAX_VISIBLE_PER_CATEGORY,
        PaletteItem, build_display_list, index_update, inject_item, same_items, stable_matches,
    };
    use cntp_i18n::I18nString;
    use gpui::{App, SharedString};
    use std::sync::Arc;

    use nucleo::{
        Config, Matcher, Nucleo, Utf32String,
        pattern::{CaseMatching, Normalization},
    };
    use tokio::sync::mpsc::channel;

    fn arcs(n: usize) -> Vec<Arc<u32>> {
        (0..n as u32).map(Arc::new).collect()
    }

    fn matcher_with(items: &[Arc<u32>]) -> Nucleo<IndexedItem> {
        let matcher = Nucleo::<IndexedItem>::new(Config::DEFAULT, Arc::new(|| {}), Some(1), 1);
        let injector = matcher.injector();
        for item in items {
            inject_item(&injector, item.clone(), Utf32String::from("same"));
        }
        matcher
    }

    #[test]
    fn restart_keeps_the_previous_snapshot_until_new_matches_are_ready() {
        let items = arcs(2);
        let mut matcher = matcher_with(&items);
        let wait_for_match = |matcher: &mut Nucleo<IndexedItem>| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while matcher.tick(10).running {
                assert!(std::time::Instant::now() < deadline, "matcher timed out");
            }
            stable_matches::<u32>(matcher)
        };
        let original = wait_for_match(&mut matcher);
        assert!(same_items(&items, &original));

        matcher.restart(false);
        let replacement = Arc::new(42_u32);
        inject_item(
            &matcher.injector(),
            replacement.clone(),
            Utf32String::from("new"),
        );
        assert!(same_items(&original, &stable_matches(&matcher)));
        assert!(same_items(&[replacement], &wait_for_match(&mut matcher)));
    }

    #[test]
    fn identical_set_is_a_noop_append() {
        let current = Arc::new(arcs(4));
        let rebuilt = Arc::new(current.as_ref().clone());
        assert_eq!(index_update(&current, &rebuilt, 4), IndexUpdate::Append);
    }

    #[test]
    fn online_refresh_leaves_partial_injection_running() {
        let current = Arc::new(arcs(4));
        let forwarded = current.clone();
        assert_eq!(
            index_update(&current, &forwarded, 2),
            IndexUpdate::Unchanged
        );
    }

    #[test]
    fn only_the_injected_prefix_must_match() {
        let current = Arc::new(arcs(4));
        let mut next = current[..2].to_vec();
        next.push(Arc::new(42));
        let next = Arc::new(next);
        assert_eq!(index_update(&current, &next, 2), IndexUpdate::Append);
        assert_eq!(index_update(&current, &next, 3), IndexUpdate::Restart);
    }

    #[test]
    fn growing_set_is_append_only() {
        let next = Arc::new(arcs(6));
        let current = Arc::new(next[..4].to_vec());
        assert_eq!(index_update(&current, &next, 4), IndexUpdate::Append);
    }

    #[test]
    fn shrinking_set_needs_restart() {
        let current = Arc::new(arcs(4));
        let next = Arc::new(current[..3].to_vec());
        assert_eq!(index_update(&current, &next, 4), IndexUpdate::Restart);
    }

    #[test]
    fn middle_insert_needs_restart() {
        let current = Arc::new(arcs(2));
        let next = Arc::new(vec![current[0].clone(), Arc::new(99), current[1].clone()]);
        assert_eq!(index_update(&current, &next, 2), IndexUpdate::Restart);
    }

    #[test]
    fn same_values_but_new_arcs_needs_restart() {
        // 值相等但指针不同 ⇒ 索引里的条目仍是旧的，必须重注入。
        let current = Arc::new(arcs(3));
        let next = Arc::new(arcs(3));
        assert_eq!(index_update(&current, &next, 3), IndexUpdate::Restart);
    }

    #[test]
    fn empty_injected_is_append_only_from_zero() {
        let current = Arc::new(Vec::new());
        let next = Arc::new(arcs(3));
        assert_eq!(index_update(&current, &next, 0), IndexUpdate::Append);
    }

    #[test]
    fn cjk_full_word_scores_against_online_text() {
        // 在线结果的匹配文本与生产路径一致（"歌名 歌手"）；若 nucleo 能匹配
        // 完整中文词，则「长词空结果」只可能来自列表未刷新/结果被二次淘汰。
        let (sender, _receiver) = channel(10);
        let notify = Arc::new(move || {
            let _ = sender.try_send(());
        });
        let mut nucleo: Nucleo<u32> = Nucleo::new(Config::DEFAULT, notify, None, 1);
        nucleo
            .pattern
            .reparse(0, "晴天", CaseMatching::Smart, Normalization::Smart, false);
        let mut matcher = Matcher::new(Config::DEFAULT);
        let haystack = Utf32String::from("晴天 周杰伦");
        assert!(
            nucleo
                .pattern
                .column_pattern(0)
                .score(haystack.slice(..), &mut matcher)
                .is_some()
        );
    }

    // ---- build_display_list 分类展示规则（纯函数，R29/R30 两轮深审点名零测试）----

    /// 最小 PaletteItem fixture：只带分类与序号，content 三件套给哑实现
    /// （build_display_list 只消费 category()）。
    struct TestItem {
        id: usize,
        category: Option<I18nString>,
    }

    impl PaletteItem for TestItem {
        fn left_content(&self, _cx: &mut App) -> Option<FinderItemLeft> {
            None
        }
        fn middle_content(&self, _cx: &mut App) -> SharedString {
            SharedString::from(format!("item{}", self.id))
        }
        fn right_content(&self, _cx: &mut App) -> Option<SharedString> {
            None
        }
        fn category(&self) -> Option<I18nString> {
            self.category.clone()
        }
    }

    fn item(id: usize, category: &str) -> Arc<TestItem> {
        Arc::new(TestItem {
            id,
            category: Some(I18nString::from(category.to_string())),
        })
    }

    fn uncat(id: usize) -> Arc<TestItem> {
        Arc::new(TestItem { id, category: None })
    }

    fn cat(entries: &[DisplayEntry<TestItem>], name: &str) -> bool {
        entries
            .iter()
            .any(|e| matches!(e, DisplayEntry::Header(c) if c.as_ref() == name))
    }

    /// 无分类条目：直接平铺 Item 列表，无 Header 无 ShowMore。
    #[test]
    fn uncategorized_matches_render_flat() {
        let matches = vec![uncat(0), uncat(1)];
        let out = build_display_list(&matches, &[], false);
        assert_eq!(out.len(), 2);
        assert!(matches!(out[0], DisplayEntry::Item(_)));
        assert!(matches!(out[1], DisplayEntry::Item(_)));
    }

    /// 未分类条目前置、分类按首次出现序分组、组内保持匹配序。
    #[test]
    fn categories_group_in_first_seen_order_with_uncategorized_first() {
        // 匹配序：A1, 无分类, B1, A2 —— 展示序：无分类 → Header(A) A1 A2 → Header(B) B1
        let matches = vec![item(1, "A"), uncat(0), item(3, "B"), item(2, "A")];
        let out = build_display_list(&matches, &[], false);
        assert!(cat(&out, "A") && cat(&out, "B"));
        let ids: Vec<usize> = out
            .iter()
            .filter_map(|e| match e {
                DisplayEntry::Item(i) => Some(i.id),
                _ => None,
            })
            .collect();
        assert_eq!(ids, vec![0, 1, 2, 3], "未分类前置 + 组内保持匹配序");
        assert!(matches!(out.first(), Some(DisplayEntry::Item(i)) if i.id == 0));
    }

    /// 超过 MAX_VISIBLE_PER_CATEGORY 的组折叠并尾随 ShowMore(组名, 总数)。
    #[test]
    fn oversized_category_folds_with_show_more() {
        let matches: Vec<_> = (0..8).map(|i| item(i, "A")).collect();
        let out = build_display_list(&matches, &[], false);
        let items = out
            .iter()
            .filter(|e| matches!(e, DisplayEntry::Item(_)))
            .count();
        assert_eq!(items, MAX_VISIBLE_PER_CATEGORY);
        assert!(
            out.iter()
                .any(|e| matches!(e, DisplayEntry::ShowMore(_, 8))),
            "折叠组尾随 ShowMore(组名, 总数)"
        );
        // 展开同组：全量出、无 ShowMore
        let expanded = vec![I18nString::from("A")];
        let out = build_display_list(&matches, &expanded, false);
        assert_eq!(
            out.iter()
                .filter(|e| matches!(e, DisplayEntry::Item(_)))
                .count(),
            8
        );
        assert!(!out.iter().any(|e| matches!(e, DisplayEntry::ShowMore(..))));
        // expand_all 等效于把所有组放进 expanded_categories
        let out = build_display_list(&matches, &[], true);
        assert_eq!(
            out.iter()
                .filter(|e| matches!(e, DisplayEntry::Item(_)))
                .count(),
            8
        );
    }

    /// 不超过上限的组即使未展开也全量出、无 ShowMore。
    #[test]
    fn small_categories_never_fold() {
        let matches = vec![item(0, "A"), item(1, "A"), item(2, "B")];
        let out = build_display_list(&matches, &[], false);
        assert_eq!(
            out.iter()
                .filter(|e| matches!(e, DisplayEntry::Item(_)))
                .count(),
            3
        );
        assert!(!out.iter().any(|e| matches!(e, DisplayEntry::ShowMore(..))));
    }
}

// --- 调色板条目的库域实现（Phase B5 自 bin 迁入）---
// TrackList 是 add-to-playlist 调色板的选区快照形态；PaletteItem 的两个 impl
// 原在 bin，但 trait 定义在 member 且 Playlist 是 meliora-library 类型——孤儿
// 规则下实现必须落在 trait 所在 crate。TrackList 随迁（bin 的对话框逻辑经
// import 使用），方法可见性放宽 pub。
use crate::components::icons::{PLAYLIST, STAR_FILLED};
use meliora_library::types::{Playlist, PlaylistTarget, PlaylistType};

#[derive(Clone, Debug, PartialEq)]
pub enum TrackList {
    Single(i64),
    // 共享形态：对话框每一行都对选区做快照，而快照里的 ids 从不被读回（accept 读的是
    // 活列表），所以给每行发一份新的 Vec clone 就是 O(歌单数 x 选区数) 的死数据。
    Multi(Arc<[i64]>),
}

impl TrackList {
    pub fn from_ids(ids: Vec<i64>) -> Self {
        if ids.len() == 1 {
            TrackList::Single(ids[0])
        } else {
            TrackList::Multi(ids.into())
        }
    }

    pub fn first(&self) -> i64 {
        match self {
            TrackList::Single(id) => *id,
            // 空的 multi 列表是专辑流程的初始状态：它的曲目 ids 在对话框打开之后才由
            // 后台加载。曲目 id 0 在数据库中绝不可能存在，所以它退化到「不在歌单里」
            // 分支，而不是在索引上 panic。
            TrackList::Multi(ids) => ids.first().copied().unwrap_or(0),
        }
    }

    pub fn is_multi(&self) -> bool {
        matches!(self, TrackList::Multi(ids) if ids.len() > 1)
    }

    pub fn ids(&self) -> &[i64] {
        match self {
            TrackList::Single(id) => std::slice::from_ref(id),
            TrackList::Multi(ids) => ids,
        }
    }
}

impl PaletteItem for (TrackList, PlaylistTarget, bool) {
    fn left_content(&self, cx: &mut App) -> Option<FinderItemLeft> {
        self.1.left_content(cx)
    }

    fn middle_content(&self, _cx: &mut App) -> SharedString {
        if self.0.is_multi() || !self.2 {
            tr!(
                "ADD_TO_SELECTED_PLAYLIST",
                "Add to {{name}}",
                name = self.1.name.0.as_str()
            )
            .into()
        } else {
            tr!(
                "REMOVE_FROM_SELECTED_PLAYLIST",
                "Remove from {{name}}",
                name = self.1.name.0.as_str()
            )
            .into()
        }
    }

    fn right_content(&self, cx: &mut App) -> Option<SharedString> {
        self.1.right_content(cx)
    }
}

impl PaletteItem for Playlist {
    fn left_content(&self, _: &mut App) -> Option<FinderItemLeft> {
        Some(FinderItemLeft::Icon(match self.playlist_type {
            PlaylistType::User => PLAYLIST.into(),
            PlaylistType::System => STAR_FILLED.into(),
        }))
    }

    fn middle_content(&self, _: &mut App) -> SharedString {
        tr!(
            "UPDATE_PLAYLIST",
            "Update {{name}}",
            name = self.name.0.as_str()
        )
        .into()
    }

    fn right_content(&self, _: &mut App) -> Option<SharedString> {
        None
    }
}

impl PaletteItem for PlaylistTarget {
    fn left_content(&self, _: &mut App) -> Option<FinderItemLeft> {
        Some(FinderItemLeft::Icon(match self.playlist_type {
            PlaylistType::User => PLAYLIST.into(),
            PlaylistType::System => STAR_FILLED.into(),
        }))
    }

    fn middle_content(&self, _: &mut App) -> SharedString {
        tr!("UPDATE_PLAYLIST", name = self.name.0.as_str()).into()
    }

    fn right_content(&self, _: &mut App) -> Option<SharedString> {
        None
    }
}
