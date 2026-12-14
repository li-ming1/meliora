//! MPRIS（Linux 桌面媒体控制）控制器：把播放镜像（曲目/播放态/进度）发布到 D-Bus，
//! 并把外部 Play/Pause/Next/Seek 命令回送为动作。
//!
//! 只在 Linux 构建编译（`src/controllers/mod.rs` 门控）；所有状态都从 `Models` 镜像读，不直接
//! 访问播放线程——控制器不能成为第二条状态源。新增属性/方法时同步补 D-Bus 接口描述与回送动作，
//! 两边不对称会让桌面环境控制栏卡在旧状态。
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use async_trait::async_trait;
use base64::{Engine, prelude::BASE64_STANDARD};
use mpris_server::{
    LoopStatus, PlaybackRate, PlaybackStatus, PlayerInterface, Property, RootInterface, Server,
    Signal, Time, Volume,
};
use raw_window_handle::RawWindowHandle;
use tokio::sync::{RwLock, mpsc::UnboundedSender};
use zbus::fdo;

use crate::controllers::PlaybackController;
use meliora_core::media::metadata::Metadata;
use meliora_playback::{
    events::{PlaybackCommand, RepeatState},
    thread::PlaybackState,
};

pub struct MprisControllerData {
    last_mdata: Option<Metadata>,
    last_file: Option<PathBuf>,
    last_album_art: Option<String>,
    last_playback_state: Option<PlaybackState>,
    last_repeat_state: Option<RepeatState>,
    last_position: Option<u64>,
    last_duration: Option<u64>,
    last_volume: Option<f64>,
    last_shuffle: bool,
}

pub struct MprisControllerServer {
    cmd_tx: UnboundedSender<PlaybackCommand>,
    data: Arc<RwLock<MprisControllerData>>,
}

impl MprisControllerServer {
    /// 播放器当前是否能接受传输命令：已载入文件且播放未停止。`CanPlay`、`CanPause`
    /// 和 `CanSeek` 报告的都是同一个谓词。
    async fn can_control_playback_int(&self) -> fdo::Result<bool> {
        let data = self.data.read().await;
        Ok(data.last_playback_state != Some(PlaybackState::Stopped) && data.last_file.is_some())
    }

    async fn can_play_int(&self) -> fdo::Result<bool> {
        self.can_control_playback_int().await
    }

    async fn can_pause_int(&self) -> fdo::Result<bool> {
        self.can_control_playback_int().await
    }

    async fn can_seek_int(&self) -> fdo::Result<bool> {
        self.can_control_playback_int().await
    }

    async fn metadata_int(&self) -> fdo::Result<mpris_server::Metadata> {
        let data = self.data.read().await;

        if let Some(metadata) = &data.last_mdata {
            let mut mpris_data = mpris_server::Metadata::new();

            mpris_data.set_title(metadata.name.clone());
            mpris_data.set_album(metadata.album.clone());
            mpris_data.set_artist(metadata.artist.clone().map(|v| [v]));
            mpris_data.set_album_artist(metadata.album_artist.clone().map(|v| [v]));
            mpris_data.set_genre(metadata.genre.clone().map(|v| [v]));
            // 与入库守卫同口径：超 i32 的编号回绕成负数，不该经 MPRIS 暴露。
            mpris_data.set_audio_bpm(metadata.bpm.and_then(|v| i32::try_from(v).ok()));
            mpris_data.set_track_number(metadata.track_current.and_then(|v| i32::try_from(v).ok()));
            mpris_data.set_disc_number(metadata.disc_current.and_then(|v| i32::try_from(v).ok()));
            mpris_data.set_length(data.last_duration.map(|v| Time::from_secs(v as i64)));
            mpris_data.set_art_url(data.last_album_art.clone());
            mpris_data.set_lyrics(metadata.lyrics.clone());

            Ok(mpris_data)
        } else {
            Ok(mpris_server::Metadata::new())
        }
    }

    async fn playback_status_int(&self) -> fdo::Result<PlaybackStatus> {
        let data = self.data.read().await;
        Ok(match data.last_playback_state {
            Some(PlaybackState::Playing) => PlaybackStatus::Playing,
            Some(PlaybackState::Paused) => PlaybackStatus::Paused,
            Some(PlaybackState::Stopped) | None => PlaybackStatus::Stopped,
        })
    }

    async fn position_int(&self) -> fdo::Result<Time> {
        let data = self.data.read().await;
        Ok(data
            .last_position
            .map(|v| Time::from_secs(v as i64))
            .unwrap_or_default())
    }

    async fn shuffle_int(&self) -> fdo::Result<bool> {
        let data = self.data.read().await;
        Ok(data.last_shuffle)
    }

    async fn volume_int(&self) -> fdo::Result<Volume> {
        let data = self.data.read().await;
        Ok(data.last_volume.unwrap_or(1_f64))
    }

    async fn loop_status_int(&self) -> fdo::Result<LoopStatus> {
        let data = self.data.read().await;
        Ok(match data.last_repeat_state {
            Some(RepeatState::Repeating) => LoopStatus::Playlist,
            Some(RepeatState::RepeatingOne) => LoopStatus::Track,
            _ => LoopStatus::None,
        })
    }
}

impl RootInterface for MprisControllerServer {
    async fn raise(&self) -> fdo::Result<()> {
        // 刻意不支持：can_raise() 报 false
        Ok(())
    }

    async fn quit(&self) -> fdo::Result<()> {
        // 刻意不支持：can_quit() 报 false
        Ok(())
    }

    async fn can_quit(&self) -> fdo::Result<bool> {
        Ok(false)
    }

    async fn can_raise(&self) -> fdo::Result<bool> {
        Ok(false)
    }

    async fn fullscreen(&self) -> fdo::Result<bool> {
        Ok(false)
    }

    async fn set_fullscreen(&self, _: bool) -> zbus::Result<()> {
        Ok(())
    }

    async fn can_set_fullscreen(&self) -> fdo::Result<bool> {
        Ok(false)
    }

    async fn has_track_list(&self) -> fdo::Result<bool> {
        // Meliora 没有 MPRIS 的播放列表概念；客户端退回普通控制方法，规范对我们的
        // 要求也就止于此。
        Ok(false)
    }

    async fn desktop_entry(&self) -> fdo::Result<String> {
        Ok("org.li-ming1.meliora".to_string())
    }

    async fn identity(&self) -> fdo::Result<String> {
        Ok("Meliora".to_string())
    }

    async fn supported_mime_types(&self) -> fdo::Result<Vec<String>> {
        // 解码器来自 symphonia（外加 libopus/fdk-aac 适配层）；给客户端报我们确实
        // 打得开的常见容器类型。
        Ok([
            "audio/mpeg",
            "audio/flac",
            "audio/ogg",
            "audio/opus",
            "audio/mp4",
            "audio/x-m4a",
            "audio/aiff",
            "audio/wav",
            "audio/x-wav",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect())
    }

    async fn supported_uri_schemes(&self) -> fdo::Result<Vec<String>> {
        // 我们根本不能从 URI 开播（`open_uri` 返回 NotSupported），报空列表才能
        // 让客户端把 OpenUri 控件禁掉；报 `file/http/https` 是把客户端引到一个
        // 总会失败的路径。
        Ok(Vec::new())
    }
}

impl PlayerInterface for MprisControllerServer {
    async fn next(&self) -> fdo::Result<()> {
        let _ = self.cmd_tx.send(PlaybackCommand::Next);
        Ok(())
    }

    async fn can_go_next(&self) -> fdo::Result<bool> {
        self.can_control_playback_int().await
    }

    async fn previous(&self) -> fdo::Result<()> {
        let _ = self.cmd_tx.send(PlaybackCommand::Previous);
        Ok(())
    }

    async fn can_go_previous(&self) -> fdo::Result<bool> {
        self.can_control_playback_int().await
    }

    async fn play_pause(&self) -> fdo::Result<()> {
        let _ = self.cmd_tx.send(PlaybackCommand::TogglePlayPause);
        Ok(())
    }

    async fn play(&self) -> fdo::Result<()> {
        let _ = self.cmd_tx.send(PlaybackCommand::Play);
        Ok(())
    }

    async fn can_play(&self) -> fdo::Result<bool> {
        self.can_play_int().await
    }

    async fn pause(&self) -> fdo::Result<()> {
        let _ = self.cmd_tx.send(PlaybackCommand::Pause);
        Ok(())
    }

    async fn can_pause(&self) -> fdo::Result<bool> {
        self.can_pause_int().await
    }

    async fn seek(&self, offset: Time) -> fdo::Result<()> {
        let data = self.data.read().await;

        if let Some(position) = data.last_position {
            let offset = offset.as_secs();
            let _ = self.cmd_tx.send(PlaybackCommand::Seek(
                position.saturating_add_signed(offset) as f64,
            ));
        }

        Ok(())
    }

    async fn can_seek(&self) -> fdo::Result<bool> {
        self.can_seek_int().await
    }

    async fn loop_status(&self) -> fdo::Result<LoopStatus> {
        self.loop_status_int().await
    }

    async fn set_loop_status(&self, loop_status: LoopStatus) -> zbus::Result<()> {
        let _ = self
            .cmd_tx
            .send(PlaybackCommand::SetRepeat(match loop_status {
                LoopStatus::None => RepeatState::NotRepeating,
                LoopStatus::Track => RepeatState::RepeatingOne,
                LoopStatus::Playlist => RepeatState::Repeating,
            }));
        Ok(())
    }

    async fn set_position(
        &self,
        _track_id: mpris_server::TrackId, // 单曲目位置；id 无关紧要
        position: Time,
    ) -> fdo::Result<()> {
        let position = position.as_secs();
        let _ = self.cmd_tx.send(PlaybackCommand::Seek(position as f64));

        Ok(())
    }

    async fn set_rate(&self, _rate: PlaybackRate) -> zbus::Result<()> {
        // `rate()`/`minimum_rate`/`maximum_rate` 恒为 1.0：回 OK 等于逼客户端用
        // 一个永远不被尊重的速率，回 NotSupported 才会让它禁用对应控件。
        Err(zbus::fdo::Error::NotSupported("playback rate is fixed at 1.0".into()).into())
    }

    async fn can_control(&self) -> fdo::Result<bool> {
        Ok(true)
    }

    async fn metadata(&self) -> fdo::Result<mpris_server::Metadata> {
        self.metadata_int().await
    }

    async fn open_uri(&self, _uri: String) -> fdo::Result<()> {
        // 刻意不支持；客户端经自己的界面播放——但要如实回错，而不是回 OK 让
        // 调用方以为已经在播。
        Err(fdo::Error::NotSupported("open_uri is not supported".into()))
    }

    async fn playback_status(&self) -> fdo::Result<PlaybackStatus> {
        self.playback_status_int().await
    }

    async fn position(&self) -> fdo::Result<Time> {
        self.position_int().await
    }

    async fn rate(&self) -> fdo::Result<PlaybackRate> {
        Ok(1_f64)
    }

    async fn set_shuffle(&self, shuffle: bool) -> zbus::Result<()> {
        let _ = self.cmd_tx.send(PlaybackCommand::SetShuffle(shuffle));

        Ok(())
    }

    async fn shuffle(&self) -> fdo::Result<bool> {
        self.shuffle_int().await
    }

    async fn set_volume(&self, volume: Volume) -> zbus::Result<()> {
        // 只钳上界会把负音量原样下发，引擎反正照样回广播，镜像里就留住了负值。
        let _ = self
            .cmd_tx
            .send(PlaybackCommand::SetVolume(volume.clamp(0.0, 1.0)));
        Ok(())
    }

    async fn volume(&self) -> fdo::Result<Volume> {
        self.volume_int().await
    }

    async fn stop(&self) -> fdo::Result<()> {
        let _ = self.cmd_tx.send(PlaybackCommand::Stop);
        Ok(())
    }

    async fn maximum_rate(&self) -> fdo::Result<PlaybackRate> {
        // NB: 如果我们以后支持倍速播放，这里也要跟着改
        Ok(1.0_f64)
    }

    async fn minimum_rate(&self) -> fdo::Result<PlaybackRate> {
        Ok(1.0_f64)
    }
}

pub struct MprisController {
    data: Arc<RwLock<MprisControllerData>>,
    server: Server<MprisControllerServer>,
}

impl MprisController {
    pub fn init(
        cmd_tx: UnboundedSender<PlaybackCommand>,
        _handle: Option<RawWindowHandle>,
    ) -> anyhow::Result<Box<dyn PlaybackController>> {
        let data = Arc::new(RwLock::new(MprisControllerData {
            last_mdata: None,
            last_file: None,
            last_album_art: None,
            last_playback_state: None,
            last_repeat_state: None,
            last_position: None,
            last_duration: None,
            last_volume: None,
            last_shuffle: false,
        }));

        let server = MprisControllerServer {
            cmd_tx,
            data: data.clone(),
        };

        let server = meliora_core::RUNTIME.block_on(Server::new("org.li-ming1.meliora", server))?;

        Ok(Box::new(MprisController { data, server }))
    }

    /// 重广播一次 `Metadata` 属性，让客户端回来读。三个"改了缓存就要通知"的方法
    /// （时长 / 元数据 / 专辑图）共用这条尾巴。调用方必须先释放 `data` 写锁——
    /// `metadata_int()` 要读同一份数据。
    async fn broadcast_metadata(&self) -> anyhow::Result<()> {
        self.server
            .properties_changed([Property::Metadata(
                self.server.imp().metadata_int().await.unwrap(),
            )])
            .await?;
        Ok(())
    }
}

#[async_trait]
impl PlaybackController for MprisController {
    async fn position_changed(&mut self, new_position: u64) -> anyhow::Result<()> {
        let mut data = self.data.write().await;
        let original_position = data.last_position;

        data.last_position = Some(new_position);
        drop(data);

        if let Some(original_position) = original_position {
            let position_diff = new_position as i64 - original_position as i64;
            // 正常播放期间位置 tick 每秒到一次；负载下丢一个 tick 会出现 +2s，
            // 那不是跳转。只有正向超过一个漏 tick 或任何倒退才发 Seeked。
            if !(1..=2).contains(&position_diff) {
                self.server
                    .emit(Signal::Seeked {
                        position: Time::from_secs(new_position as i64),
                    })
                    .await?;
            }
        }

        Ok(())
    }

    async fn duration_changed(&mut self, new_duration: u64) -> anyhow::Result<()> {
        let mut data = self.data.write().await;
        data.last_duration = Some(new_duration);
        drop(data);

        self.broadcast_metadata().await?;

        Ok(())
    }

    async fn volume_changed(&mut self, new_volume: f64) -> anyhow::Result<()> {
        let mut data = self.data.write().await;
        data.last_volume = Some(new_volume);
        // 写锁不得跨 await：`properties_changed` 卡住（客户端不读 socket）时，
        // 所有走 `data.read()` 的属性 getter 会随之挂起，客户端看到播放器无响应。
        drop(data);

        self.server
            .properties_changed([Property::Volume(new_volume)])
            .await?;

        Ok(())
    }

    async fn metadata_changed(&mut self, metadata: &Metadata) -> anyhow::Result<()> {
        let mut data = self.data.write().await;
        data.last_mdata = Some(metadata.clone());
        drop(data);

        self.broadcast_metadata().await?;

        Ok(())
    }

    async fn album_art_changed(&mut self, album_art: &[u8]) -> anyhow::Result<()> {
        let mut data = self.data.write().await;

        let b64 = BASE64_STANDARD.encode(album_art);
        // 封面可能是 PNG/WebP/BMP，不只是 JPEG；客户端按 MIME 解码。
        let mime = match image::guess_format(album_art) {
            Ok(image::ImageFormat::Png) => "image/png",
            Ok(image::ImageFormat::WebP) => "image/webp",
            Ok(image::ImageFormat::Bmp) => "image/bmp",
            _ => "image/jpeg",
        };
        let url = format!("data:{mime};base64,{b64}");

        data.last_album_art = Some(url);
        drop(data);

        self.broadcast_metadata().await?;

        Ok(())
    }

    async fn repeat_state_changed(&mut self, repeat_state: RepeatState) -> anyhow::Result<()> {
        let mut data = self.data.write().await;
        data.last_repeat_state = Some(repeat_state);
        drop(data);

        self.server
            .properties_changed([Property::LoopStatus(
                self.server.imp().loop_status_int().await.unwrap(),
            )])
            .await?;

        Ok(())
    }

    async fn playback_state_changed(
        &mut self,
        playback_state: PlaybackState,
    ) -> anyhow::Result<()> {
        let mut data = self.data.write().await;
        data.last_playback_state = Some(playback_state);
        drop(data);

        self.server
            .properties_changed([
                Property::PlaybackStatus(self.server.imp().playback_status_int().await.unwrap()),
                Property::CanPause(self.server.imp().can_pause_int().await.unwrap()),
                Property::CanPlay(self.server.imp().can_play_int().await.unwrap()),
                Property::CanSeek(self.server.imp().can_seek_int().await.unwrap()),
            ])
            .await?;

        Ok(())
    }

    async fn shuffle_state_changed(&mut self, shuffling: bool) -> anyhow::Result<()> {
        let mut data = self.data.write().await;
        data.last_shuffle = shuffling;
        drop(data);

        self.server
            .properties_changed([Property::Shuffle(shuffling)])
            .await?;

        Ok(())
    }

    async fn new_file(&mut self, path: &Path) -> anyhow::Result<()> {
        let mut data = self.data.write().await;
        data.last_file = Some(path.to_path_buf());
        data.last_position = None;
        data.last_duration = None;
        data.last_mdata = None;
        data.last_album_art = None;
        drop(data);

        self.server
            .properties_changed([
                Property::PlaybackStatus(self.server.imp().playback_status_int().await.unwrap()),
                Property::CanPause(self.server.imp().can_pause_int().await.unwrap()),
                Property::CanPlay(self.server.imp().can_play_int().await.unwrap()),
                Property::CanSeek(self.server.imp().can_seek_int().await.unwrap()),
                Property::Metadata(self.server.imp().metadata_int().await.unwrap()),
            ])
            .await?;

        Ok(())
    }
}
