//! 库表格的 UI 适配层：`Column`/`TableData` 实现、行缓存、排序与旧键迁移。
//! 库域只提供数据与事务，表格语义全在我这里。
//!
//! 两条不变式：**列清单唯一来源是 `all_columns()`**（`ident()` 与 `from_ident`
//! 都从它派生，见 `GOVERNANCE.local.md` §8 决策 5）；**持久化键一律用
//! `Column::ident`**，本地化显示名（`tr!`）绝不入存储（切语言即静默重置）。
//! 新增列必须同时进 `all_columns()`、`ident()`，并补 `Column` 变体的两种解析。

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};

use chrono::{DateTime, NaiveDate, Utc};
use cntp_i18n::{Date, I18N_MANAGER, StringModifier, tr};
use futures::future::BoxFuture;
use gpui::{App, SharedString};
use indexmap::IndexMap;
use rustc_hash::{FxBuildHasher, FxHashMap};

use crate::ui::storage::TableSettings;
use crate::ui::{
    availability::is_online_path,
    components::{
        drag_drop::{AlbumDragData, TrackDragData},
        managed_image::ManagedImageKey,
        table::table_data::{
            Column, ContextMenuBuilder, GridContext, TableData, TableDragData, TableSort,
        },
    },
    library::context_menus::{
        AlbumContextMenuContext, TrackContextMenuContext, album::AlbumContextMenu, play_album_next,
        play_track_next, track::TrackContextMenu,
    },
    library_access::LibraryAccess,
    models::{Models, cached_album},
    util::{format_duration, vinyl_side_label},
};
use meliora_core::sync::{RecoveredMutex, RecoveredRwLock};
use meliora_library::db::{self, AlbumSortMethod, ArtistSortMethod, TrackSortMethod};
use meliora_library::types::{
    Album, ArtistWithCounts, DATE_PRECISION_FULL_DATE, DATE_PRECISION_YEAR,
    DATE_PRECISION_YEAR_MONTH, DBString, Track,
};

/// 把旧版以本地化显示名为键的表格设置迁移到稳定键（`get_table_key` /
/// `Column::ident`）。显示名随界面语言漂移，用它做键曾让切换语言后三张表的
/// 列宽/列序静默重置。列内键按「稳定键直认，否则当前 locale 显示名反查」
/// 解析，解析不了的条目丢弃；表键对不上任何已知表的条目原样保留。跨语言
/// 保存的遗留条目（存时 locale ≠ 载时 locale）解析后按「稳定键条目优先」
/// 落地——遗留条目只在表键未被稳定键条目占据时写入；否则两条各写一次的
/// 胜者由 HashMap 迭代序随机决定（约 50% 概率陈旧快照覆盖用户当前设置）。
pub fn migrate_legacy_table_settings(settings: &mut HashMap<String, TableSettings>) {
    for (key, mut entry) in std::mem::take(settings) {
        let table_key = migrate_legacy_table_entry::<Album, AlbumColumn>(&key, &mut entry)
            .or_else(|| migrate_legacy_table_entry::<Track, TrackColumn>(&key, &mut entry))
            .or_else(|| {
                migrate_legacy_table_entry::<ArtistWithCounts, ArtistColumn>(&key, &mut entry)
            });

        match table_key {
            Some(table_key) => {
                // 遗留条目（key ≠ 稳定键）不覆盖已落地的稳定键条目。此前版本
                // 的遗留条目不清出也不会被覆盖剔除——persist_settings 只
                // insert 不 remove，"随保存时的整表写回自然清出"与实现不符。
                if key == table_key || !settings.contains_key(table_key) {
                    settings.insert(table_key.to_owned(), entry);
                }
            }
            None => {
                settings.insert(key, entry);
            }
        }
    }
}

/// 单表迁移：表键（稳定键或当前 locale 显示名）对上号才处理，已是稳定键的
/// 条目经 ident 直认后原样重建（幂等）。
fn migrate_legacy_table_entry<T, C>(key: &str, entry: &mut TableSettings) -> Option<&'static str>
where
    T: TableData<C>,
    C: Column + 'static,
{
    let table_key = T::get_table_key();
    if key != table_key && &*T::get_table_name() != key {
        return None;
    }

    let resolve = |name: &str| -> Option<String> {
        C::from_ident(name)
            .map(|column| column.ident().to_owned())
            .or_else(|| {
                T::default_columns()
                    .keys()
                    .copied()
                    .find(|column| column.get_column_name() == name)
                    .map(|column| column.ident().to_owned())
            })
    };

    let column_widths = entry
        .column_widths
        .iter()
        .filter_map(|(name, width)| resolve(name).map(|ident| (ident, *width)))
        .collect::<HashMap<String, f32>>();
    let mut column_order = entry
        .column_order
        .iter()
        .filter_map(|name| resolve(name))
        .collect::<Vec<String>>();
    // 最老的设置文件只有 `hidden_columns`（显示名）而没有 `column_order`。
    // 这里直接派生稳定 ident 顺序，避免下游 legacy 分支拿显示名去匹配 ident。
    if column_order.is_empty() && !entry.hidden_columns.is_empty() {
        let hidden: std::collections::HashSet<String> = entry
            .hidden_columns
            .iter()
            .filter_map(|name| resolve(name))
            .collect();
        column_order = T::default_columns()
            .keys()
            .filter(|column| !hidden.contains(column.ident()))
            .map(|column| column.ident().to_owned())
            .collect();
    }

    *entry = TableSettings {
        column_widths,
        column_order,
        ..std::mem::take(entry)
    };

    Some(table_key)
}

fn parse_album_release_date(release_date: &DBString) -> Option<DateTime<Utc>> {
    let date = NaiveDate::parse_from_str(release_date.0.as_ref(), "%Y-%m-%d").ok()?;
    Some(DateTime::from_naive_utc_and_offset(
        date.and_hms_opt(0, 0, 0)?,
        Utc,
    ))
}

fn album_release_date_format(precision: i32) -> Option<(&'static str, &'static str)> {
    match precision {
        DATE_PRECISION_YEAR => Some(("Y", "medium")),
        DATE_PRECISION_YEAR_MONTH => Some(("YM", "medium")),
        DATE_PRECISION_FULL_DATE => Some(("YMD", "medium")),
        _ => None,
    }
}

fn format_album_release_date_with(
    release_date: Option<&DBString>,
    format: &'static str,
    length: &'static str,
) -> Option<SharedString> {
    let release_date = parse_album_release_date(release_date?)?;
    let format_var = (None, format);
    let length_var = (Some("length"), length);
    let variables = [&format_var, &length_var];
    let locale = &I18N_MANAGER.read_recovered().locale;
    Some(Date.transform(locale, &release_date, &variables).into())
}

fn format_album_release_date(
    release_date: Option<&DBString>,
    date_precision: Option<i32>,
) -> Option<SharedString> {
    let (format, length) = album_release_date_format(date_precision?)?;
    format_album_release_date_with(release_date, format, length)
}

/// 单行预取缓存的容量上界（简单 FIFO，不引 LRU 依赖）：两个完整的 ±256 行预取
/// 窗口再留些余量。
const ROW_CACHE_CAPACITY: usize = 1024;

/// 所有表格类型共用的行预取缓存，也是歌单详情视图本地行缓存的权威实现（视图按
/// 实例各持一份，见 `library::playlist_view`）：超出 keep-around 区带之后，每个新
/// 构建的行都靠 `TableData::get_row` 自我解析，而那是每行一次 UI 线程
/// `RUNTIME.block_on` 打库（`cx.get_track_by_id` 一类）。表格组件在窗口移动时于
/// 异步运行时上批量预取可见窗口 ± 256 行进该类型的缓存；`get_row` 先读缓存，只有
/// 未命中才回落到阻塞路径。
///
/// `generation` 用来让已在途的预取任务失效：`clear_row_cache` 在每次表格重载
/// （排序变更、扫描完成；歌单视图是每次 `reload`）时都会跑并递增它，因此重载之前
/// 启动的任务永远无法把重载前的旧行写回。
pub(crate) struct RowCache<Id, Row> {
    generation: u64,
    order: VecDeque<Id>,
    rows: FxHashMap<Id, Arc<Row>>,
}

impl<Id: Eq + std::hash::Hash, Row> RowCache<Id, Row> {
    pub(crate) fn empty() -> Self {
        Self {
            generation: 0,
            order: VecDeque::new(),
            rows: FxHashMap::default(),
        }
    }
}

/// 命中缓存的行查询；`Mutex` 临界区极短，符合教条 §18。
pub(crate) fn cached_row<Id: Eq + std::hash::Hash, Row>(
    cache: &Mutex<RowCache<Id, Row>>,
    id: Id,
) -> Option<Arc<Row>> {
    cache.lock_recovered().rows.get(&id).cloned()
}

/// FIFO 有界插入；缓存若在预取途中被清空（代际过期）返回 false，
/// 据此告诉预取任务提前停止。
pub(crate) fn insert_cached_row<Id: Eq + std::hash::Hash + Clone, Row>(
    cache: &Mutex<RowCache<Id, Row>>,
    id: Id,
    row: Arc<Row>,
    generation: u64,
) -> bool {
    let mut cache = cache.lock_recovered();
    if cache.generation != generation {
        return false;
    }

    if cache.rows.contains_key(&id) {
        return true;
    }

    if cache.order.len() >= ROW_CACHE_CAPACITY
        && let Some(oldest) = cache.order.pop_front()
    {
        cache.rows.remove(&oldest);
    }
    cache.order.push_back(id.clone());
    cache.rows.insert(id, row);
    true
}

/// 清空行缓存内容并让已在途的预取任务失效。
pub(crate) fn clear_row_cache<Id, Row>(cache: &Mutex<RowCache<Id, Row>>) {
    let mut cache = cache.lock_recovered();
    cache.rows.clear();
    cache.order.clear();
    cache.generation = cache.generation.wrapping_add(1);
}

/// 代际快照，在预取循环开始前读一次，好让每次插入能察觉途中的清空。
pub(crate) fn row_cache_generation<Id, Row>(cache: &Mutex<RowCache<Id, Row>>) -> u64 {
    cache.lock_recovered().generation
}

fn track_row_cache() -> &'static Mutex<RowCache<i64, Track>> {
    static CACHE: OnceLock<Mutex<RowCache<i64, Track>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(RowCache::empty()))
}

fn album_row_cache() -> &'static Mutex<RowCache<i64, Album>> {
    static CACHE: OnceLock<Mutex<RowCache<i64, Album>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(RowCache::empty()))
}

/// 曲目行取专辑元数据：先查专辑表格预取缓存，再落到 Models 的全局缓存。
/// 专辑页先加载后切到曲目页时，预取缓存已有整行，避免逐专辑一次 UI 线程 block_on。
fn cached_album_metadata(cx: &mut App, album_id: i64) -> Option<Arc<Album>> {
    cached_row(album_row_cache(), album_id).or_else(|| cached_album(cx, album_id))
}

fn artist_row_cache() -> &'static Mutex<RowCache<i64, ArtistWithCounts>> {
    static CACHE: OnceLock<Mutex<RowCache<i64, ArtistWithCounts>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(RowCache::empty()))
}

/// 分块预取的行契约：整行查询语句住在 `queries/`，与同表的单行查询取回同一组列
/// （对齐由 `chunk_queries_match_their_single_row_queries` 钉住）。
trait PrefetchRow: for<'r> sqlx::FromRow<'r, sqlx::sqlite::SqliteRow> {
    /// `… WHERE id IN ({})` 模板，`{}` 处填绑定槽。
    const CHUNK_SQL: &'static str;
    /// 分块查询失败日志用的表标签。
    const LOG_LABEL: &'static str;

    /// IN 查询的返回顺序与请求顺序无关，主键必须取自行本身。
    fn row_id(&self) -> i64;
}

impl PrefetchRow for Album {
    const CHUNK_SQL: &'static str = include_str!("../../queries/library/find_albums_by_ids.sql");
    const LOG_LABEL: &'static str = "album";

    fn row_id(&self) -> i64 {
        self.id
    }
}

impl PrefetchRow for Track {
    const CHUNK_SQL: &'static str = include_str!("../../queries/library/find_tracks_by_ids.sql");
    const LOG_LABEL: &'static str = "track";

    fn row_id(&self) -> i64 {
        self.id
    }
}

impl PrefetchRow for ArtistWithCounts {
    const CHUNK_SQL: &'static str =
        include_str!("../../queries/library/find_artists_with_counts_by_ids.sql");
    const LOG_LABEL: &'static str = "artist";

    fn row_id(&self) -> i64 {
        self.id
    }
}

/// 三类表格共用的行预取主体：剔除缓存已持有的 id（重叠窗口保持廉价）后，
/// 剩余 id 按 ≤[`meliora_library::db::SQL_BIND_CHUNK`] 个绑定变量分块，每块一条
/// `… WHERE id IN (…)` 整行取回——替代逐行串行 await（pool 仅 3 连接，
/// 快速滚动时排空慢，未命中行还会退化成 UI 线程逐行 `block_on`）。
/// 代际不符（预取途中 `clear_row_cache`）即中止，过期行绝不回写。
// `Send + Unpin`：fetch_all 对查询输出类型的固有要求，BoxFuture<'static, ()>
// 调用点的 future Send 也依赖它（三个行类型均为纯数据结构，自动满足）。
async fn prefetch_rows_chunked<Row: PrefetchRow + Send + Unpin>(
    cache: &'static Mutex<RowCache<i64, Row>>,
    pool: sqlx::SqlitePool,
    ids: Vec<i64>,
) {
    let mut pending = ids;
    // 一次临界区同时完成"过滤已缓存 id + 快照代际"：逐 id 调 cached_row 是
    // O(n) 次锁获取（快速滚动时 n 达数百）。std Mutex 不可重入，guard 内
    // 不能调用 cached_row / row_cache_generation，判定就地内联。
    let generation = {
        let cache = cache.lock_recovered();
        pending.retain(|id| !cache.rows.contains_key(id));
        cache.generation
    };

    for chunk in pending.chunks(meliora_library::db::SQL_BIND_CHUNK) {
        // 每块之间校验代际：缓存已被清空（重载）则不再发过期查询
        if row_cache_generation(cache) != generation {
            return;
        }

        // 模板里的 `{}` 只有 IN 的绑定槽这一处（门禁不让模板文件的注释里再出现）。
        // `format!` 只吃字面量，模板是按类型取的关联常量，所以用 replacen 填洞
        let sql = Row::CHUNK_SQL.replacen("{}", &db::in_placeholders(chunk.len()), 1);
        let mut query = sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(sql));
        for &id in chunk {
            query = query.bind(id);
        }

        match query.fetch_all(&pool).await {
            Ok(rows) => {
                for row in rows {
                    if !insert_cached_row(cache, row.row_id(), Arc::new(row), generation) {
                        // 查询期间缓存被清空（重载）：停止回写过期行
                        return;
                    }
                }
            }
            Err(err) => {
                tracing::debug!(
                    table = Row::LOG_LABEL,
                    count = chunk.len(),
                    error = %err,
                    "row prefetch chunk failed"
                );
            }
        }
    }
}

/// 三个行缓存实现共用的 `prefetch_rows` 尾巴：空 id 集合直接不 spawn（返回
/// `None`），否则把分块预取装箱成 `'static` future。id 映射仍留在各站点，
/// 因为三种 Identifier 的换算方式不同。
/// `Sync`：装箱成 `BoxFuture`（Send 约束）时，捕获的 `&'static Mutex<RowCache<…>>`
/// 必须可跨线程共享。具体行类型在三个站点上都满足，泛型化后必须显式写出。
fn prefetch_ids<Row: PrefetchRow + Send + Sync + Unpin>(
    cache: &'static Mutex<RowCache<i64, Row>>,
    pool: sqlx::SqlitePool,
    ids: Vec<i64>,
) -> Option<BoxFuture<'static, ()>> {
    if ids.is_empty() {
        return None;
    }

    Some(Box::pin(prefetch_rows_chunked(cache, pool, ids)))
}

/// 曲目预取同时补齐其专辑元数据：曲目列的专辑名/艺人回退/黑胶编号经
/// `cached_album_metadata` 读专辑行缓存，冷缓存时否则每张专辑会在渲染列内走一次
/// UI 线程 `block_on`。
async fn prefetch_tracks_and_albums(pool: sqlx::SqlitePool, ids: Vec<i64>) {
    prefetch_rows_chunked(track_row_cache(), pool.clone(), ids.clone()).await;
    let mut album_ids: Vec<i64> = {
        let cache = track_row_cache().lock_recovered();
        ids.iter()
            .filter_map(|id| cache.rows.get(id).and_then(|track| track.album_id))
            .collect()
    };
    album_ids.sort_unstable();
    album_ids.dedup();
    if !album_ids.is_empty() {
        prefetch_rows_chunked(album_row_cache(), pool, album_ids).await;
    }
}

/// 按显示顺序给出的各列默认宽度（逻辑像素），供下面的 `default_columns`
/// 实现共用。
fn default_column_widths<C>(
    widths: impl IntoIterator<Item = (C, f32)>,
) -> IndexMap<C, f32, FxBuildHasher>
where
    C: std::hash::Hash + Eq,
{
    let mut columns: IndexMap<C, f32, FxBuildHasher> = IndexMap::with_hasher(FxBuildHasher);
    columns.extend(widths);
    columns
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum AlbumColumn {
    Title,
    Artist,
    Date,
    Label,
    CatalogNumber,
}

impl Column for AlbumColumn {
    fn get_column_name(&self) -> SharedString {
        match self {
            AlbumColumn::Title => tr!("COLUMN_TITLE", "Title").into(),
            AlbumColumn::Artist => tr!("COLUMN_ARTIST", "Artist").into(),
            AlbumColumn::Date => tr!("COLUMN_DATE", "Date").into(),
            AlbumColumn::Label => tr!("COLUMN_LABEL", "Label").into(),
            AlbumColumn::CatalogNumber => tr!("COLUMN_CATALOG_NUMBER", "Catalog Number").into(),
        }
    }

    fn ident(&self) -> &'static str {
        match self {
            AlbumColumn::Title => "title",
            AlbumColumn::Artist => "artist",
            AlbumColumn::Date => "date",
            AlbumColumn::Label => "label",
            AlbumColumn::CatalogNumber => "catalog_number",
        }
    }

    fn is_hideable(&self) -> bool {
        !matches!(self, AlbumColumn::Title)
    }

    fn all_columns() -> &'static [Self] {
        &[
            AlbumColumn::Title,
            AlbumColumn::Artist,
            AlbumColumn::Date,
            AlbumColumn::Label,
            AlbumColumn::CatalogNumber,
        ]
    }
}

impl TableData<AlbumColumn> for Album {
    type Identifier = (u32, String);
    type ContextMenuContext = AlbumContextMenuContext;

    fn get_table_name() -> SharedString {
        tr!("TABLE_ALBUMS", "Albums").into()
    }

    fn get_table_key() -> &'static str {
        "albums"
    }

    fn get_rows(
        pool: sqlx::SqlitePool,
        sort: Option<TableSort<AlbumColumn>>,
    ) -> BoxFuture<'static, anyhow::Result<Vec<Self::Identifier>>> {
        let sort_method = match sort {
            Some(TableSort { column, ascending }) => match (column, ascending) {
                (AlbumColumn::Title, true) => AlbumSortMethod::TitleAsc,
                (AlbumColumn::Title, false) => AlbumSortMethod::TitleDesc,
                (AlbumColumn::Artist, true) => AlbumSortMethod::ArtistAsc,
                (AlbumColumn::Artist, false) => AlbumSortMethod::ArtistDesc,
                (AlbumColumn::Date, true) => AlbumSortMethod::ReleaseAsc,
                (AlbumColumn::Date, false) => AlbumSortMethod::ReleaseDesc,
                (AlbumColumn::Label, true) => AlbumSortMethod::LabelAsc,
                (AlbumColumn::Label, false) => AlbumSortMethod::LabelDesc,
                (AlbumColumn::CatalogNumber, true) => AlbumSortMethod::CatalogAsc,
                (AlbumColumn::CatalogNumber, false) => AlbumSortMethod::CatalogDesc,
            },
            None => AlbumSortMethod::ArtistAsc,
        };

        Box::pin(async move { Ok(db::list_albums(&pool, sort_method).await?) })
    }

    fn get_row(cx: &mut gpui::App, id: Self::Identifier) -> anyhow::Result<Option<Arc<Self>>> {
        // 先查预取缓存：命中就绕开下面那次 UI 线程 `block_on`
        // （滚出 keep-around 区带后，每个新建行都要付一次）
        if let Some(album) = cached_row(album_row_cache(), id.0 as i64) {
            return Ok(Some(album));
        }

        Ok(cached_album(cx, id.0 as i64))
    }

    fn prefetch_rows(
        pool: sqlx::SqlitePool,
        ids: &[Self::Identifier],
    ) -> Option<BoxFuture<'static, ()>> {
        prefetch_ids(
            album_row_cache(),
            pool,
            ids.iter().map(|id| id.0 as i64).collect(),
        )
    }

    fn clear_row_cache() {
        clear_row_cache(album_row_cache());
    }

    fn get_column(&self, _cx: &mut App, column: AlbumColumn) -> Option<SharedString> {
        match column {
            AlbumColumn::Title => Some(self.title.0.clone()),
            AlbumColumn::Artist => self.artist_display_override.as_ref().map(|v| v.0.clone()),
            AlbumColumn::Date => {
                format_album_release_date(self.release_date.as_ref(), self.date_precision)
            }
            AlbumColumn::Label => self.label.as_ref().map(|v| v.0.clone()),
            AlbumColumn::CatalogNumber => self.catalog_number.as_ref().map(|v| v.0.clone()),
        }
    }

    fn get_image_path(&self) -> Option<SharedString> {
        Some(format!("!db://album/{}/thumb", self.id).into())
    }

    fn get_full_image_key(&self) -> Option<ManagedImageKey> {
        Some(ManagedImageKey::Album(self.id))
    }

    fn has_images() -> bool {
        true
    }

    fn column_monospace(_column: AlbumColumn) -> bool {
        false
    }

    fn get_element_id(&self) -> impl Into<gpui::ElementId> {
        ("album", self.id as u32)
    }

    fn get_table_id(&self) -> Self::Identifier {
        (self.id as u32, self.title.0.clone().into())
    }

    fn default_columns() -> IndexMap<AlbumColumn, f32, FxBuildHasher> {
        default_column_widths([
            (AlbumColumn::Title, 300.0),
            (AlbumColumn::Artist, 200.0),
            (AlbumColumn::Date, 125.0),
            (AlbumColumn::Label, 150.0),
            // 这个宽度看着奇怪，是因为图片列占 47.0
            (AlbumColumn::CatalogNumber, 178.0),
        ])
    }

    fn get_drag_data(&self) -> Option<TableDragData> {
        Some(TableDragData::Album(AlbumDragData::new(
            self.id,
            self.title.0.clone(),
        )))
    }

    fn get_context_menu(
        &self,
        _window: &mut gpui::Window,
        _cx: &mut App,
        context: &Self::ContextMenuContext,
        _grid_context: GridContext,
        _is_available: bool,
    ) -> Option<ContextMenuBuilder> {
        Some(AlbumContextMenu::for_table(Arc::new(self.clone()), context))
    }

    fn get_context_menu_shared(
        row: &Arc<Self>,
        _window: &mut gpui::Window,
        _cx: &mut App,
        context: &Self::ContextMenuContext,
        _grid_context: GridContext,
        _is_available: bool,
    ) -> Option<ContextMenuBuilder> {
        // 行以引用计数的形式进入 builder；深度克隆只在菜单真正打开时才发生
        Some(AlbumContextMenu::for_table(row.clone(), context))
    }

    fn handle_middle_mouse(
        &self,
        _window: &mut gpui::Window,
        cx: &mut App,
        _grid_context: GridContext,
    ) {
        play_album_next(cx, self);
    }

    fn supports_grid_view() -> bool {
        true
    }

    fn get_grid_content(&self, _cx: &mut App) -> Option<(SharedString, Option<SharedString>)> {
        let title = self.title.0.clone();
        let artist = self.artist_display_override.as_ref().map(|v| v.0.clone());
        Some((title, artist))
    }

    fn get_grid_content_for(
        &self,
        _cx: &mut App,
        context: GridContext,
    ) -> Option<(SharedString, Option<SharedString>)> {
        let title = self.title.0.clone();

        let artist_part: Option<String> = match context {
            GridContext::Table => self
                .artist_display_override
                .as_ref()
                .map(|v| v.0.to_string()),
            GridContext::Standalone => None,
        };

        let secondary = match artist_part {
            Some(artist) => {
                format_album_release_date_with(self.release_date.as_ref(), "Y", "medium")
                    .map(|year| format!("{artist} • {year}").into())
                    .or(Some(SharedString::from(artist)))
            }
            None => format_album_release_date(self.release_date.as_ref(), self.date_precision),
        };

        Some((title, secondary))
    }

    fn is_available(&self, cx: &mut App) -> bool {
        // 缓存的可用性快照（启动与扫描完成时各自重载一次）：先前每行一次
        // `block_on` 查询加每曲目一次 stat，会让每次滚动的行构建都卡住
        cx.global::<Models>()
            .available_albums
            .read(cx)
            .as_ref()
            .is_some_and(|set| set.contains(&self.id))
    }
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum TrackColumn {
    TrackNumber,
    Title,
    Album,
    Artist,
    Length,
}

impl Column for TrackColumn {
    fn get_column_name(&self) -> SharedString {
        match self {
            TrackColumn::TrackNumber => tr!("TRACK_NUMBER", "#").into(),
            TrackColumn::Title => tr!("COLUMN_TITLE").into(),
            TrackColumn::Album => tr!("COLUMN_ALBUM", "Album").into(),
            TrackColumn::Artist => tr!("COLUMN_ARTIST").into(),
            TrackColumn::Length => tr!("COLUMN_LENGTH", "Length").into(),
        }
    }

    fn ident(&self) -> &'static str {
        match self {
            TrackColumn::TrackNumber => "track_number",
            TrackColumn::Title => "title",
            TrackColumn::Album => "album",
            TrackColumn::Artist => "artist",
            TrackColumn::Length => "length",
        }
    }

    fn is_hideable(&self) -> bool {
        !matches!(self, TrackColumn::Title)
    }

    fn all_columns() -> &'static [Self] {
        &[
            TrackColumn::TrackNumber,
            TrackColumn::Title,
            TrackColumn::Album,
            TrackColumn::Artist,
            TrackColumn::Length,
        ]
    }
}

impl TableData<TrackColumn> for Track {
    type Identifier = (i64, Option<i64>, String);
    type ContextMenuContext = TrackContextMenuContext;

    fn get_table_name() -> SharedString {
        tr!("TABLE_TRACKS", "Tracks").into()
    }

    fn get_table_key() -> &'static str {
        "tracks"
    }

    fn get_rows(
        pool: sqlx::SqlitePool,
        sort: Option<TableSort<TrackColumn>>,
    ) -> BoxFuture<'static, anyhow::Result<Vec<Self::Identifier>>> {
        let sort_method = match sort {
            Some(TableSort { column, ascending }) => match (column, ascending) {
                (TrackColumn::Title, true) => TrackSortMethod::TitleAsc,
                (TrackColumn::Title, false) => TrackSortMethod::TitleDesc,
                (TrackColumn::Artist, true) => TrackSortMethod::ArtistAsc,
                (TrackColumn::Artist, false) => TrackSortMethod::ArtistDesc,
                (TrackColumn::Album, true) => TrackSortMethod::AlbumAsc,
                (TrackColumn::Album, false) => TrackSortMethod::AlbumDesc,
                (TrackColumn::Length, true) => TrackSortMethod::DurationAsc,
                (TrackColumn::Length, false) => TrackSortMethod::DurationDesc,
                (TrackColumn::TrackNumber, true) => TrackSortMethod::TrackNumberAsc,
                (TrackColumn::TrackNumber, false) => TrackSortMethod::TrackNumberDesc,
            },
            None => TrackSortMethod::ArtistAsc,
        };

        Box::pin(async move { Ok(db::list_tracks(&pool, sort_method).await?) })
    }

    fn get_row(cx: &mut gpui::App, id: Self::Identifier) -> anyhow::Result<Option<Arc<Self>>> {
        // 先查预取缓存：命中就绕开下面那次 UI 线程 `block_on`
        // （滚出 keep-around 区带后，每个新建行都要付一次）
        if let Some(track) = cached_row(track_row_cache(), id.0) {
            return Ok(Some(track));
        }

        Ok(cx.get_track_by_id(id.0).ok())
    }

    fn get_column(&self, cx: &mut App, column: TrackColumn) -> Option<SharedString> {
        match column {
            TrackColumn::TrackNumber => {
                // 缓存的专辑元数据：重建一行过去会为每个渲染列发一次 `get_album_by_id` block_on
                let vinyl_numbering = self
                    .album_id
                    .and_then(|id| cached_album_metadata(cx, id))
                    .map(|album| album.vinyl_numbering)
                    .unwrap_or(false);

                match (self.disc_number, self.track_number) {
                    (Some(disc), Some(track)) => {
                        match vinyl_side_label(disc).filter(|_| vinyl_numbering) {
                            Some(side) => Some(format!("{}{}", side, track).into()),
                            None => Some(format!("{}-{}", disc, track).into()),
                        }
                    }
                    (None, Some(track)) => Some(track.to_string().into()),
                    _ => None,
                }
            }
            TrackColumn::Title => Some(self.title.0.clone()),
            TrackColumn::Album => {
                if let Some(album_id) = self.album_id {
                    cached_album_metadata(cx, album_id).map(|v| v.title.0.clone())
                } else {
                    None
                }
            }
            TrackColumn::Artist => {
                if let Some(artist) = &self.artist_names {
                    Some(artist.0.clone())
                } else if let Some(album_id) = self.album_id {
                    cached_album_metadata(cx, album_id).and_then(|album| {
                        album.artist_display_override.as_ref().map(|v| v.0.clone())
                    })
                } else {
                    None
                }
            }
            TrackColumn::Length => Some(format_duration(self.duration, true).into()),
        }
    }

    fn get_image_path(&self) -> Option<SharedString> {
        // 每首曲目都有自己的封面关联（与专辑相同时即共享同一张）
        Some(format!("!db://track/{}/thumb", self.id).into())
    }

    fn get_full_image_key(&self) -> Option<ManagedImageKey> {
        Some(ManagedImageKey::Track(self.id))
    }

    fn has_images() -> bool {
        true
    }

    fn column_monospace(_column: TrackColumn) -> bool {
        false
    }

    fn get_element_id(&self) -> impl Into<gpui::ElementId> {
        ("track", self.id as u32)
    }

    fn get_table_id(&self) -> Self::Identifier {
        (
            self.id,
            self.album_id,
            self.location.to_string_lossy().to_string(),
        )
    }

    fn track_path(&self) -> Option<&std::path::Path> {
        Some(&self.location)
    }

    fn default_columns() -> IndexMap<TrackColumn, f32, FxBuildHasher> {
        default_column_widths([
            (TrackColumn::TrackNumber, 75.0),
            (TrackColumn::Title, 425.0),
            (TrackColumn::Album, 210.0),
            (TrackColumn::Artist, 190.0),
            (TrackColumn::Length, 100.0),
        ])
    }

    fn get_drag_data(&self) -> Option<TableDragData> {
        Some(TableDragData::Track(TrackDragData::from_track(
            self.id,
            self.album_id,
            self.location.clone(),
            self.title.0.clone(),
        )))
    }

    fn is_available(&self, cx: &mut App) -> bool {
        // HTTP(S) 流没有磁盘文件，而可用性快照只认本地路径：在线曲目必须直接
        // 短路为可用，与 is_track_path_available 的做法完全一致
        if is_online_path(&self.location) {
            return true;
        }

        // 缓存的可用性快照（启动与扫描完成时重载，与专辑/歌手集合同一趟）：先前
        // 每行一次 `path.exists()` stat 会让每次滚动的行构建都卡住。不过在首次
        // 重载落地之前，仍要回落到加快照之前的确切行为——`None` 绝不能被读成
        // 「不可用」，因为在那个启动窗口里构建的行只捕获一次判定，此后一直是
        // 置灰且点不动，直到整表重载。
        match cx.global::<Models>().available_tracks.read(cx).as_ref() {
            Some(set) => set.contains(&self.id),
            None => self.location.exists(),
        }
    }

    fn get_context_menu(
        &self,
        _window: &mut gpui::Window,
        _cx: &mut App,
        context: &Self::ContextMenuContext,
        _grid_context: GridContext,
        is_available: bool,
    ) -> Option<ContextMenuBuilder> {
        // `is_available` 在行构建时解析一次并被 builder 捕获：菜单树本身只在打开
        // 时才构建，因此每次重绘都重新 stat 文件既没必要也是错的。
        Some(TrackContextMenu::for_table(
            Arc::new(self.clone()),
            is_available,
            context,
        ))
    }

    fn get_context_menu_shared(
        row: &Arc<Self>,
        _window: &mut gpui::Window,
        _cx: &mut App,
        context: &Self::ContextMenuContext,
        _grid_context: GridContext,
        is_available: bool,
    ) -> Option<ContextMenuBuilder> {
        // 行以引用计数的形式进入 builder；深度克隆只在菜单真正打开时才发生
        Some(TrackContextMenu::for_table(
            row.clone(),
            is_available,
            context,
        ))
    }

    fn prefetch_rows(
        pool: sqlx::SqlitePool,
        ids: &[Self::Identifier],
    ) -> Option<BoxFuture<'static, ()>> {
        let ids: Vec<i64> = ids.iter().map(|id| id.0).collect();
        if ids.is_empty() {
            return None;
        }
        Some(Box::pin(prefetch_tracks_and_albums(pool, ids)))
    }

    fn clear_row_cache() {
        clear_row_cache(track_row_cache());
    }

    fn handle_middle_mouse(
        &self,
        _window: &mut gpui::Window,
        cx: &mut App,
        _grid_context: GridContext,
    ) {
        play_track_next(cx, self);
    }
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum ArtistColumn {
    Name,
    Albums,
    Tracks,
}

impl Column for ArtistColumn {
    fn get_column_name(&self) -> SharedString {
        match self {
            ArtistColumn::Name => tr!("COLUMN_NAME", "Name").into(),
            ArtistColumn::Albums => tr!("COLUMN_ALBUMS", "# of Albums").into(),
            ArtistColumn::Tracks => tr!("COLUMN_TRACKS", "# of Tracks").into(),
        }
    }

    fn ident(&self) -> &'static str {
        match self {
            ArtistColumn::Name => "name",
            ArtistColumn::Albums => "albums",
            ArtistColumn::Tracks => "tracks",
        }
    }

    fn is_hideable(&self) -> bool {
        !matches!(self, ArtistColumn::Name)
    }

    fn all_columns() -> &'static [Self] {
        &[
            ArtistColumn::Name,
            ArtistColumn::Albums,
            ArtistColumn::Tracks,
        ]
    }
}

impl TableData<ArtistColumn> for ArtistWithCounts {
    type Identifier = i64;
    type ContextMenuContext = ();

    fn get_table_name() -> SharedString {
        tr!("TABLE_ARTISTS", "Artists").into()
    }

    fn get_table_key() -> &'static str {
        "artists"
    }

    fn get_rows(
        pool: sqlx::SqlitePool,
        sort: Option<TableSort<ArtistColumn>>,
    ) -> BoxFuture<'static, anyhow::Result<Vec<Self::Identifier>>> {
        let sort_method = match sort {
            Some(TableSort { column, ascending }) => match (column, ascending) {
                (ArtistColumn::Name, true) => ArtistSortMethod::NameAsc,
                (ArtistColumn::Name, false) => ArtistSortMethod::NameDesc,
                (ArtistColumn::Albums, true) => ArtistSortMethod::AlbumsAsc,
                (ArtistColumn::Albums, false) => ArtistSortMethod::AlbumsDesc,
                (ArtistColumn::Tracks, true) => ArtistSortMethod::TracksAsc,
                (ArtistColumn::Tracks, false) => ArtistSortMethod::TracksDesc,
            },
            None => ArtistSortMethod::NameAsc,
        };

        Box::pin(async move { Ok(db::list_artists(&pool, sort_method).await?) })
    }

    fn get_row(cx: &mut gpui::App, id: Self::Identifier) -> anyhow::Result<Option<Arc<Self>>> {
        // 先查预取缓存：命中就绕开下面那次 UI 线程 `block_on`
        // （滚出 keep-around 区带后，每个新建行都要付一次）
        if let Some(artist) = cached_row(artist_row_cache(), id) {
            return Ok(Some(artist));
        }

        Ok(cx.get_artist_with_counts(id).ok())
    }

    fn prefetch_rows(
        pool: sqlx::SqlitePool,
        ids: &[Self::Identifier],
    ) -> Option<BoxFuture<'static, ()>> {
        prefetch_ids(artist_row_cache(), pool, ids.to_vec())
    }

    fn clear_row_cache() {
        clear_row_cache(artist_row_cache());
    }

    fn get_column(&self, _cx: &mut App, column: ArtistColumn) -> Option<SharedString> {
        match column {
            ArtistColumn::Name => self.name.as_ref().map(|v| v.0.clone()),
            ArtistColumn::Albums => Some(self.album_count.to_string().into()),
            ArtistColumn::Tracks => Some(self.track_count.to_string().into()),
        }
    }

    fn get_image_path(&self) -> Option<SharedString> {
        None
    }

    fn get_full_image_key(&self) -> Option<ManagedImageKey> {
        None
    }

    fn has_images() -> bool {
        false
    }

    fn column_monospace(_column: ArtistColumn) -> bool {
        false
    }

    fn get_element_id(&self) -> impl Into<gpui::ElementId> {
        ("artist", self.id as u32)
    }

    fn get_table_id(&self) -> Self::Identifier {
        self.id
    }

    fn is_available(&self, cx: &mut App) -> bool {
        // 缓存的可用性快照（启动与扫描完成时各自重载一次）：先前每行一次
        // `list_all_tracks_by_artist` 查询加每曲目一次 stat，会让每次滚动的行构建都卡住
        cx.global::<Models>()
            .available_artists
            .read(cx)
            .as_ref()
            .is_some_and(|set| set.contains(&self.id))
    }

    fn default_columns() -> IndexMap<ArtistColumn, f32, FxBuildHasher> {
        default_column_widths([
            (ArtistColumn::Name, 400.0),
            (ArtistColumn::Albums, 150.0),
            (ArtistColumn::Tracks, 150.0),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AlbumColumn, ArtistColumn, TrackColumn, album_release_date_format, parse_album_release_date,
    };
    use crate::ui::components::table::table_data::Column;
    use chrono::{TimeZone, Utc};
    use meliora_library::types::{
        DATE_PRECISION_FULL_DATE, DATE_PRECISION_YEAR, DATE_PRECISION_YEAR_MONTH, DBString,
    };

    /// 分块预取与逐行读取必须取回同一组列：两张查询的 SELECT 清单各写一份，单侧改动
    /// （给单行查询加一列、漏给分块查询）会让同一行在滚动预取后与逐行读取后形状
    /// 不同——缺列在预取路径上只留一条 debug 日志，那一行永远显示占位。
    /// 断言方式：两份语句各去掉自己的 WHERE 尾巴后，剩余文本（忽略空白与注释）相等。
    #[test]
    fn chunk_queries_match_their_single_row_queries() {
        fn normalize(sql: &str) -> String {
            sql.lines()
                .map(str::trim)
                .filter(|line| !line.is_empty() && !line.starts_with("--"))
                .collect::<Vec<_>>()
                .join(" ")
        }
        fn head(label: &str, sql: &str, tail: &str) -> String {
            normalize(sql)
                .strip_suffix(&normalize(tail))
                .unwrap_or_else(|| panic!("{label}: 查询不再以 `{tail}` 收尾"))
                .to_owned()
        }

        let cases = [
            (
                "album",
                include_str!("../../queries/library/find_albums_by_ids.sql"),
                include_str!("../../queries/library/find_album_metadata_by_id.sql"),
                "WHERE id IN ({})",
                "WHERE id = $1;",
            ),
            (
                "track",
                include_str!("../../queries/library/find_tracks_by_ids.sql"),
                include_str!("../../queries/library/find_track_by_id.sql"),
                "WHERE id IN ({})",
                "WHERE id = $1;",
            ),
            (
                "artist",
                include_str!("../../queries/library/find_artists_with_counts_by_ids.sql"),
                include_str!("../../queries/library/find_artist_with_counts_by_id.sql"),
                "WHERE a.id IN ({})",
                "WHERE a.id = $1;",
            ),
        ];
        for (label, chunk, single, chunk_tail, single_tail) in cases {
            assert_eq!(
                head(label, chunk, chunk_tail),
                head(label, single, single_tail),
                "{label}: 分块查询与单行查询的列集漂移"
            );
        }
    }

    #[test]
    fn selects_release_date_formats_for_each_precision() {
        assert_eq!(
            album_release_date_format(DATE_PRECISION_YEAR),
            Some(("Y", "medium"))
        );
        assert_eq!(
            album_release_date_format(DATE_PRECISION_YEAR_MONTH),
            Some(("YM", "medium"))
        );
        assert_eq!(
            album_release_date_format(DATE_PRECISION_FULL_DATE),
            Some(("YMD", "medium"))
        );
    }

    #[test]
    fn parses_stored_release_dates_at_utc_midnight() {
        assert_eq!(
            parse_album_release_date(&DBString::from("1995-06-01")),
            Some(Utc.with_ymd_and_hms(1995, 6, 1, 0, 0, 0).single().unwrap())
        );
    }

    /// 表格图像键契约：TableItem 消费 `get_image_path`（22px 列表小行走 70px 缩略图
    /// URI），GridItem 消费 `get_full_image_key`（网格卡片用全尺寸封面键 + 256px
    /// 受界解码）。两条路径键不同、互不混用，破坏任何一边都会静默降级封面清晰度。
    #[test]
    fn album_image_contract_distinguishes_table_thumb_and_grid_full_key() {
        use crate::ui::components::managed_image::ManagedImageKey;
        use crate::ui::components::table::table_data::TableData;
        use meliora_library::types::Album;

        let album = Album {
            id: 42,
            title: DBString::from("测试专辑"),
            artist_display_override: None,
            release_date: None,
            date_precision: None,
            label: None,
            catalog_number: None,
            isrc: None,
            vinyl_numbering: false,
        };

        // TableItem 消费 get_image_path：22px 列表小行使用 70px 缩略图
        assert_eq!(
            album.get_image_path().map(|s| s.to_string()),
            Some("!db://album/42/thumb".to_string())
        );

        // GridItem 消费 get_full_image_key：网格卡片使用全尺寸封面键 + 256px 受界解码
        assert_eq!(album.get_full_image_key(), Some(ManagedImageKey::Album(42)));
    }

    /// 列持久化键契约（AGENTS 10-31 契约 3）：列宽/列序/排序一律以 `ident` 为键，
    /// 本地化显示名（`get_column_name`）绝不参与——否则切界面语言即静默重置整表
    /// 设置。三条断言对应三种真实翻车：键重复（两列共用一个槽位）、ident 与
    /// from_ident 不成对（设置加载静默丢列）、键并非稳定标识（含空白或非小写
    /// ASCII 说明它来自 tr! 显示名）。
    fn assert_column_ident_contract<C: Column + 'static>() {
        let all = C::all_columns();
        assert!(
            !all.is_empty(),
            "{} 的 all_columns 为空",
            std::any::type_name::<C>()
        );
        for (i, column) in all.iter().enumerate() {
            let ident = column.ident();
            assert!(
                !ident.is_empty()
                    && ident
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'),
                "{column:?} 的 ident 不是稳定键：{ident:?}"
            );
            for other in &all[i + 1..] {
                assert_ne!(
                    ident,
                    other.ident(),
                    "{column:?} 与 {other:?} 共用 ident {ident:?}"
                );
            }
            assert_eq!(
                C::from_ident(ident),
                Some(*column),
                "{ident:?} 无法反解回 {column:?}"
            );
        }
    }

    #[test]
    fn table_columns_use_stable_persistence_keys() {
        assert_column_ident_contract::<AlbumColumn>();
        assert_column_ident_contract::<TrackColumn>();
        assert_column_ident_contract::<ArtistColumn>();
    }
}

/// 表格读取路径的耗时探针——库加载、排序以及滚动时行预取的 §37 回归防护层。
/// 配套探针：`row_build_bench`（逐行查询）、`test_support::scale_probe`
/// （100k 次热读取，含搜索索引查询）、`session_storage` 的大会话 bench。
///
/// ```text
/// cargo test --release table::bench -- --ignored --nocapture
/// ```
#[cfg(test)]
mod bench {
    use super::{clear_row_cache, prefetch_rows_chunked, track_row_cache};
    use meliora_library::db::{self, TrackSortMethod};
    use meliora_library::testing::{create_test_pool, seed_library};

    const ALBUMS: usize = 200;
    const TRACKS_PER_ALBUM: usize = 50;
    const ARTISTS: usize = ALBUMS;

    /// 这个规模下整表加载要几十 ms，因此只跑寥寥几轮，而不用共享的 400 次
    /// 微查询助手。
    fn summarize_table(name: &str, runs: usize, mut f: impl FnMut()) {
        f(); // 预热：首轮会把页缓存填满
        let mut samples = Vec::with_capacity(runs);
        for _ in 0..runs {
            let start = std::time::Instant::now();
            f();
            samples.push(start.elapsed().as_secs_f64() * 1_000.0);
        }
        let min = samples.iter().copied().fold(f64::INFINITY, f64::min);
        let mean = samples.iter().sum::<f64>() / runs as f64;
        println!("{name:<28} min={min:>8.1}ms  mean={mean:>8.1}ms  ({runs} runs)");
    }

    #[test]
    #[ignore = "timing report, run with --ignored --nocapture"]
    fn report_table_read_costs() {
        // 启动期数据库那一半：建池 + 迁移（[startup] 日志里的
        // `database pool ready elapsed_ms` 在现场量的是同一件事）。
        let pool_start = std::time::Instant::now();
        let (_dir, pool) = meliora_core::RUNTIME.block_on(async {
            let (dir, pool) = create_test_pool("table-bench").await;
            seed_library(&pool, ALBUMS, TRACKS_PER_ALBUM, ARTISTS).await;
            (dir, pool)
        });
        println!(
            "create_test_pool (pool + migrate): {:?}",
            pool_start.elapsed()
        );
        let total_tracks = ALBUMS * TRACKS_PER_ALBUM;
        println!("library: {ALBUMS} albums, {total_tracks} tracks, {ARTISTS} artists");

        // ---- 库加载 + 排序：全部表格排序方式 ----
        // 默认排序（`None` → ArtistAsc）就是 find_tracks_artist_asc.sql 里记录的那笔
        // 已接受技术债——整表 JOIN + COALESCE 排序；这些数字是它的回归基线。
        let sorts: Vec<(&str, TrackSortMethod)> = vec![
            (
                "list_tracks ArtistAsc (default)",
                TrackSortMethod::ArtistAsc,
            ),
            ("list_tracks ArtistDesc", TrackSortMethod::ArtistDesc),
            ("list_tracks TitleAsc", TrackSortMethod::TitleAsc),
            ("list_tracks AlbumAsc", TrackSortMethod::AlbumAsc),
            ("list_tracks DurationAsc", TrackSortMethod::DurationAsc),
            (
                "list_tracks TrackNumberAsc",
                TrackSortMethod::TrackNumberAsc,
            ),
        ];
        for (label, sort) in sorts {
            summarize_table(label, 5, || {
                let _ = meliora_core::RUNTIME
                    .block_on(db::list_tracks(&pool, sort))
                    .unwrap();
            });
        }

        // ---- 滚动预取：对冷 id 的分块 IN 查询 ----
        // 预取会滤掉已在缓存里的 id，所以每次发射都拿一段全新的冷 id 并先清空缓存
        // （属准备工作，不计入耗时）；3 次中的最好值代表每块的成本。
        let all_ids: Vec<i64> = (0..total_tracks as i64).collect();
        for chunk_count in [1usize, 10] {
            let mut best_ms = f64::INFINITY;
            for shot in 0..3 {
                let slice: Vec<i64> = all_ids.iter().skip(shot * 900).take(900).copied().collect();
                if slice.len() < 900 {
                    break;
                }
                clear_row_cache(track_row_cache());
                let start = std::time::Instant::now();
                meliora_core::RUNTIME.block_on(prefetch_rows_chunked(
                    track_row_cache(),
                    pool.clone(),
                    slice,
                ));
                best_ms = best_ms.min(start.elapsed().as_secs_f64() * 1_000.0);
            }
            println!(
                "prefetch chunk x{chunk_count:<2} (900 ids each)   {:>8.1}ms per chunk  \
                 {:>7.1}µs/id  (best of 3)",
                best_ms,
                best_ms * 1_000.0 / 900.0,
            );
        }
        clear_row_cache(track_row_cache());
    }
}

/// settings 持久化层的旧键迁移测试（Phase B1 自 meliora-settings member
/// 迁入：被测迁移逻辑依赖 Album/AlbumColumn 与 TableData trait，这些类型
/// 住在本 crate，member 测试够不着）。
#[cfg(test)]
mod legacy_table_settings_migration_tests {
    use std::collections::HashMap;

    #[test]
    fn legacy_hidden_columns_are_migrated_to_stable_idents() {
        use super::{Album, AlbumColumn, migrate_legacy_table_entry};
        use crate::ui::components::table::table_data::{Column, TableData};

        let mut entry = crate::ui::storage::TableSettings {
            hidden_columns: vec![AlbumColumn::Artist.get_column_name().to_string()],
            ..Default::default()
        };
        let legacy_key = <Album as TableData<AlbumColumn>>::get_table_name().to_string();
        let table_key = migrate_legacy_table_entry::<Album, AlbumColumn>(&legacy_key, &mut entry);

        assert_eq!(table_key, Some("albums"));
        assert!(!entry.column_order.iter().any(|c| c == "artist"));
        assert!(entry.column_order.iter().any(|c| c == "title"));
        assert!(entry.column_order.iter().any(|c| c == "date"));
    }

    #[test]
    fn legacy_locale_dependent_table_settings_migrate_to_stable_keys() {
        use super::{Album, AlbumColumn, migrate_legacy_table_settings};
        use crate::ui::components::table::table_data::{Column, TableData};

        let dir = meliora_test_support::TestDir::new("meliora-settings-mig-test");
        let path = dir.join("storage.json");
        let storage = crate::ui::storage::Storage::new(path);

        let legacy_key = <Album as TableData<AlbumColumn>>::get_table_name().to_string();
        let display_name = |column: &AlbumColumn| column.get_column_name().to_string();
        let stored = crate::ui::storage::StorageData {
            table_settings: HashMap::from([
                (
                    legacy_key.clone(),
                    crate::ui::storage::TableSettings {
                        column_widths: HashMap::from([
                            (display_name(&AlbumColumn::Title), 240.0),
                            (display_name(&AlbumColumn::Artist), 180.0),
                            // 解析不了的引用直接丢弃
                            ("not-a-column".to_string(), 55.0),
                        ]),
                        column_order: vec![
                            display_name(&AlbumColumn::Artist),
                            display_name(&AlbumColumn::Title),
                        ],
                        hidden_columns: Vec::new(),
                        view_mode: crate::ui::storage::TableViewModeSetting::List,
                        sort: None,
                    },
                ),
                // 表键对不上任何已知表的条目原样保留
                (
                    "made-up-table".to_string(),
                    crate::ui::storage::TableSettings::default(),
                ),
            ]),
            ..crate::ui::storage::StorageData::default()
        };

        storage.save(&stored);
        let mut loaded = storage.load_or_default();
        migrate_legacy_table_settings(&mut loaded.table_settings);

        let migrated = loaded
            .table_settings
            .get("albums")
            .expect("旧键应迁移到稳定表键");
        assert_eq!(migrated.column_order, ["artist", "title"]);
        assert_eq!(migrated.column_widths.get("title"), Some(&240.0));
        assert_eq!(migrated.column_widths.get("artist"), Some(&180.0));
        assert!(!migrated.column_widths.contains_key("not-a-column"));
        assert!(!loaded.table_settings.contains_key(&legacy_key));
        assert!(loaded.table_settings.contains_key("made-up-table"));
    }
}
