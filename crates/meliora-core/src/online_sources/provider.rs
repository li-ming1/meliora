//! 在线源共享的身份、显示元数据与刷新契约。
use std::path::Path;

/// 在线源共享的展示元数据结构：`(name, artist, duration, cover_url)`。
pub type OnlineDisplay = (Option<String>, Option<String>, Option<i64>, Option<String>);

/// 标出一条 HTTP 队列条目来自哪个在线服务，信息量足以在重启后为它重新取一个新鲜（未过期）
/// 的流 URL。
///
/// 由 `playback::queue` 下沉而来（第①步；该模块再导出它，以保持既有使用点不变）。
/// Hash/Eq 供队列镜像对齐（queue_manager reconcile_original_queue_paths）按 identity
/// 建键：字段全为 String/i64，派生与手写 PartialEq 同语义，无行为变化。
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum OnlineIdentity {
    /// 酷狗：`song_url(hash, mix_song_id, album_id, quality, free_part)`。
    Kugou {
        hash: String,
        mix_song_id: i64,
        album_id: i64,
    },
}

/// 每次调用的刷新输入：每个编进来的 provider 的音质设置，加上队列条目的展示元数据。音质
/// 字段按 feature 门控以匹配实际存在的 provider，所以没有在线 feature 的构建里不带死字段。
/// 无 `kugou` 时没有任何借用字段，用零尺寸标记保住 `'a` 被使用（否则 E0392：
/// 「`online_sources` 不带 `kugou`」是根的合法 feature 组合，必须编得过）。
///
/// `non_exhaustive` 是结构守卫：外部只能经 [`RefreshContext::new`] 构造，新增/门控字段
/// 不会再把别的 member 的 struct literal 打穿（2026-12-03 实测：`_lifetime` 私有字段
/// 曾让 `--features online_sources` 单开时编译失败）。
#[non_exhaustive]
pub struct RefreshContext<'a> {
    #[cfg(feature = "kugou")]
    pub kugou_quality: &'a str,
    #[cfg(not(feature = "kugou"))]
    _lifetime: std::marker::PhantomData<&'a ()>,
    pub display: OnlineDisplay,
}

impl<'a> RefreshContext<'a> {
    pub fn new(display: OnlineDisplay) -> Self {
        Self {
            #[cfg(feature = "kugou")]
            kugou_quality: "",
            #[cfg(not(feature = "kugou"))]
            _lifetime: std::marker::PhantomData,
            display,
        }
    }

    /// 音质快照由播放层/UI 层提供；无 `kugou` 的构建里不存在这个旋钮。
    #[cfg(feature = "kugou")]
    #[must_use]
    pub fn with_kugou_quality(mut self, quality: &'a str) -> Self {
        self.kugou_quality = quality;
        self
    }
}

/// 与 provider 无关的持久化流路径视图：从该 provider 的注册表恢复出的 identity，加上为它
/// 记下的展示元数据。
pub struct OnlineTrackMatch {
    pub identity: OnlineIdentity,
    pub title: String,
    pub artist: String,
    pub album: String,
}

/// 第②步的接缝：每个编进来的 provider 一个实现。`kugou` 子模块里的自由函数仍是事实来源，
/// impl 只委托给它们，所以「加一个 provider」= 实现这个 trait 并注册进 [`super::providers`]——
/// 共享管线里不需要新的 match 分支。
#[async_trait::async_trait]
pub trait OnlineSourceProvider: Sync {
    /// `identity` 属于本 provider 的某个变体时返回 true。
    fn handles(&self, identity: &OnlineIdentity) -> bool;
    /// 经该 provider 的流注册表把持久化的流路径解析回 identity + 展示元数据。
    fn identify_path(&self, path: &Path) -> Option<OnlineTrackMatch>;
    /// 为 `identity` 重新取一个新鲜的流 URL，并把它重新登记进该 provider 的流注册表
    /// （歌词/喜欢/下载都按那个注册表解析，所以刷新过的 URL 必须重新注册，否则这些坏掉）。
    /// provider 再也产不出可播放 URL 时返回 `None`。
    async fn refresh_url(
        &self,
        identity: &OnlineIdentity,
        ctx: &RefreshContext<'_>,
    ) -> Option<String>;
}
