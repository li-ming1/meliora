//! 命令面板 / 搜索列表的通用基座：nucleo 匹配、分组渲染与键盘导航。
//!
//! 契约：项类型由 `PaletteItem` 提供（实现与 trait 同 crate，孤儿规则）；列表一律虚拟化。
//! 具体业务面板（命令、歌单、榜单）只提供数据和动作，不自行实现匹配与滚动。
use std::{cell::Cell, marker::PhantomData, rc::Rc, sync::Arc, time::Duration};

use crate::design::{SPACE_SM, SPACE_XS};
use cntp_i18n::{I18nString, tr, trn};
use gpui::{
    AnyElement, App, AppContext, Context, ElementId, Entity, EventEmitter, FontWeight,
    InteractiveElement, IntoElement, ListAlignment, ListState, ParentElement, Render, Rgba,
    SharedString, StatefulInteractiveElement, Styled, WeakEntity, Window, div, img, list,
    prelude::FluentBuilder, px,
};
use nucleo::{
    Config, Matcher, Nucleo, Utf32String,
    pattern::{CaseMatching, Normalization},
};
use rustc_hash::FxHashMap;
use tokio::sync::mpsc::channel;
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

/// 分帧注入的在途状态：`items[next..]` 是尚未推入 matcher 的稳定条目。
/// `generation` 与 Finder 的 `injection_generation` 对账，换代后旧任务退场。
struct PendingInjection<T> {
    items: Vec<Arc<T>>,
    next: usize,
    generation: u64,
}

/// 条目列表的指针相等判定：同样的 `Arc` 同样的顺序就是同样的条目，从而避免每 25ms 一次
/// matcher 轮询上做深 `PartialEq` 遍历（逐项 String 比较）。
fn same_items<T>(a: &[Arc<T>], b: &[Arc<T>]) -> bool {
    a.len() == b.len() && a.iter().zip(b.iter()).all(|(a, b)| Arc::ptr_eq(a, b))
}

/// `stable` 复现了 `injected` 多长的前缀，以及新集合是否为已注入集合的**纯追加**。
///
/// 返回 `(common, append_only)`：`append_only == true` 表示 `injected` 整体是
/// `stable` 的前缀，此时 matcher 无需 `restart`、只需推入 `stable[common..]`。
///
/// 判据必须是"注入项被**完整**复现"（`common == injected.len()`），而不是"没遇到
/// 指针不等"：后者会把"已注入项耗尽、后面全是新条目"这种最典型的追加误判成不匹配。
/// 2026-10-21 之前就是这个形状——`None`（耗尽）与 `Some(不相等)` 共用一个 arm，
/// 于是任何**增长**的列表都走 restart + 全量重注入，纯追加分支只在"集合完全不变"
/// 时才会命中，等于从没生效过。
fn common_prefix<T>(injected: &[Arc<T>], stable: &[Arc<T>]) -> (usize, bool) {
    let mut common = 0;
    while common < injected.len() && common < stable.len() {
        if !Arc::ptr_eq(&injected[common], &stable[common]) {
            return (common, false);
        }
        common += 1;
    }
    // 注入项全被复现 ⇒ 纯追加（或完全不变）；否则是删除/重排 ⇒ 必须 restart。
    (common, common == injected.len())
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
    matcher: Nucleo<Arc<T>>,
    views_model: ViewsModel<T, MatcherFunc, OnAccept>,
    render_counter: Entity<usize>,
    last_match: Vec<Arc<T>>,
    /// 当前注入 matcher 的稳定条目，用于对账更新：纯追加的变化只推入新的尾部，而不重建整个
    /// matcher（见 `set_items`）。
    injected: Vec<Arc<T>>,
    /// 稳定条目的搜索文本构造器：分帧注入跨帧推进时需要它（`set_items` 的调用方
    /// 只借不存，故这里存一份 Arc）。
    item_display: Arc<MatcherFunc>,
    /// 在途的分帧注入（非纯追加的大集重注入）：matcher 已 restart，条目按每帧
    /// [`INJECTION_CHUNK`] 条推进，避免大库重扫/首载时一次数十到数百 ms 的 UI
    /// 线程长任务。`None` = 没有在途注入。
    pending_injection: Option<PendingInjection<T>>,
    /// 每次启动新的分帧注入都递增；在途任务发现世代不符即自行退场（被更新的
    /// `set_items` 取代，不与新注入交错推同一批条目）。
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
    phantom: PhantomData<MatcherFunc>,
}

impl<T, MatcherFunc, OnAccept> Finder<T, MatcherFunc, OnAccept>
where
    T: Send + Sync + PartialEq + PaletteItem + 'static,
    MatcherFunc: Fn(&Arc<T>, &mut App) -> Utf32String + 'static,
    OnAccept: Fn(&Arc<T>, &mut App) + 'static,
{
    pub fn new(
        cx: &mut App,
        items: Vec<Arc<T>>,
        get_item_display: Arc<MatcherFunc>,
        on_accept: Arc<OnAccept>,
    ) -> Entity<Self> {
        cx.new(|cx| {
            let config = Config::DEFAULT;

            // 建立通知通道
            let (sender, mut receiver) = channel(10);
            let notify = Arc::new(move || {
                // 通道满了也无所谓，反正本来就要更新
                _ = sender.try_send(());
            });

            let views_model = cx.new(|_| FxHashMap::default());
            let render_counter = cx.new(|_| 0);

            let dynamic_matcher = Matcher::new(config.clone());
            let matcher = Nucleo::new(config, notify, None, 1);
            let injector = matcher.injector();

            // 稳定条目注入 matcher 索引；易变的（例如在线搜索结果）改为与当前查询比对
            // ——见 `set_items`。
            let mut injected = Vec::with_capacity(items.len());
            let mut dynamic_items = Vec::new();
            for item in &items {
                let search_text = (get_item_display)(item, cx);
                if item.is_volatile() {
                    dynamic_items.push((item.clone(), search_text));
                } else {
                    trace!("Injecting item with search text: '{search_text}'");
                    injector.push(item.clone(), move |_v, dest| {
                        dest[0] = search_text;
                    });
                    injected.push(item.clone());
                }
            }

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

            // 处理条目列表更新
            let get_item_display_for_updates = get_item_display.clone();
            cx.subscribe(&cx.entity(), move |this, _, items: &Vec<Arc<T>>, cx| {
                this.set_items(items, &get_item_display_for_updates, cx);

                cx.notify();
            })
            .detach();

            let current_selection = cx.new(|_| 0);

            Self {
                query: String::new(),
                matcher,
                views_model,
                last_match: Vec::new(),
                injected,
                item_display: get_item_display,
                pending_injection: None,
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
                phantom: PhantomData,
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

    /// 用新的条目列表对账 matcher。稳定条目注入 nucleo，索引跨更新保持纯追加：只有稳定集
    /// 内部发生变化（本地索引重载、库重扫描）才触发完整 `restart` + 重新注入。易变条目
    /// （例如在线搜索结果，每次查询变化都整体替换）永不进索引——它们连同搜索文本存在这里，
    /// 在 `get_matches` 里与当前查询打分，于是刷新它们的成本是 O(易变条目数)，
    /// 而不是一次索引重建。
    ///
    /// 大集的全新注入（本地索引首载/重扫，10 万条库上是数十到数百 ms 的 UI
    /// 线程工作）走分帧推进：matcher 先 restart，条目按每帧
    /// [`INJECTION_CHUNK`] 条推入，注入期间匹配结果逐步增长、轮询循环照常
    /// 刷新展示——用户看到列表填起来，而不是一次长卡顿。世代守卫保证更新的
    /// `set_items` 到达时在途注入立即作废。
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

    fn set_items(
        &mut self,
        items: &[Arc<T>],
        get_item_display: &Arc<MatcherFunc>,
        cx: &mut Context<Self>,
    ) {
        // 分帧注入跨帧要用构造器，先存一份（调用方只借不存）。
        self.item_display = get_item_display.clone();

        self.dynamic_items.clear();
        self.dynamic_items.extend(
            items
                .iter()
                .filter(|item| item.is_volatile())
                .map(|item| (item.clone(), (self.item_display)(item, cx))),
        );

        // 稳定条目（易变条目不进索引，只与当前查询比对）。
        let stable: Vec<Arc<T>> = items
            .iter()
            .filter(|item| !item.is_volatile())
            .cloned()
            .collect();

        // 新稳定条目能复现当前已注入前缀的多少（同样的 `Arc`、同样的相对顺序）。
        let (common, append_only) = common_prefix(&self.injected, &stable);

        if !append_only {
            self.matcher.restart(false);
        }

        // 换代：在途的分帧注入（若有）就此作废——其任务下次醒来发现世代不符
        // 即退场，不会与新注入交错推同一批条目。
        self.injection_generation = self.injection_generation.wrapping_add(1);
        let generation = self.injection_generation;
        self.pending_injection = None;

        self.injected.clear();
        // 纯追加时前缀已在 matcher 里，只需推新尾部；否则（restart 后）从零推。
        let skip = if append_only { common } else { 0 };
        let fresh = stable.len() - skip;

        if fresh > INJECTION_SYNC_MAX {
            if skip > 0 {
                // 前缀已在 matcher 里：`injected` 先收回前缀，分帧注入只追加
                // 尾部——否则注入完成后 `injected` 缺前缀，之后的对账永远判
                // 不出纯追加，白丢这份优化。
                self.injected = stable[..skip].to_vec();
            }
            self.pending_injection = Some(PendingInjection {
                items: stable,
                next: skip,
                generation,
            });
            self.spawn_injection(cx);
            self.refresh_matches(cx);
            return;
        }

        let injector = self.matcher.injector();
        for item in &stable[skip..] {
            let search_text = (self.item_display)(item, cx);
            injector.push(item.clone(), move |_v, dest| {
                dest[0] = search_text;
            });
        }
        self.injected = stable;
        self.refresh_matches(cx);
    }

    /// 启动分帧注入任务：每帧推一批（[`inject_chunk`]），推完或世代作废即退场。
    /// 任务跟随 Finder 实体生命周期（弱引用），面板关闭后实体销毁时自然结束。
    fn spawn_injection(&mut self, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        cx.spawn(async move |_, cx| {
            loop {
                let finished = weak
                    .update(cx, |this, cx| this.inject_chunk(cx))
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

    /// 分帧注入的一帧：推入至多 [`INJECTION_CHUNK`] 条稳定条目。返回 `true`
    /// 表示无需继续——全部推完、没有在途注入、或世代已被更新的 `set_items`
    /// 作废（旧任务自行退场，不与新注入交错）。
    fn inject_chunk(&mut self, cx: &mut Context<Self>) -> bool {
        let Self {
            matcher,
            pending_injection,
            injected,
            item_display,
            injection_generation,
            ..
        } = self;
        let Some(pending) = pending_injection.as_mut() else {
            return true;
        };
        if pending.generation != *injection_generation {
            return true;
        }
        let start = pending.next;
        let end = (start + INJECTION_CHUNK).min(pending.items.len());
        let total = pending.items.len();

        let injector = matcher.injector();
        for item in &pending.items[start..end] {
            let search_text = (item_display)(item, cx);
            injector.push(item.clone(), move |_v, dest| {
                dest[0] = search_text;
            });
        }
        // `injected` 只记录真正推进去的条目：在途期间到达的新 `set_items`
        // 拿它做前缀对账，对不上即走完整 restart + 重新分帧注入。
        injected.extend_from_slice(&pending.items[start..end]);

        if end >= total {
            *pending_injection = None;
            true
        } else {
            pending.next = end;
            false
        }
    }

    fn get_matches(&mut self) -> Vec<Arc<T>> {
        let snapshot = self.matcher.snapshot();
        let count = snapshot.matched_item_count();
        let limit = MAX_MATCHES.min(count as usize) as u32;

        let mut matches: Vec<Arc<T>> = snapshot
            .matched_items(..limit)
            .map(|item| item.data.clone())
            .collect();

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

impl<T, MatcherFunc, OnAccept> EventEmitter<Vec<Arc<T>>> for Finder<T, MatcherFunc, OnAccept>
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
        let query_text = self.query.clone();

        div()
            .w_full()
            .h_full()
            .image_cache(meliora_cache("finder-cache", 50))
            .id("finder")
            .flex()
            .p(SPACE_XS)
            .when(total_items == 0, move |el| {
                let theme = cx.global::<Theme>();
                let is_searching = !query_text.trim().is_empty();
                el.child(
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
                                    crate::components::icons::icon(
                                        crate::components::icons::SEARCH,
                                    )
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
                        .child(div().text_xs().text_color(theme.text_secondary).child(
                            if is_searching {
                                tr!("SEARCH_NO_RESULTS_HINT", "Try a shorter keyword, or check for typos")
                            } else {
                                tr!(
                                    "SEARCH_EMPTY_HINT_SECONDARY",
                                    "Pinyin initial search and instant online matching supported"
                                )
                            },
                        )),
                )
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
    let theme = cx.global::<Theme>();
    let remaining = count.saturating_sub(MAX_VISIBLE_PER_CATEGORY);
    let current_sel = *current_selection.read(cx);
    let is_selected = current_sel == idx;
    let weak = weak_finder.clone();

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
        .child(trn!(
            "PALETTE_SHOW_MORE",
            "Show {{count}} more...",
            "Show {{count}} more...",
            count = remaining
        ))
        .into_any_element()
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

        let item = div()
            .px(px(10.0))
            .py(px(6.0))
            .flex()
            .flex_row()
            .items_center()
            .when(is_enabled, |this| this.cursor_pointer())
            .when(!is_enabled, |this| this.cursor_default().opacity(0.5))
            .id(self.id.clone())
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
            .when(self.current_selection == self.idx && is_enabled, |this| {
                this.bg(theme.palette_item_hover)
                    .border_color(theme.palette_item_border_hover)
            })
            .rounded(px(theme.radius_md))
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
            })
            .when_some(self.left.clone(), |div_outer, left| {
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
                    .child(self.middle.clone()),
            )
            .when_some(self.right.clone(), |div_outer, right| {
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
        DisplayEntry, FinderItemLeft, MAX_VISIBLE_PER_CATEGORY, PaletteItem, build_display_list,
        common_prefix,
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

    #[test]
    fn identical_set_is_a_noop_append() {
        let injected = arcs(4);
        let (common, append_only) = common_prefix(&injected, &injected);
        assert_eq!((common, append_only), (4, true));
    }

    /// 回归：增长（纯追加）必须被认成 append_only。旧实现里"注入项耗尽"与
    /// "指针不等"共用 arm，这里会返回 (4, false)，于是每次索引刷新都 restart。
    #[test]
    fn growing_set_is_append_only() {
        let injected = arcs(4);
        let mut stable = injected.clone();
        stable.extend(arcs(6).into_iter().skip(4));
        let (common, append_only) = common_prefix(&injected, &stable);
        assert_eq!((common, append_only), (4, true));
    }

    #[test]
    fn shrinking_set_needs_restart() {
        let injected = arcs(4);
        let stable = injected[..3].to_vec();
        let (common, append_only) = common_prefix(&injected, &stable);
        assert_eq!((common, append_only), (3, false));
    }

    #[test]
    fn middle_insert_needs_restart() {
        let injected = arcs(4);
        let stable = vec![injected[0].clone(), Arc::new(99), injected[1].clone()];
        let (common, append_only) = common_prefix(&injected, &stable);
        assert_eq!((common, append_only), (1, false));
    }

    #[test]
    fn same_values_but_new_arcs_needs_restart() {
        // 值相等但指针不同 ⇒ 索引里的条目仍是旧的，必须重注入。
        let injected = arcs(3);
        let stable = arcs(3);
        let (common, append_only) = common_prefix(&injected, &stable);
        assert_eq!((common, append_only), (0, false));
    }

    #[test]
    fn empty_injected_is_append_only_from_zero() {
        let injected: Vec<Arc<u32>> = Vec::new();
        let stable = arcs(3);
        assert_eq!(common_prefix(&injected, &stable), (0, true));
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
