//! 队列操作在点击时登记，加载可并行。本地和在线各按点击顺序提交，避免取流超时拖住本地操作。
//! 状态归当前应用所有，跨页面共享。等待期间只持有操作所需的数据，不依赖原页面存活。
use std::collections::VecDeque;

use gpui::{App, Global};
use meliora_playback::interface::PlaybackInterface;
use tokio::task::{JoinError, JoinHandle};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum QueueIntent {
    /// 立即播放、替换或随机播放。只有最后一次尚未执行的播放选择有效。
    Play,
    /// 追加和插队各自独立，每次点击都要执行。
    Add,
}

struct Pending<T> {
    id: u64,
    intent: QueueIntent,
    ready: Option<T>,
    on_cancel: Option<Box<dyn FnOnce()>>,
}

impl<T> Drop for Pending<T> {
    fn drop(&mut self) {
        // 撤销、清空或后台任务失败时立即释放在线抓取标记，允许用户重试同一首歌。
        if let Some(cancel) = self.on_cancel.take() {
            cancel();
        }
    }
}

struct QueueOrder<T> {
    next_id: u64,
    local: VecDeque<Pending<T>>,
    online: VecDeque<Pending<T>>,
}

impl<T> Default for QueueOrder<T> {
    fn default() -> Self {
        Self {
            next_id: 0,
            local: VecDeque::new(),
            online: VecDeque::new(),
        }
    }
}

impl<T> QueueOrder<T> {
    fn cancel_play(&mut self) {
        self.local.retain(|entry| entry.intent == QueueIntent::Add);
        self.online.retain(|entry| entry.intent == QueueIntent::Add);
    }

    fn reserve(&mut self, intent: QueueIntent) -> Pending<T> {
        if intent == QueueIntent::Play {
            self.cancel_play();
        }
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        Pending {
            id,
            intent,
            ready: None,
            on_cancel: None,
        }
    }

    fn begin(&mut self, intent: QueueIntent) -> u64 {
        let entry = self.reserve(intent);
        let id = entry.id;
        self.local.push_back(entry);
        id
    }

    fn begin_online(&mut self, intent: QueueIntent, on_cancel: impl FnOnce() + 'static) -> u64 {
        let mut entry = self.reserve(intent);
        entry.on_cancel = Some(Box::new(on_cancel));
        let id = entry.id;
        self.online.push_back(entry);
        id
    }

    fn finish(&mut self, id: u64, action: Option<T>) {
        for pending in [&mut self.local, &mut self.online] {
            if let Some(index) = pending.iter().position(|entry| entry.id == id) {
                if action.is_some() {
                    pending[index].ready = action;
                } else {
                    // 失败的任务也必须让出位置，否则后续点击会一直等它。
                    pending.remove(index);
                }
                return;
            }
        }
        // 请求已被撤销，迟到的结果不能清掉同曲重试的新标记。
    }

    fn pop_ready(&mut self) -> Option<T> {
        for pending in [&mut self.local, &mut self.online] {
            if pending.front().is_some_and(|entry| entry.ready.is_some()) {
                let mut entry = pending.pop_front()?;
                // 已提交的操作由回调负责结算抓取，释放其撤销钩子。
                entry.on_cancel = None;
                return entry.ready.take();
            }
        }
        None
    }

    fn clear_online(&mut self) {
        self.online.clear();
    }

    fn clear(&mut self) {
        // 保留序号，防止清空前的回调命中新请求。
        self.local.clear();
        self.clear_online();
    }
}

type Apply = Box<dyn FnOnce(&mut App)>;
type PendingActions = QueueOrder<Apply>;

impl Global for PendingActions {}

fn drain_ready(cx: &mut App) {
    // 先结束对 Global 的借用，再让回调访问播放状态和当前队列。
    while let Some(apply) = cx.default_global::<PendingActions>().pop_ready() {
        apply(cx);
    }
}

impl QueueIntent {
    /// 数据已就绪的点击也要排在先前的异步请求之后。没有在途请求时直接执行。
    pub fn run(self, cx: &mut App, apply: impl FnOnce(&mut App) + 'static) {
        let order = cx.default_global::<PendingActions>();
        if order.local.is_empty() && order.online.is_empty() {
            apply(cx);
            return;
        }
        let id = order.begin(self);
        order.finish(id, Some(Box::new(apply)));
        drain_ready(cx);
    }

    /// 只等待后台任务的结果，排队期间不占用连接和执行线程。
    pub fn after<T: 'static>(
        self,
        cx: &mut App,
        task: JoinHandle<T>,
        apply: impl FnOnce(&mut App, T) + 'static,
    ) {
        let id = cx.default_global::<PendingActions>().begin(self);
        await_action(cx, id, task, apply);
    }

    /// 网络请求独立排队。撤销和任务失败时调用 on_cancel，正常返回由 apply 结算。
    pub fn after_online<T: 'static>(
        self,
        cx: &mut App,
        task: JoinHandle<T>,
        on_cancel: impl FnOnce() + 'static,
        apply: impl FnOnce(&mut App, T) + 'static,
    ) {
        let id = cx
            .default_global::<PendingActions>()
            .begin_online(self, on_cancel);
        await_action(cx, id, task, apply);
    }
}

// 各种任务结果和回调共用一份日志代码，避免随 await_action 的每个实例展开。
#[cold]
#[inline(never)]
fn log_preparation_failure(error: &JoinError) {
    tracing::warn!(%error, "queue preparation task failed");
}

fn await_action<T: 'static>(
    cx: &mut App,
    id: u64,
    task: JoinHandle<T>,
    apply: impl FnOnce(&mut App, T) + 'static,
) {
    // 撤销旧播放选择可能已经让后面的追加成为队首。
    drain_ready(cx);
    cx.spawn(async move |cx| {
        let action: Option<Apply> = match task.await {
            Ok(result) => Some(Box::new(move |cx: &mut App| apply(cx, result))),
            Err(error) => {
                log_preparation_failure(&error);
                None
            }
        };
        cx.update(|cx| {
            cx.default_global::<PendingActions>().finish(id, action);
            drain_ready(cx);
        });
    })
    .detach();
}

pub fn cancel_online(cx: &mut App) {
    cx.default_global::<PendingActions>().clear_online();
}

/// 行号对应点击时的队列。先跳转再放行等待中的插队操作，避免插入后同一行号指向别的歌。
pub fn jump(cx: &mut App, index: usize) {
    cx.default_global::<PendingActions>().cancel_play();
    cx.global::<PlaybackInterface>().jump(index);
    drain_ready(cx);
}

pub fn clear_queue(cx: &mut App) {
    cx.default_global::<PendingActions>().clear();
    cx.global::<PlaybackInterface>().clear_queue();
}

#[cfg(test)]
mod tests {
    use super::{QueueIntent, QueueOrder};
    use std::{cell::Cell, rc::Rc};

    fn cancellation_counter() -> (Rc<Cell<usize>>, impl Fn() + Clone) {
        let count = Rc::new(Cell::new(0));
        let captured = count.clone();
        (count, move || captured.set(captured.get() + 1))
    }

    #[test]
    fn additions_commit_in_click_order_even_if_the_second_finishes_first() {
        let mut order = QueueOrder::default();
        let album = order.begin(QueueIntent::Add);
        let playlist = order.begin(QueueIntent::Add);
        order.finish(playlist, Some("playlist"));
        assert_eq!(order.pop_ready(), None);
        order.finish(album, Some("album"));
        assert_eq!(order.pop_ready(), Some("album"));
        assert_eq!(order.pop_ready(), Some("playlist"));
        assert_eq!(order.pop_ready(), None);
    }

    #[test]
    fn only_playback_selections_supersede_one_another() {
        let mut order = QueueOrder::default();
        let old = order.begin(QueueIntent::Play);
        let append = order.begin(QueueIntent::Add);
        order.finish(append, Some("append"));
        let latest = order.begin(QueueIntent::Play);
        let next = order.begin(QueueIntent::Add);
        order.finish(next, Some("next"));
        order.finish(old, Some("stale"));
        assert_eq!(order.pop_ready(), Some("append"));
        assert_eq!(order.pop_ready(), None);
        order.finish(latest, Some("play"));
        assert_eq!(order.pop_ready(), Some("play"));
        assert_eq!(order.pop_ready(), Some("next"));
        assert_eq!(order.pop_ready(), None);
    }

    #[test]
    fn failed_load_releases_following_additions_and_clear_rejects_late_results() {
        let mut order = QueueOrder::default();
        let failed = order.begin(QueueIntent::Add);
        let ready = order.begin(QueueIntent::Add);
        order.finish(ready, Some("ready"));
        order.finish(failed, None);
        assert_eq!(order.pop_ready(), Some("ready"));

        let stale = order.begin(QueueIntent::Add);
        order.clear();
        let fresh = order.begin(QueueIntent::Add);
        order.finish(stale, Some("stale"));
        order.finish(fresh, Some("fresh"));
        assert_eq!(order.pop_ready(), Some("fresh"));
        assert_eq!(order.pop_ready(), None);
    }

    #[test]
    fn newer_play_discards_a_ready_play_waiting_behind_an_addition() {
        let mut order = QueueOrder::default();
        let first = order.begin(QueueIntent::Add);
        let old = order.begin(QueueIntent::Play);
        order.finish(old, Some("old"));
        let latest = order.begin(QueueIntent::Play);
        order.finish(latest, Some("new"));
        order.finish(first, Some("album"));
        assert_eq!(order.pop_ready(), Some("album"));
        assert_eq!(order.pop_ready(), Some("new"));
        assert_eq!(order.pop_ready(), None);
    }

    #[test]
    fn selecting_a_queue_row_cancels_pending_play_but_keeps_additions() {
        let mut order = QueueOrder::default();
        let old = order.begin(QueueIntent::Play);
        let ready = order.begin(QueueIntent::Add);
        let loading = order.begin(QueueIntent::Add);
        order.finish(ready, Some("ready"));

        order.cancel_play();
        assert_eq!(order.pop_ready(), Some("ready"));
        order.finish(old, Some("stale"));
        order.finish(loading, Some("loading"));
        assert_eq!(order.pop_ready(), Some("loading"));
        assert_eq!(order.pop_ready(), None);
    }

    #[test]
    fn slow_online_additions_keep_their_order_without_blocking_local_items() {
        let (cancelled, on_cancel) = cancellation_counter();
        let mut order = QueueOrder::default();
        let first = order.begin_online(QueueIntent::Add, on_cancel.clone());
        let second = order.begin_online(QueueIntent::Add, on_cancel);
        let local = order.begin(QueueIntent::Add);
        order.finish(second, Some("second"));
        order.finish(local, Some("local"));
        assert_eq!(order.pop_ready(), Some("local"));
        assert_eq!(order.pop_ready(), None);
        order.finish(first, Some("first"));
        assert_eq!(order.pop_ready(), Some("first"));
        assert_eq!(order.pop_ready(), Some("second"));
        assert_eq!(cancelled.get(), 0);
    }

    #[test]
    fn failed_or_superseded_online_play_releases_the_fetch_once() {
        let (cancelled, on_cancel) = cancellation_counter();
        let mut order = QueueOrder::default();
        let first = order.begin_online(QueueIntent::Play, on_cancel.clone());
        let local = order.begin(QueueIntent::Play);
        assert_eq!(cancelled.get(), 1);
        let retry = order.begin_online(QueueIntent::Play, on_cancel);
        order.finish(first, Some("late"));
        order.finish(local, Some("stale"));
        order.finish(retry, None);
        assert_eq!(cancelled.get(), 2);
        assert_eq!(order.pop_ready(), None);
    }

    #[test]
    fn switching_accounts_discards_only_online_work_and_clear_discards_both() {
        let (cancelled, on_cancel) = cancellation_counter();
        let mut order = QueueOrder::default();
        let local = order.begin(QueueIntent::Add);
        let old = order.begin_online(QueueIntent::Add, on_cancel.clone());
        let ready = order.begin_online(QueueIntent::Play, on_cancel.clone());
        order.finish(ready, Some("ready"));
        order.clear_online();
        assert_eq!(cancelled.get(), 2);
        order.finish(old, Some("old"));
        order.finish(local, Some("local"));
        assert_eq!(order.pop_ready(), Some("local"));
        let late = order.begin_online(QueueIntent::Add, on_cancel);
        let file = order.begin(QueueIntent::Add);
        order.clear();
        order.finish(late, Some("late"));
        order.finish(file, Some("file"));
        assert_eq!(cancelled.get(), 3);
        assert_eq!(order.pop_ready(), None);
    }
}
