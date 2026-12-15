//! 系统媒体控制器的事件协议与分发。各平台只实现本协议，GPUI 订阅由装配层管理。
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use async_trait::async_trait;
use meliora_core::media::metadata::Metadata;
use meliora_playback::events::{PlaybackState, RepeatState};

#[async_trait]
/// 把外部控制器（如系统媒体控制键）接到 Meliora 上。
///
/// 打开新文件时事件按此顺序发出：`new_file -> duration_changed
/// -> metadata_changed -> album_art_changed`；其中 `metadata_changed` 与
/// `album_art_changed` 仅在该曲目确实带有元数据 / 专辑封面时才发出。
/// 并非所有曲目都有元数据：仍应显示文件名，并允许控制播放。
///
/// 控制器由各平台模块的 `init` 关联函数创建，返回装箱的 [`PlaybackController`]。
///
/// 可同时挂载多个控制器；它们收到完全相同的事件与数据。并非每个
/// `PlaybackController` 都必须处理所有事件——不想处理某个事件时，
/// 直接实现该函数并返回 `Ok(())` 即可。
///
/// 本 trait 的所有实现都必须前置 `#[async_trait]`，来自 [`async_trait`] crate。
pub trait PlaybackController: Send {
    /// 表示当前文件的播放位置发生变化。
    async fn position_changed(&mut self, new_position: u64) -> anyhow::Result<()>;

    /// 表示当前文件的时长发生变化。每个文件只应发生一次。
    async fn duration_changed(&mut self, new_duration: u64) -> anyhow::Result<()>;

    /// 表示播放音量发生变化。
    async fn volume_changed(&mut self, new_volume: f64) -> anyhow::Result<()>;

    /// 本 controller 是否消费 `volume_changed`。Windows SMTC 与 macOS 实现
    /// 把它当 no-op，因此它们的 volume 观察者整体跳过；MPRIS（Linux）确实
    /// 消费这些事件。编译期折叠为常量，等价于各平台实现分别覆写，
    /// 但不需要触碰平台模块。
    fn handles_volume(&self) -> bool {
        cfg!(target_os = "linux")
    }

    /// 表示解码器给出了新的元数据。每首曲目可能出现多次。
    async fn metadata_changed(&mut self, metadata: &Metadata) -> anyhow::Result<()>;

    /// 表示解码器给出了新的专辑封面。每首曲目可能出现多次。
    async fn album_art_changed(&mut self, album_art: &[u8]) -> anyhow::Result<()>;

    /// 表示单曲循环状态发生变化。
    async fn repeat_state_changed(&mut self, repeat_state: RepeatState) -> anyhow::Result<()>;

    /// 表示播放状态发生变化。当传入状态为 [`PlaybackState::Stopped`] 时，
    /// 队列中没有任何待播放文件。
    async fn playback_state_changed(&mut self, playback_state: PlaybackState)
    -> anyhow::Result<()>;

    /// 表示随机播放状态发生变化。
    async fn shuffle_state_changed(&mut self, shuffling: bool) -> anyhow::Result<()>;

    /// 表示开始播放新文件。收到该事件时，元数据、时长、位置和专辑封面都应
    /// 重置为默认/空值。
    async fn new_file(&mut self, path: &Path) -> anyhow::Result<()>;
}

#[derive(derive_more::Debug)]
pub(super) enum PbcEvent {
    MetadataChanged(#[debug(skip)] Box<Metadata>),
    AlbumArtChanged(#[debug(skip)] Arc<[u8]>),
    PositionChanged(u64),
    DurationChanged(u64),
    NewFile(PathBuf),
    VolumeChanged(f64),
    RepeatStateChanged(RepeatState),
    PlaybackStateChanged(PlaybackState),
    ShuffleStateChanged(bool),
}

impl PbcEvent {
    pub(super) async fn handle_event(
        &self,
        pbc: &mut dyn PlaybackController,
    ) -> anyhow::Result<()> {
        match self {
            Self::MetadataChanged(metadata) => pbc.metadata_changed(metadata).await,
            Self::AlbumArtChanged(art) => pbc.album_art_changed(art).await,
            Self::PositionChanged(pos) => pbc.position_changed(*pos).await,
            Self::DurationChanged(dur) => pbc.duration_changed(*dur).await,
            Self::NewFile(path) => pbc.new_file(path).await,
            Self::VolumeChanged(vol) => pbc.volume_changed(*vol).await,
            Self::RepeatStateChanged(state) => pbc.repeat_state_changed(*state).await,
            Self::PlaybackStateChanged(state) => pbc.playback_state_changed(*state).await,
            Self::ShuffleStateChanged(shuffle) => pbc.shuffle_state_changed(*shuffle).await,
        }
    }
}
