//! 扫描器外壳：命令循环、扫描模式选择与两阶段准备（对账 → 发现）。
//!
//! 启动时合并崩溃检查点。每次扫描由 `Scanner::prepare` 先对账（根目录可用性、
//! 缺失文件夹策略、清理缺失/被移除的曲目），再交给
//! `ScanExecution` 做发现与写入。清理在发现之前，且非 force 扫描受批量删除熔断
//! 保护（`discover::MassDeleteGuard`）；`ScanMode::Full { is_force: true }` 是用户
//! 显式确认，绕过熔断并在清理后清空扫描记录。`SCAN_VERSION` 不匹配会强制一次全量
//! 重扫；旧版本检查点在合并前被丢弃。
//!
//! 监视器（`watch::WatcherState`）随设置重建，根目录不可用时按 10s 重试；恢复的根
//! 触发一次追赶全量扫描。所有命令都经同一条 `ScanCommand` 通道串行处理。
use std::{
    path::{Path, PathBuf},
    time::Instant,
};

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
    control::{PendingScans, ScanCommand, ScanEvent, ScanMode, resolve_missing_folder_action},
    discover::{
        full::{cleanup_stale_tracks, cleanup_stale_tracks_forced},
        targeted::reconcile_rescan_paths,
    },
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
    let directory = paths::data_dir();
    let scan_record_path = directory.join("scan_record.hsr");
    let checkpoint_path = directory.join("scan_record_checkpoint.hsr");
    let scan_record = load_record(&directory, &scan_record_path, &checkpoint_path).await;
    let scanner = Scanner {
        pool,
        scan_settings,
        command_rx,
        cmd_tx,
        event_tx,
        scan_record_path,
        checkpoint_path,
        pending: PendingScans::default(),
        initial_scan_requested: false,
        // 在首次扫描时启动监视器——那次扫描已覆盖更早的变化
        watcher: WatcherState::default(),
    };
    scanner.run(scan_record).await;
}

async fn load_record(
    directory: &Path,
    scan_record_path: &Path,
    checkpoint_path: &Path,
) -> ScanRecord {
    // 旧版 JSON 扫描记录已不再支持——存在就删掉
    if let Err(error) = tokio::fs::remove_file(directory.join("scan_record.json")).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        warn!("Could not delete legacy JSON scan record: {:?}", error);
    }
    let mut scan_record = load_scan_record(scan_record_path).await;

    // 合并崩溃扫描留下的检查点，然后把它删掉。检查点自身也带 SCAN_VERSION：
    // 旧版本写的检查点不能并进当前记录——若基准记录恰好缺失/损坏，合并会让
    // 后续「版本不匹配 → 强制全量重扫」的门槛失效，旧算法的跳过判据被当作
    // 本版结果使用。丢弃只损失一次断点续扫进度（重扫这些文件），换来版本语义
    // 不被绕过。
    if try_exists(checkpoint_path).await.unwrap_or(false) {
        let checkpoint = load_scan_record(checkpoint_path).await;
        if checkpoint.is_version_mismatch() {
            warn!(
                found = checkpoint.version,
                expected = SCAN_VERSION,
                "discarding scan record checkpoint from a different scan version"
            );
            let _ = tokio::fs::remove_file(checkpoint_path).await;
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
            if let Err(error) = tokio::fs::remove_file(checkpoint_path).await {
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

    scan_record
}

struct Scanner {
    pool: SqlitePool,
    scan_settings: ScanSettings,
    command_rx: Receiver<ScanCommand>,
    cmd_tx: WeakSender<ScanCommand>,
    event_tx: UnboundedSender<ScanEvent>,
    scan_record_path: PathBuf,
    checkpoint_path: PathBuf,
    pending: PendingScans,
    initial_scan_requested: bool,
    watcher: WatcherState,
}

impl Scanner {
    async fn next_mode(&mut self) -> Option<ScanMode> {
        if let Some(mode) = self.pending.take_next() {
            return Some(mode);
        }
        loop {
            let command = tokio::select! {
                command = self.command_rx.recv() => command,
                _ = self.watcher.retry_tick() => {
                    let (recovered, _) = self.watcher.refresh(&self.scan_settings, &self.cmd_tx).await;
                    if recovered {
                        return Some(ScanMode::Full { is_force: false });
                    }
                    continue;
                }
            };

            match command {
                Some(ScanCommand::Start(mode @ ScanMode::Full { .. })) => {
                    self.initial_scan_requested = true;
                    self.watcher.rearm(&self.scan_settings, &self.cmd_tx).await;
                    self.watcher.set_retry(self.scan_settings.watch_for_changes);
                    return Some(mode);
                }
                Some(ScanCommand::Start(ScanMode::Targeted(request))) => {
                    // 首次扫描之前的监视器事件由那次扫描一并覆盖。
                    if self.initial_scan_requested && !request.paths.is_empty() {
                        return Some(ScanMode::Targeted(request));
                    }
                }
                Some(ScanCommand::ResolveMissingFolders(_)) => {}
                Some(ScanCommand::UpdateSettings(settings)) => {
                    self.scan_settings = settings;
                    if self.initial_scan_requested
                        && self
                            .watcher
                            .apply_settings(&self.scan_settings, &self.cmd_tx)
                            .await
                    {
                        // 监视器刚激活，补上关闭期间漏掉的变化。
                        return Some(ScanMode::Full { is_force: false });
                    }
                }
                Some(ScanCommand::Stop) => continue,
                None => return None,
            }
        }
    }

    async fn run(mut self, mut scan_record: ScanRecord) {
        while let Some(mut mode) = self.next_mode().await {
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

            info!(
                "Starting scan (mode: {:?}) with settings: {:?}",
                mode, self.scan_settings
            );
            let started_at = Instant::now();

            // 清理可能删行——封面收尾仍须清掉孤儿行
            let preparation = self.prepare(&mode, &mut scan_record).await;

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
                pending: &mut self.pending,
                watcher: &mut self.watcher,
                mode,
                tracks_deleted: preparation.tracks_deleted,
                checkpoint_dirs,
                checkpoint_path: &self.checkpoint_path,
                scan_record_path: &self.scan_record_path,
                started_at,
            };
            let result = ScanExecution::new(active_scan, context).await.run().await;

            let Some(updated) = result else {
                return;
            };
            scan_record = updated;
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

impl Scanner {
    /// 开始发现之前，先对账库内容与扫描记录。
    async fn prepare(&mut self, mode: &ScanMode, scan_record: &mut ScanRecord) -> ScanPreparation {
        let Self {
            pool,
            scan_settings,
            command_rx,
            event_tx,
            pending,
            ..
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
                        pending,
                    )
                    .await;
                    let (recovered, _) = self.watcher.refresh(scan_settings, &self.cmd_tx).await;
                    if recovered {
                        pending.push(ScanMode::Full { is_force: false });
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
            ScanMode::Targeted(request) => {
                // 定向重扫从不因为库根目录缺失而弹窗
                let missing_roots = split_available_roots(&scan_settings.paths).await.1;

                let records_before_cleanup = scan_record.records.len();
                let updated_playlists =
                    reconcile_rescan_paths(pool, scan_record, &request.paths, &missing_roots).await;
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
