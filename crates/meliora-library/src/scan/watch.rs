//! 文件系统监视（扫描的增量入口）：notify 事件 → 防抖 → 归并成目标目录集合 → 发 `ScanCommand`。
//!
//! `DEBOUNCE_WINDOW`（2s）合并同一批写入；`STORM_TARGET_CAP`（200）限制单次事件风暴展开的目标数，
//! 超了就整体退化为全量扫描（`affected_targets` 越限即提前返回哨兵；哨兵不是“目标集合为空”）。音轨/`.lrc`/封面事件都归到
//! **父目录**（`media_lyrics_and_art_events_map_to_parent_directory` 钉住），非媒体文件直接丢。
//! 注册 watch 失败按 `WATCH_RETRY_INTERVAL`（10s）重试；`try_send_command` 在扫描器已退出
//! （弱引用失效）时返回 false，让监视任务自行收尾。
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use camino::Utf8PathBuf;
use notify_debouncer_full::{
    DebounceEventResult, DebouncedEvent, Debouncer, RecommendedCache, new_debouncer,
    notify::{
        RecommendedWatcher, RecursiveMode,
        event::{AccessKind, AccessMode, EventKind},
    },
};
use rustc_hash::FxHashSet;
use tokio::{sync::mpsc::WeakSender, task::spawn_blocking};
use tracing::{error, info, warn};

use crate::scan::{
    control::{ScanCommand, ScanMode, TargetedScan},
    sidecar::{is_folder_art_name, is_lyrics_sidecar_name},
};
use meliora_core::media::{lookup_table::can_be_read, traits::MediaProviderFeatures};
use meliora_settings::scan::ScanSettings;

/// 合并成一批防抖事件的文件系统活动。
const DEBOUNCE_WINDOW: Duration = Duration::from_secs(2);
/// 单个事件批次触及的目录超过这个数就改为全量扫描。上限在 affected_targets 的
/// 分类循环内执行（越限即提前返回哨兵），风暴批次不必为注定被丢弃的结果逐条
/// 付文件系统探测。
const STORM_TARGET_CAP: usize = 200;
/// 监视器状态刷新的频率，同时重试当初监视不上的根目录。
const WATCH_RETRY_INTERVAL: Duration = Duration::from_secs(10);

pub(super) struct LibraryWatcher {
    // 保留它是为了 Drop 时能停掉 notify 线程
    _debouncer: Debouncer<RecommendedWatcher, RecommendedCache>,
    watched: FxHashSet<Utf8PathBuf>,
    unwatched: FxHashSet<Utf8PathBuf>,
    /// 已经告过警的根目录，这样重试不会刷屏日志。
    warned: FxHashSet<Utf8PathBuf>,
}

impl LibraryWatcher {
    fn new(roots: &[Utf8PathBuf], cmd_tx: WeakSender<ScanCommand>) -> Option<Self> {
        let mut debouncer =
            match new_debouncer(DEBOUNCE_WINDOW, None, move |result: DebounceEventResult| {
                handle_debounced(result, &cmd_tx)
            }) {
                Ok(debouncer) => debouncer,
                Err(e) => {
                    error!("Could not start library watcher: {:?}", e);
                    return None;
                }
            };

        let mut watched = FxHashSet::default();
        let mut unwatched = FxHashSet::default();
        let mut warned = FxHashSet::default();
        let mut seen = FxHashSet::default();
        for root in roots {
            let Some(canonical) = root.canonicalize_utf8().ok() else {
                unwatched.insert(root.clone());
                continue;
            };

            if !seen.insert(canonical.clone()) {
                continue;
            }

            match debouncer.watch(canonical.as_std_path(), RecursiveMode::Recursive) {
                Ok(()) => {
                    watched.insert(canonical);
                }
                Err(e) => {
                    warn!("Could not watch {:?}: {:?}", canonical, e);
                    #[cfg(target_os = "linux")]
                    warn!("If this is a watch count limit, raise fs.inotify.max_user_watches");
                    warned.insert(canonical.clone());
                    unwatched.insert(canonical);
                }
            }
        }

        Some(Self {
            _debouncer: debouncer,
            watched,
            unwatched,
            warned,
        })
    }

    pub(super) fn is_active(&self) -> bool {
        !self.watched.is_empty()
    }

    pub(super) fn watched_roots(&self) -> Vec<Utf8PathBuf> {
        self.watched.iter().cloned().collect()
    }

    pub(super) fn unwatched_roots(&self) -> Vec<Utf8PathBuf> {
        self.unwatched.iter().cloned().collect()
    }

    /// 探测之后：停止监视已丢失的根，尝试重新监视恢复的根。有任何新根被监视则为 true。
    pub(super) fn apply_probe(
        &mut self,
        lost: Vec<Utf8PathBuf>,
        recoverable: Vec<Utf8PathBuf>,
    ) -> bool {
        for root in lost {
            self.watched.remove(&root);
            self.unwatched.insert(root);
        }

        let mut recovered = false;
        for canonical in recoverable {
            if self.watched.contains(&canonical) {
                continue;
            }

            match self
                ._debouncer
                .watch(canonical.as_std_path(), RecursiveMode::Recursive)
            {
                Ok(()) => {
                    info!("Now watching {:?}", canonical);
                    self.warned.remove(&canonical);
                    self.watched.insert(canonical);
                    recovered = true;
                }
                Err(e) => {
                    if self.warned.insert(canonical.clone()) {
                        warn!("Could not watch {:?}: {:?}", canonical, e);
                    }
                    self.unwatched.insert(canonical);
                }
            }
        }

        recovered
    }
}

/// 在阻塞线程上检查根目录可用性，免得死掉的网络挂载把扫描器卡住。
pub(super) fn probe_roots(
    watched: &[Utf8PathBuf],
    unwatched: &[Utf8PathBuf],
) -> (Vec<Utf8PathBuf>, Vec<Utf8PathBuf>) {
    let lost: Vec<Utf8PathBuf> = watched
        .iter()
        .filter(|root| matches!(root.as_std_path().try_exists(), Ok(false)))
        .cloned()
        .collect();
    let recoverable: Vec<Utf8PathBuf> = unwatched
        .iter()
        .filter_map(|root| root.canonicalize_utf8().ok())
        .collect();
    (lost, recoverable)
}

pub(super) fn arm(
    settings: &ScanSettings,
    cmd_tx: &WeakSender<ScanCommand>,
) -> Option<LibraryWatcher> {
    if !settings.watch_for_changes || settings.paths.is_empty() {
        return None;
    }
    LibraryWatcher::new(&settings.paths, cmd_tx.clone())
}

fn try_send_command(cmd_tx: &WeakSender<ScanCommand>, command: ScanCommand) -> bool {
    cmd_tx
        .upgrade()
        .is_some_and(|cmd_tx| cmd_tx.blocking_send(command).is_ok())
}

fn handle_debounced(result: DebounceEventResult, cmd_tx: &WeakSender<ScanCommand>) {
    let events = match result {
        Ok(events) => events,
        Err(errors) => {
            // 错误批次可能已经丢了事件——用全量扫描补回来
            for e in &errors {
                warn!("Library watcher error: {:?}", e);
            }
            let _ = try_send_command(
                cmd_tx,
                ScanCommand::Start(ScanMode::Full { is_force: false }),
            );
            return;
        }
    };

    // 忽略纯访问事件，但保留 close-write——某些后端用它代替 modify
    let events: Vec<DebouncedEvent> = events
        .into_iter()
        .filter(|e| {
            e.need_rescan()
                || matches!(
                    e.event.kind,
                    EventKind::Create(_)
                        | EventKind::Modify(_)
                        | EventKind::Remove(_)
                        | EventKind::Access(AccessKind::Close(AccessMode::Write))
                )
        })
        .collect();

    if events.is_empty() {
        return;
    }

    if events.iter().any(|e| e.need_rescan()) {
        let _ = try_send_command(
            cmd_tx,
            ScanCommand::Start(ScanMode::Full { is_force: false }),
        );
        return;
    }

    let paths: Vec<PathBuf> = events
        .iter()
        .flat_map(|e| e.event.paths.iter().cloned())
        .collect();
    let Some((targets, force_rescan)) = affected_targets(&paths) else {
        // 风暴哨兵：目标数越过 STORM_TARGET_CAP，直接升级全量扫描。
        // force_rescan 无需消费——全量扫描按记录判定是否需要重读。
        let _ = try_send_command(
            cmd_tx,
            ScanCommand::Start(ScanMode::Full { is_force: false }),
        );
        return;
    };
    if targets.is_empty() {
        return;
    }

    let command = ScanCommand::Start(ScanMode::Targeted(TargetedScan {
        paths: targets.into_iter().collect(),
        respect_record: !force_rescan,
        // 移入的文件夹不会为其内容发事件——要递归进去找
        recursive: true,
    }));

    if !try_send_command(cmd_tx, command) {
        warn!("Could not queue watcher rescan, scanner is gone");
    }
}

/// 把事件路径映射成重扫目标：媒体/封面/歌词用父文件夹，目录用自身。那个旗标报告
/// 是否有路径属于专辑封面，它会让随后的重扫忽略扫描记录。
///
/// `None` 是风暴哨兵：目标集合越过 [`STORM_TARGET_CAP`] 的第一时间就地放行，
/// 剩余路径不再逐条分类探测（它们的结果反正会被全量扫描升级整体丢弃）。判定
/// 口径与旧的「循环结束后统一比对 len」精确等价——集合只增不减，越限即不可能
/// 回落，提前返回不改变升级判定结果。
fn affected_targets(paths: &[PathBuf]) -> Option<(FxHashSet<Utf8PathBuf>, bool)> {
    let mut targets = FxHashSet::default();
    let mut force_rescan = false;
    let mut non_utf8: usize = 0;

    for path in paths {
        let Ok(path) = Utf8PathBuf::try_from(path.clone()) else {
            non_utf8 += 1;
            continue;
        };

        let is_media = can_be_read(
            path.as_std_path(),
            MediaProviderFeatures::PROVIDES_METADATA | MediaProviderFeatures::ALLOWS_INDEXING,
        )
        .unwrap_or(false);
        // 监听端放宽大小写：多触发一次重扫无害，漏触发才会让 sidecar 变更不可见。
        let is_lyrics = is_lyrics_sidecar_name(&path, true);
        let is_album_art = is_album_art(path.as_std_path());

        if is_media || is_lyrics || is_album_art {
            force_rescan |= is_album_art;
            if let Some(parent) = path.parent() {
                targets.insert(parent.to_path_buf());
            }
        } else {
            match path.as_std_path().try_exists() {
                Ok(true) => {
                    if path.is_dir() {
                        targets.insert(path);
                    }
                }
                Ok(false) => {
                    targets.insert(path);
                }
                Err(_) => {}
            }
        }

        if targets.len() > STORM_TARGET_CAP {
            if non_utf8 > 0 {
                warn!(
                    "Dropped {} non-UTF-8 watcher event path(s) before storm cutoff",
                    non_utf8
                );
            }
            return None;
        }
    }

    if non_utf8 > 0 {
        warn!("Dropped {} non-UTF-8 watcher event path(s)", non_utf8);
    }

    Some((targets, force_rescan))
}

fn is_album_art(path: &Path) -> bool {
    let stem = path.file_stem().and_then(|stem| stem.to_str());
    let extension = path.extension().and_then(|extension| extension.to_str());

    stem.zip(extension)
        .and_then(|(stem, extension)| is_folder_art_name(stem, extension))
        .is_some()
}

/// 持有跨扫描之间存续的监视器状态。
#[derive(Default)]
pub(super) struct WatcherState {
    watcher: Option<LibraryWatcher>,
    config: Option<(bool, Vec<Utf8PathBuf>)>,
    probe: Option<WatchProbe>,
    retry: Option<tokio::time::Interval>,
}

/// 后台根目录检查。持有监视器，好让慢挂载不会拖住扫描器。
type WatchProbe = tokio::task::JoinHandle<(LibraryWatcher, bool)>;

impl WatcherState {
    /// 空闲与扫描中应用设置的步骤相同，是否立即补扫由当前阶段决定。
    pub(super) async fn apply_settings(
        &mut self,
        settings: &ScanSettings,
        cmd_tx: &WeakSender<ScanCommand>,
    ) -> bool {
        let rearmed = self.rearm(settings, cmd_tx).await;
        self.set_retry(settings.watch_for_changes);
        if !settings.watch_for_changes {
            // 摘下句柄不会取消正在执行的阻塞探测。
            self.probe = None;
        }
        rearmed
    }

    /// 设置变更后重建监视器。返回 true 表示监视已激活。
    pub(super) async fn rearm(
        &mut self,
        settings: &ScanSettings,
        cmd_tx: &WeakSender<ScanCommand>,
    ) -> bool {
        // 有一次探测正持有监视器——等它结束
        if self.probe.is_some() {
            return false;
        }

        let unchanged = self.config.as_ref().is_some_and(|(enabled, paths)| {
            *enabled == settings.watch_for_changes && *paths == settings.paths
        });
        if self.watcher.is_some() && unchanged {
            return false;
        }

        let was_active = self.watcher.as_ref().is_some_and(LibraryWatcher::is_active);
        let config = (settings.watch_for_changes, settings.paths.clone());
        let settings = settings.clone();
        let cmd_tx = cmd_tx.clone();
        self.watcher = spawn_blocking(move || arm(&settings, &cmd_tx))
            .await
            .unwrap_or_default();
        if self.watcher.is_some() {
            self.config = Some(config);
        } else {
            self.config = None;
        }
        !was_active && self.watcher.as_ref().is_some_and(LibraryWatcher::is_active)
    }

    fn spawn_probe(&mut self) {
        if self.probe.is_some() {
            return;
        }
        let Some(mut watcher) = self.watcher.take() else {
            return;
        };
        self.probe = Some(spawn_blocking(move || {
            let watched = watcher.watched_roots();
            let unwatched = watcher.unwatched_roots();
            let (lost, recoverable) = probe_roots(&watched, &unwatched);
            let recovered = watcher.apply_probe(lost, recoverable);
            (watcher, recovered)
        }));
    }

    /// 若一次已完成的探测带回了某个根，则为 `Some(true)`。
    async fn poll_probe(&mut self) -> Option<bool> {
        if !self.probe.as_ref().is_some_and(|probe| probe.is_finished()) {
            return None;
        }
        match self.probe.take()?.await {
            Ok((watcher, recovered)) => {
                self.watcher = Some(watcher);
                Some(recovered)
            }
            // 探测 panic 并把监视器一起带了下去
            Err(e) => {
                error!("Watcher probe failed: {:?}", e);
                self.watcher = None;
                Some(false)
            }
        }
    }

    /// 应用设置变更并在后台探测根目录。返回 (recovered, watching)。
    pub(super) async fn refresh(
        &mut self,
        settings: &ScanSettings,
        cmd_tx: &WeakSender<ScanCommand>,
    ) -> (bool, bool) {
        let recovered = self.poll_probe().await.unwrap_or(false);
        let rearmed = self.rearm(settings, cmd_tx).await;
        let watching = self.watcher.as_ref().is_some_and(LibraryWatcher::is_active);
        self.spawn_probe();
        (rearmed || recovered, watching)
    }

    pub(super) async fn retry_tick(&mut self) {
        match &mut self.retry {
            Some(interval) => {
                interval.tick().await;
            }
            None => std::future::pending::<()>().await,
        }
    }

    pub(super) fn set_retry(&mut self, watch_for_changes: bool) {
        if watch_for_changes && self.retry.is_none() {
            let mut retry = tokio::time::interval(WATCH_RETRY_INTERVAL);
            retry.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            self.retry = Some(retry);
        } else if !watch_for_changes {
            self.retry = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use notify_debouncer_full::{
        DebouncedEvent,
        notify::{
            Event,
            event::{AccessKind, AccessMode, CreateKind, EventKind, Flag},
        },
    };
    use tokio::sync::mpsc::channel;

    use super::*;
    use crate::testing::register_test_media_providers;
    use meliora_test_support::TestDir;

    fn handle_for_test(result: DebounceEventResult, tx: &tokio::sync::mpsc::Sender<ScanCommand>) {
        let weak_tx = tx.downgrade();
        handle_debounced(result, &weak_tx);
    }

    #[test]
    fn media_lyrics_and_art_events_map_to_parent_directory() {
        register_test_media_providers();
        for (name, contents) in [
            ("track.flac", Some(b"".as_slice())),
            ("track.lrc", Some(b"".as_slice())),
            ("cover.JPG", None),
            ("gone.flac", None),
        ] {
            let dir = TestDir::new("watch-test");
            let file = dir.join(name);
            if let Some(contents) = contents {
                std::fs::write(&file, contents).unwrap();
            }

            let (targets, force_rescan) = affected_targets(std::slice::from_ref(&file)).unwrap();
            // 事件按原始路径取父目录，临时目录可能经过符号链接或带有扩展长度前缀。
            assert_eq!(targets.len(), 1);
            assert!(targets.contains(&dir.utf8_path()));
            assert_eq!(force_rescan, name == "cover.JPG");
        }
    }

    #[test]
    fn non_media_files_are_dropped() {
        register_test_media_providers();
        let dir = TestDir::new("watch-test");
        let file = dir.join("notes.txt");
        std::fs::write(&file, b"").unwrap();

        assert!(affected_targets(&[file]).unwrap().0.is_empty());
    }

    #[test]
    fn deleted_directory_maps_to_itself() {
        register_test_media_providers();
        let dir = TestDir::new("watch-test");

        let targets = affected_targets(&[dir.join("artist")]).unwrap().0;
        assert_eq!(targets.len(), 1);
        assert!(targets.contains(&dir.utf8_join("artist")));
    }

    #[test]
    fn existing_directory_maps_to_itself() {
        register_test_media_providers();
        let dir = TestDir::new("watch-test");
        let sub = dir.join("album");
        std::fs::create_dir(&sub).unwrap();

        let targets = affected_targets(std::slice::from_ref(&sub)).unwrap().0;
        assert_eq!(targets.len(), 1);
        assert!(targets.contains(&Utf8PathBuf::try_from(sub).unwrap()));
    }

    #[test]
    fn access_events_are_dropped() {
        register_test_media_providers();
        let dir = TestDir::new("watch-test");
        let file = dir.join("track.flac");
        std::fs::write(&file, b"").unwrap();
        let (tx, mut rx) = channel(1);
        let event = DebouncedEvent::new(
            Event::new(EventKind::Access(AccessKind::Open(AccessMode::Read))).add_path(file),
            Instant::now(),
        );

        // 只开/关而没有写入并不改变内容——不重扫
        handle_for_test(Ok(vec![event]), &tx);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn write_events_queue_record_aware_rescans() {
        register_test_media_providers();
        for kind in [
            EventKind::Access(AccessKind::Close(AccessMode::Write)),
            EventKind::Create(CreateKind::File),
        ] {
            let dir = TestDir::new("watch-test");
            let file = dir.join("track.flac");
            std::fs::write(&file, b"").unwrap();
            let (tx, mut rx) = channel(1);
            let event = DebouncedEvent::new(Event::new(kind).add_path(file), Instant::now());

            handle_for_test(Ok(vec![event]), &tx);
            match rx.blocking_recv() {
                Some(ScanCommand::Start(ScanMode::Targeted(TargetedScan {
                    paths,
                    respect_record,
                    recursive,
                }))) => {
                    assert!(respect_record);
                    assert!(recursive);
                    assert_eq!(paths.len(), 1);
                }
                other => panic!("expected a record-aware rescan command, got {:?}", other),
            }
        }
    }

    #[test]
    fn rescan_flag_promotes_to_full_scan() {
        let (tx, mut rx) = channel(1);
        let event = DebouncedEvent::new(
            Event::new(EventKind::Create(CreateKind::File)).set_flag(Flag::Rescan),
            Instant::now(),
        );

        handle_for_test(Ok(vec![event]), &tx);
        assert!(matches!(
            rx.blocking_recv(),
            Some(ScanCommand::Start(ScanMode::Full { is_force: false }))
        ));
    }

    #[test]
    fn storm_of_directories_promotes_to_full_scan() {
        register_test_media_providers();
        let (tx, mut rx) = channel(1);
        let events: Vec<DebouncedEvent> = (0..=STORM_TARGET_CAP)
            .map(|i| {
                DebouncedEvent::new(
                    Event::new(EventKind::Create(CreateKind::Folder))
                        .add_path(PathBuf::from(format!("/music/dir{i}"))),
                    Instant::now(),
                )
            })
            .collect();

        handle_for_test(Ok(events), &tx);
        assert!(matches!(
            rx.blocking_recv(),
            Some(ScanCommand::Start(ScanMode::Full { is_force: false }))
        ));
    }

    /// 哨兵等价性回归：提前返回的判定口径仍是「去重后 target 数 > cap」。
    /// 恰好 cap 个目标不动用升级；cap+1 个媒体文件事件（扩展名分类，零文件系统
    /// 探测）在媒体分支内越过上限就地放行哨兵，同样升级全量扫描。
    #[test]
    fn storm_sentinel_matches_deduped_target_count_exactly() {
        register_test_media_providers();
        let (tx, mut rx) = channel(1);
        let events: Vec<DebouncedEvent> = (0..STORM_TARGET_CAP)
            .map(|i| {
                DebouncedEvent::new(
                    Event::new(EventKind::Create(CreateKind::Folder))
                        .add_path(PathBuf::from(format!("/music/dir{i}"))),
                    Instant::now(),
                )
            })
            .collect();

        handle_for_test(Ok(events), &tx);
        match rx.blocking_recv() {
            Some(ScanCommand::Start(ScanMode::Targeted(TargetedScan { paths, .. }))) => {
                assert_eq!(paths.len(), STORM_TARGET_CAP)
            }
            other => panic!(
                "expected a targeted rescan at the cap boundary, got {:?}",
                other
            ),
        }

        let (tx, mut rx) = channel(1);
        let events: Vec<DebouncedEvent> = (0..=STORM_TARGET_CAP)
            .map(|i| {
                DebouncedEvent::new(
                    Event::new(EventKind::Create(CreateKind::File))
                        .add_path(PathBuf::from(format!("/music/dir{i}/track.flac"))),
                    Instant::now(),
                )
            })
            .collect();

        handle_for_test(Ok(events), &tx);
        assert!(matches!(
            rx.blocking_recv(),
            Some(ScanCommand::Start(ScanMode::Full { is_force: false }))
        ));
    }

    #[test]
    fn album_art_batch_forces_rescan_of_recorded_files() {
        // 本条会走到媒体 provider 查表：不先注册就只能在「别的测试恰好先跑过」时通过，
        // 单条跑（`cargo test album_art_batch`）则会 `media providers not registered`。
        register_test_media_providers();
        let dir = TestDir::new("watch-test");
        let file = dir.join("folder.png");
        let (tx, mut rx) = channel(1);
        let event = DebouncedEvent::new(
            Event::new(EventKind::Create(CreateKind::File)).add_path(file),
            Instant::now(),
        );

        handle_for_test(Ok(vec![event]), &tx);
        match rx.blocking_recv() {
            Some(ScanCommand::Start(ScanMode::Targeted(TargetedScan {
                respect_record,
                recursive,
                ..
            }))) => {
                assert!(!respect_record);
                assert!(recursive);
            }
            other => panic!("expected an artwork rescan command, got {:?}", other),
        }
    }

    #[test]
    fn error_batch_promotes_to_full_scan() {
        let (tx, mut rx) = channel(1);
        handle_for_test(
            Err(vec![notify_debouncer_full::notify::Error::generic(
                "test error",
            )]),
            &tx,
        );
        assert!(matches!(
            rx.blocking_recv(),
            Some(ScanCommand::Start(ScanMode::Full { is_force: false }))
        ));
    }

    #[test]
    fn probe_roots_classifies_lost_and_recoverable() {
        // 十五轮测试缺口矩阵中危档收尾：probe_roots 是「网络盘恢复后监视器
        // 装回去」的唯一入口——丢失/恢复的分类错了，自动扫描就静默失效。
        let dir = meliora_test_support::TestDir::new("probe-roots-test");
        let alive = dir.join("alive");
        std::fs::create_dir_all(&alive).unwrap();
        let alive_path = camino::Utf8PathBuf::from_path_buf(alive.clone()).unwrap();

        // 目录里放个文件让 canonicalize 稳定
        std::fs::write(alive.join("marker.txt"), b"x").unwrap();

        let gone_watch = camino::Utf8PathBuf::from_path_buf(dir.join("gone-watch")).unwrap();
        let gone_unwatch = camino::Utf8PathBuf::from_path_buf(dir.join("gone-unwatch")).unwrap();
        let alive_unwatch = camino::Utf8PathBuf::from_path_buf(dir.join("alive-unwatch")).unwrap();
        std::fs::create_dir_all(&alive_unwatch).unwrap();

        let watched = vec![alive_path.clone(), gone_watch.clone()];
        let unwatched = vec![gone_unwatch.clone(), alive_unwatch.clone()];

        let (lost, recoverable) = probe_roots(&watched, &unwatched);

        // 丢失：watched 里的 gone_watch（磁盘上不存在）
        assert_eq!(lost, vec![gone_watch.clone()]);

        // 可恢复：unwatched 里的 alive_unwatch（磁盘上存在，canonicalize 成功）
        assert_eq!(recoverable.len(), 1);
        assert!(
            recoverable[0].ends_with("alive-unwatch"),
            "recoverable 应是 canonicalize 后的路径: {:?}",
            recoverable
        );
        // gone_unwatch 不存在 → canonicalize 失败 → 不在 recoverable 里
        assert!(!recoverable.iter().any(|r| r.ends_with("gone-unwatch")));
    }
}
