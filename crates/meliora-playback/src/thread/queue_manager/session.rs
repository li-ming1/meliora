//! Session 持久化防抖：队列快照/播放位置的防抖持久化与挂起快照冲刷。
//! 自 queue_manager.rs 原样搬出；经 `use super::*` 白盒访问 QueueManager
//! 的私有字段与关联函数。内部方法放宽为 `pub(super)`（宿主子树可见），
//! `flush_pending_session` 维持 `pub`（thread.rs 主循环经原路径调用）。

use meliora_core::sync::RecoveredRwLock;
use std::time::{Duration, Instant};

use super::*;

/// 会话发送的前导沿间隔：距上一次发送不足这个时长的变更不在操作里就地发送，只把
/// 会话标脏，留给本轮循环末尾的 `flush_pending_session`。它**不是**发送频率的下限
/// ——冲刷每轮无条件执行、不看这个窗口（非播放态下线程随后就要挂起，脏快照不能
/// 留到挂起之后）。实际的合并发生在同一轮命令批量之内：距上次发送已满窗口时，
/// 批量里的第一次变更就地发送，其余的合并成本轮末尾的一次；没满则全部留到末尾。
/// 发送对播放线程只是引用计数递增（队列写时复制）；贵的是存储 worker 每次通知
/// 都要把整条队列序列化并重写一遍文件。
const SESSION_PERSIST_DEBOUNCE: Duration = Duration::from_millis(500);

impl QueueManager {
    /// 仅播放状态变化时（切歌前进、跳转定位、循环/随机切换）持久化队列会话。
    ///
    /// 按共用的防抖窗口（`last_session_send`）三分支处理：
    ///
    /// - `session_dirty` 已置（有队列快照待发）：立刻升级为完整发送。这是正确性
    ///   要求——待发快照早于本次状态变化，在其上只打状态补丁可能持久化出指向
    ///   旧队列内容的位置（"新位置、旧队列"）。完整快照同时带上全新队列与本次
    ///   状态变化。
    /// - 窗口之内：只置 `state_dirty`；本轮循环末尾的 `flush_pending_session` 把
    ///   同一轮命令批量里的连续跳曲合并成一次仅状态发送（跨轮次的各发一次）。延后
    ///   是安全的：watch 值始终在已存队列快照之上保持最新状态，连续状态更新因此
    ///   无损合并；挂起的状态最迟在本轮末尾交给存储 worker，不比队列变更更陈旧。
    /// - 窗口之外：立即发送（前导沿、仅状态的低成本路径——已存队列快照原样复用）
    ///   并占用窗口，同一轮里紧随其后的队列变更因此只留到末尾发一次快照，而不是
    ///   各自就地再发。
    pub(super) fn persist_session_state(&mut self) {
        if self.session_dirty {
            self.send_session_with_queue();
            return;
        }

        let due = self
            .last_session_send
            .is_none_or(|sent| sent.elapsed() >= SESSION_PERSIST_DEBOUNCE);
        if due {
            self.send_session_state_only();
        } else {
            self.state_dirty = true;
        }
    }

    /// 仅状态的会话发送：复用已存队列快照，刷新 position/shuffle/repeat，然后
    /// 清除 `state_dirty` 并占用防抖窗口。发送侧比 `send_session_with_queue` 少
    /// 两次引用计数递增；存储 worker 仍是每次通知重写一次文件——同一轮里连续的
    /// 状态变化靠标脏合并成一次通知。
    fn send_session_state_only(&mut self) {
        let queue_position = self.current_position();
        let shuffle = self.shuffle;
        let repeat = self.repeat;
        let playing = self.session_playing;

        self.storage_tx.send_modify(|session| {
            session.queue_position = queue_position;
            session.shuffle = shuffle;
            session.repeat = repeat;
            session.playing = playing;
        });

        self.state_dirty = false;
        self.last_session_send = Some(Instant::now());
    }

    /// 队列内容或顺序发生变化时持久化队列会话。
    ///
    /// 发送受防抖：空闲窗口之后的第一次变更立即发送（前导沿），窗口内的后续变更
    /// 只把会话标脏，由播放主循环在本轮末尾调用 `flush_pending_session` 冲刷。一次
    /// 发送要让存储 worker 把整条队列重新序列化落盘，所以同一轮命令批量里的多次
    /// 变更至多发两次（前导沿一次、末尾一次），而不是每项一次。
    ///
    /// 窗口锚点与仅状态路径（`persist_session_state`）共用：状态发送同样占用窗口，
    /// 同一轮里紧随其后的队列变更留到末尾发一次快照，而不是各自就地再发。
    pub(super) fn persist_session_with_queue(&mut self) {
        let due = self
            .last_session_send
            .is_none_or(|sent| sent.elapsed() >= SESSION_PERSIST_DEBOUNCE);
        if due {
            self.send_session_with_queue();
        } else {
            self.session_dirty = true;
        }
    }

    /// 冲刷挂起的会话发送（若有），否则是廉价空操作；播放主循环每轮都调用，且
    /// 不看防抖窗口——下一步线程可能挂起（非播放态），脏快照不能留到挂起之后。
    /// 按顺序分三档判断：
    ///
    /// 1. `session_dirty` —— 欠一次完整队列快照（其前导沿发送被窗口挡住）。
    ///    快照同时带上当前状态，因此挂着的 `state_dirty` 被并入并一并清除。
    /// 2. 仅 `state_dirty` —— 窗口内播放状态有变；仅状态发送在已存队列快照上
    ///    刷新 position/shuffle/repeat。
    /// 3. 两者皆无 —— 无事可做。
    pub fn flush_pending_session(&mut self) {
        if self.session_dirty {
            self.send_session_with_queue();
        } else if self.state_dirty {
            self.send_session_state_only();
        }
    }

    /// 取一份一致的队列快照并发送给会话存储 worker。
    ///
    /// 队列是写时复制的，因此读锁内只是两次引用计数递增——worker 在锁释放后
    /// 用它自己那份引用做序列化。调用点靠标脏把同一轮里的突发合并到本轮末尾。
    ///
    /// 完整快照必然覆盖播放状态，所以两个脏标志都在这里清除，不会有挂起的仅状态
    /// 更新活过它。
    pub(super) fn send_session_with_queue(&mut self) {
        let queue = self.queue.read_recovered();
        let queue_snapshot = Arc::clone(&queue);
        let queue_position = Self::cursor_index(queue.len(), self.queue_next);
        drop(queue);

        let original_queue = self.original_queue.clone();
        let shuffle = self.shuffle;
        let repeat = self.repeat;
        let playing = self.session_playing;

        self.storage_tx.send_modify(move |session| {
            session.queue = queue_snapshot;
            session.original_queue = original_queue;
            session.queue_position = queue_position;
            session.shuffle = shuffle;
            session.repeat = repeat;
            session.playing = playing;
        });

        self.session_dirty = false;
        self.state_dirty = false;
        self.last_session_send = Some(Instant::now());
    }
}
