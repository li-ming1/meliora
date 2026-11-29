//! 导航历史与视图切换消息（Phase B4d 自 bin library.rs 迁入）。
//!
//! `NavigationHistory` 是导航的回退/前进栈（最多 100 条，含重聚焦替换语义）；
//! `ViewSwitchMessage` 同时是切屏命令与历史条目，酷狗变体由 feature 门控。

use gpui::EventEmitter;

/// 导航历史 + 一个指出「当前是哪条」的光标。
#[derive(Debug)]
pub struct NavigationHistory {
    startup_view: ViewSwitchMessage,
    history: Vec<ViewSwitchMessage>,
    cursor: usize,
}

impl NavigationHistory {
    pub fn new(startup_view: ViewSwitchMessage) -> Self {
        Self {
            startup_view,
            history: vec![startup_view],
            cursor: 0,
        }
    }

    pub fn current(&self) -> ViewSwitchMessage {
        self.history[self.cursor]
    }

    pub fn can_go_back(&self) -> bool {
        self.cursor > 0
    }

    pub fn can_go_forward(&self) -> bool {
        self.cursor < self.history.len() - 1
    }

    /// 返回光标紧邻的前一条历史条目（如果存在）。
    pub fn previous(&self) -> Option<ViewSwitchMessage> {
        if self.cursor > 0 {
            Some(self.history[self.cursor - 1])
        } else {
            None
        }
    }

    pub fn go_back(&mut self) -> Option<ViewSwitchMessage> {
        if self.can_go_back() {
            self.cursor -= 1;
            Some(self.current())
        } else {
            None
        }
    }

    pub fn go_forward(&mut self) -> Option<ViewSwitchMessage> {
        if self.can_go_forward() {
            self.cursor += 1;
            Some(self.current())
        } else {
            None
        }
    }

    /// 导航到一个新视图。光标之后的所有历史条目都被丢弃，然后把新视图追加进去、
    /// 光标前进到它。历史最多保留 100 条。
    ///
    /// 导航到光标已经所在的那个页面是空操作。追加重复条目会让「后退」按钮
    /// 看起来像坏了：它仍然可点（光标不在起点），但按下去只是走到一个一模一样的
    /// 页面、什么都不会变。点侧栏里你当前就在的那一项是很平常的事，所以在这里
    /// 处理，而不是指望每个调用点先自己检查。
    ///
    /// 返回历史是否真的移动了。
    pub fn navigate(&mut self, message: ViewSwitchMessage) -> bool {
        if self.current() == message {
            return false;
        }

        // 在用户已经所在的页面内部重新聚焦——同一张专辑、另一首曲目——是替换
        // 当前条目而不是追加。追加会让后退又落到那张完全相同的专辑上，
        // 看起来就是个死按钮。
        if is_refocus_of(self.current(), message) {
            self.history[self.cursor] = message;
            return true;
        }

        // 丢掉全部前进历史。
        self.history.truncate(self.cursor + 1);

        // 通过逐出最旧的条目，把历史总量封顶在 100 条。
        if self.history.len() >= 100 {
            let remove_idx = self.eviction_index();
            self.history.remove(remove_idx);

            if remove_idx <= self.cursor {
                self.cursor = self.cursor.saturating_sub(1);
            }
        }

        self.history.push(message);
        self.cursor = self.history.len() - 1;
        true
    }

    fn eviction_index(&self) -> usize {
        let oldest_idx = 0;
        let most_recent_key_idx = self
            .history
            .iter()
            .rposition(ViewSwitchMessage::is_key_page);

        if most_recent_key_idx == Some(oldest_idx) && self.history.len() > 1 {
            1
        } else {
            oldest_idx
        }
    }

    /// 找到（光标之前）匹配谓词的最新一条历史条目。
    pub fn last_matching(
        &self,
        pred: impl Fn(&ViewSwitchMessage) -> bool,
    ) -> Option<ViewSwitchMessage> {
        self.history[..self.cursor]
            .iter()
            .rev()
            .find(|m| pred(m))
            .copied()
    }

    /// 移除不满足 `f` 的历史条目，同时调整光标：它若还活着就继续指向同一条，
    /// 否则退到最近的前一条幸存者。历史保证永不为空（回退到启动视图）。
    ///
    /// 用于移除已经失效的条目。
    pub fn retain<F>(&mut self, f: F)
    where
        F: Fn(&ViewSwitchMessage) -> bool,
    {
        // 数一下光标及其之前有多少条目会被移除。
        let removed_before_or_at_cursor = self.history[..=self.cursor]
            .iter()
            .filter(|v| !f(v))
            .count();

        self.history.retain(f);

        if self.history.is_empty() {
            self.history.push(self.startup_view);
            self.cursor = 0;
        } else {
            self.cursor = self
                .cursor
                .saturating_sub(removed_before_or_at_cursor)
                .min(self.history.len() - 1);
        }
    }
}

/// `next` 是否与 `current` 是同一个页面、只是打开了不同的目标：目前只指
/// 「同一张专辑的另一首曲目」。这种移动是页面内部重新聚焦，不是浏览历史上的一步。
fn is_refocus_of(current: ViewSwitchMessage, next: ViewSwitchMessage) -> bool {
    matches!(
        (current, next),
        (ViewSwitchMessage::Release(a, _), ViewSwitchMessage::Release(b, _)) if a == b
    )
}

impl Default for NavigationHistory {
    fn default() -> Self {
        Self::new(ViewSwitchMessage::Albums)
    }
}

impl EventEmitter<ViewSwitchMessage> for NavigationHistory {}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum ViewSwitchMessage {
    Albums,
    Tracks,
    Artists,
    Files,
    /// 专辑 id、曲目 id
    Release(i64, Option<i64>),
    Artist(i64),
    Playlist(i64),
    /// 酷狗云歌单页（仅 kugou feature）
    #[cfg(feature = "kugou")]
    KugouPlaylists,
    /// 酷狗发现页：榜单 + 每日推荐（仅 kugou feature）
    #[cfg(feature = "kugou")]
    KugouRanks,
    Back,
    Forward,
    Refresh,
}

impl ViewSwitchMessage {
    pub fn is_detail_page(&self) -> bool {
        matches!(
            self,
            ViewSwitchMessage::Release(_, _) | ViewSwitchMessage::Artist(_)
        )
    }

    pub fn is_key_page(&self) -> bool {
        !self.is_detail_page()
            && !matches!(
                self,
                ViewSwitchMessage::Back | ViewSwitchMessage::Forward | ViewSwitchMessage::Refresh
            )
    }
}

#[cfg(test)]
mod tests {
    // 刻意不写 `use super::*`：把本模块的 GPUI glob 再导入一次会让 `#[test]`
    // 的展开超过默认递归上限。
    use super::{NavigationHistory, ViewSwitchMessage};

    fn history() -> NavigationHistory {
        NavigationHistory::new(ViewSwitchMessage::Albums)
    }

    /// 报告出来的症状，最小化版本：点你当前已经在的那个侧栏项，然后按后退。
    /// 那个重复条目过去会吞掉这一步，让按钮仍可点却只是走到一个一模一样的页面。
    #[test]
    fn re_navigating_to_the_current_page_does_not_grow_history() {
        let mut h = history();
        assert!(!h.navigate(ViewSwitchMessage::Albums));
        assert_eq!(h.history.len(), 1);
        assert!(!h.can_go_back(), "back must stay disabled after a no-op");
    }

    #[test]
    fn clicking_the_current_sidebar_item_keeps_back_meaningful() {
        let mut h = history();
        h.navigate(ViewSwitchMessage::Artists);
        // 用户已经在 Artists 上时再点一次 "Artists"。
        assert!(!h.navigate(ViewSwitchMessage::Artists));

        assert_eq!(h.go_back(), Some(ViewSwitchMessage::Albums));
        assert!(!h.can_go_back());
    }

    #[test]
    fn navigation_records_one_entry_per_distinct_page() {
        let mut h = history();
        assert!(h.navigate(ViewSwitchMessage::Artists));
        assert!(h.navigate(ViewSwitchMessage::Tracks));
        assert_eq!(h.history.len(), 3);
        assert!(h.can_go_back());

        assert_eq!(h.go_back(), Some(ViewSwitchMessage::Artists));
        assert_eq!(h.go_back(), Some(ViewSwitchMessage::Albums));
        assert!(!h.can_go_back());
        assert_eq!(h.go_back(), None);
    }

    /// 另一张专辑是真实的一步；同一张专辑的另一首曲目是重新聚焦、替换该条目；
    /// 完全相同的消息则是普通空操作。
    #[test]
    fn detail_pages_compare_by_their_payload() {
        let mut h = history();
        assert!(h.navigate(ViewSwitchMessage::Release(1, None)));
        assert!(h.navigate(ViewSwitchMessage::Release(1, Some(7))));
        assert_eq!(h.history.len(), 2, "same album re-focus replaces the entry");
        assert!(!h.navigate(ViewSwitchMessage::Release(1, Some(7))));

        assert!(h.navigate(ViewSwitchMessage::Release(2, None)));
        assert_eq!(h.history.len(), 3);
    }

    /// 「后退没反应」的第二种报告形态：跳到你正在看的那张专辑里的一首曲目
    /// （比如从搜索里）过去会追加一步，于是后退又落到同一张专辑。
    #[test]
    fn refocusing_within_an_album_leaves_back_a_real_step() {
        let mut h = history();
        h.navigate(ViewSwitchMessage::Release(1, None));
        h.navigate(ViewSwitchMessage::Release(1, Some(7)));

        assert_eq!(h.go_back(), Some(ViewSwitchMessage::Albums));
        assert!(!h.can_go_back());
    }

    #[test]
    fn navigating_away_drops_the_forward_branch() {
        let mut h = history();
        h.navigate(ViewSwitchMessage::Artists);
        h.navigate(ViewSwitchMessage::Tracks);
        h.go_back();
        assert!(h.can_go_forward());
        assert_eq!(h.go_forward(), Some(ViewSwitchMessage::Tracks));

        h.go_back();
        h.navigate(ViewSwitchMessage::Files);
        assert!(
            !h.can_go_forward(),
            "the Tracks branch must be gone after a new navigation"
        );
    }

    /// 删除歌单时使用：它的条目离开历史，光标落在最近的前一条幸存者上。
    #[test]
    fn retain_keeps_the_cursor_on_a_surviving_entry() {
        let mut h = history();
        h.navigate(ViewSwitchMessage::Playlist(1));
        h.navigate(ViewSwitchMessage::Playlist(2));

        h.retain(|v| *v != ViewSwitchMessage::Playlist(2));
        assert_eq!(h.current(), ViewSwitchMessage::Playlist(1));

        // 全部移除时回退到启动视图。
        h.retain(|v| *v != ViewSwitchMessage::Playlist(1));
        assert_eq!(h.current(), ViewSwitchMessage::Albums);
        assert_eq!(h.history.len(), 1);
        assert!(!h.can_go_back());
    }

    /// 上限绝不可能逐出用户当前站立的那一条。
    #[test]
    fn history_cap_keeps_the_current_entry() {
        let mut h = history();
        for id in 0..150i64 {
            h.navigate(ViewSwitchMessage::Playlist(id));
        }
        assert!(h.can_go_back(), "the current entry must survive eviction");
        assert_eq!(h.current(), ViewSwitchMessage::Playlist(149));

        let mut seen = Vec::new();
        while let Some(msg) = h.go_back() {
            seen.push(msg);
        }
        assert!(seen.contains(&ViewSwitchMessage::Playlist(148)));
        assert!(
            !seen.contains(&ViewSwitchMessage::Playlist(0)),
            "the oldest entries are the ones evicted: {} entries kept",
            seen.len()
        );
    }
}
