//! cpal 后端（`DeviceProvider` / `Device` 实现）：枚举设备、开流、环形缓冲取数与欠载/错误上报。
//!
//! 时序常量定了实时路径的行为：`DEVICE_BUFFER_TARGET`（80ms）是设备缓冲、
//! `RING_BUFFER_TARGET`（250ms，= cpal 环形缓冲帧数）是生产者/消费者之间的中间缓冲、
//! `PRODUCER_STALL_REPORT_MS`（100ms）是生产者停顿告警阈值（接近 250ms 的停顿正是饿死实时
//! 回调的那种）；`pause_fade_wait` 按设备缓冲推导暂停淡出等待。改这些值必须同步重测切歌/
//! 暂停/欠载（80ms 设备缓冲是判读历史日志的签名）。错误文本先写进 `DeviceErrorMessage`
//! （`DEVICE_ERROR_MESSAGE_CAP` 截断），避免在回调里分配/格式化；欠载日志按
//! `UNDERRUN_LOG_INTERVAL` 限频；`DITHER_SEED` 是输出抖动种子。
use crate::sync::RecoveredMutex;
use crate::{
    devices::{
        errors::{
            CloseError, FindError, InfoError, OpenError, ResetError, StateError, SubmissionError,
        },
        format::{BufferSize, ChannelSpec, FormatInfo, SampleFormat},
        resample::SampleFrom,
        traits::{Device, DeviceProvider, OutputStream},
        util::{AtomicF64, DitherLsb, GAIN_RAMP_MS, GainRamp, Scale, soft_limit, tpdf},
    },
    media::pipeline::{
        ChannelConsumers, DEFAULT_BUFFER_FRAMES, RING_WRITE_DEADLINE, read_available,
        write_bounded_planar,
    },
};
use cpal::{
    Host, SizedSample,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use rtrb::{Producer, RingBuffer};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tracing::{info, warn};

macro_rules! make_unknown_error {
    ($from:ty, $to:ty) => {
        impl From<$from> for $to {
            fn from(value: $from) -> Self {
                <$to>::Unknown(value.to_string())
            }
        }
    };
}

/// 请求淡出到真正暂停流之间的等待窗，随生效设备缓冲周期推导。设备缓冲里可能
/// 刚灌满一整段全增益音频（Fixed 缓冲宿主上，下一次回调要等宿主把整段播完才会
/// 来），等窗必须 ≥「两个缓冲周期」+ 增益斜坡：第一个周期排空在途段，第二个
/// 周期给音频线程把环内数据拉到零增益，斜坡收尾后硬暂停切的是静音。等窗更短
/// 会在半途切断非静音音频（可闻咔哒）——2bf9a9592e 把缓冲目标 20→80 ms 时，
/// 旧的 50 ms 常量恰好打破这个不变量（R26 深审抓获；等窗内的额外静音不可感知，
/// 淡出在第一个周期末已完成）。
fn pause_fade_wait(device_buffer: Duration) -> Duration {
    device_buffer + device_buffer + Duration::from_secs_f64(GAIN_RAMP_MS / 1000.0)
}
/// 目标回调缓冲区大小。放宽至 80 ms（约 3500~3840 帧）以吸收 Windows DWM 窗口复合、
/// mimalloc 回收与高负荷系统调度带来的微秒级抖动，彻底消除实时音频回调欠载（underrun）。
/// 播放器在开流与暂停时自带平滑淡入淡出，80 ms 不会带来任何可感知的操作迟滞。
const DEVICE_BUFFER_TARGET: Duration = Duration::from_millis(80);
/// 内部环形缓冲目标。它必须大于设备缓冲区，解码器才能吸收调度抖动而不至于把流
/// 拖到欠载。100 ms 只要生产者停顿超过一个缓冲区就会欠载（开曲、在线流抓取、
/// 封面解码突发）；250 ms 能吸收这些而代价很小（约 1 MB）——seek/pause 路径经
/// `reset()` 重建流，所以这段余量里不会播出陈旧音频。
const RING_BUFFER_TARGET: Duration = Duration::from_millis(250);
/// 生产者停顿达到该时长即记录日志。设备环形缓冲是 250 ms，接近这个长度的停顿
/// 正是饿死实时回调的那个；量出它，远好过面对一行光秃秃的 `underran` 猜原因。
const PRODUCER_STALL_REPORT_MS: u64 = 100;

/// 实时错误回调写入的固定长度错误消息槽容量。后端消息过长会被截断。
const DEVICE_ERROR_MESSAGE_CAP: usize = 256;
/// 欠载日志行的最小间隔；同一窗口内的突发折叠成一条报告。
const UNDERRUN_LOG_INTERVAL: Duration = Duration::from_secs(1);
/// 逐样本 TPDF 抖动的非零 xorshift 种子（64 位黄金比例常数；任何非零值都行）。
const DITHER_SEED: u64 = 0x9E37_79B9_7F4A_7C15;

/// 最近一次 cpal 错误：由实时错误回调写入，由生产者读出（并打日志）。回调只
/// 拷贝字节——实时线程上不分配；文本在生产者侧重建。
struct DeviceErrorMessage {
    /// 错误类别，用于后端没附消息的情形（其 `Display` 是静态描述）。
    kind: cpal::ErrorKind,
    /// 后端附带消息的字节数。
    len: usize,
    bytes: [u8; DEVICE_ERROR_MESSAGE_CAP],
}

impl DeviceErrorMessage {
    fn record(err: &cpal::Error) -> Self {
        let mut slot = Self {
            kind: err.kind(),
            len: 0,
            bytes: [0; DEVICE_ERROR_MESSAGE_CAP],
        };
        if let Some(message) = err.message() {
            let n = message.len().min(slot.bytes.len());
            // 刻意按字节切片：按 str 切片会在截断点落在字符中间时 panic，而这段
            // 跑在实时回调线程上；生产侧用有损方式重建文本（`text`）
            slot.bytes[..n].copy_from_slice(&message.as_bytes()[..n]);
            slot.len = n;
        }
        slot
    }

    /// 在（非实时的）生产侧重建供人阅读的文本。
    fn text(&self) -> std::borrow::Cow<'_, str> {
        if self.len > 0 {
            String::from_utf8_lossy(&self.bytes[..self.len])
        } else {
            std::borrow::Cow::Owned(self.kind.to_string())
        }
    }
}

pub struct CpalProvider {
    host: Host,
}

impl Default for CpalProvider {
    fn default() -> Self {
        Self {
            host: cpal::default_host(),
        }
    }
}

impl DeviceProvider for CpalProvider {
    fn initialize(&mut self) {
        self.host = cpal::default_host();

        info!("Using cpal host {}", self.host.id().name());
    }

    fn get_default_device(&mut self) -> Result<Box<dyn Device>, FindError> {
        self.host
            .default_output_device()
            .ok_or(FindError::DeviceDoesNotExist)
            .map(|dev| Box::new(CpalDevice::from(dev)) as Box<dyn Device>)
    }
}

struct CpalDevice {
    device: cpal::Device,
}

impl From<cpal::Device> for CpalDevice {
    fn from(value: cpal::Device) -> Self {
        CpalDevice { device: value }
    }
}

impl TryFrom<cpal::SampleFormat> for SampleFormat {
    type Error = InfoError;

    fn try_from(value: cpal::SampleFormat) -> Result<Self, Self::Error> {
        match value {
            cpal::SampleFormat::I8 => Ok(SampleFormat::Signed8),
            cpal::SampleFormat::I16 => Ok(SampleFormat::Signed16),
            cpal::SampleFormat::I32 => Ok(SampleFormat::Signed32),
            cpal::SampleFormat::U8 => Ok(SampleFormat::Unsigned8),
            cpal::SampleFormat::U16 => Ok(SampleFormat::Unsigned16),
            cpal::SampleFormat::U32 => Ok(SampleFormat::Unsigned32),
            cpal::SampleFormat::F32 => Ok(SampleFormat::Float32),
            cpal::SampleFormat::F64 => Ok(SampleFormat::Float64),
            unsupported => Err(InfoError::SampleFmt(unsupported.to_string())),
        }
    }
}

fn cpal_config_from_info(format: &FormatInfo) -> Result<cpal::StreamConfig, ()> {
    if format.originating_provider != "cpal" {
        return Err(());
    }

    let target_frames = frames_for_duration(format.sample_rate, DEVICE_BUFFER_TARGET);
    let buffer_size = match format.buffer_size {
        // 宿主/驱动上报畸形 Range（min > max）时 std clamp 会 panic——panic=
        // abort 下即进程死亡。排序后钳位保持语义（仍落在 [min,max] 交集），
        // 对外部元数据防御。
        BufferSize::Range(min, max) => {
            cpal::BufferSize::Fixed(target_frames.clamp(min.min(max), min.max(max)))
        }
        BufferSize::Fixed(size) => cpal::BufferSize::Fixed(size),
        BufferSize::Unknown => cpal::BufferSize::Default,
    };

    Ok(cpal::StreamConfig {
        channels: format.channels.count(),
        sample_rate: format.sample_rate,
        buffer_size,
    })
}

fn frames_for_duration(sample_rate: u32, duration: Duration) -> u32 {
    ((u64::from(sample_rate) * duration.as_micros() as u64) / 1_000_000).max(1) as u32
}

/// 设备环提交量的钳位公式（AUDIO-2 修订）：
/// 提交帧数 = min(管线可给量, 交织容量, 环空闲帧 + 半窗排空视野)。
///
/// 环空闲帧是「此刻就能写下」的量；半窗排空视野给满环情形留出边排边写的
/// 窗口。独立成纯函数是为了让公式边界可被表驱动测试钉住。
fn clamp_submission_frames(
    potential: usize,
    capacity_frames: usize,
    free_frames: usize,
    drain_view_frames: usize,
) -> usize {
    potential
        .min(capacity_frames)
        .min(free_frames + drain_view_frames)
}

trait CpalSample: SizedSample + Default + Send + Sized + 'static + Scale {}

impl<T> CpalSample for T where T: SizedSample + Default + Send + Sized + 'static + Scale {}

fn create_stream_internal<T: CpalSample + SampleFrom<f64>>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    buffer_size: usize,
    target_gain: Arc<AtomicF64>,
    underruns: Arc<AtomicU64>,
    primed: Arc<AtomicBool>,
    device_error_message: Arc<Mutex<Option<DeviceErrorMessage>>>,
) -> Result<(cpal::Stream, Producer<T>, Arc<AtomicBool>), OpenError> {
    let (prod, mut cons) = RingBuffer::<T>::new(buffer_size);
    let channels = config.channels as usize;
    let mut ramp = GainRamp::new(config.sample_rate);

    let device_errored = Arc::new(AtomicBool::new(false));
    let error_flag = device_errored.clone();

    let stream = device.build_output_stream(
        config,
        move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
            // 实时回调线程的 MMCSS 登记（cpal 自建线程无法在创建侧做）：
            // 每线程一次，后续只剩 thread_local 读，实时路径安全。见
            // devices::mmcss 模块文档（2026-10-04 调度饥饿事故的应用侧
            // 防线）。
            crate::devices::mmcss::register_audio_thread_once();
            let read = read_available(&mut cons, data);
            if read < data.len() {
                // 尾部用数字静音填满，这样欠载时播的是静音，而不是设备缓冲区里
                // 残留的陈旧样本。填的是量化后的 0.0 而非 `T::default()`：无符号
                // 格式的静音点在中位，而 0 回读成全幅负 DC。
                data[read..].fill(T::sample_from(0.0));
                // 生产者首次提交之前，这段静音是 open->prime 之间的预期空档
                // （设备流已在运行，管线还在准备第一条曲目），不是欠载——
                // 把它计入会在每次会话启动刷出约 20 次回调的虚假突发
                // （2026-09 日志）。用 primed 设门，让计数器只报告已喂料流的
                // 真实饥饿。
                // 计数器口径（2026-12-03 实测）：单位是**回调次数**——一次「缺 1
                // 帧」与「整个回调全静音」同计 1；上限≈回调频率（实测 10-16 次/
                // 秒 = 600-1000 次/分钟），所以 burst 数值只能读作「断了多久」，
                // 不是「破音多严重」。`total` 是进程内累计、跨曲不清。已知污染：
                // 播放中换曲的空窗（open 在 Playing 态不 reset）每曲 15-40 次，
                // 判读时先减掉这个量级。
                if primed.load(Ordering::Relaxed) {
                    underruns.fetch_add(1, Ordering::Relaxed);
                }
            }

            let target = target_gain.load(Ordering::Relaxed);
            ramp.apply(data, channels, target);
        },
        move |err| {
            // 实时线程：只记录错误。打日志（文件 IO 与文本格式化）留给生产者
            // 观察到旗标时再做。槽位拷贝逐字节进行——这里不分配。
            //
            // 用 `try_lock` 而不是 `lock`：生产者也锁这同一把互斥锁，而实时线程
            // 绝不能在它上面阻塞。若生产者恰好在并发排空，这条消息就被丢弃——
            // 错误风暴期间丢消息可以接受，且下面的旗标无论如何都会触发生产者侧
            // 的错误路径。
            if let Ok(mut slot) = device_error_message.try_lock() {
                *slot = Some(DeviceErrorMessage::record(&err));
            }
            error_flag.store(true, Ordering::Relaxed);
        },
        None,
    )?;

    Ok((stream, prod, device_errored))
}

impl CpalDevice {
    fn create_stream<T>(&mut self, format: FormatInfo) -> Result<Box<dyn OutputStream>, OpenError>
    where
        T: CpalSample + SampleFrom<f64> + DitherLsb,
    {
        let config =
            cpal_config_from_info(&format).map_err(|_| OpenError::InvalidConfigProvider)?;
        // 生效设备缓冲周期：Fixed（宿主自报，或 Range 钳位后已物化为 Fixed）按帧数
        // 换算；Default（宿主自选周期，通常远小于目标）退回目标值。
        let device_buffer = match config.buffer_size {
            cpal::BufferSize::Fixed(frames) => Duration::from_micros(
                (u64::from(frames) * 1_000_000) / u64::from(config.sample_rate),
            ),
            cpal::BufferSize::Default => DEVICE_BUFFER_TARGET,
        };
        let channels = format.channels.count();
        let ring_buffer_frames = frames_for_duration(config.sample_rate, RING_BUFFER_TARGET);
        let buffer_size = ring_buffer_frames as usize * channels as usize;
        info!(
            "audio ring: {ring_buffer_frames} frames ({} ms) × {channels} ch, \
            CPAL buffer {buffer_size} samples; device buffer target {} ms",
            RING_BUFFER_TARGET.as_millis(),
            DEVICE_BUFFER_TARGET.as_millis()
        );
        let target_gain = Arc::new(AtomicF64::new(1.0));
        let underruns = Arc::new(AtomicU64::new(0));
        let primed = Arc::new(AtomicBool::new(false));
        let device_error_message = Arc::new(Mutex::new(None::<DeviceErrorMessage>));
        let (stream, prod, device_errored) = create_stream_internal::<T>(
            &self.device,
            config,
            buffer_size,
            target_gain.clone(),
            underruns.clone(),
            primed.clone(),
            device_error_message.clone(),
        )?;

        Ok(Box::new(CpalStream {
            ring_buf: prod,
            stream,
            config,
            buffer_size,
            device: self.device.clone(),
            target_gain,
            last_user_volume: 1.0,
            replaygain: 1.0,
            dither: DITHER_SEED,
            // 最坏情况：一整个管线中转缓冲区，交织排列
            interleave_buffer: Vec::with_capacity(DEFAULT_BUFFER_FRAMES * channels as usize),
            misalign: 0,
            underruns,
            primed,
            underruns_reported: 0,
            last_underrun_log: Instant::now(),
            stream_started_at: Instant::now(),
            idle_since: None,
            logged_first_submit: false,
            device_errored,
            device_error_message,
            device_buffer,
            pause_at: None,
        }))
    }
}

impl Device for CpalDevice {
    fn open_device(&mut self, format: FormatInfo) -> Result<Box<dyn OutputStream>, OpenError> {
        if format.originating_provider != "cpal" {
            return Err(OpenError::InvalidConfigProvider);
        }

        match format.sample_type {
            SampleFormat::Signed8 => self.create_stream::<i8>(format),
            SampleFormat::Signed16 => self.create_stream::<i16>(format),
            SampleFormat::Signed32 => self.create_stream::<i32>(format),
            SampleFormat::Unsigned8 => self.create_stream::<u8>(format),
            SampleFormat::Unsigned16 => self.create_stream::<u16>(format),
            SampleFormat::Unsigned32 => self.create_stream::<u32>(format),
            SampleFormat::Float32 => self.create_stream::<f32>(format),
            SampleFormat::Float64 => self.create_stream::<f64>(format),
            _ => Err(OpenError::InvalidSampleFormat),
        }
    }

    fn get_default_format(&self) -> Result<FormatInfo, InfoError> {
        let format = self.device.default_output_config()?;
        Ok(FormatInfo {
            originating_provider: "cpal",
            sample_type: format.sample_format().try_into()?,
            sample_rate: format.sample_rate(),
            buffer_size: match format.buffer_size() {
                &cpal::SupportedBufferSize::Range { min, max } => BufferSize::Range(min, max),
                cpal::SupportedBufferSize::Unknown => BufferSize::Unknown,
            },
            channels: ChannelSpec::Count(format.channels()),
        })
    }

    fn get_name(&self) -> Result<String, InfoError> {
        self.device
            .description()
            .map_err(Into::into)
            .map(|description| description.name().to_string())
    }
}

struct CpalStream<T>
where
    T: SizedSample + Default,
{
    pub ring_buf: Producer<T>,
    pub stream: cpal::Stream,
    pub config: cpal::StreamConfig,
    pub device: cpal::Device,
    pub buffer_size: usize,
    pub target_gain: Arc<AtomicF64>,
    /// 用户最近一次要求的音量。它与 `target_gain` 分开跟踪，因为 pause-fade 会
    /// 临时把共享原子写成 0.0；`play()` 从该字段恢复。
    pub last_user_volume: f64,
    pub replaygain: f64,
    /// 喂养逐样本 TPDF 抖动的 xorshift 状态（非零）。
    pub dither: u64,
    pub interleave_buffer: Vec<T>,
    /// 环形缓冲写指针相对回调帧栅格的错位样本数（0 = 对齐）。WriteTimeout
    /// 的部分写入会让它非零——此后回调按帧读取把声道角色永久旋转（立体声
    /// 即 L/R 互换）。consume_from 在下一次写入前按它丢弃新批次头部的样本
    /// 补齐栅格（F-1 专项，见写入处注释）；reset/重建流时归零。
    pub misalign: usize,
    pub underruns: Arc<AtomicU64>,
    /// 在生产者首次成功提交之前一直是清除态（`reset` 时再次清除）：实时回调
    /// 只在该位为真时统计欠载，于是 open->prime 之间的静音空档不算饥饿。
    pub primed: Arc<AtomicBool>,
    /// 已经报告过的欠载次数，避免同一突发被反复记录。
    underruns_reported: u64,
    last_underrun_log: Instant,
    /// 本流开始消费的时刻，用于计量 open -> 首个音频之间的空档。
    stream_started_at: Instant,
    /// 生产者上次无数据可提交的时刻，首次成功提交时清除。只在生产者侧使用，
    /// 因此完全不触碰实时回调。
    idle_since: Option<Instant>,
    /// 本流是否已经打过 open -> 首次提交 的日志行。
    logged_first_submit: bool,
    device_errored: Arc<AtomicBool>,
    /// 最近一次 cpal 错误：由实时错误回调写入，由生产者读出（并打日志）。
    /// 定容量字节槽：把分配和日志都挪出音频线程。
    device_error_message: Arc<Mutex<Option<DeviceErrorMessage>>>,
    /// 生效设备缓冲周期：Fixed 宿主按宿主/钳位后的帧数换算，Default 宿主退回
    /// [`DEVICE_BUFFER_TARGET`]。暂停淡出等窗随它推导（见 [`pause_fade_wait`]）。
    device_buffer: Duration,
    /// 表示流正在淡出，需在该时刻之前暂停。
    pause_at: Option<Instant>,
}

impl<T> CpalStream<T>
where
    T: SizedSample + Default,
{
    fn report_underruns(&mut self) {
        let total = self.underruns.load(Ordering::Relaxed);
        if total > self.underruns_reported
            && self.last_underrun_log.elapsed() >= UNDERRUN_LOG_INTERVAL
        {
            warn!(
                "audio callback underran {} time(s) ({} total)",
                total - self.underruns_reported,
                total
            );
            self.underruns_reported = total;
            self.last_underrun_log = Instant::now();
        }
    }
}

impl<T> OutputStream for CpalStream<T>
where
    T: CpalSample + SampleFrom<f64> + DitherLsb,
{
    fn close_stream(&mut self) -> Result<(), CloseError> {
        Ok(())
    }

    fn play(&mut self) -> Result<(), StateError> {
        self.pause_at = None;
        self.target_gain
            .store(self.last_user_volume, Ordering::Relaxed);
        self.stream.play().map_err(|v| v.into())
    }

    fn pause(&mut self) -> Result<(), StateError> {
        self.target_gain.store(0.0, Ordering::Relaxed);
        self.pause_at = Some(Instant::now() + pause_fade_wait(self.device_buffer));
        Ok(())
    }

    fn poll(&mut self) -> Result<(), StateError> {
        if let Some(deadline) = self.pause_at
            && Instant::now() >= deadline
        {
            self.pause_at = None;
            return self.stream.pause().map_err(|v| v.into());
        }
        Ok(())
    }

    fn has_deferred_work(&self) -> bool {
        self.pause_at.is_some()
    }

    fn reset(&mut self) -> Result<(), ResetError> {
        let pause_pending = self.pause_at.take().is_some();
        let (stream, prod, device_errored) = create_stream_internal::<T>(
            &self.device,
            self.config,
            self.buffer_size,
            self.target_gain.clone(),
            self.underruns.clone(),
            self.primed.clone(),
            self.device_error_message.clone(),
        )?;

        self.stream = stream;
        self.ring_buf = prod;
        self.device_errored = device_errored;
        self.interleave_buffer.clear();
        // 新环从零开始，帧对齐不变量复位（F-1 自愈簿记）。
        self.misalign = 0;
        self.stream_started_at = Instant::now();
        self.idle_since = None;
        self.logged_first_submit = false;
        // 重建后的流尚未布防，直到样本重新流动。
        self.primed.store(false, Ordering::Relaxed);
        // 同步欠载基线：stop 后回调在 primed 仍为 true 期间会把停止间隙的
        // 静音填充计成欠载，这些幻影计数不归属新曲——reset 时按当前值吸收，
        // 避免新曲首个 consume_from 把幻影差额整批误告警（只影响诊断口径，
        // 无音频行为变化）。
        self.underruns_reported = self.underruns.load(Ordering::Relaxed);

        if pause_pending && let Err(e) = self.stream.pause() {
            return Err(ResetError::Unknown(e.to_string()));
        }

        Ok(())
    }

    fn set_volume(&mut self, volume: f64) -> Result<(), StateError> {
        self.last_user_volume = volume;
        if self.pause_at.is_none() {
            self.target_gain.store(volume, Ordering::Relaxed);
        }
        Ok(())
    }

    fn set_replaygain(&mut self, gain: f64) -> Result<(), StateError> {
        self.replaygain = gain;
        Ok(())
    }

    #[allow(clippy::needless_range_loop)]
    fn consume_from(&mut self, input: &mut ChannelConsumers) -> Result<usize, SubmissionError> {
        if self.device_errored.load(Ordering::Relaxed) {
            // 在锁内取走消息、在锁外打日志：实时错误回调共用这把互斥锁，
            // 绝不能让它排在文件 IO 后面等待。毒化锁也要恢复，这样别处持锁时
            // panic 永远不会让消息无从取回。
            let message = self.device_error_message.lock_recovered().take();
            if let Some(msg) = message {
                warn!("cpal stream error: {}", msg.text());
            }
            return Err(SubmissionError::DeviceError);
        }

        // 纵深守卫：本流按 open 时的 `config.channels` 交织消费，管线生产者
        // 平面数不一致即拒绝——否则样本会被拆进错误声道（率漂移则是变调变速）
        // 且表现为静默垃圾音频。整数比较零分配；引擎侧在 recreate_stream 后
        // 校验管线与流格式一致（修复后此处结构上不可达：不经 recreate_stream
        // 的格式变化不存在，CpalStream::reset 沿用同一 config）。
        if input.channel_count() != self.config.channels as usize {
            return Err(SubmissionError::FormatMismatch {
                stream_channels: self.config.channels as usize,
                pipeline_channels: input.channel_count(),
            });
        }

        self.report_underruns();

        // 声道数已由 FormatMismatch 守卫强制与 config.channels 相等；环内样本按
        // 它交织排列，回帧数统一用它（max(1) 防 0 除）。
        let channels = input.channel_count().max(1);
        let capacity_frames = self.interleave_buffer.capacity() / channels;
        // 提交量按「环空闲帧 + 半窗排空视野」钳位（AUDIO-2 修订）。固定上限 8192
        // 帧与设备环的排空视野脱节：环只装 RING_BUFFER_TARGET(250ms) 的帧数，低
        // 速率上报端点（<32kHz，16k 环仅 4000 帧）产速快于实时是常态，满环提交
        // 8192 帧时瞬时可写为 0，250ms 内回调最多排空一个环容量 → 必然
        // Err(WriteTimeout) 假故障循环，触发引擎重建退避。视野取半窗（125ms）
        // 而非全窗：贴 250ms 边界的完成时间会被 1ms park 粒度（RING_WRITE_PARK）
        // 与回调抖动打穿，半窗留一倍余量。满环（free=0）不早退：钳位 = 半窗排空
        // 量，125ms 内排完即写入成功；真设备故障时 free 恒 0 且无排空，写入仍满
        // 250ms 超时——WriteTimeout 语义还原为真设备故障。触发面：dummy 输出不
        // 走 rtrb 环，产不出该超时，真实触发面是低速上报端点。健康流代价：环近
        // 满时（free < 8192 - 半窗排空量）提交被切成多周期小份，吞吐不变，余量
        // 留在有界 device_input 由引擎侧既有 throttle 自调节。
        let available = clamp_submission_frames(
            input.potentially_available(),
            capacity_frames,
            self.ring_buf.slots() / channels,
            frames_for_duration(self.config.sample_rate, RING_WRITE_DEADLINE / 2) as usize,
        );
        if available == 0 {
            self.idle_since.get_or_insert_with(Instant::now);
            return Ok(0);
        }

        let read = input.try_read_to_staging(available);
        if read == 0 {
            self.idle_since.get_or_insert_with(Instant::now);
            return Ok(0);
        }

        // 生产者无料可交给设备环形缓冲了多久，这才是真正饿死实时回调的量，
        // 也是光秃秃一行 `underran` 唯一不给的数字。只在 idle -> 有料的转换处
        // 记录，稳定播放期间日志保持安静。
        if let Some(since) = self.idle_since.take() {
            let idle_ms = since.elapsed().as_millis() as u64;
            if idle_ms >= PRODUCER_STALL_REPORT_MS {
                info!(
                    idle_ms,
                    underruns = self.underruns.load(Ordering::Relaxed),
                    "[audio] producer had nothing to submit"
                );
            }
        }
        if !self.logged_first_submit {
            self.logged_first_submit = true;
            info!(
                elapsed_ms = self.stream_started_at.elapsed().as_millis() as u64,
                "[audio] first samples submitted after stream start"
            );
        }

        let staging = input.staging();

        let channel_count = staging.len();
        let rg = self.replaygain;
        let mut dither = self.dither;

        self.interleave_buffer.clear();
        // 容量充足是结构性的：`clamp_submission_frames` 的上界就是本缓冲的帧容量
        // （见上方 `capacity_frames`），故不再在回调里加一道恒不触发的
        // `debug_assert`——本仓只有 release 构建，且实时回调里不应出现断言。

        for i in 0..read {
            for ch in 0..channel_count {
                // 量化之前先做软限幅：让增益（ReplayGain / EQ 提升）曲线趋近
                // 满幅，而不是硬削顶。
                let sample = soft_limit(staging[ch][i] * rg);
                // TPDF 抖动打散浅位整数目标的量化误差噪声相关；float 与
                // ≥24-bit 原样转换。
                let sample = match T::DITHER_LSB {
                    Some(lsb) => sample + tpdf(&mut dither) * lsb,
                    None => sample,
                };
                self.interleave_buffer.push(T::sample_from(sample));
            }
        }
        self.dither = dither;

        // 帧对齐自愈（第四轮 F-1 专项）：上一次 WriteTimeout 的部分写入可能
        // 在环内留下错位样本（见 misalign），此后回调按帧读取会把声道角色永
        // 久旋转（立体声即 L/R 互换）。修复 = 按当前错位从本批头部丢弃恰好
        // 补齐栅格的样本数：代价是拼帧瞬态的少量内容毛刺（故障恢复场景下不
        // 可闻），换来错位永久恢复——比朴素的 reset（以可能过时的 config 重
        // 建流、与 drift 守卫的重建互相打架，7064b69ad8 已回退该方案）安全。
        // 错位 ≤ channels-1 个样本，丢弃量为 0 时零开销。
        let drop_samples = if self.interleave_buffer.is_empty() {
            0
        } else {
            (self.interleave_buffer.len() + self.misalign) % channel_count
        }
        .min(self.interleave_buffer.len());
        if drop_samples > 0 {
            self.interleave_buffer.drain(..drop_samples);
        }

        let write_result = write_bounded_planar(
            std::slice::from_mut(&mut self.ring_buf),
            &[&self.interleave_buffer],
            self.interleave_buffer.len(),
        );
        // 写指针按实际落环样本数推进；超时的部分写入把错位记入 misalign，
        // 由下一次 consume_from 的头部丢弃自愈（见上方帧对齐自愈注释）。
        let submitted = match write_result {
            // Ok 契约即全量落环（write_bounded_planar 返回 Ok 时 written ==
            // total）：落环样本数就是头部丢弃后的 interleave_buffer.len()，
            // 与 Err 臂 e.written 同口径进 misalign 簿记。
            Ok(()) => self.interleave_buffer.len(),
            Err(e) => {
                // 超时路径透传实际写入量：诊断停滞场景时不再只看到总量口径。
                warn!(written = e.written, "ring write timed out");
                self.misalign = (self.misalign + e.written) % channel_count.max(1);
                return Err(SubmissionError::WriteTimeout);
            }
        };
        self.misalign = (self.misalign + submitted) % channel_count.max(1);
        // 样本已进环形缓冲：此后回调饥饿就是真欠载，要被计数。
        self.primed.store(true, Ordering::Relaxed);

        Ok(read)
    }
}

make_unknown_error!(OpenError, ResetError);
make_unknown_error!(cpal::Error, StateError);
make_unknown_error!(cpal::Error, InfoError);
make_unknown_error!(cpal::Error, OpenError);
make_unknown_error!(cpal::Error, FindError);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::resample::SampleInto;

    /// 暂停淡出等窗不变量：必须覆盖「两个设备缓冲周期 + 增益斜坡」。等窗更短时，
    /// Fixed 缓冲宿主上 poll() 到期的硬暂停会切断非静音音频（可闻咔哒）——
    /// 2bf9a9592e 把缓冲目标 20→80 ms 时旧的 50 ms 常量正是这样被打破的。
    #[test]
    fn pause_fade_wait_covers_device_buffer_drain_and_ramp() {
        let ramp = Duration::from_secs_f64(GAIN_RAMP_MS / 1000.0);
        for buffer in [
            Duration::from_millis(80),
            Duration::from_millis(100),
            Duration::from_millis(500),
        ] {
            let wait = pause_fade_wait(buffer);
            assert!(
                wait >= buffer + buffer + ramp,
                "fade wait {wait:?} must cover two {buffer:?} periods plus the {ramp:?} ramp"
            );
        }
        // 80ms 目标与 15ms 斜坡下的具体值：175ms。
        assert_eq!(
            pause_fade_wait(DEVICE_BUFFER_TARGET),
            Duration::from_millis(175)
        );
    }

    /// 80ms 目标缓冲的帧数换算钉住（2bf9a9592e 的核心行为变化此前无测试）。
    #[test]
    fn frames_for_duration_pins_80ms_buffer_conversion() {
        assert_eq!(frames_for_duration(48_000, DEVICE_BUFFER_TARGET), 3840);
        assert_eq!(frames_for_duration(44_100, DEVICE_BUFFER_TARGET), 3528);
        // 极小输入的下防：至少 1 帧，永不 0。
        assert_eq!(frames_for_duration(1, Duration::from_micros(1)), 1);
    }

    /// 欠载尾部填充必须在每个被派发的样本格式下都回读为数字静音。
    /// `T::default()` 只对带符号与 float 目标成立：无符号格式把静音放在中位，
    /// 那里 0 回读成全幅负 DC，所以取值必须来自对 0.0 做量化
    /// （`SampleFrom`/`SampleInto` 里的符号位翻转）。
    #[test]
    fn underrun_silence_fill_reads_zero_in_every_format() {
        fn assert_silent<T: CpalSample + SampleFrom<f64> + SampleInto<f64>>() {
            // 先填入陈旧缓冲区内容，再执行回调实际做的那次填充
            let mut data = [T::default(); 8];
            data.fill(T::sample_from(0.0));
            for (i, sample) in data.iter().enumerate() {
                let value = sample.sample_into();
                assert_eq!(
                    value,
                    0.0,
                    "{} sample {i} reads {value}",
                    std::any::type_name::<T>()
                );
            }
        }

        assert_silent::<u8>();
        assert_silent::<u16>();
        assert_silent::<u32>();
        assert_silent::<i8>();
        assert_silent::<i16>();
        assert_silent::<i32>();
        assert_silent::<f32>();
        assert_silent::<f64>();
    }

    /// 提交钳位公式的边界（AUDIO-2 修订）。以 16kHz 流钉半窗换算
    /// （RING_WRITE_DEADLINE 半窗 = 125ms → 2000 帧），再表驱动钉公式四端：
    /// 满环、空环、8192 满量直通与钳位取端。
    #[test]
    fn submission_clamp_formula_boundaries() {
        assert_eq!(
            frames_for_duration(16_000, RING_WRITE_DEADLINE / 2),
            2000,
            "half-window drain view at 16kHz must be 2000 frames"
        );

        // (说明, potential, capacity_frames, free_frames, drain_view, expected)
        let cases: &[(&str, usize, usize, usize, usize, usize)] = &[
            // 满环（free=0）：不早退为 0，钳位 = 半窗排空量，125ms 内排完即写入成功
            ("full ring", 8192, 8192, 0, 2000, 2000),
            // 空环（free=满）：16k 环仅 4000 帧，free+视野 咬合，余量下一周期续交
            ("empty low-rate ring", 8192, 8192, 4000, 2000, 6000),
            // 健康流（48k：环 12000 帧、视野 6000）：8192 满量直通，钳位不咬合
            ("healthy stream", 8192, 8192, 12000, 6000, 8192),
            // 钳位取端：管线可给量压住一切
            ("pipeline limited", 1234, 8192, 0, 2000, 1234),
            // 钳位取端：交织容量压住
            ("capacity limited", 8192, 1000, 4000, 2000, 1000),
            // 管线空：available=0，走既有 idle 分支
            ("no input", 0, 8192, 0, 2000, 0),
        ];
        for &(name, potential, capacity, free, view, expected) in cases {
            assert_eq!(
                clamp_submission_frames(potential, capacity, free, view),
                expected,
                "case {name}"
            );
        }
    }
}
