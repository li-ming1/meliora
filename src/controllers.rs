#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "linux")]
mod mpris;
mod protocol;
#[cfg(target_os = "windows")]
mod windows;

use std::sync::{Arc, Weak};

use gpui::{App, Entity, Global, Window};
use raw_window_handle::HasWindowHandle;
use tokio::sync::mpsc::Sender;
use tracing::{Instrument as _, debug, debug_span, error, info, trace_span, warn};

use self::protocol::{PbcEvent, PlaybackController};
use crate::ui::models::{ImageEvent, Models, PlaybackInfo};
use meliora_playback::interface::PlaybackInterface;

pub struct PbcHandle {
    /// 下方观察者写入播放控制器事件的发送端。
    event_tx: Sender<PbcEvent>,
    /// 上次交给播放控制器的封面之 `Arc` 身份。播放线程对同一专辑的每首曲目
    /// 都会重新发出同一内嵌封面；没有这个判断，后台整段会话里每次发出都会
    /// 重建一次 WinRT 缩略图（MB 级瞬时分配）。
    last_art: Option<Weak<[u8]>>,
    /// 上次发给控制器的位置（秒）。窗口聚焦时位置事件以 30 Hz 触发，但该值
    /// 每秒才变一次；逐个转发会让 Windows 控制器每个事件白做两次 WinRT 调用。
    last_position_secs: u64,
    /// 初始化时向 controller 查询一次的 volume 消费能力（见
    /// `PlaybackController::handles_volume`）；false 时 volume 实体不注册
    /// 观察者。
    handles_volume: bool,
}

impl Global for PbcHandle {}

/// 播放控制器事件队列的容量。要大到能吸收一阵连续切歌事件，又要小到让消费方
/// 停滞时（WinRT 调用偶尔会卡在 shell 上）堆不出封面体积的载荷：
/// `AlbumArtChanged` 携带完整内嵌封面，64 个槽位可能钉住约 64 张封面
/// （高解析度下单张 MB 级）的陈旧事件，而 16 仍能吸收多曲连跳（每曲约 5 个
/// 事件）。队列满时 `send_pbc_event` 的 `try_send` 语义 shed 掉最新事件，
/// 反正下一首曲目就会刷新 SMTC 状态。
const PBC_CHANNEL_CAP: usize = 16;

/// 发送一个播放控制器事件；消费方落后时 shed 负载。丢弃最新事件对每个变体都
/// 安全：SMTC 状态反正会被下一首曲目刷新，而 shell 卡住只是让更新稍晚一点。
fn send_pbc_event(tx: &Sender<PbcEvent>, event: PbcEvent) {
    use tokio::sync::mpsc::error::TrySendError;
    match tx.try_send(event) {
        Ok(()) => {}
        Err(TrySendError::Full(event)) => {
            debug!(?event, "pbc queue full; dropping event");
        }
        Err(TrySendError::Closed(event)) => {
            error!(?event, "pbc channel closed; event dropped");
        }
    }
}

/// 观察 `entity`，把每次通知都转成 `make_event` 构造的事件发给播放控制器。
fn forward_pbc_events<T: 'static>(
    cx: &mut App,
    entity: &Entity<T>,
    make_event: impl Fn(&T) -> PbcEvent + 'static,
) {
    cx.observe(entity, move |e, cx| {
        let event = make_event(e.read(cx));
        let handle = cx.global::<PbcHandle>();
        send_pbc_event(&handle.event_tx, event);
    })
    .detach();
}

pub fn register_pbc_event_handlers(cx: &mut App) {
    let handles_volume = cx.global::<PbcHandle>().handles_volume;
    let models = cx.global::<Models>();
    let metadata = models.metadata.clone();
    let albumart = models.albumart.clone();

    let playback_info = cx.global::<PlaybackInfo>();
    let position = playback_info.position.clone();
    let duration = playback_info.duration.clone();
    let track = playback_info.current_track.clone();
    let volume = playback_info.volume.clone();
    let repeat = playback_info.repeating.clone();
    let state = playback_info.playback_state.clone();
    let shuffle = playback_info.shuffling.clone();

    cx.observe(&track, |e, cx| {
        if let Some(track) = e.read(cx) {
            let path = track.get_path().clone();
            let handle = cx.global_mut::<PbcHandle>();
            // new_file 会清掉 SMTC 缩略图，所以下一次封面事件必须重发，
            // 哪怕内容与之前发出的完全相同。
            handle.last_art = None;
            send_pbc_event(&handle.event_tx, PbcEvent::NewFile(path));
        }
    })
    .detach();

    forward_pbc_events(cx, &metadata, |meta| {
        PbcEvent::MetadataChanged(Box::new(meta.clone()))
    });
    forward_pbc_events(cx, &duration, |dur| PbcEvent::DurationChanged(*dur / 1_000));
    // 不消费 volume 的 controller（Windows SMTC / macOS）连观察者都不注册，
    // 省去向 PBC 队列推送注定为 no-op 的事件。
    if handles_volume {
        forward_pbc_events(cx, &volume, |vol| PbcEvent::VolumeChanged(*vol));
    }
    forward_pbc_events(cx, &repeat, |repeat| PbcEvent::RepeatStateChanged(*repeat));
    forward_pbc_events(cx, &state, |state| PbcEvent::PlaybackStateChanged(*state));
    forward_pbc_events(cx, &shuffle, |shuffle| {
        PbcEvent::ShuffleStateChanged(*shuffle)
    });

    cx.subscribe(&albumart, |_, ImageEvent(img), cx| {
        let handle = cx.global_mut::<PbcHandle>();
        // 相同封面去重：重复发出时重建 SMTC 缩略图，在长时间后台会话里纯属空转。
        let already_sent = handle
            .last_art
            .as_ref()
            .and_then(|last| last.upgrade())
            .is_some_and(|current| Arc::ptr_eq(&current, img));
        if already_sent {
            return;
        }
        handle.last_art = Some(Arc::downgrade(img));
        send_pbc_event(&handle.event_tx, PbcEvent::AlbumArtChanged(img.clone()));
    })
    .detach();

    cx.observe(&position, |e, cx| {
        let &pos = e.read(cx);
        let secs = pos / 1_000;
        // 位置广播每 33-250 ms 到达一次，但秒值每秒才变。跳过这成百上千次重复
        // 转发，SMTC 时间线就不会以 4-30 Hz 反复重建。先用只读
        // global() 比较再取可变借用：global_mut 每次调用都入队一个
        // NotifyGlobalObservers effect（本仓未注册任何 global 观察者），
        // 30Hz 下去重通过也推空 effect。
        let handle = cx.global::<PbcHandle>();
        if handle.last_position_secs == secs {
            return;
        }
        let handle = cx.global_mut::<PbcHandle>();
        handle.last_position_secs = secs;
        send_pbc_event(&handle.event_tx, PbcEvent::PositionChanged(secs));
    })
    .detach();
}

pub fn init_pbc_task(cx: &mut App, window: &Window) {
    let mut controller: Option<Box<dyn PlaybackController>> = None;

    let cmd_tx = cx.global::<PlaybackInterface>().get_sender();

    let rwh = if cfg!(target_os = "linux") {
        // X11 窗口调用它会 panic（unimplemented），而这里用不到
        None
    } else {
        HasWindowHandle::window_handle(window)
            .ok()
            .map(|v| v.as_raw())
    };

    #[cfg(target_os = "macos")]
    {
        match macos::MacMediaPlayerController::init(cmd_tx, rwh) {
            Ok(macos_pc) => controller = Some(macos_pc),
            Err(_) => {
                error!("Failed to initialize MacMediaPlayerController!");
                warn!("Desktop integration will be unavailable.");
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        match mpris::MprisController::init(cmd_tx, rwh) {
            Ok(mpris_pc) => controller = Some(mpris_pc),
            Err(_) => {
                error!("Failed to initialize MprisController!");
                warn!("Desktop integration will be unavailable.");
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        match windows::WindowsController::init(cmd_tx, rwh) {
            Ok(windows_pc) => controller = Some(windows_pc),
            Err(_) => {
                error!("Failed to initialize WindowsController!");
                warn!("Desktop integration will be unavailable.");
            }
        }
    }

    let (pbc_tx, mut pbc_rx) = tokio::sync::mpsc::channel::<PbcEvent>(PBC_CHANNEL_CAP);
    // controller 随后 move 进消费任务，能力查询必须在其 move 之前完成。
    let handles_volume = controller
        .as_ref()
        .map(|c| c.handles_volume())
        .unwrap_or(true);
    // 消费循环的执行位置按平台分（audit-2026-10-22 P2-3）：
    //
    // Windows 的循环体内是 WinRT 调用（SetPosition / SetThumbnail /
    // UpdateTimelineProperties…），走 shell RPC，偶尔会卡住——tray/windows.rs
    // 里记录过一次 Shell_NotifyIconW 阻塞 7.06s。卡在 RUNTIME 的 2 个 async
    // worker 上就等于吃掉 50% 的异步容量，而 UI 线程的
    // `LibraryAccess::blocking_query` 等的正是这个 runtime，于是"壳一卡，
    // 行预取跟着卡"。阻塞线程池本来就是为"可能卡住的调用"准备的，SMTC 又是
    // 单消费者，常驻一个阻塞线程没有并发代价。
    //
    // macOS 的控制器是纯同步 API（0 处 await）；Linux 的 MPRIS 是真正 await
    // D-Bus 的 zbus 调用，与 shell RPC 无关，两者都留在 async 循环上。
    #[cfg(windows)]
    meliora_core::RUNTIME.spawn_blocking(move || {
        let span = debug_span!("pbc_task");

        while let Some(event) = pbc_rx.blocking_recv() {
            let span = trace_span!(parent: &span, "handle_all", ?event);
            // 各平台的 handler 都是 async fn；Windows 只有 StoreAsync 一处真
            // 异步（WinRT 完成回调在线程池上，不需要 tokio reactor），所以
            // block_on 足够。将来若有平台引入真正的 await，block_on 也只会
            // 停住这个阻塞线程，不会传染给别人。
            if let Some(pbc) = controller.as_mut()
                && let Err(err) =
                    futures::executor::block_on(event.handle_event(pbc.as_mut()).instrument(span))
            {
                error!(?err, "playback controller: {err}");
            }
        }

        info!("channel closed, ending task");
    });

    #[cfg(not(windows))]
    meliora_core::RUNTIME.spawn(async move {
        let span = debug_span!("pbc_task");

        while let Some(event) = pbc_rx.recv().await {
            let span = trace_span!(parent: &span, "handle_all", ?event);
            if let Some(pbc) = controller.as_mut()
                && let Err(err) = event
                    .handle_event(pbc.as_mut())
                    .instrument(span.clone())
                    .await
            {
                error!(?err, "playback controller: {err}");
            }
        }

        info!("channel closed, ending task");
    });

    cx.set_global(PbcHandle {
        event_tx: pbc_tx,
        last_art: None,
        last_position_secs: 0,
        handles_volume,
    });
}
