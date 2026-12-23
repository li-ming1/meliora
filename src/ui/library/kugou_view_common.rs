//! 两个酷狗发现视图（`kugou_ranks` 与 `kugou_playlists`）的共享部分：固定的曲目行高、
//! 曲目行视图构造器、共享加载态、加载失败文案与点赞状态机。与它的两个使用者一起受
//! `kugou` cargo feature 门控。
//!
//! 这里放的是当所有真实差异——元素 id 前缀、时长补齐、已点赞谓词、点赞回调——都改为
//! 参数注入后，两个视图之间逐字节相同的片段（2026-10-15 收编台阶 D）。同一轮收编里与
//! 音源无关的布局片段（列表容器、页面滚动器、Load More 药丸）住在 `ui::online_common`；
//! 本文件只收天生属于酷狗的部分（liked-set 谓词、播放/点赞/下载回调、加载失败文案与共享加载态）。

use std::collections::HashSet;
use std::sync::Arc;

use cntp_i18n::tr;
use gpui::{AnyElement, App, Context, Entity, IntoElement, SharedString};

use crate::ui::{
    kugou::{KugouTrackInfo, play_track_now},
    online_track_row::track_row,
    theme::Theme,
};

/// uniform_list 按第一行量出的单一固定高度步进各行，所以曲目行钉死为自然高度：
/// 上下 padding 8px 各一次、一个 text_sm 标题行、1px 间隔、一个 text_xs 副标题行，
/// 再加 1px 下边框。两个发现视图渲染同一套行布局，因此共用这个值。
pub(crate) const ONLINE_TRACK_ROW_HEIGHT: f32 = 60.0;

/// 两个发现视图统一的「加载失败」文案：前缀本地化，原始错误原样接在后面。
/// 这是 `KUGOU_LOAD_FAILED` 词条的唯一定义点（带默认串），其它地方只许裸引用。
pub(crate) fn load_failed_message(err: &impl std::fmt::Display) -> SharedString {
    tr!("KUGOU_LOAD_FAILED", "Request failed: {{err}}", err = !err).into()
}

/// 两个发现视图共享的曲目列表加载态：数据本体在视图的 `tracks` 向量里，
/// 这里只记「是否在途 / 上次失败」。成功回到 `Idle`。
pub(crate) enum TracksState {
    Idle,
    Loading,
    Failed(SharedString),
}

/// 两个发现视图共用的点赞状态：会话内乐观覆盖、在途去重与失败回滚。
///
/// `unliked` 只服务「我喜欢的」歌单（listid 2）：该页每首曲目默认已点赞，
/// 判据是「全局集合 − 本会话取消赞」；其余页面的判据是「会话赞 OR 全局集合」，
/// 因此其它视图不会往里写。账号切换清三个集合；打开另一个歌单只清 `unliked`
/// （会话赞跨歌单继续有效）。
#[derive(Default)]
pub(crate) struct LikeState {
    liked: HashSet<String>,
    unliked: HashSet<String>,
    in_flight: HashSet<String>,
    /// 账号代纪：`clear()`（换号/登出）递增。乐观更新的结果回调跨网络往返，
    /// 旧账号回调落地时若代纪已变，既不回滚也不碰 `in_flight`——否则旧账号的
    /// 失败快照会把它的 liked/unliked 旗标写进新账号的会话状态（契约 3 的
    /// 视图级同型守卫）。
    epoch: u64,
}

/// 一次乐观更新的失败回滚快照。
#[derive(Clone, Copy)]
struct LikeSnapshot {
    want_liked: bool,
    was_liked: bool,
    was_unliked: bool,
    /// 发起本次更新的账号代纪；落地时与 `LikeState::epoch` 不符即丢弃。
    epoch: u64,
}

impl LikeState {
    /// 账号切换/重置：三个集合一并清空，并递增代纪使旧账号的在途回调失效。
    pub(crate) fn clear(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.liked.clear();
        self.unliked.clear();
        self.in_flight.clear();
    }

    /// 打开另一个歌单：只清「本会话取消赞」。
    pub(crate) fn clear_unliked(&mut self) {
        self.unliked.clear();
    }

    fn is_liked_with(&self, hash: &str, liked_playlist: bool, global_liked: bool) -> bool {
        if liked_playlist {
            global_liked && !self.unliked.contains(hash)
        } else {
            self.liked.contains(hash) || global_liked
        }
    }

    /// 在途去重 + 乐观更新。`None` 表示该曲目已有请求在途。
    fn begin(&mut self, hash: &str, liked_playlist: bool) -> Option<LikeSnapshot> {
        let global_liked = crate::ui::kugou::liked_set_contains(hash);
        self.begin_with(hash, liked_playlist, global_liked)
    }

    /// 纯状态机入口：全局已点赞状态由调用方给入，便于单测。
    fn begin_with(
        &mut self,
        hash: &str,
        liked_playlist: bool,
        global_liked: bool,
    ) -> Option<LikeSnapshot> {
        if !self.in_flight.insert(hash.to_string()) {
            return None;
        }
        let want_liked = !self.is_liked_with(hash, liked_playlist, global_liked);
        let snapshot = LikeSnapshot {
            want_liked,
            was_liked: self.liked.contains(hash),
            was_unliked: self.unliked.contains(hash),
            epoch: self.epoch,
        };
        if want_liked {
            self.liked.insert(hash.to_string());
            if liked_playlist {
                self.unliked.remove(hash);
            }
        } else {
            self.liked.remove(hash);
            if liked_playlist {
                self.unliked.insert(hash.to_string());
            }
        }
        Some(snapshot)
    }

    /// 结果落地：移除在途标记；失败按快照回滚。返回是否需要重绘（仅失败为 true）。
    fn finish(&mut self, hash: &str, liked: bool, snapshot: LikeSnapshot) -> bool {
        // 账号已切换（或状态被整体重置）：旧账号的结果既不回滚也不释放
        // `in_flight`——那个标记此刻可能属于新账号对同一首的新一次点击。
        if snapshot.epoch != self.epoch {
            return false;
        }
        self.in_flight.remove(hash);
        if liked {
            return false;
        }
        if snapshot.was_liked {
            self.liked.insert(hash.to_string());
        } else {
            self.liked.remove(hash);
        }
        if snapshot.was_unliked {
            self.unliked.insert(hash.to_string());
        } else {
            self.unliked.remove(hash);
        }
        true
    }
}

/// 视图提供点赞状态与「当前是否在『我喜欢的』歌单」。
pub(crate) trait HasLikeState {
    fn like_state(&self) -> &LikeState;
    fn like_state_mut(&mut self) -> &mut LikeState;
    fn is_liked_playlist(&self) -> bool;

    /// 行渲染与舞台焦点用的前置判定（全局已点赞集合在此取）。
    fn track_liked(&self, hash: &str) -> bool {
        self.like_state().is_liked_with(
            hash,
            self.is_liked_playlist(),
            crate::ui::kugou::liked_set_contains(hash),
        )
    }
}

/// 赞/取消赞的完整流程：在途去重、乐观更新、失败回滚。两个发现视图共用；
/// 视图只需持有 [`LikeState`] 并声明当前是否在「我喜欢的」歌单里。
pub(crate) fn toggle_track_like<V: HasLikeState + 'static>(
    view: &mut V,
    track: &KugouTrackInfo,
    cx: &mut Context<V>,
) {
    let hash = track.hash.clone();
    let liked_playlist = view.is_liked_playlist();
    let Some(snapshot) = view.like_state_mut().begin(&hash, liked_playlist) else {
        return;
    };
    cx.notify();

    // 结果回调是唯一的回滚机制：失败立即还原乐观更新。
    let entity = cx.weak_entity();
    let on_result = Box::new(move |liked: bool, cx: &mut App| {
        let _ = entity.update(cx, |view, cx| {
            if view.like_state_mut().finish(&hash, liked, snapshot) {
                cx.notify();
            }
        });
    });
    if snapshot.want_liked {
        crate::ui::kugou::like_track_with_result(cx, track, on_result);
    } else {
        crate::ui::kugou::unlike_track_with_result(cx, track, on_result);
    }
}

/// 为两个视图之一构造一行发现曲目。行本身是 [`track_row`]；两个视图之间的差异只有
/// 元素 id 前缀、时长是否补齐到整分钟、已点赞谓词与点赞回调——全部注入，于是逐行的
/// 闭包管道（用 Arc clone 而非深拷贝、弱实体 upgrade）只存在一份而不是两份。
///
/// 行是在 uniform_list 的渲染闭包内部构造的，那里只有 `&App`，因此这里没有
/// `cx.listener` 可用：点赞处理器改经弱句柄抵达视图。
#[allow(clippy::too_many_arguments)] // 构建器风格的行 API，与它喂给的 track_row 同形
pub(crate) fn kugou_track_row_view<V: 'static>(
    view: &V,
    entity: &Entity<V>,
    track: &Arc<KugouTrackInfo>,
    index: usize,
    cx: &App,
    id_prefix: &'static str,
    pad_minutes: bool,
    is_liked: impl Fn(&V, &str) -> bool,
    on_like: impl Fn(&mut V, &Arc<KugouTrackInfo>, &mut Context<V>) + 'static,
) -> AnyElement {
    let theme = cx.global::<Theme>();
    let liked = is_liked(view, &track.hash);
    // 行闭包必须持有自己数据的拥有权（'static）：捕获 Arc clone（只加引用计数），
    // 而不是每个可见行每次重绘三次深拷贝——完整 clone 每次都重新分配 `hash: String`。
    let play = track.clone();
    let like = track.clone();
    let download = track.clone();
    let weak = entity.downgrade();

    track_row(
        theme,
        track,
        index,
        id_prefix,
        true,
        pad_minutes,
        liked,
        move |_, _, cx| {
            play_track_now(cx, &play);
        },
        move |_, _, cx| {
            let Some(view) = weak.upgrade() else {
                return;
            };
            view.update(cx, |this, cx| on_like(this, &like, cx));
        },
        move |_, _, cx| {
            crate::ui::kugou::download::download_track_ui(cx, (*download).clone());
        },
    )
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 回归哨兵：榜单与歌单两个视图取的是同一个常量，行步进的一致由构造保证，
    /// 不需要这条测试来比对两个视图。它防的是"常量被改而没人注意"；行布局与
    /// 60.0 是否仍然相符，得靠肉眼或截图核对。
    #[test]
    fn shared_online_row_constants_are_pinned() {
        assert_eq!(ONLINE_TRACK_ROW_HEIGHT, 60.0);
    }

    /// 普通页：点一下转成「已赞」，在途时再点被忽略，失败回滚到点前状态。
    #[test]
    fn optimistic_like_rolls_back_on_failure() {
        let mut state = LikeState::default();
        let snapshot = state.begin_with("h", false, false).expect("first click");
        assert!(snapshot.want_liked);
        assert!(state.is_liked_with("h", false, false));
        assert!(state.begin_with("h", false, false).is_none());
        assert!(state.finish("h", false, snapshot));
        assert!(!state.is_liked_with("h", false, false));
    }

    /// 「我喜欢的」歌单：曲目默认全局已赞；取消赞先只落本会话，失败回滚后
    /// 重新可见为已赞。
    #[test]
    fn liked_playlist_unlike_rolls_back_to_globally_liked() {
        let mut state = LikeState::default();
        let snapshot = state.begin_with("h", true, true).expect("first click");
        assert!(!snapshot.want_liked);
        assert!(!state.is_liked_with("h", true, true));
        assert!(state.finish("h", false, snapshot));
        assert!(state.is_liked_with("h", true, true));
    }

    /// 成功落地：保留乐观值、清掉在途标记（同一首能再点一次）。
    #[test]
    fn success_keeps_optimistic_value_and_releases_in_flight() {
        let mut state = LikeState::default();
        let snapshot = state.begin_with("h", false, false).expect("first click");
        assert!(!state.finish("h", true, snapshot));
        assert!(state.is_liked_with("h", false, false));
        assert!(state.begin_with("h", false, false).is_some());
    }

    /// 换号（`clear`）后，旧账号在途请求的结果不得写进新账号的会话状态：
    /// 失败不回滚，也不得释放新账号对同一首重新发起的在途标记。
    #[test]
    fn stale_result_after_account_switch_is_ignored() {
        let mut state = LikeState::default();
        // 旧账号：普通页点成已赞，请求在途。
        let stale = state.begin_with("h", false, false).expect("old click");
        state.clear();

        // 新账号：同一首再次点击（新的在途标记与乐观值）。
        let fresh = state.begin_with("h", false, false).expect("new click");
        // 旧账号的失败回调不得回滚新状态，也不得清掉新在途标记。
        assert!(!state.finish("h", false, stale));
        assert!(state.is_liked_with("h", false, false));
        assert!(
            state.begin_with("h", false, false).is_none(),
            "new in-flight must survive the stale callback"
        );

        // 新账号的回调仍正常落地并释放在途标记。
        assert!(!state.finish("h", true, fresh));
        assert!(state.begin_with("h", false, false).is_some());
    }
}
