pub mod queries;
mod recorder;

use std::{
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use gpui::{AsyncApp, Entity, Global};
use meliora_core::sync::{RecoveredCondvar, RecoveredMutex};
use meliora_playback::events::PlaybackState;
use tracing::warn;

use crate::ui::models::Queue;
#[cfg(feature = "online_sources")]
use meliora_core::online_sources::{OnlineIdentity, identify_path};

use recorder::{ListenRow, StatsRecorder, TrackMeta};

/// 收听统计开始的年份；热力图的年份翻页器到此为止。
pub fn epoch_year() -> i32 {
    2026
}

/// [`epoch_year`] 年 8 月 1 日本地午夜的 Unix 秒，即收听统计开始追踪的第一天。
/// 早于此的一切都被每个查询和热力图窗口忽略（该功能于 2026-08 上线）。
pub fn epoch_ts() -> i64 {
    use chrono::TimeZone;
    chrono::Local
        .with_ymd_and_hms(epoch_year(), 8, 1, 0, 0, 0)
        .earliest()
        .map(|t| t.timestamp())
        .unwrap_or(0)
}

/// 共享的记录器句柄：播放事件循环在 UI 线程喂它，应用退出钩子把它排空。
#[derive(Clone)]
pub struct StatsHandle(Arc<Mutex<StatsRecorder>>);

impl Global for StatsHandle {}

impl StatsHandle {
    pub(crate) fn new() -> Self {
        Self(Arc::new(Mutex::new(StatsRecorder::new())))
    }

    /// 在同一把锁内处理事件并取走产生的行，释放锁后才调度写盘。
    fn record(&self, update: impl FnOnce(&mut StatsRecorder)) -> Vec<ListenRow> {
        let mut recorder = self.0.lock_recovered();
        update(&mut recorder);
        recorder.take_pending()
    }

    pub(crate) fn record_and_flush(
        &self,
        pool: &sqlx::SqlitePool,
        update: impl FnOnce(&mut StatsRecorder),
    ) {
        let rows = self.record(update);
        if !rows.is_empty() {
            flush_rows_async(pool.clone(), rows);
        }
    }

    /// 三条退出路径各自安排在途等待与写盘。停止事件先结清当前曲目，
    /// 更新重启随后再触发正常退出时，已经取走的行不会重复写入。
    pub(crate) fn finish_for_exit(&self) -> Vec<ListenRow> {
        self.record(|recorder| recorder.on_state(PlaybackState::Stopped))
    }
}

/// 在途异步 flush 的计数：[`flush_rows_async`] 登记 +1、任务收尾 -1 并唤醒
/// 退出等待者。此前的裸 spawn 无人追踪——退出前某次 flush 的 spawn 尚未被
/// 调度执行时，那批行（≤60s 收听）随进程退出无声丢失且无日志。
static FLUSH_INFLIGHT: AtomicUsize = AtomicUsize::new(0);
/// 退出等待的低频唤醒通道。计数才是事实源，收尾侧在**同一互斥域**内递减并
/// 唤醒（与等待循环的「检查计数 → `wait_timeout`」互斥），唤醒不会丢失；
/// 超时路径的计数复检只是兜底。
static FLUSH_DONE: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());
/// 退出路径等在途 flush 清零的上限：超时 warn 放行——不为一行收听统计
/// 拖死退出。
const FLUSH_EXIT_WAIT: Duration = Duration::from_millis(500);

/// 在 UI 线程之外持久化已完成的行。spawn 计入在途计数，
/// 退出路径经 [`drain_inflight_flushes_for_exit`] 等它清零。
fn flush_rows_async(pool: sqlx::SqlitePool, rows: Vec<ListenRow>) {
    FLUSH_INFLIGHT.fetch_add(1, Ordering::Release);
    meliora_core::RUNTIME.spawn(async move {
        queries::write_rows(&pool, rows).await;
        // 递减与唤醒必须在等待侧「检查计数 → 进入等待」的同一互斥域里：否则
        // 收尾恰好落在两者之间时唤醒丢失，退出路径会空等满 FLUSH_EXIT_WAIT。
        let _guard = FLUSH_DONE.0.lock_recovered();
        FLUSH_INFLIGHT.fetch_sub(1, Ordering::Release);
        FLUSH_DONE.1.notify_all();
    });
}

/// 等待在途的收听统计 flush 清零，最多 `timeout`（超时 warn 放行）。
fn wait_inflight_flushes(timeout: Duration) {
    // 锁毒化：等不了就不等，退出路径不为它加新的失败模式。
    let Ok(mut guard) = FLUSH_DONE.0.lock() else {
        return;
    };
    let deadline = Instant::now() + timeout;
    while FLUSH_INFLIGHT.load(Ordering::Acquire) > 0 {
        let now = Instant::now();
        if now >= deadline {
            warn!(
                in_flight = FLUSH_INFLIGHT.load(Ordering::Acquire),
                "exit drain: stats flush still in flight, proceeding (rows may be lost)"
            );
            return;
        }
        let (next, _) = FLUSH_DONE.1.wait_timeout_recovered(guard, deadline - now);
        guard = next;
    }
}

/// 正常退出、更新重启与硬上限重启都先等在途写入，再取尾段。硬上限探针
/// 运行在 RUNTIME 上，必须用条件变量等待，嵌套 block_on 会 panic。
pub fn drain_inflight_flushes_for_exit() {
    wait_inflight_flushes(FLUSH_EXIT_WAIT);
}

/// 刚刚开始的曲目的身份 + 展示元数据，作为 `listen_event.track_key` 的键。本地
/// 文件用路径作键；在线流用 provider 身份作键，并在缺失时退回 URL 哈希。
pub fn song_info(
    path: &std::path::Path,
    queue: &Entity<Queue>,
    cx: &mut AsyncApp,
) -> (String, Option<TrackMeta>) {
    if !meliora_core::media::is_http_path(path) {
        return (format!("local:{}", path.to_string_lossy()), None);
    }

    #[cfg(feature = "online_sources")]
    {
        // 正常在线播放的 URL 已在流注册表里：直接按注册表身份出键，
        // 省掉 SongChanged 时对整条队列的线性查找（大队列下是 O(n) 路径比较）。
        let identified = identify_path(path);
        let (key, fallback_meta) = if let Some(matched) = &identified {
            let key = match &matched.identity {
                OnlineIdentity::Kugou { mix_song_id, .. } => format!("kugou:{mix_song_id}"),
            };
            (key, None)
        } else {
            let found = queue.update(cx, |q, _| {
                let items = q.data.read().ok()?;
                let item = items.iter().find(|item| item.get_path() == path)?;
                match item.online_identity() {
                    // 已知口径限制：mix_song_id=0（端点省略 id 的哨兵，见 online_sources/kugou.rs
                    // 的注册表守卫）的曲目全部并进 kugou:0 一个键——去重侧已加 0 守卫（ui/kugou.rs），
                    // 统计侧改键会制造历史孤儿行，维持现状。
                    Some(OnlineIdentity::Kugou { mix_song_id, .. }) => {
                        let meta = item
                            .persisted_display()
                            .map(|(name, artist, _, _)| TrackMeta {
                                title: name.unwrap_or_default(),
                                artist: artist.unwrap_or_default(),
                                album: String::new(),
                            });
                        Some((format!("kugou:{mix_song_id}"), meta))
                    }
                    None => None,
                }
            });

            let Some((key, fallback_meta)) = found else {
                return (format!("hash:{}", url_hash(path)), None);
            };
            (key, fallback_meta)
        };

        // 编译期注册表会查每个已编译进来 provider 的流映射；命中就意味着这个身份
        // （URL 只存在于产生它的那个服务的映射里）。注册表不认识该 URL 时，退回
        // 队列条目已持久化的展示元数据。
        let meta = identified
            .map(|m| TrackMeta {
                title: m.title,
                artist: m.artist,
                album: m.album,
            })
            .or(fallback_meta);
        (key, meta)
    }

    #[cfg(not(feature = "online_sources"))]
    {
        let _ = (queue, cx);
        (format!("hash:{}", url_hash(path)), None)
    }
}

fn url_hash(path: &std::path::Path) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

#[cfg(test)]
mod tests {
    use super::{FLUSH_DONE, FLUSH_INFLIGHT, wait_inflight_flushes};
    use std::{
        sync::Mutex,
        sync::atomic::Ordering,
        time::{Duration, Instant},
    };

    /// 串行化触碰在途计数 statics 的测试（#[test] 并行跑会互踩）。
    static INFIGHT_LOCK: Mutex<()> = Mutex::new(());

    /// 计数为零时立即返回：空闲退出不为统计多等一毫秒。
    #[test]
    fn wait_inflight_flushes_returns_immediately_when_idle() {
        let _guard = INFIGHT_LOCK.lock().unwrap();
        FLUSH_INFLIGHT.store(0, Ordering::Release);
        let started = Instant::now();
        wait_inflight_flushes(Duration::from_millis(500));
        assert!(started.elapsed() < Duration::from_millis(200));
    }

    /// 在途计数非零且无人清零：等到超时 warn 放行（退出被拖死比丢一行
    /// 统计更糟），计数原样保留交还给运行时。
    #[test]
    fn wait_inflight_flushes_times_out_when_counter_stuck() {
        let _guard = INFIGHT_LOCK.lock().unwrap();
        FLUSH_INFLIGHT.store(2, Ordering::Release);
        let started = Instant::now();
        wait_inflight_flushes(Duration::from_millis(100));
        assert!(started.elapsed() >= Duration::from_millis(90));
        assert_eq!(FLUSH_INFLIGHT.load(Ordering::Acquire), 2);
        FLUSH_INFLIGHT.store(0, Ordering::Release);
    }

    /// 在途任务收尾（计数清零 + 条件变量唤醒）必须早于超时返回：这是
    /// 退出等待的正常路径，超时只是兜底。
    #[test]
    fn wait_inflight_flushes_wakes_on_completion() {
        let _guard = INFIGHT_LOCK.lock().unwrap();
        FLUSH_INFLIGHT.store(1, Ordering::Release);
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(30));
            // 镜像生产路径：递减与唤醒在同一互斥域内。
            let _guard = FLUSH_DONE.0.lock().unwrap();
            FLUSH_INFLIGHT.fetch_sub(1, Ordering::Release);
            FLUSH_DONE.1.notify_all();
        });
        let started = Instant::now();
        wait_inflight_flushes(Duration::from_secs(3));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "收尾唤醒必须在超时前返回"
        );
        assert_eq!(FLUSH_INFLIGHT.load(Ordering::Acquire), 0);
    }
}
