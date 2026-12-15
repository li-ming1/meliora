//! 有界撤销历史。只能从最新端回放、最旧端逐出，避免产生缺失中间步骤的逆操作序列。
use std::{collections::VecDeque, path::PathBuf, sync::Arc};

use smallvec::SmallVec;
use tracing::info;

use crate::queue::QueueItemData;

pub(super) const UNDO_STACK_CAPACITY: usize = 30;

/// 持全量队列快照的动作（`UndoAction::Replaced`）的独立驻留上限：快照经
/// `Arc` 共享零拷贝，但每条仍驻留一整份旧队列（10 万项可达数十 MB），
/// 30 层满栈会威胁 500MB 内存硬上限（见 AGENTS.md）。撤销整队替换的可用
/// 深度随之变浅属有意取舍；单项操作（Inserted/Moved）维持
/// UNDO_STACK_CAPACITY 不变，Removed 另受 UNDO_REMOVED_ITEM_CAP 约束。
const UNDO_SNAPSHOT_CAPACITY: usize = 6;

/// 单条 `UndoAction::Removed`（dequeue_many 批删）携带的项数上限：undo
/// 记录全量 (index, item) 实件，UNDO_STACK_CAPACITY 只限条数不限大小，
/// 一次 5 万项的批删即单条数十 MB 驻留——内存硬上限唯一无界的驻留口子。
/// 超限时不记录该动作并清空整个 undo 栈（该批删不可撤销）：LIFO 纪律下
/// 旧动作不能叠在不可撤销的大删除之后被单独 undo（其逆操作基于删除前的
/// 队列状态），整栈清空是唯一一致做法。批删不可撤销、撤销深度随之变浅
/// 同属有意取舍；恰好等于上限仍正常记录。
pub(super) const UNDO_REMOVED_ITEM_CAP: usize = 1000;

#[derive(Debug, Clone)]
/// 存放各类队列变更之逆操作的类型，用于撤销队列改动。
///
/// `Removed` 变体带着两个内联容量为 1 的 `SmallVec`，比其余变体大四百多字节。
/// `clippy::large_enum_variant` 此前被同样大的 `MovedMany` 掩着，后者改成只记下标
/// 后才露出来。不装箱：这个枚举只住在上限 30 条的 undo 栈里、每次操作按值移动
/// 两三次，几百字节的移动无关紧要，装箱反而给每次删除多一次分配。
#[allow(clippy::large_enum_variant)]
pub enum UndoAction {
    /// 队列被一整批新条目替换，载荷是替换前的队列状态。快照以 `Arc` 共享：
    /// 拷进撤销栈绝不能把 10 万条队列深拷贝 30 遍；若快照还被别处持有，
    /// 撤销时仍可能需要交出一个新的 `Vec`。
    Replaced {
        old_queue: Arc<Vec<QueueItemData>>,
        old_original_queue: Arc<Vec<QueueItemData>>,
        previous_queue_next: usize,
        previous_shuffle: bool,
    },
    /// 队列被打乱（随机播放开启）。乱前队列在撤销时取 `original_queue` 即可恢复，
    /// 因此无需额外载荷。
    Shuffled,
    /// 队列已取消打乱（随机播放关闭）。存的是取消前（打乱态）的队列；
    /// 取消前的 `original_queue` 在撤销时可从队列本身恢复。
    Unshuffled {
        shuffled_queue: Arc<Vec<QueueItemData>>,
        previous_queue_next: usize,
    },
    /// 队列中有条目被移除，载荷是被移除条目及其索引的列表。
    Removed {
        queue_items: SmallVec<[(usize, QueueItemData); 1]>,
        original_queue_items: SmallVec<[(usize, QueueItemData); 1]>,
        previous_queue_next: usize,
        previous_shuffle: bool,
    },
    /// 有条目插入队列。插入总是连续的，因此撤销载荷是 `(start, len)` 区间，
    /// 而不是索引列表。
    Inserted {
        queue_range: (usize, usize),
        original_queue_range: (usize, usize),
        previous_queue_next: usize,
        previous_shuffle: bool,
    },
    /// 队列内条目被移动，载荷是原索引与新索引。
    Moved {
        original: usize,
        new: usize,
        previous_queue_next: usize,
        previous_shuffle: bool,
    },
    /// 队列内多条目被移动。只记 pristine 升序下标与目标位，不留存条目载荷：目标块
    /// 里的就是被移动的条目（`QueueItemData` 的 `Clone` 复制 uid，克隆体与原件同
    /// uid 同内容），撤销时把它们取出归位即可。留存原件有两处代价——撤销时把移动
    /// 之后落到队列侧的路径刷新 / 元数据回写盖回旧值（单条路径的 `Moved` 一直还原
    /// 活队列里的条目，没有这个问题），以及每条记录驻留整批条目直到被逐出（与
    /// `Removed` 受 `UNDO_REMOVED_ITEM_CAP` 约束是同一类驻留）。
    MovedMany {
        indices: Vec<usize>,
        destination: usize,
        previous_queue_next: usize,
        previous_shuffle: bool,
    },
}

#[derive(Debug, Clone)]
pub enum UndoResult {
    /// 最后一步已成功撤销，载荷是当前索引与路径。
    Ok {
        current_idx: usize,
        current_path: PathBuf,
        shuffle: bool,
    },
    /// 最后一步已成功撤销，但没有选中当前曲目。
    OkNoCurrent { shuffle: bool },
    /// 没有可撤销的动作。
    None,
}

pub(super) struct UndoHistory {
    entries: VecDeque<UndoAction>,
}

impl UndoHistory {
    pub(super) fn new() -> Self {
        Self {
            entries: VecDeque::with_capacity(UNDO_STACK_CAPACITY),
        }
    }

    pub(super) fn push(&mut self, action: UndoAction) {
        // 超限批删不入栈且整栈清空，取舍见 UNDO_REMOVED_ITEM_CAP 的注释。
        if let UndoAction::Removed { queue_items, .. } = &action
            && queue_items.len() > UNDO_REMOVED_ITEM_CAP
        {
            info!(
                items = queue_items.len(),
                cap = UNDO_REMOVED_ITEM_CAP,
                "batch removal exceeds the undo item cap; clearing undo history, this removal is not undoable"
            );
            self.entries.clear();
            return;
        }

        // 逐出只从最旧端进行，保证剩余撤销历史连续（撤销按 LIFO 逐条回放，
        // 从中间挖洞会让后续 undo 跳过中间步骤的逆操作）。
        let is_snapshot = matches!(action, UndoAction::Replaced { .. });
        while self.entries.len() >= UNDO_STACK_CAPACITY
            || (is_snapshot
                && self
                    .entries
                    .iter()
                    .filter(|entry| matches!(entry, UndoAction::Replaced { .. }))
                    .count()
                    >= UNDO_SNAPSHOT_CAPACITY)
        {
            if self.entries.pop_front().is_none() {
                break;
            }
        }

        self.entries.push_back(action);
    }

    pub(super) fn pop(&mut self) -> Option<UndoAction> {
        self.entries.pop_back()
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }
}
