//! 搜索面板的结果项（实现 `PaletteItem`）：左侧封面、中间标题、右侧副信息与分类标签。
//!
//! 本地曲目与在线（酷狗）结果的差异全收在 `SearchPaletteItem` 的变体里（`online_title` 负责加
//! 源标记）；`reuse_unchanged` 是列表重建时的复用口（`reuse_key` 用 (变体, id) 做键），不做复用
//! 会让每次输入都重建整屏实体。`is_volatile` 的项不参与缓存。
use std::{rc::Rc, sync::Arc};

use cntp_i18n::{I18nString, tr};
use gpui::{App, IntoElement, SharedString, Window, div};
use rustc_hash::FxHashMap;

use crate::ui::{
    components::{
        context::ContextMenuBuilder,
        icons::{DISC, USERS},
        palette::{FinderItemLeft, PaletteItem},
    },
    library::context_menus::{
        AlbumContextMenuContext, TrackContextMenuContext, album::AlbumContextMenu, play_album_next,
        play_track_next, track::TrackContextMenu,
    },
    library_access::LibraryAccess,
    models::is_song_liked,
};
// 与 ui.rs 的 `mod online_track_row` 同 gate：trait 仅服务下方 kugou
// 匹配臂的 `detail_label()`（trait 方法，需在作用域内）。use 树嵌套段上不能
// 挂 `#[cfg]`（rustc 判为解析错误），故按全仓惯例拆为独立 use 语句。
#[cfg(feature = "kugou")]
use crate::ui::online_track_row::OnlineTrackDisplay;

#[derive(Debug, Clone, PartialEq)]
pub enum SearchPaletteItem {
    Album {
        id: i64,
        title: SharedString,
        artist: SharedString,
        artists: SharedString,
        available: bool,
        /// 预计算的模糊匹配文本，构造时算一次，好让面板匹配器永不在 UI 线程上
        /// 格式化字符串。
        search_text: Arc<str>,
    },
    Artist {
        id: i64,
        name: SharedString,
        search_text: Arc<str>,
    },
    Track {
        id: i64,
        title: SharedString,
        artists: SharedString,
        album_id: Option<i64>,
        search_text: Arc<str>,
    },
    /// 从酷狗串流的在线曲目（仅 kugou feature）。
    #[cfg(feature = "kugou")]
    KugouTrack {
        track: crate::ui::kugou::KugouTrackInfo,
        search_text: Arc<str>,
    },
}

/// 复用上一份索引里**内容完全相同**的条目 `Arc`，让索引重建后的 `set_items`
/// 能认出"纯追加"（见 `Finder` 的 `common_prefix`）。
///
/// 为什么必须有这一步：`Finder` 判断"要不要 restart 索引"靠的是 `Arc` 指针
/// 相等。本地索引每次重建都 `Arc::new` 出一批全新指针，于是即使整个库一个字节
/// 都没变，对账也会在索引 0 就失败、退化成 `restart` + 全量重注入——10 万条库
/// 上是数百 ms 的 UI 线程工作（`Finder` 只能用分帧推进把它摊开）。复用旧
/// `Arc` 之后：无变更重扫 → 零注入；新增 5 首 → 只注入 5 条。
///
/// 正确性：只有**值相等**（`SearchPaletteItem` 的 `PartialEq`，逐字段比较）
/// 才复用；改过名/改过艺人的条目会拿到新 `Arc`，索引随之重注入。比较成本是
/// 一次 memcmp 级别的逐字段比对，且发生在**后台线程**（调用点在
/// `load_search_items_off_thread` 的返回值上），不占 UI 线程。
pub fn reuse_unchanged(
    old: &[Arc<SearchPaletteItem>],
    new: Vec<Arc<SearchPaletteItem>>,
) -> Vec<Arc<SearchPaletteItem>> {
    if old.is_empty() || new.is_empty() {
        return new;
    }
    let mut by_key: FxHashMap<(u8, i64), &Arc<SearchPaletteItem>> =
        FxHashMap::with_capacity_and_hasher(old.len(), Default::default());
    for item in old {
        if let Some(key) = item.reuse_key() {
            // 同一 key 重复出现时保留先出现的那个：索引顺序本身不该有重复，
            // 真出现了也只影响复用命中率，不影响正确性。
            by_key.entry(key).or_insert(item);
        }
    }
    new.into_iter()
        .map(
            |item| match item.reuse_key().and_then(|key| by_key.get(&key)) {
                Some(previous) if **previous == item => Arc::clone(previous),
                _ => item,
            },
        )
        .collect()
}

impl SearchPaletteItem {
    /// 条目身份键：同一 `(类别, id)` 在两次索引重建之间指的是"同一条目"，
    /// 可以拿去比对内容是否变过（见 [`reuse_unchanged`]）。
    ///
    /// 在线（酷狗）条目不给键：它们是易变条目，根本不进稳定集，也不会出现在
    /// 本地索引里。
    fn reuse_key(&self) -> Option<(u8, i64)> {
        match self {
            Self::Album { id, .. } => Some((0, *id)),
            Self::Artist { id, .. } => Some((1, *id)),
            Self::Track { id, .. } => Some((2, *id)),
            #[cfg(feature = "kugou")]
            Self::KugouTrack { .. } => None,
        }
    }

    /// 某专辑缩略图的图片缓存 URI。
    fn thumbnail_path(album_id: i64) -> String {
        format!("!db://album/{}/thumb", album_id)
    }

    /// 在线曲目的标题在音源没给时退回本地化的 UNKNOWN_TRACK 标签。
    #[cfg(feature = "kugou")]
    fn online_title(title: &str) -> SharedString {
        if title.is_empty() {
            tr!("UNKNOWN_TRACK").into()
        } else {
            title.to_owned().into()
        }
    }

    /// 构建本地（音乐库）条目。每个条目用来被匹配到的模糊文本在这里预计算——
    /// 在 UI 线程之外、每条目一次——于是面板匹配器只需克隆它，而不是每次注入索引时
    /// 逐条目重新格式化。
    pub fn from_search_results(
        albums: Vec<(i64, String, Option<String>, String, bool)>,
        artists: Vec<(i64, String)>,
        tracks: Vec<(i64, String, String, Option<i64>)>,
    ) -> Vec<Arc<SearchPaletteItem>> {
        let mut items: Vec<Arc<SearchPaletteItem>> = Vec::new();

        for (id, name) in artists {
            let search_text: Arc<str> = name.clone().into();
            items.push(Arc::new(SearchPaletteItem::Artist {
                id,
                name: name.into(),
                search_text,
            }));
        }

        for (id, title, artist_override, artists, available) in albums {
            let artist = artist_override.unwrap_or_else(|| artists.clone());
            let search_text: Arc<str> = format!("{} {} {}", title, artist, artists).into();
            items.push(Arc::new(SearchPaletteItem::Album {
                id,
                title: title.into(),
                artist: artist.into(),
                artists: artists.into(),
                available,
                search_text,
            }));
        }

        for (id, title, artists, album_id) in tracks {
            let search_text: Arc<str> = format!("{} {}", title, artists).into();
            items.push(Arc::new(SearchPaletteItem::Track {
                id,
                title: title.into(),
                artists: artists.into(),
                album_id,
                search_text,
            }));
        }

        items
    }
}

impl PaletteItem for SearchPaletteItem {
    fn left_content(&self, _cx: &mut App) -> Option<FinderItemLeft> {
        match self {
            SearchPaletteItem::Album { id, .. } => {
                Some(FinderItemLeft::Image(Self::thumbnail_path(*id).into()))
            }
            SearchPaletteItem::Artist { .. } => Some(FinderItemLeft::Icon(USERS.into())),
            SearchPaletteItem::Track { album_id, .. } => {
                if let Some(album_id) = album_id {
                    Some(FinderItemLeft::Image(
                        Self::thumbnail_path(*album_id).into(),
                    ))
                } else {
                    Some(FinderItemLeft::Icon(DISC.into()))
                }
            }
            #[cfg(feature = "kugou")]
            SearchPaletteItem::KugouTrack { .. } => Some(FinderItemLeft::Icon(DISC.into())),
        }
    }

    fn middle_content(&self, _cx: &mut App) -> SharedString {
        match self {
            SearchPaletteItem::Album { title, .. } => title.clone(),
            SearchPaletteItem::Artist { name, .. } => name.clone(),
            SearchPaletteItem::Track { title, .. } => title.clone(),
            #[cfg(feature = "kugou")]
            SearchPaletteItem::KugouTrack { track, .. } => Self::online_title(&track.title),
        }
    }

    fn right_content(&self, _cx: &mut App) -> Option<SharedString> {
        match self {
            SearchPaletteItem::Album { artist, .. } => Some(artist.clone()),
            SearchPaletteItem::Track { artists, .. } => Some(artists.clone()),
            SearchPaletteItem::Artist { .. } => None,
            #[cfg(feature = "kugou")]
            SearchPaletteItem::KugouTrack { track, .. } => Some(track.detail_label()),
        }
    }

    fn is_enabled(&self, _cx: &App) -> bool {
        match self {
            SearchPaletteItem::Album { available, .. } => *available,
            SearchPaletteItem::Artist { .. } => true,
            SearchPaletteItem::Track { album_id, .. } => album_id.is_some(),
            #[cfg(feature = "kugou")]
            SearchPaletteItem::KugouTrack { .. } => true,
        }
    }

    /// 在线结果在每次查询变化时整体替换；把它们挡在 finder 的 nucleo 索引之外
    /// （见 `PaletteItem::is_volatile`），意味着刷新它们永远不会重建全库索引。
    fn is_volatile(&self) -> bool {
        match self {
            #[cfg(feature = "kugou")]
            SearchPaletteItem::KugouTrack { .. } => true,
            _ => false,
        }
    }

    fn category(&self) -> Option<I18nString> {
        Some(match self {
            SearchPaletteItem::Artist { .. } => tr!("ARTISTS"),
            SearchPaletteItem::Album { .. } => tr!("ALBUMS"),
            SearchPaletteItem::Track { .. } => tr!("TRACKS"),
            #[cfg(feature = "kugou")]
            SearchPaletteItem::KugouTrack { .. } => tr!("KUGOU_ONLINE_RESULTS", "Online · KuGou"),
        })
    }

    fn on_middle_click(&self, cx: &mut App) {
        match self {
            SearchPaletteItem::Artist { .. } => {}
            SearchPaletteItem::Album { id, .. } => {
                if let Ok(album) = cx.get_album_by_id(*id) {
                    play_album_next(cx, &album);
                }
            }
            SearchPaletteItem::Track { id, .. } => {
                if let Ok(track) = cx.get_track_by_id(*id) {
                    play_track_next(cx, &track);
                }
            }
            #[cfg(feature = "kugou")]
            SearchPaletteItem::KugouTrack { track, .. } => {
                crate::ui::kugou::queue_track(cx, track);
            }
        }
    }

    fn context_menu(&self, _window: &mut Window, _cx: &mut App) -> Option<ContextMenuBuilder> {
        match self {
            SearchPaletteItem::Album { id, .. } => {
                let id = *id;
                Some(Rc::new(move |window, cx| {
                    let album =
                        window.use_keyed_state(("pi_context_album", id as usize), cx, |_, cx| {
                            cx.get_album_by_id(id)
                        });

                    if let Ok(album) = album.read(cx) {
                        AlbumContextMenu::new(
                            Rc::new((**album).clone()),
                            AlbumContextMenuContext {
                                show_go_to_artist: true,
                            },
                        )
                        .into_any_element()
                    } else {
                        div().into_any_element()
                    }
                }))
            }
            SearchPaletteItem::Track { id, .. } => {
                let id = *id;
                Some(Rc::new(move |window, cx| {
                    let track =
                        window.use_keyed_state(("pi_context_track", id as usize), cx, |_, cx| {
                            cx.get_track_by_id(id)
                        });

                    if let Ok(track) = track.read(cx) {
                        // 已缓存的喜欢集合：在这里查 DB 会阻塞 UI 线程（见 is_song_liked 的文档）
                        let is_liked = is_song_liked(cx, track.id);
                        TrackContextMenu::new(
                            Rc::new((**track).clone()),
                            true,
                            is_liked,
                            TrackContextMenuContext {
                                show_go_to_album: true,
                                show_go_to_artist: true,
                                play_from_here: None,
                            },
                            None,
                        )
                        .into_any_element()
                    } else {
                        div().into_any_element()
                    }
                }))
            }
            _ => None,
        }
    }
}

/// 搜索索引条目构建的耗时探针——面板打开重建中，DB 侧 `scale_probe`（它的
/// "3) 搜索索引四查询"一节）没有覆盖的那一半：把三个查询结果变成带预计算匹配文本的
/// `SearchPaletteItem`。它在打开时跑在 `spawn_blocking` 上，所以这里的退化就是打开延迟。
///
/// ```text
/// cargo test --release search_item::bench -- --ignored --nocapture
/// ```
#[cfg(test)]
mod bench {
    use super::SearchPaletteItem;
    use meliora_library::testing::bench_summarize_n;

    const ALBUMS: usize = 2_000;
    const ARTISTS: usize = 2_000;
    const TRACKS: usize = 10_000;

    fn synthetic_results() -> SyntheticResults {
        let albums = (0..ALBUMS as i64)
            .map(|id| {
                (
                    id,
                    format!("Album {id:05}"),
                    Some(format!("Artist {:05}", id % ARTISTS as i64)),
                    format!("Artist {:05} · Album {id:05}", id % ARTISTS as i64),
                    id % 7 != 0,
                )
            })
            .collect();
        let artists = (0..ARTISTS as i64)
            .map(|id| (id, format!("Artist {id:05}")))
            .collect();
        let tracks = (0..TRACKS as i64)
            .map(|id| {
                (
                    id,
                    format!("Track {id:05}"),
                    format!("Artist {:05} · Track {id:05}", id % ARTISTS as i64),
                    Some(id % ALBUMS as i64),
                )
            })
            .collect();
        SyntheticResults {
            albums,
            artists,
            tracks,
        }
    }

    struct SyntheticResults {
        albums: Vec<(i64, String, Option<String>, String, bool)>,
        artists: Vec<(i64, String)>,
        tracks: Vec<(i64, String, String, Option<i64>)>,
    }

    #[test]
    #[ignore = "timing report, run with --ignored --nocapture"]
    fn report_search_item_build_costs() {
        let data = synthetic_results();
        println!("search index: {ALBUMS} albums, {ARTISTS} artists, {TRACKS} tracks");
        // 每次运行都会克隆查询结果（from_search_results 按值消费它们）；14k 条目时
        // 这个克隆是每次运行的固定开销，读构建本身的数字时要把它扣掉。
        bench_summarize_n("from_search_results (14k items)", 2, 50, || {
            let albums = data.albums.clone();
            let artists = data.artists.clone();
            let tracks = data.tracks.clone();
            let items = SearchPaletteItem::from_search_results(albums, artists, tracks);
            assert_eq!(items.len(), ALBUMS + ARTISTS + TRACKS);
        });
    }
}

#[cfg(test)]
mod reuse_tests {
    use super::{SearchPaletteItem, reuse_unchanged};
    use std::sync::Arc;

    fn track(id: i64, title: &str) -> Arc<SearchPaletteItem> {
        Arc::new(SearchPaletteItem::Track {
            id,
            title: title.into(),
            artists: "someone".into(),
            album_id: Some(1),
            search_text: title.into(),
        })
    }

    fn same_arc(a: &Arc<SearchPaletteItem>, b: &Arc<SearchPaletteItem>) -> bool {
        Arc::ptr_eq(a, b)
    }

    /// 内容全同 ⇒ 每个条目都拿到旧 `Arc`，`Finder` 的对账因此判出"完全不变"。
    #[test]
    fn identical_rebuild_reuses_every_arc() {
        let old = vec![track(1, "a"), track(2, "b"), track(3, "c")];
        let new = vec![track(1, "a"), track(2, "b"), track(3, "c")];
        let merged = reuse_unchanged(&old, new);
        assert_eq!(merged.len(), 3);
        for (m, o) in merged.iter().zip(old.iter()) {
            assert!(same_arc(m, o), "内容未变的条目必须复用旧 Arc");
        }
    }

    /// 只追加 ⇒ 旧前缀全部复用，新条目保持新 `Arc`（对账因此是"纯追加"）。
    #[test]
    fn append_reuses_prefix_and_keeps_new() {
        let old = vec![track(1, "a"), track(2, "b")];
        let new = vec![track(1, "a"), track(2, "b"), track(3, "c")];
        let merged = reuse_unchanged(&old, new);
        assert_eq!(merged.len(), 3);
        assert!(same_arc(&merged[0], &old[0]));
        assert!(same_arc(&merged[1], &old[1]));
        assert_eq!(
            merged[2].as_ref(),
            &SearchPaletteItem::Track {
                id: 3,
                title: "c".into(),
                artists: "someone".into(),
                album_id: Some(1),
                search_text: "c".into(),
            }
        );
    }

    /// 内容变过的条目**不能**复用，否则索引里留的是旧搜索文本。
    #[test]
    fn changed_content_is_not_reused() {
        let old = vec![track(1, "a"), track(2, "b")];
        let new = vec![track(1, "a"), track(2, "b renamed")];
        let merged = reuse_unchanged(&old, new);
        assert!(same_arc(&merged[0], &old[0]));
        assert!(!same_arc(&merged[1], &old[1]), "改名必须重注入");
    }

    /// 跨类别同 id 不能互相顶替（专辑 7 与曲目 7 是两条不同条目）。
    #[test]
    fn same_id_across_categories_is_not_reused() {
        let old = vec![track(7, "x")];
        let new = vec![Arc::new(SearchPaletteItem::Album {
            id: 7,
            title: "x".into(),
            artist: "someone".into(),
            artists: "someone".into(),
            available: true,
            search_text: "x".into(),
        })];
        let merged = reuse_unchanged(&old, new);
        assert!(!same_arc(&merged[0], &old[0]));
    }

    #[test]
    fn empty_old_returns_new_unchanged() {
        let old: Vec<Arc<SearchPaletteItem>> = Vec::new();
        let new = vec![track(1, "a")];
        assert_eq!(reuse_unchanged(&old, new).len(), 1);
    }

    #[test]
    fn search_item_content_access_is_zero_allocation_for_shared_strings() {
        use meliora_test_support::alloc_guard::count_allocations;

        let item = SearchPaletteItem::Track {
            id: 1,
            title: "歌曲标题".into(),
            artists: "歌手".into(),
            album_id: Some(42),
            search_text: "歌曲标题 歌手".into(),
        };

        let (_, allocs) = count_allocations(|| {
            // 模拟 Finder 在渲染列表中展示标题与副标题
            let mut total_bytes = 0usize;
            for _ in 0..100 {
                let mid = match &item {
                    SearchPaletteItem::Track { title, .. } => title.clone(),
                    _ => unreachable!(),
                };
                let right = match &item {
                    SearchPaletteItem::Track { artists, .. } => Some(artists.clone()),
                    _ => unreachable!(),
                };
                total_bytes += mid.len() + right.as_ref().map(|s| s.len()).unwrap_or(0);
            }
            total_bytes
        });

        assert_eq!(
            allocs, 0,
            "基于 SharedString 的内容访问在渲染时应为 0 堆分配"
        );
    }
}
