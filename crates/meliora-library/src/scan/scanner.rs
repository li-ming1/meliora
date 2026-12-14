//! 扫描器外壳：命令循环、扫描模式选择与两阶段准备（对账 → 发现）。
//!
//! 一次扫描的次序是固定的：`ScanPreparationContext::run` 先对账（根目录可用性、
//! 缺失文件夹策略、清理缺失/被移除的曲目、合并崩溃检查点），再交给
//! `ScanExecution` 做发现与写入。清理在发现之前，且非 force 扫描受批量删除熔断
//! 保护（`discover::MassDeleteGuard`）；`ScanMode::Full { is_force: true }` 是用户
//! 显式确认，绕过熔断并在清理后清空扫描记录。`SCAN_VERSION` 不匹配会强制一次全量
//! 重扫；旧版本检查点在合并前被丢弃。
//!
//! 监视器（`watch::WatcherState`）随设置重建，根目录不可用时按 10s 重试；恢复的根
//! 触发一次追赶全量扫描。所有命令都经同一条 `ScanCommand` 通道串行处理。
use std::{path::PathBuf, time::Instant};

use camino::Utf8PathBuf;
use rustc_hash::FxHashSet;
use sqlx::SqlitePool;
use tokio::{
    fs::try_exists,
    sync::mpsc::{Receiver, UnboundedSender, WeakSender},
    task::spawn_blocking,
};
use tracing::{info, warn};

use super::{
    active_scan::ActiveScan,
    control::{
        PendingRescan, ScanCommand, ScanEvent, ScanMode, queue_pending_rescan,
        resolve_missing_folder_action,
    },
    discover::{cleanup_stale_tracks, cleanup_stale_tracks_forced, reconcile_rescan_paths},
    execution::{ScanExecution, ScanExecutionContext},
    fs_case::fold_path,
    record::{SCAN_VERSION, ScanRecord, load_scan_record},
    watch::WatcherState,
};
use meliora_core::paths;
use meliora_settings::scan::{MissingFolderPolicy, ScanSettings};

pub(super) async fn run_scanner(
    pool: SqlitePool,
    scan_settings: ScanSettings,
    command_rx: Receiver<ScanCommand>,
    cmd_tx: WeakSender<ScanCommand>,
    event_tx: UnboundedSender<ScanEvent>,
) {
    Scanner::new(pool, scan_settings, command_rx, cmd_tx, event_tx)
        .await
        .run()
        .await;
}

struct Scanner {
    pool: SqlitePool,
    scan_settings: ScanSettings,
    command_rx: Receiver<ScanCommand>,
    cmd_tx: WeakSender<ScanCommand>,
    event_tx: UnboundedSender<ScanEvent>,
    scan_record_path: PathBuf,
    checkpoint_path: PathBuf,
    scan_record_slot: Option<ScanRecord>,
    pending_start: Option<bool>,
    initial_scan_requested: bool,
    pending_rescan: Option<PendingRescan>,
    watcher: WatcherState,
}

struct NextScanContext<'a> {
    scan_settings: &'a mut ScanSettings,
    command_rx: &'a mut Receiver<ScanCommand>,
    cmd_tx: &'a WeakSender<ScanCommand>,
    scan_record_slot: &'a mut Option<ScanRecord>,
    pending_start: &'a mut Option<bool>,
    initial_scan_requested: &'a mut bool,
    pending_rescan: &'a mut Option<PendingRescan>,
    watcher: &'a mut WatcherState,
}

impl NextScanContext<'_> {
    async fn select(self) -> Option<(ScanMode, ScanRecord)> {
        let Self {
            scan_settings,
            command_rx,
            cmd_tx,
            scan_record_slot,
            pending_start,
            initial_scan_requested,
            pending_rescan,
            watcher,
        } = self;

        let mut scan_record = scan_record_slot
            .take()
            .expect("scan record should always be present between scan iterations");

        // 排队的全量扫描优先于定向重扫
        let mut mode = if let Some(force) = pending_start.take() {
            ScanMode::Full { is_force: force }
        } else if let Some(PendingRescan {
            paths,
            respect_record,
            recursive,
        }) = pending_rescan.take()
        {
            ScanMode::Targeted {
                paths,
                respect_record,
                recursive,
            }
        } else {
            loop {
                let command = tokio::select! {
                    command = command_rx.recv() => command,
                    _ = watcher.retry_tick() => {
                        let (recovered, _) = watcher.refresh(scan_settings, cmd_tx).await;
                        if recovered {
                            break ScanMode::Full { is_force: false };
                        }
                        continue;
                    }
                };

                match command {
                    Some(command @ (ScanCommand::Scan | ScanCommand::ForceScan)) => {
                        let is_force = matches!(command, ScanCommand::ForceScan);
                        *initial_scan_requested = true;
                        watcher.rearm(scan_settings, cmd_tx).await;
                        watcher.set_retry(scan_settings.watch_for_changes);
                        break ScanMode::Full { is_force };
                    }
                    Some(ScanCommand::RescanPaths {
                        paths,
                        respect_record,
                        recursive,
                    }) => {
                        // 首次扫描之前的监视器事件由那次扫描一并覆盖
                        if !*initial_scan_requested || paths.is_empty() {
                            continue;
                        }
                        break ScanMode::Targeted {
                            paths,
                            respect_record,
                            recursive,
                        };
                    }
                    Some(ScanCommand::ResolveMissingFolders(_)) => {}
                    Some(ScanCommand::UpdateSettings(settings)) => {
                        *scan_settings = settings;
                        if !*initial_scan_requested {
                            continue;
                        }
                        let rearmed = watcher.rearm(scan_settings, cmd_tx).await;
                        watcher.set_retry(scan_settings.watch_for_changes);
                        if !scan_settings.watch_for_changes {
                            watcher.stop_probe();
                        }
                        // 监视器刚激活——扫一次，补上它关闭期间漏掉的变化
                        if rearmed {
                            break ScanMode::Full { is_force: false };
                        }
                    }
                    Some(ScanCommand::Stop) => continue,
                    None => return None,
                }
            }
        };

        if let ScanMode::Full { is_force } = &mut mode
            && scan_record.is_version_mismatch()
        {
            info!(
                "Scan record version mismatch (found {}, expected {}), forcing full scan",
                scan_record.version, SCAN_VERSION
            );
            *is_force = true;
        }
        scan_record.version = SCAN_VERSION;

        Some((mode, scan_record))
    }
}

impl Scanner {
    async fn new(
        pool: SqlitePool,
        scan_settings: ScanSettings,
        command_rx: Receiver<ScanCommand>,
        cmd_tx: WeakSender<ScanCommand>,
        event_tx: UnboundedSender<ScanEvent>,
    ) -> Self {
        let directory = paths::data_dir();
        let scan_record_path = directory.join("scan_record.hsr");
        let checkpoint_path = directory.join("scan_record_checkpoint.hsr");
        // 旧版 JSON 扫描记录已不再支持——存在就删掉
        if let Err(error) = tokio::fs::remove_file(directory.join("scan_record.json")).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            warn!("Could not delete legacy JSON scan record: {:?}", error);
        }
        let mut scan_record = load_scan_record(&scan_record_path).await;

        // 合并崩溃扫描留下的检查点，然后把它删掉。检查点自身也带 SCAN_VERSION：
        // 旧版本写的检查点不能并进当前记录——若基准记录恰好缺失/损坏，合并会让
        // 后续「版本不匹配 → 强制全量重扫」的门槛失效，旧算法的跳过判据被当作
        // 本版结果使用。丢弃只损失一次断点续扫进度（重扫这些文件），换来版本语义
        // 不被绕过。
        if try_exists(&checkpoint_path).await.unwrap_or(false) {
            let checkpoint = load_scan_record(&checkpoint_path).await;
            if checkpoint.is_version_mismatch() {
                warn!(
                    found = checkpoint.version,
                    expected = SCAN_VERSION,
                    "discarding scan record checkpoint from a different scan version"
                );
                let _ = tokio::fs::remove_file(&checkpoint_path).await;
            } else {
                let base_dirs: FxHashSet<Utf8PathBuf> = scan_record
                    .directories
                    .iter()
                    .map(|directory| fold_path(directory))
                    .collect();
                for directory in checkpoint.directories {
                    if !base_dirs.contains(&fold_path(&directory)) {
                        scan_record.directories.push(directory);
                    }
                }
                let added = checkpoint.records.len();
                scan_record.records.extend(checkpoint.records);
                if let Err(error) = tokio::fs::remove_file(&checkpoint_path).await {
                    warn!(
                        "Failed to delete scan record checkpoint after merging: {:?}",
                        error
                    );
                }
                info!(
                    "Merged scan record checkpoint ({} entries, {} total)",
                    added,
                    scan_record.records.len()
                );
            }
        }

        Self {
            pool,
            scan_settings,
            command_rx,
            cmd_tx,
            event_tx,
            scan_record_path,
            checkpoint_path,
            scan_record_slot: Some(scan_record),
            pending_start: None,
            initial_scan_requested: false,
            pending_rescan: None,
            // 在首次扫描时启动监视器——那次扫描已覆盖更早的变化
            watcher: WatcherState::default(),
        }
    }

    async fn run(mut self) {
        loop {
            let Some((mode, mut scan_record)) = (NextScanContext {
                scan_settings: &mut self.scan_settings,
                command_rx: &mut self.command_rx,
                cmd_tx: &self.cmd_tx,
                scan_record_slot: &mut self.scan_record_slot,
                pending_start: &mut self.pending_start,
                initial_scan_requested: &mut self.initial_scan_requested,
                pending_rescan: &mut self.pending_rescan,
                watcher: &mut self.watcher,
            })
            .select()
            .await
            else {
                return;
            };

            info!(
                "Starting scan (mode: {:?}) with settings: {:?}",
                mode, self.scan_settings
            );
            let started_at = Instant::now();

            // 清理可能删行——封面收尾仍须清掉孤儿行
            let preparation = ScanPreparationContext {
                pool: &self.pool,
                scan_settings: &mut self.scan_settings,
                command_rx: &mut self.command_rx,
                cmd_tx: &self.cmd_tx,
                event_tx: &self.event_tx,
                pending_start: &mut self.pending_start,
                pending_rescan: &mut self.pending_rescan,
                watcher: &mut self.watcher,
            }
            .run(&mode, &mut scan_record)
            .await;

            let checkpoint_dirs = scan_record.directories.clone();
            let active_scan = ActiveScan::start(
                &self.pool,
                &self.scan_settings,
                &mode,
                scan_record,
                preparation.full_available_paths,
            )
            .await;

            let context = ScanExecutionContext {
                pool: &self.pool,
                scan_settings: &mut self.scan_settings,
                command_rx: &mut self.command_rx,
                cmd_tx: &self.cmd_tx,
                event_tx: &self.event_tx,
                pending_start: &mut self.pending_start,
                pending_rescan: &mut self.pending_rescan,
                watcher: &mut self.watcher,
                mode,
                tracks_deleted: preparation.tracks_deleted,
                checkpoint_dirs,
                checkpoint_path: &self.checkpoint_path,
                scan_record_path: &self.scan_record_path,
                started_at,
            };
            let result = ScanExecution::new(active_scan, context).await.run().await;

            let Some(scan_record) = result else {
                return;
            };
            self.scan_record_slot = Some(scan_record);
        }
    }
}

struct ScanPreparation {
    full_available_paths: Vec<Utf8PathBuf>,
    tracks_deleted: bool,
}

/// 在阻塞线程上检查根目录可用性，免得死掉的网络挂载占住 worker 线程池。
/// 注意口径：本调用在 `Scanner::run` 里被串行 await，等待期间 command_rx 里
/// 的 Stop 只能排队——Stop 是被延迟而非被保护；探针自身无超时，延迟上界由
/// OS 挂载超时决定（full.rs 的 `missing_paths` 同窗口）。
/// 返回 (available, missing)。
async fn split_available_roots(paths: &[Utf8PathBuf]) -> (Vec<Utf8PathBuf>, Vec<Utf8PathBuf>) {
    let paths = paths.to_vec();
    spawn_blocking(move || paths.into_iter().partition(|path| path.exists()))
        .await
        .expect("root availability probe panicked")
}

struct ScanPreparationContext<'a> {
    pool: &'a SqlitePool,
    scan_settings: &'a mut ScanSettings,
    command_rx: &'a mut Receiver<ScanCommand>,
    cmd_tx: &'a WeakSender<ScanCommand>,
    event_tx: &'a UnboundedSender<ScanEvent>,
    pending_start: &'a mut Option<bool>,
    pending_rescan: &'a mut Option<PendingRescan>,
    watcher: &'a mut WatcherState,
}

pub(super) enum ActiveCommandOutcome {
    Continue,
    Cancel,
    Shutdown,
}

pub(super) struct ActiveCommandContext<'a> {
    pub(super) scan_settings: &'a mut ScanSettings,
    pub(super) cmd_tx: &'a WeakSender<ScanCommand>,
    pub(super) pending_start: &'a mut Option<bool>,
    pub(super) pending_rescan: &'a mut Option<PendingRescan>,
    pub(super) watcher: &'a mut WatcherState,
}

impl ActiveCommandContext<'_> {
    pub(super) async fn handle(self, command: Option<ScanCommand>) -> ActiveCommandOutcome {
        match command {
            Some(ScanCommand::Stop) => ActiveCommandOutcome::Cancel,
            Some(ScanCommand::Scan) => {
                self.pending_start.get_or_insert(false);
                ActiveCommandOutcome::Continue
            }
            Some(ScanCommand::ForceScan) => {
                *self.pending_start = Some(true);
                ActiveCommandOutcome::Continue
            }
            Some(ScanCommand::RescanPaths {
                paths,
                respect_record,
                recursive,
            }) => {
                queue_pending_rescan(self.pending_rescan, paths, respect_record, recursive);
                ActiveCommandOutcome::Continue
            }
            Some(ScanCommand::UpdateSettings(settings)) => {
                *self.scan_settings = settings;
                if self.watcher.rearm(self.scan_settings, self.cmd_tx).await {
                    self.pending_start.get_or_insert(false);
                }
                self.watcher.set_retry(self.scan_settings.watch_for_changes);
                if !self.scan_settings.watch_for_changes {
                    self.watcher.stop_probe();
                }
                ActiveCommandOutcome::Continue
            }
            Some(ScanCommand::ResolveMissingFolders(_)) => ActiveCommandOutcome::Continue,
            None => ActiveCommandOutcome::Shutdown,
        }
    }
}

/// 开始发现之前，先对账库内容与扫描记录。
impl ScanPreparationContext<'_> {
    async fn run(self, mode: &ScanMode, scan_record: &mut ScanRecord) -> ScanPreparation {
        let Self {
            pool,
            scan_settings,
            command_rx,
            cmd_tx,
            event_tx,
            pending_start,
            pending_rescan,
            watcher,
        } = self;

        match mode {
            ScanMode::Full { is_force } => {
                let (available_paths, missing_paths) =
                    split_available_roots(&scan_settings.paths).await;

                let missing_action = if missing_paths.is_empty() {
                    MissingFolderPolicy::DeleteFromLibrary
                } else {
                    let action = resolve_missing_folder_action(
                        command_rx,
                        event_tx,
                        scan_settings,
                        missing_paths.clone(),
                        pending_start,
                        pending_rescan,
                    )
                    .await;
                    let (recovered, _) = watcher.refresh(scan_settings, cmd_tx).await;
                    if recovered {
                        pending_start.get_or_insert(false);
                    }
                    action
                };

                let excluded_missing_roots: &[_] =
                    if missing_action == MissingFolderPolicy::KeepInLibrary {
                        &missing_paths
                    } else {
                        &[]
                    };

                let cleanup_start = std::time::Instant::now();
                let _ = event_tx.send(ScanEvent::Cleaning);

                let records_before_cleanup = scan_record.records.len();
                let updated_playlists = if *is_force {
                    cleanup_stale_tracks_forced(
                        pool,
                        scan_record,
                        &scan_settings.paths,
                        excluded_missing_roots,
                    )
                    .await
                } else {
                    cleanup_stale_tracks(
                        pool,
                        scan_record,
                        &scan_settings.paths,
                        excluded_missing_roots,
                    )
                    .await
                };
                let tracks_deleted = scan_record.records.len() < records_before_cleanup;
                if !updated_playlists.is_empty() {
                    let _ = event_tx.send(ScanEvent::PlaylistsUpdated(
                        updated_playlists.into_iter().collect(),
                    ));
                }

                info!("Cleanup took {:?}", cleanup_start.elapsed());

                scan_record.directories = scan_settings.paths.clone();
                if *is_force {
                    scan_record.records.clear();
                }

                ScanPreparation {
                    full_available_paths: available_paths,
                    tracks_deleted,
                }
            }
            ScanMode::Targeted { paths, .. } => {
                // 定向重扫从不因为库根目录缺失而弹窗
                let missing_roots = split_available_roots(&scan_settings.paths).await.1;

                let records_before_cleanup = scan_record.records.len();
                let updated_playlists =
                    reconcile_rescan_paths(pool, scan_record, paths, &missing_roots).await;
                let tracks_deleted = scan_record.records.len() < records_before_cleanup;
                if !updated_playlists.is_empty() {
                    let _ = event_tx.send(ScanEvent::PlaylistsUpdated(
                        updated_playlists.into_iter().collect(),
                    ));
                }

                ScanPreparation {
                    full_available_paths: Vec::new(),
                    tracks_deleted,
                }
            }
        }
    }
}
