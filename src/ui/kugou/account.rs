//! 酷狗账号的会话缓存和换号通知。匿名榜单目录由榜单页单独持有。
use std::sync::Arc;

use gpui::{App, Context};

use super::{KugouPlaylistInfo, KugouTrackInfo};
use crate::ui::{
    online_common::{RootCache, write_pending_fetches},
    queue_actions,
};

pub(crate) static CACHED_PLAYLISTS: RootCache<Vec<KugouPlaylistInfo>> = RootCache::new();
pub(crate) static CACHED_RECOMMEND: RootCache<Vec<Arc<KugouTrackInfo>>> = RootCache::new();

/// 账号身份变了（登录/登出或换了一个账号）：丢掉所有以登录用户为键的会话缓存。
pub(crate) fn invalidate_online_account_caches(cx: &mut App) {
    // 先撤销取流请求和已就绪的待入队结果，释放抓取标记，再清掉旧账号的点击冷却。
    queue_actions::cancel_online(cx);
    write_pending_fetches().recent.clear();
    CACHED_PLAYLISTS.clear();
    CACHED_RECOMMEND.clear();
    // 喜欢缓存（星标 + unlike 用的 fileid）同属账号键：登录成功（on_login）与登出
    // 都经本函数，换号后旧账号的喜欢状态不再点亮星标、不再误删旧账号列表。
    meliora_core::online_sources::kugou::invalidate_liked_cache();
    // 直链缓存同理：条目是旧账号会话签发的签名 URL，换号后若命中会 403/无声。
    // 清空后新账号的首次播放会重新取自己的 URL（30min TTL 内也不会复用旧凭据）。
    meliora_core::online_sources::kugou::invalidate_stream_url_cache();
    // 代际信号递增：挂载中的在线歌单/榜单/发现页视图 observe 它按新登录态
    // 重建展示数据——设置是独立窗口，主窗的 kugou 页在换号期间仍挂载，
    // 只清缓存不发事件会让它滞留旧账号的歌单、榜单与星标。
    cx.set_global(KugouAccountEpoch(KugouAccountEpoch::current(cx) + 1));
}

/// 账号代际仅由身份变化推进。初次登录前为零。
#[derive(Clone, Copy, Default)]
pub(crate) struct KugouAccountEpoch(u64);

impl gpui::Global for KugouAccountEpoch {}

impl KugouAccountEpoch {
    fn current(cx: &App) -> u64 {
        cx.try_global::<Self>().map_or(0, |epoch| epoch.0)
    }

    /// 挂载时已按当前身份加载过，换号后才重建视图并使旧请求失效。
    pub(crate) fn observe_switch<V: 'static>(
        cx: &mut Context<V>,
        reset: fn(&mut V, &mut Context<V>),
    ) {
        let initial = Self::current(cx);
        cx.observe_global::<Self>(move |view: &mut V, cx: &mut Context<V>| {
            if Self::current(cx) != initial {
                reset(view, cx);
            }
        })
        .detach();
    }
}
