use camino::Utf8PathBuf;
use gpui::{App, Entity, Global};
use tokio::sync::mpsc::{Receiver, Sender, UnboundedReceiver, UnboundedSender};
use tracing::error;

use crate::playlist::{PlaylistEvent, PlaylistInfoTransfer};
use meliora_settings::scan::{MissingFolderPolicy, ScanSettings};

#[derive(Debug, PartialEq, Clone)]
pub enum ScanEvent {
    Cleaning,
    PlaylistsUpdated(Vec<i64>),
    WaitingForMissingFolderDecision { paths: Vec<Utf8PathBuf> },
    ScanProgress { current: u64, total: u64 },
    ScanCompleteWatching { changed: bool },
    ScanCompleteIdle { changed: bool },
    TargetedRescanComplete { changed: bool },
}

impl ScanEvent {
    /// 扫描完成且数据库（曲目、搬迁、删轨或封面链接）确实发生过写入时为 true；
    /// 零变更完成时下游缓存与整库刷新可直接跳过。
    pub fn is_complete_with_changes(&self) -> bool {
        matches!(
            self,
            ScanEvent::ScanCompleteWatching { changed: true }
                | ScanEvent::ScanCompleteIdle { changed: true }
                | ScanEvent::TargetedRescanComplete { changed: true }
        )
    }
}

#[derive(Debug, Clone)]
pub(super) enum ScanCommand {
    Start(ScanMode),
    ResolveMissingFolders(MissingFolderDecision),
    UpdateSettings(ScanSettings),
    Stop,
}

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum MissingFolderDecision {
    KeepInLibrary,
    DeleteFromLibrary,
}

#[derive(Debug, Clone)]
pub(super) enum ScanMode {
    /// 强制扫描忽略已有扫描记录。
    Full {
        is_force: bool,
    },
    Targeted(TargetedScan),
}

#[derive(Debug, Clone)]
pub(super) struct TargetedScan {
    pub(super) paths: Vec<Utf8PathBuf>,
    /// false 强制重读元数据，两种策略都保留纯大小写改名的搬迁判定。
    pub(super) respect_record: bool,
    pub(super) recursive: bool,
}

impl ScanMode {
    /// 强制全量扫描会把专辑从头重建。定向重扫不得清掉专辑封面。
    pub(super) fn force_albums(&self) -> bool {
        matches!(self, ScanMode::Full { is_force: true })
    }

    pub(super) fn completion_event(&self, watching: bool, changed: bool) -> ScanEvent {
        if watching {
            ScanEvent::ScanCompleteWatching { changed }
        } else if matches!(self, ScanMode::Targeted(_)) {
            ScanEvent::TargetedRescanComplete { changed }
        } else {
            ScanEvent::ScanCompleteIdle { changed }
        }
    }
}

/// 向扫描器发送命令。命令都是幂等请求，所以通道满时直接丢弃（记日志），
/// 而不是在发送时阻塞 UI 线程。
pub struct ScanInterface {
    cmd_tx: Sender<ScanCommand>,
}

impl ScanInterface {
    pub(super) fn new(cmd_tx: Sender<ScanCommand>) -> Self {
        ScanInterface { cmd_tx }
    }

    /// 发送一条命令；通道满或已关闭时只记日志而不报错。
    fn try_send(&self, command: ScanCommand, label: &str) {
        if let Err(err) = self.cmd_tx.try_send(command) {
            error!("could not send {label}: {err}");
        }
    }

    pub fn scan(&self) {
        self.try_send(
            ScanCommand::Start(ScanMode::Full { is_force: false }),
            "scan start command",
        );
    }

    pub fn force_scan(&self) {
        self.try_send(
            ScanCommand::Start(ScanMode::Full { is_force: true }),
            "force re-scan start command",
        );
    }

    /// record-blind 定向重扫（右键重扫 / watcher 封面批次）：强制重读元数据。
    /// 纯大小写改名仍会搬迁合并（rescan_discover 保证），不会给同一文件插出
    /// 新拼写行而留下双行。
    pub fn rescan_paths(&self, paths: Vec<Utf8PathBuf>) {
        if paths.is_empty() {
            return;
        }
        self.try_send(
            ScanCommand::Start(ScanMode::Targeted(TargetedScan {
                paths,
                respect_record: false,
                recursive: false,
            })),
            "rescan-paths command",
        );
    }

    pub fn stop(&self) {
        self.try_send(ScanCommand::Stop, "scan stop command");
    }

    pub fn update_settings(&self, settings: ScanSettings) {
        self.try_send(
            ScanCommand::UpdateSettings(settings),
            "scan settings update command",
        );
    }

    pub fn resolve_missing_folders(&self, decision: MissingFolderDecision) {
        self.try_send(
            ScanCommand::ResolveMissingFolders(decision),
            "missing folder resolution",
        );
    }

    /// 启动扫描事件桥。镜像出去的 UI 实体（`scan_state`、`playlist_tracker`）由 UI
    /// 调用方传入，因此本模块保持对 `crate::ui` 零 import；循环体本身没有变化。
    pub fn start_broadcast(
        &self,
        mut events_rx: UnboundedReceiver<ScanEvent>,
        scan_state: Entity<ScanEvent>,
        playlist_tracker: Entity<PlaylistInfoTransfer>,
        cx: &mut App,
    ) {
        cx.spawn(async move |cx| {
            while let Some(event) = events_rx.recv().await {
                if let ScanEvent::PlaylistsUpdated(playlist_ids) = event {
                    if !playlist_ids.is_empty() {
                        playlist_tracker.update(cx, |_, cx| {
                            for playlist_id in playlist_ids {
                                cx.emit(PlaylistEvent::PlaylistUpdated(playlist_id));
                            }
                        });
                    }
                    continue;
                }

                scan_state.update(cx, |m, cx| {
                    *m = event;
                    cx.notify()
                });
            }
        })
        .detach();
    }
}

impl Global for ScanInterface {}

/// 等待用户决定和扫描执行期间共用同一份请求队列。两类请求独立保留，
/// 强制全量不能降级，定向重扫中任一请求要求重读或递归就对整批生效。
#[derive(Default)]
pub(super) struct PendingScans {
    full: Option<bool>,
    targeted: Option<TargetedScan>,
}

impl PendingScans {
    pub(super) fn push(&mut self, mode: ScanMode) {
        match mode {
            ScanMode::Full { is_force } => {
                *self.full.get_or_insert(false) |= is_force;
            }
            ScanMode::Targeted(request) => {
                if request.paths.is_empty() {
                    return;
                }
                if let Some(merged) = &mut self.targeted {
                    merged.paths.extend(request.paths);
                    merged.respect_record &= request.respect_record;
                    merged.recursive |= request.recursive;
                } else {
                    self.targeted = Some(request);
                }
            }
        }
    }

    pub(super) fn take_next(&mut self) -> Option<ScanMode> {
        if let Some(is_force) = self.full.take() {
            return Some(ScanMode::Full { is_force });
        }
        self.targeted.take().map(ScanMode::Targeted)
    }
}

pub(super) async fn resolve_missing_folder_action(
    command_rx: &mut Receiver<ScanCommand>,
    event_tx: &UnboundedSender<ScanEvent>,
    scan_settings: &mut ScanSettings,
    missing_paths: Vec<Utf8PathBuf>,
    pending: &mut PendingScans,
) -> MissingFolderPolicy {
    match scan_settings.missing_folder_policy {
        MissingFolderPolicy::Ask => {}
        already_decided => return already_decided,
    }

    let _ = event_tx.send(ScanEvent::WaitingForMissingFolderDecision {
        paths: missing_paths,
    });

    loop {
        match command_rx.recv().await {
            Some(ScanCommand::ResolveMissingFolders(decision)) => {
                break match decision {
                    MissingFolderDecision::KeepInLibrary => MissingFolderPolicy::KeepInLibrary,
                    MissingFolderDecision::DeleteFromLibrary => {
                        MissingFolderPolicy::DeleteFromLibrary
                    }
                };
            }
            Some(ScanCommand::UpdateSettings(s)) => {
                *scan_settings = s;
                match scan_settings.missing_folder_policy {
                    MissingFolderPolicy::Ask => {}
                    decided => break decided,
                }
            }
            Some(ScanCommand::Stop) => break MissingFolderPolicy::KeepInLibrary,
            Some(ScanCommand::Start(mode)) => pending.push(mode),
            None => break MissingFolderPolicy::KeepInLibrary,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stopping_missing_folder_prompt_keeps_files_and_queued_scans() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(3);
        let (events, mut received) = tokio::sync::mpsc::unbounded_channel();
        let mut settings = ScanSettings {
            paths: Vec::new(),
            missing_folder_policy: MissingFolderPolicy::Ask,
            slow_disk_mode: false,
            watch_for_changes: false,
        };
        let mut pending = PendingScans::default();
        let missing = vec![Utf8PathBuf::from("offline")];
        tx.try_send(ScanCommand::Start(ScanMode::Full { is_force: true }))
            .unwrap();
        tx.try_send(ScanCommand::Start(ScanMode::Full { is_force: false }))
            .unwrap();
        tx.try_send(ScanCommand::Stop).unwrap();
        drop(tx);

        let action = resolve_missing_folder_action(
            &mut rx,
            &events,
            &mut settings,
            missing.clone(),
            &mut pending,
        )
        .await;
        assert_eq!(action, MissingFolderPolicy::KeepInLibrary);
        assert_eq!(
            received.try_recv().unwrap(),
            ScanEvent::WaitingForMissingFolderDecision { paths: missing }
        );
        assert!(matches!(
            pending.take_next(),
            Some(ScanMode::Full { is_force: true })
        ));
        assert!(pending.take_next().is_none());
    }

    #[test]
    fn pending_scans_keep_force_priority_and_targeted_work() {
        let mut pending = PendingScans::default();
        let targeted = |name: &str, respect_record, recursive| {
            ScanMode::Targeted(TargetedScan {
                paths: vec![Utf8PathBuf::from(name)],
                respect_record,
                recursive,
            })
        };
        pending.push(targeted("album", false, false));
        pending.push(ScanMode::Full { is_force: true });
        pending.push(ScanMode::Full { is_force: false });
        pending.push(targeted("folder", true, true));

        assert!(matches!(
            pending.take_next(),
            Some(ScanMode::Full { is_force: true })
        ));
        let Some(ScanMode::Targeted(TargetedScan {
            paths,
            respect_record,
            recursive,
        })) = pending.take_next()
        else {
            panic!("全量扫描后仍应处理定向请求");
        };
        assert_eq!(
            paths,
            [Utf8PathBuf::from("album"), Utf8PathBuf::from("folder")]
        );
        assert!(!respect_record);
        assert!(recursive);
        assert!(pending.take_next().is_none());

        // 空请求不能污染下一批的递归与时间戳策略。
        pending.push(ScanMode::Targeted(TargetedScan {
            paths: Vec::new(),
            respect_record: false,
            recursive: true,
        }));
        pending.push(targeted("next", true, false));
        assert!(matches!(
            pending.take_next(),
            Some(ScanMode::Targeted(TargetedScan {
                respect_record: true,
                recursive: false,
                ..
            }))
        ));
    }

    #[test]
    fn completion_event_reports_changes_accurately() {
        let full = ScanMode::Full { is_force: false };
        let targeted = ScanMode::Targeted(TargetedScan {
            paths: Vec::new(),
            respect_record: true,
            recursive: false,
        });

        assert!(
            !full
                .completion_event(false, false)
                .is_complete_with_changes()
        );
        assert!(
            !full
                .completion_event(true, false)
                .is_complete_with_changes()
        );
        assert!(
            !targeted
                .completion_event(false, false)
                .is_complete_with_changes()
        );

        assert!(
            full.completion_event(false, true)
                .is_complete_with_changes()
        );
        assert!(full.completion_event(true, true).is_complete_with_changes());
        assert!(
            targeted
                .completion_event(false, true)
                .is_complete_with_changes()
        );
        assert!(
            targeted
                .completion_event(true, true)
                .is_complete_with_changes()
        );

        assert!(!ScanEvent::Cleaning.is_complete_with_changes());
        assert!(
            !ScanEvent::ScanProgress {
                current: 1,
                total: 2
            }
            .is_complete_with_changes()
        );
    }
}
