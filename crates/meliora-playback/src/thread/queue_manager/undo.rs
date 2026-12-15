//! 在队列所有者内回放逆操作，原队列、打乱后的队列与游标一同还原。
use std::{mem::take, sync::Arc};

use meliora_core::sync::RecoveredRwLock;
use smallvec::SmallVec;

use super::{QueueManager, UndoAction, UndoResult};
use crate::queue::QueueItemData;

impl QueueManager {
    fn undo_result_from_state(
        queue: &[QueueItemData],
        queue_next: usize,
        shuffle: bool,
    ) -> UndoResult {
        if let Some(current_idx) = Self::cursor_index(queue.len(), queue_next) {
            UndoResult::Ok {
                current_idx,
                current_path: queue[current_idx].get_path().clone(),
                shuffle,
            }
        } else {
            UndoResult::OkNoCurrent { shuffle }
        }
    }

    /// 撤销删除：把被移除的 `(index, item)` 对按升序一趟归并回队列
    /// ascending pass（逐对 insert 是 k 次 O(n) memmove，k 大的多选删除在
    /// undo 时会退回 dequeue_many 修掉的那类冻结；归并重建只付一遍）.
    fn undo_reinsert_items(
        queue: &mut Vec<QueueItemData>,
        removed: SmallVec<[(usize, QueueItemData); 1]>,
    ) {
        let mut removed = removed.into_vec();
        removed.sort_unstable_by_key(|(idx, _)| *idx);
        let extra = removed.len();
        let mut removed = removed.into_iter().peekable();
        let mut restored = Vec::with_capacity(queue.len() + extra);
        for q_item in queue.drain(..) {
            while removed
                .peek()
                .is_some_and(|(idx, _)| *idx <= restored.len())
            {
                let (_, item) = removed.next().expect("just peeked");
                restored.push(item);
            }
            restored.push(q_item);
        }
        for (idx, item) in removed {
            if idx <= restored.len() {
                restored.push(item);
            }
        }
        *queue = restored;
    }

    /// 撤销插入：一次 move 排空记录的连续区间
    /// （逐索引 remove 是 O(k×n) memmove，范围 drain 只需一次）.
    fn undo_remove_items(queue: &mut Vec<QueueItemData>, (start, len): (usize, usize)) {
        queue.drain(start..start + len);
    }

    pub fn undo_last_action(&mut self) -> UndoResult {
        let action = self.undo_stack.pop();

        let result = match action {
            Some(UndoAction::Replaced {
                old_queue,
                old_original_queue,
                previous_queue_next,
                previous_shuffle,
            }) => {
                let mut queue = self.queue.write_recovered();
                *queue = old_queue;
                self.original_queue = old_original_queue;
                self.queue_next = previous_queue_next;
                self.shuffle = previous_shuffle;

                Self::undo_result_from_state(&queue, self.queue_next, self.shuffle)
            }
            Some(UndoAction::Removed {
                queue_items,
                original_queue_items,
                previous_queue_next,
                previous_shuffle,
            }) => {
                let mut queue = self.queue.write_recovered();
                let queue = Arc::make_mut(&mut queue);
                Self::undo_reinsert_items(queue, queue_items);

                let original_queue = Arc::make_mut(&mut self.original_queue);
                Self::undo_reinsert_items(original_queue, original_queue_items);

                self.queue_next = previous_queue_next;
                self.shuffle = previous_shuffle;

                Self::undo_result_from_state(queue, self.queue_next, self.shuffle)
            }
            Some(UndoAction::Inserted {
                queue_range,
                original_queue_range,
                previous_queue_next,
                previous_shuffle,
            }) => {
                let mut queue = self.queue.write_recovered();
                let queue = Arc::make_mut(&mut queue);
                Self::undo_remove_items(queue, queue_range);

                let original_queue = Arc::make_mut(&mut self.original_queue);
                Self::undo_remove_items(original_queue, original_queue_range);

                self.queue_next = previous_queue_next;
                self.shuffle = previous_shuffle;

                Self::undo_result_from_state(queue, self.queue_next, self.shuffle)
            }
            Some(UndoAction::Moved {
                original,
                new,
                previous_queue_next,
                previous_shuffle,
            }) => {
                let mut queue = self.queue.write_recovered();

                // 越界说明队列在记录之后被别处改过（LIFO 纪律下不可达，见该变体的
                // 文档）：整体放弃而不是半还原——内容与光标必须同步不动，否则光标
                // 指向的槽位与槽位里的条目错位；越界的 `Vec::remove` 在 panic=abort
                // 构建下直接杀进程。与下面 `MovedMany` 的守门同口径。
                if new >= queue.len() || original >= queue.len() {
                    return Self::undo_result_from_state(&queue, self.queue_next, self.shuffle);
                }

                let queue = Arc::make_mut(&mut queue);

                let item = queue.remove(new);
                queue.insert(original, item);

                self.queue_next = previous_queue_next;
                self.shuffle = previous_shuffle;

                Self::undo_result_from_state(queue, self.queue_next, self.shuffle)
            }
            Some(UndoAction::MovedMany {
                indices,
                destination,
                previous_queue_next,
                previous_shuffle,
            }) => {
                let mut queue = self.queue.write_recovered();

                // 目标块里的就是被移动的条目（见 `UndoAction::MovedMany`）：整块取出，
                // 与 pristine 下标配对后走和 `Removed` 相同的升序归并——单遍 O(n)、
                // 零克隆。块越界说明队列在记录之后被别处改过：整体放弃（内容与光标都
                // 不动，见 `Moved` 分支的同一守门），不 panic。
                let block_end = destination.saturating_add(indices.len());
                if block_end > queue.len() {
                    return Self::undo_result_from_state(&queue, self.queue_next, self.shuffle);
                }

                let queue = Arc::make_mut(&mut queue);
                let mut moved: SmallVec<[(usize, QueueItemData); 1]> = SmallVec::new();
                moved.extend(indices.into_iter().zip(queue.drain(destination..block_end)));
                Self::undo_reinsert_items(queue, moved);

                self.queue_next = previous_queue_next;
                self.shuffle = previous_shuffle;

                Self::undo_result_from_state(queue, self.queue_next, self.shuffle)
            }
            Some(UndoAction::Shuffled) => {
                let mut queue = self.queue.write_recovered();
                *queue = take(&mut self.original_queue);
                self.shuffle = false;

                Self::undo_result_from_state(&queue, self.queue_next, self.shuffle)
            }
            Some(UndoAction::Unshuffled {
                shuffled_queue,
                previous_queue_next,
            }) => {
                let mut queue = self.queue.write_recovered();
                self.original_queue = std::mem::replace(&mut *queue, shuffled_queue);
                self.queue_next = previous_queue_next;
                self.shuffle = true;

                Self::undo_result_from_state(&queue, self.queue_next, self.shuffle)
            }
            None => UndoResult::None,
        };

        if !matches!(result, UndoResult::None) {
            self.persist_session_with_queue();
        }

        result
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::super::{
        DequeueManyResult, MoveItemsResult, QueueManager,
        tests::{QueueManagerState, item, manager_with_queue, queue_ids, snapshot},
    };
    use super::{UndoAction, UndoResult};

    fn assert_undo_round_trip(manager: &mut QueueManager, before: QueueManagerState) {
        let undo = manager.undo_last_action();
        assert!(
            !matches!(undo, UndoResult::None),
            "expected an undoable action"
        );
        assert_eq!(snapshot(manager), before);
    }

    #[test]
    fn undo_insert_item_restores_previous_state() {
        let mut manager = manager_with_queue(vec![item(1), item(2), item(3)]);
        manager.set_position(1);

        let before = snapshot(&manager);

        manager.insert_item(0, item(9));

        assert_undo_round_trip(&mut manager, before);
    }

    #[test]
    fn undo_queue_items_in_shuffle_mode_restores_original_queue() {
        let mut manager = manager_with_queue(vec![item(1), item(2), item(3)]);
        manager.set_position(1);
        manager.toggle_shuffle();
        manager.undo_stack.clear();

        let before = snapshot(&manager);

        manager.queue_items(vec![item(10), item(11), item(12)]);

        assert_undo_round_trip(&mut manager, before);
    }

    #[test]
    fn undo_dequeue_in_shuffle_mode_restores_original_queue_indexes() {
        let mut manager = manager_with_queue(vec![item(1), item(2), item(3), item(4)]);
        manager.set_position(2);
        manager.toggle_shuffle();
        manager.undo_stack.clear();

        let before = snapshot(&manager);

        manager.dequeue(1);

        assert_undo_round_trip(&mut manager, before);
    }

    /// 下标失效的 undo 记录（记录之后队列被别处改过）必须整体放弃：内容、光标与随机态
    /// 一个都不动。LIFO 纪律下不可达，但失败方向必须是「什么都不做」——半还原会让光标
    /// 指向别的条目，越界的 `Vec::remove` 在 panic=abort 下直接杀进程。
    #[test]
    fn stale_move_undo_entries_abandon_the_whole_restore() {
        let mut manager = manager_with_queue(vec![item(1), item(2), item(3)]);
        manager.set_position(2);
        let before = snapshot(&manager);

        manager.undo_stack.push(UndoAction::Moved {
            original: 99,
            new: 0,
            previous_queue_next: 1,
            previous_shuffle: true,
        });
        assert!(!matches!(manager.undo_last_action(), UndoResult::None));
        assert_eq!(snapshot(&manager), before);

        manager.undo_stack.push(UndoAction::MovedMany {
            indices: vec![0, 1],
            destination: 99,
            previous_queue_next: 1,
            previous_shuffle: true,
        });
        assert!(!matches!(manager.undo_last_action(), UndoResult::None));
        assert_eq!(snapshot(&manager), before);
    }

    #[test]
    fn undo_move_restores_previous_track_position() {
        let mut manager = manager_with_queue(vec![item(1), item(2), item(3), item(4)]);
        manager.set_position(2);

        let before = snapshot(&manager);

        manager.move_item(0, 3);

        assert_undo_round_trip(&mut manager, before);
    }

    #[test]
    fn undo_replace_queue_restores_full_previous_state() {
        let mut manager = manager_with_queue(vec![item(1), item(2), item(3)]);
        manager.set_position(1);
        manager.toggle_shuffle();
        manager.undo_stack.clear();

        let before = snapshot(&manager);

        manager.replace_queue(vec![item(7), item(8)]);

        assert_undo_round_trip(&mut manager, before);
    }

    #[test]
    fn undo_clear_keep_current_restores_full_previous_state() {
        let mut manager = manager_with_queue(vec![item(1), item(2), item(3), item(4)]);
        manager.set_position(2);

        let before = snapshot(&manager);

        manager.clear(true);

        assert_undo_round_trip(&mut manager, before);
    }

    #[test]
    fn undo_toggle_shuffle_restores_previous_state() {
        let mut manager = manager_with_queue(vec![item(1), item(2), item(3), item(4)]);
        manager.set_position(1);

        let before = snapshot(&manager);

        manager.toggle_shuffle();

        assert_undo_round_trip(&mut manager, before);
    }

    #[test]
    fn undo_twice_restores_state_before_both_actions() {
        let mut manager = manager_with_queue(vec![item(1), item(2), item(3)]);
        manager.set_position(1);

        let before = snapshot(&manager);

        manager.insert_item(0, item(9));
        manager.move_item(0, 2);

        assert!(!matches!(manager.undo_last_action(), UndoResult::None));
        assert!(!matches!(manager.undo_last_action(), UndoResult::None));
        assert_eq!(snapshot(&manager), before);
    }

    #[test]
    fn undo_on_empty_stack_returns_none() {
        let mut manager = manager_with_queue(vec![item(1), item(2)]);
        let before = snapshot(&manager);

        assert!(matches!(manager.undo_last_action(), UndoResult::None));
        assert_eq!(snapshot(&manager), before);
    }

    #[test]
    fn undo_stack_evicts_oldest_when_exceeding_capacity() {
        use super::super::history::UNDO_STACK_CAPACITY;

        let mut manager = manager_with_queue(vec![item(1)]);

        manager.insert_item(0, item(100));
        let after_first_insert = snapshot(&manager);

        for i in 0..UNDO_STACK_CAPACITY {
            manager.insert_item(0, item(200 + i as i64));
        }

        assert_eq!(manager.undo_stack.len(), UNDO_STACK_CAPACITY);

        for _ in 0..UNDO_STACK_CAPACITY {
            assert!(!matches!(manager.undo_last_action(), UndoResult::None));
        }

        assert!(matches!(manager.undo_last_action(), UndoResult::None));
        assert_eq!(snapshot(&manager), after_first_insert);
    }

    /// 超过 UNDO_REMOVED_ITEM_CAP 的批删不记录 undo 且整栈清空（取舍见
    /// UNDO_REMOVED_ITEM_CAP 注释）：先记一条小动作，验证它随大删除一并
    /// 丢弃——LIFO 纪律下旧动作不能叠在不可撤销删除之后被单独 undo。
    #[test]
    fn dequeue_many_above_undo_item_cap_clears_the_undo_stack() {
        use super::super::history::UNDO_REMOVED_ITEM_CAP;

        let count = UNDO_REMOVED_ITEM_CAP as i64 + 1;
        let items: Vec<_> = (1..=count).map(item).collect();
        let mut manager = manager_with_queue(items);
        manager.set_position(0);

        manager.insert_item(0, item(10_000));
        assert_eq!(manager.undo_stack.len(), 1);

        let res = manager.dequeue_many((0..count as usize).collect());

        match res {
            DequeueManyResult::RemovedCurrent { new_path } => assert_eq!(new_path, None),
            other => panic!("expected RemovedCurrent, got {other:?}"),
        }
        assert_eq!(manager.undo_stack.len(), 0);
        assert!(matches!(manager.undo_last_action(), UndoResult::None));
    }

    /// 恰好等于上限的批删仍正常记录、正常撤销（严格大于上限才触发清栈）。
    #[test]
    fn dequeue_many_at_undo_item_cap_is_still_undoable() {
        use super::super::history::UNDO_REMOVED_ITEM_CAP;

        let count = UNDO_REMOVED_ITEM_CAP as i64;
        let items: Vec<_> = (1..=count).map(item).collect();
        let mut manager = manager_with_queue(items);

        let res = manager.dequeue_many((0..count as usize).collect());

        match res {
            DequeueManyResult::Removed { new_position } => assert_eq!(new_position, 0),
            other => panic!("expected Removed, got {other:?}"),
        }
        assert_eq!(manager.undo_stack.len(), 1);
        assert!(matches!(
            manager.undo_last_action(),
            UndoResult::OkNoCurrent { .. }
        ));
        assert_eq!(manager.len(), count as usize);
    }

    #[test]
    fn undo_toggle_shuffle_off_restores_shuffled_state() {
        let mut manager = manager_with_queue(vec![item(1), item(2), item(3), item(4)]);
        manager.set_position(1);
        manager.toggle_shuffle();
        manager.undo_stack.clear();

        let before = snapshot(&manager);
        assert!(before.shuffle);

        manager.toggle_shuffle();
        assert!(!manager.shuffle);

        assert_undo_round_trip(&mut manager, before);
    }

    #[test]
    fn undo_insert_items_restores_previous_state() {
        let mut manager = manager_with_queue(vec![item(1), item(2), item(3)]);
        manager.set_position(1);

        let before = snapshot(&manager);

        manager.insert_items(1, vec![item(10), item(11), item(12)]);

        assert_undo_round_trip(&mut manager, before);
    }

    #[test]
    fn undo_clear_without_keep_current_restores_previous_state() {
        let mut manager = manager_with_queue(vec![item(1), item(2), item(3), item(4)]);
        manager.set_position(2);

        let before = snapshot(&manager);

        manager.clear(false);

        assert_undo_round_trip(&mut manager, before);
    }

    #[test]
    fn undo_dequeue_many_restores_previous_state() {
        let mut manager = manager_with_queue(vec![item(1), item(2), item(3), item(4), item(5)]);
        manager.set_position(2);

        let before = snapshot(&manager);

        manager.dequeue_many(vec![0, 2, 4]);

        assert_undo_round_trip(&mut manager, before);
    }

    #[test]
    fn undo_dequeue_many_in_shuffle_mode_restores_original_queue() {
        let mut manager = manager_with_queue(vec![item(1), item(2), item(3), item(4)]);
        manager.set_position(1);
        manager.toggle_shuffle();
        manager.undo_stack.clear();

        let before = snapshot(&manager);

        manager.dequeue_many(vec![0, 2]);

        assert_undo_round_trip(&mut manager, before);
    }

    /// 回归：shuffle 批量删除时 original_queue 的 undo 记录必须是 pristine
    /// 位置。旧实现记录随前序删除左移的演化位置：在本用例的乱序排列下
    /// （original [1,2,3,4]、queue [2,3,1,4]、按降序队列索引处理 id1→id3
    /// →id2），id2 的记录由 pristine 1 坍缩成演化 0，undo 的升序插入会把
    /// 还原的 original_queue 重排成 [2,3,1,4]。
    #[test]
    fn undo_dequeue_many_in_shuffle_mode_restores_pristine_original_positions() {
        let mut manager = manager_with_queue(vec![item(2), item(3), item(1), item(4)]);
        // tests 模块直写私有字段构造确定性乱序排列（toggle_shuffle 的随机
        // 洗牌覆盖不到上述特定顺序）。
        manager.original_queue = Arc::new(vec![item(1), item(2), item(3), item(4)]);
        manager.shuffle = true;
        manager.undo_stack.clear();

        let before = snapshot(&manager);

        manager.dequeue_many(vec![0, 1, 2]);

        assert_eq!(manager.len(), 1);
        assert_eq!(manager.original_queue.len(), 1);
        assert_undo_round_trip(&mut manager, before);
    }

    #[test]
    fn undo_move_items_restores_previous_state() {
        let mut manager =
            manager_with_queue(vec![item(1), item(2), item(3), item(4), item(5), item(6)]);
        manager.set_position(4);

        let before = snapshot(&manager);

        manager.move_items(vec![1, 3, 4], 0);

        assert_undo_round_trip(&mut manager, before);
    }

    #[test]
    fn undo_move_items_in_shuffle_mode_restores_previous_state() {
        let mut manager = manager_with_queue(vec![item(1), item(2), item(3), item(4), item(5)]);
        manager.set_position(2);
        manager.toggle_shuffle();
        manager.undo_stack.clear();

        let before = snapshot(&manager);

        manager.move_items(vec![0, 2], 1);

        assert_undo_round_trip(&mut manager, before);
    }

    /// 多段（不相邻索引）批量移动的 undo 必须逐项还原：内容与顺序和移动
    /// 前完全一致（MovedMany 还原改单遍重建后的回归断言）。
    #[test]
    fn undo_move_items_many_segments_restores_every_item_in_order() {
        let original: Vec<_> = (1..=8).map(item).collect();
        let mut manager = manager_with_queue(original.clone());
        manager.set_position(5); // 当前 = 下标 5（第 6 项）

        let res = manager.move_items(vec![0, 3, 7], 2);

        assert_eq!(res, MoveItemsResult::MovedCurrent { new_position: 6 });
        assert_eq!(queue_ids(&manager), vec![2, 3, 1, 4, 8, 5, 6, 7]);

        let undo = manager.undo_last_action();
        assert!(matches!(undo, UndoResult::Ok { .. }));

        assert_eq!(queue_ids(&manager), (1..=8).collect::<Vec<i64>>());
        let queue = manager.queue.read().expect("poisoned queue lock");
        assert_eq!(queue.len(), original.len());
        for (idx, (restored, expected)) in queue.iter().zip(original.iter()).enumerate() {
            assert_eq!(restored, expected, "restored item at index {idx} differs");
        }
        drop(queue);
        assert_eq!(manager.queue_next, 6);
        assert!(!manager.shuffle);
    }

    /// 回归：批量移动的撤销只还原顺序，不得把移动之后落到队列侧的路径刷新盖回旧值。
    /// undo 载荷此前留存整批条目**原件**，而 `move_items` 放回队列的是**克隆体**；撤销时
    /// 「原件归位」把旧路径写了回去——在线流在「移动 → URL 刷新 → 撤销」里拿到的新 URL
    /// 被过期链接取代，当前曲在场时线程还会拿它重开在播曲目。单条路径的 `Moved` 一直
    /// 只记下标、还原活队列里的条目，没有这个问题。
    #[test]
    fn undo_move_items_keeps_paths_refreshed_after_the_move() {
        let mut manager = manager_with_queue(vec![item(1), item(2), item(3), item(4)]);
        manager.move_items(vec![0, 1], 2);
        assert_eq!(queue_ids(&manager), vec![3, 4, 1, 2]);

        let fresh = std::path::PathBuf::from("http://stream.example/fresh-1.mp3");
        {
            let mut guard = manager.queue.write().expect("queue lock");
            let entries = Arc::make_mut(&mut guard);
            let idx = entries
                .iter()
                .position(|item| item.get_db_id() == Some(1))
                .expect("the moved item is in the queue");
            entries[idx].replace_path(fresh.clone());
        }

        assert!(matches!(
            manager.undo_last_action(),
            UndoResult::OkNoCurrent { .. }
        ));

        assert_eq!(queue_ids(&manager), vec![1, 2, 3, 4]);
        let queue = manager.queue.read().expect("queue lock");
        assert_eq!(
            queue[0].get_path(),
            &fresh,
            "撤销只还原顺序，刷新后的 URL 必须保留"
        );
    }

    #[test]
    fn undo_shuffle_then_insert_unwinds_in_lifo_order() {
        let mut manager = manager_with_queue(vec![item(1), item(2), item(3)]);
        manager.set_position(0);

        let before = snapshot(&manager);

        manager.toggle_shuffle();
        let after_shuffle = snapshot(&manager);

        manager.insert_item(1, item(99));

        assert!(!matches!(manager.undo_last_action(), UndoResult::None));
        assert_eq!(snapshot(&manager), after_shuffle);

        assert!(!matches!(manager.undo_last_action(), UndoResult::None));
        assert_eq!(snapshot(&manager), before);
    }
}
