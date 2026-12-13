//! 两个酷狗发现视图（`kugou_ranks` 与 `kugou_playlists`）的共享部分：固定的曲目行高、
//! 曲目行视图构造器、共享加载态与加载失败文案。与它的两个使用者一起受 `kugou`
//! cargo feature 门控。
//!
//! 这里放的是当所有真实差异——元素 id 前缀、时长补齐、已点赞谓词、点赞回调——都改为
//! 参数注入后，两个视图之间逐字节相同的片段（2026-10-15 收编台阶 D）。同一轮收编里与
//! 音源无关的布局片段（列表容器、页面滚动器、Load More 药丸）住在 `ui::online_common`；
//! 本文件只收天生属于酷狗的部分（liked-set 谓词、播放/点赞/下载回调、加载失败文案与共享加载态）。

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
    tr!(
        "KUGOU_LOAD_FAILED",
        "Request failed: {{err}}",
        err = err.to_string()
    )
    .to_string()
    .into()
}

/// 两个发现视图共享的曲目列表加载态：数据本体在视图的 `tracks` 向量里，
/// 这里只记「是否在途 / 上次失败」。成功回到 `Idle`。
pub(crate) enum TracksState {
    Idle,
    Loading,
    Failed(SharedString),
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
            crate::ui::kugou::download_track_ui(cx, (*download).clone());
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
}
