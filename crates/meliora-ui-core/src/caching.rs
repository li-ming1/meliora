use std::{
    collections::VecDeque,
    mem::take,
    sync::atomic::{AtomicU64, Ordering},
};

use futures::FutureExt;
use gpui::{
    App, AppContext, Asset, AssetLogger, ElementId, Entity, ImageAssetLoader, ImageCache,
    ImageCacheItem, ImageCacheProvider, ImageSource, Resource, hash,
};
use rustc_hash::{FxBuildHasher, FxHashMap};
use tracing::{error, trace};

use crate::components::managed_image::{image_bytes, queue_orphan_tile_drop};

/// 所有 `MelioraImageCache` 实例合起来的实活占用，由 `[mem]` 探针上报。
/// 字节在某个条目的加载任务第一次 resolve 时计入（见 `load`），在逐出/实体释放时
/// 扣除，于是探针曲线能精确归因出各视图缓存占的常驻内存，而不把它留在
/// 无法归因的平台期里。
static IMAGE_CACHE_ENTRIES: AtomicU64 = AtomicU64::new(0);
static IMAGE_CACHE_BYTES: AtomicU64 = AtomicU64::new(0);

/// 跨所有 `MelioraImageCache` 实例的统计（活条目数、已解码 MiB）。
pub fn image_cache_stats() -> (u64, u64) {
    (
        IMAGE_CACHE_ENTRIES.load(Ordering::Relaxed),
        IMAGE_CACHE_BYTES.load(Ordering::Relaxed) / (1024 * 1024),
    )
}

/// 创建 `image_cache(...)` 调用点使用的有界逐视图图片缓存，最多容纳 `max_items`
/// 个条目。
pub fn meliora_cache(id: impl Into<ElementId>, max_items: usize) -> MelioraImageCacheProvider {
    MelioraImageCacheProvider {
        id: id.into(),
        max_items,
    }
}

/// 对每个元素 id 复用一枚 [`MelioraImageCache`] 的 gpui [`ImageCacheProvider`]
/// （缓存本体存在窗口的跨帧元素状态里）。
pub struct MelioraImageCacheProvider {
    id: ElementId,
    max_items: usize,
}

impl ImageCacheProvider for MelioraImageCacheProvider {
    fn provide(&mut self, window: &mut gpui::Window, cx: &mut App) -> gpui::AnyImageCache {
        window
            .with_global_id(self.id.clone(), |id, window| {
                window.with_element_state(id, |cache, _| {
                    let cache = cache.unwrap_or_else(|| MelioraImageCache::new(self.max_items, cx));

                    (cache.clone(), cache)
                })
            })
            .into()
    }
}

/// 单个视图的有界 LRU 图片缓存。被逐出的图片与整缓存释放都走孤儿瓦片回收漏斗，
/// 而不是就地丢弃（见 `queue_orphan_tile_drop`）。
pub struct MelioraImageCache {
    max_items: usize,
    usage: LruOrder,
    /// （加载任务、资源、计入 `[mem]` 探针的已解码像素字节——在加载任务 resolve
    /// 之前一直是 0）。
    cache: FxHashMap<u64, (ImageCacheItem, Resource, u64)>,
}

/// LRU 序与容量记账。纯代数：不碰 `Window`/`App`，因此「序是缓存键的一个排列、
/// 长度相等、不超容量」这三条不变量能被单测直接压出来（本类型外再无其他写法）。
struct LruOrder {
    cap: usize,
    order: VecDeque<u64>,
}

impl LruOrder {
    fn new(cap: usize) -> Self {
        Self {
            cap,
            order: VecDeque::with_capacity(cap),
        }
    }

    fn front(&self) -> Option<u64> {
        self.order.front().copied()
    }

    /// 命中：把键提到最前。已在最前时零成本返回——这覆盖绝大多数命中，只有冷
    /// 命中才付那次 O(n) 扫描 + 重排。键不在序里说明两个结构已失步（`expect`
    /// 在 release 下生效，宁可当场崩掉也不要带着幽灵序继续跑）。
    fn hit(&mut self, hash: u64) {
        if self.front() == Some(hash) {
            return;
        }
        let idx = self
            .order
            .iter()
            .position(|item| *item == hash)
            .expect("cache has an item usage_list doesn't");
        self.order.remove(idx);
        self.order.push_front(hash);
    }

    /// 登记一个新键，必要时逐出最旧的键并返回它（容量未满时返回 None）。
    fn admit(&mut self, hash: u64) -> Option<u64> {
        let evicted = if self.order.len() >= self.cap {
            Some(
                self.order
                    .pop_back()
                    .expect("usage_list 已满却无可逐出的键（容量记账失步）"),
            )
        } else {
            None
        };
        self.order.push_front(hash);
        evicted
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.order.len()
    }

    #[cfg(test)]
    fn keys(&self) -> impl Iterator<Item = u64> + '_ {
        self.order.iter().copied()
    }
}

impl MelioraImageCache {
    pub fn new(max_items: usize, cx: &mut App) -> Entity<Self> {
        cx.new(|cx| {
            trace!("Creating MelioraImageCache");
            cx.on_release(|this: &mut Self, cx| {
                let entries = this.cache.len() as u64;
                for (idx, (mut item, resource, recorded)) in take(&mut this.cache) {
                    IMAGE_CACHE_BYTES.fetch_sub(recorded, Ordering::Relaxed);
                    if let Some(Ok(render_image)) = item.get() {
                        trace!("Dropping image {idx}");
                        queue_orphan_tile_drop(render_image);
                    }

                    ImageSource::Resource(resource).remove_asset(cx);
                }
                IMAGE_CACHE_ENTRIES.fetch_sub(entries, Ordering::Relaxed);
            })
            .detach();

            MelioraImageCache {
                max_items,
                usage: LruOrder::new(max_items),
                cache: FxHashMap::with_capacity_and_hasher(max_items, FxBuildHasher),
            }
        })
    }
}

impl ImageCache for MelioraImageCache {
    fn load(
        &mut self,
        resource: &Resource,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) -> Option<Result<std::sync::Arc<gpui::RenderImage>, gpui::ImageCacheError>> {
        // max_items==0：零容量装不下任何条目，继续走会在空 usage_list 的逐出分支 pop_back().unwrap() 恐慌；早退不加载。
        if self.max_items == 0 {
            return None;
        }

        let hash = hash(resource);

        if let Some(item) = self.cache.get_mut(&hash) {
            self.usage.hit(hash);

            // 共享加载任务第一次 resolve 时把该条目的已解码像素计入一次，
            // 于是 [mem] 探针不必每 tick 扫描就能报出各视图缓存的实活占用。
            let resolved = item.0.get();
            if item.2 == 0
                && let Some(Ok(image)) = &resolved
            {
                let bytes = image_bytes(image);
                item.2 = bytes;
                IMAGE_CACHE_BYTES.fetch_add(bytes, Ordering::Relaxed);
            }
            return resolved;
        }

        let load_future = AssetLogger::<ImageAssetLoader>::load(resource.clone(), cx);
        let task = cx.background_executor().spawn(load_future).shared();

        if let Some(oldest) = self.usage.admit(hash) {
            trace!("Image cache is full, evicting oldest item");

            let mut entry = self
                .cache
                .remove(&oldest)
                .expect("usage_list has an item cache doesn't");

            if let Some(Ok(render_image)) = entry.0.get() {
                trace!("requesting image to be dropped");
                // 逐出发生在 img 的 request_layout/paint 调用栈内：直接
                // drop_image 会在同帧释放图集页（sprite 已记录）并可能踩
                // etagere 断言。推进回收漏斗，由事件循环的 drain 帧间释放。
                queue_orphan_tile_drop(render_image);
            }

            IMAGE_CACHE_ENTRIES.fetch_sub(1, Ordering::Relaxed);
            IMAGE_CACHE_BYTES.fetch_sub(entry.2, Ordering::Relaxed);
            ImageSource::Resource(entry.1).remove_asset(cx);
        }

        self.cache.insert(
            hash,
            (
                gpui::ImageCacheItem::Loading(task.clone()),
                resource.clone(),
                0,
            ),
        );
        IMAGE_CACHE_ENTRIES.fetch_add(1, Ordering::Relaxed);

        let entity = window.current_view();

        window
            .spawn(cx, async move |cx| {
                let result = task.await;

                if let Err(err) = result {
                    error!("error loading image into cache: {:?}", err);
                }

                cx.on_next_frame(move |_, cx| {
                    cx.notify(entity);
                });
            })
            .detach();

        None
    }
}

#[cfg(test)]
mod tests {
    use super::LruOrder;
    use rustc_hash::FxHashSet;

    /// 洗牌镜像同型的不变量：LRU 序必须是缓存键的一个排列、长度与缓存条目数
    /// 相等、不超过容量。随机访问流（xorshift64，固定种子可复现）压 500 步，
    /// 每步都验——比 example 覆盖得住「冷命中重排」与「容量边界逐出」的交错。
    #[test]
    fn lru_order_stays_a_permutation_of_cached_keys() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };

        for cap in [1usize, 2, 3, 8] {
            let mut order = LruOrder::new(cap);
            let mut cached: FxHashSet<u64> = FxHashSet::default();

            for step in 0..500 {
                let key = next() % 8;
                if cached.contains(&key) {
                    order.hit(key);
                    assert_eq!(
                        order.front(),
                        Some(key),
                        "cap={cap} step={step} 命中后键必须在最前"
                    );
                } else {
                    if let Some(evicted) = order.admit(key) {
                        assert!(
                            cached.remove(&evicted),
                            "cap={cap} step={step} 逐出的键 {evicted} 必须仍在缓存里"
                        );
                    }
                    cached.insert(key);
                }

                assert_eq!(
                    order.len(),
                    cached.len(),
                    "cap={cap} step={step} usage 序与缓存条目数必须相等"
                );
                assert!(order.len() <= cap, "cap={cap} step={step} 序长不得超容量");
                assert!(
                    order.keys().all(|k| cached.contains(&k)),
                    "cap={cap} step={step} usage 序不得含幽灵键"
                );
            }
        }
    }

    /// 容量 1 的定点行为：每次未命中都逐出上一条，序恒长 1。
    #[test]
    fn admit_at_capacity_one_evicts_the_only_entry() {
        let mut order = LruOrder::new(1);
        assert_eq!(order.admit(7), None);
        assert_eq!(order.admit(9), Some(7));
        assert_eq!(order.front(), Some(9));
        assert_eq!(order.len(), 1);
    }
}
