//! 后台频谱分析：把音频抽头排空成平滑的对数频率曲线。

use std::{
    f32::consts::{LN_2, PI},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicU32, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use gpui::{App, AppContext, Entity, Global};
use realfft::{RealFftPlanner, RealToComplex, num_complex::Complex32};
use rtrb::Consumer;

use crate::ui::{
    equalizer::mapping::{CURVE_MAX_DB, MAX_FREQ, MIN_FREQ, SPECTRUM_MIN_DB, x_to_freq},
    models::PlaybackInfo,
};
use meliora_playback::{dsp::spectrum::SpectrumTapConsumer, interface::PlaybackInterface};

/// 每条曲线的显示点数，沿图表频率轴铺开。
const SPECTRUM_POINTS: usize = 240;
/// 分析窗口的采样数。
const FFT_SIZE: usize = 4096;
/// 相邻窗口之间的采样数；窗口重叠以便分析到每一个采样。
const HOP_SIZE: usize = 1024;
/// 发布间隔：分析器每秒最多 notify 30 次。
const FRAME_MS: u64 = 33;
/// 没有均衡器视图打开时的轮询间隔；没有观众时环形缓冲保持为空。
const PARKED_FRAME_MS: u64 = 1000;
/// 显示用的倾斜补偿：典型节目素材读数接近平坦。
const TILT_DB_PER_OCT: f32 = 4.5;
/// 平滑的时间常数：约 500 ms 前那一帧的权重是 e^-2。
const SMOOTHING_TAU_MS: f32 = 250.0;
/// 开始衰减之前的静音 tick 数，用来跨过引擎推送之间的间隙（约 130 ms）。
const COAST_AFTER_FRAMES: u32 = 8;
/// 削波闩在最后一只超过满量程采样之后的保持时长，在任何 tick 节奏下都约一秒。
const CLIP_HOLD: Duration = Duration::from_secs(1);
/// 闩的阈值，约比满量程高 1 dB，重采样器的过冲保持在它之下。
const CLIP_THRESHOLD: f32 = 1.122;
/// 播放尚未上报采样率时假定的设备采样率。
const DEFAULT_RATE_HZ: f32 = 48_000.0;

/// 图表要用的最新平滑曲线；空 vec 表示没东西可画。
#[derive(Default)]
pub struct SpectrumData {
    pub pre: Rc<Vec<f32>>,
    pub post: Rc<Vec<f32>>,
    /// EQ 之后的采样超过满量程时置起的闩。
    pub clipping: bool,
}

/// 与进程同寿的分析器状态；均衡器视图打开期间会给 `viewers` 加一。
pub struct SpectrumState {
    pub data: Entity<SpectrumData>,
    pub viewers: Arc<AtomicUsize>,
}

impl Global for SpectrumState {}

/// 在播放抽头上启动与进程同寿的分析器；已在运行或没有播放时是空操作。
pub fn ensure_analyzer(cx: &mut App) {
    if cx.has_global::<SpectrumState>() || !cx.has_global::<PlaybackInterface>() {
        return;
    }
    let Some(tap) = cx.global_mut::<PlaybackInterface>().take_spectrum_tap() else {
        return;
    };
    let viewers = tap.viewers.clone();
    let data = cx.new(|_| SpectrumData::default());
    cx.spawn({
        let data = data.clone();
        let viewers = viewers.clone();
        async move |cx| {
            let mut analyzer = Analyzer::new(tap);
            loop {
                let frame_ms = if viewers.load(Ordering::Relaxed) == 0 {
                    PARKED_FRAME_MS
                } else {
                    FRAME_MS
                };
                cx.background_executor()
                    .timer(Duration::from_millis(frame_ms))
                    .await;
                let rate = cx
                    .try_read_global::<PlaybackInfo, _>(|info, cx| *info.sample_rate.read(cx))
                    .unwrap_or(0);
                // 环形缓冲为空时这个 tick 是琐碎的，别浪费执行器的一次 hop
                let frame = if analyzer.rings_have_data() {
                    let (analyzer_back, frame) = cx
                        .background_executor()
                        .spawn(async move {
                            let frame = analyzer.tick(rate, frame_ms);
                            (analyzer, frame)
                        })
                        .await;
                    analyzer = analyzer_back;
                    frame
                } else {
                    analyzer.tick(rate, frame_ms)
                };
                let Some((pre, post, clipping)) = frame else {
                    continue;
                };
                data.update(cx, |data, cx| {
                    data.pre = Rc::new(pre);
                    data.post = Rc::new(post);
                    data.clipping = clipping;
                    cx.notify();
                });
            }
        }
    })
    .detach();
    cx.set_global(SpectrumState { data, viewers });
}

struct TapAnalyzer {
    ring: Consumer<f32>,
    /// 尚未被完整窗口消费的采样，最新的在尾部。
    window: Vec<f32>,
    /// 第一个完整窗口分析完毕后置位。
    filled: bool,
    /// 平滑后的 dB 值，每个显示点一个。
    display: Vec<f32>,
}

struct FftScratch {
    fft: Arc<dyn RealToComplex<f32>>,
    hann: Vec<f32>,
    freqs: Vec<f32>,
    /// 显示点之间的倍频程间隔。
    step_oct: f32,
    input: Vec<f32>,
    bins: Vec<Complex32>,
    /// realfft 的临时缓冲，构造时用 `make_scratch_vec` 一次性预分配；
    /// 默认 `process` 每次调用都在内部重新分配。
    scratch: Vec<Complex32>,
    bins_db: Vec<f32>,
}

impl FftScratch {
    fn compute(&mut self, samples: &[f32], rate: f32, display: &mut [f32]) {
        // 最新采样右对齐，窗口首次填满之前用零填充
        let pad = FFT_SIZE - samples.len();
        self.input[..pad].fill(0.0);
        self.input[pad..].copy_from_slice(samples);
        for (sample, hann) in self.input.iter_mut().zip(&self.hann) {
            *sample *= hann;
        }
        self.fft
            .process_with_scratch(&mut self.input, &mut self.bins, &mut self.scratch)
            .ok();

        // Hann 的相干增益是 0.5，所以满量程正弦落在 0 dB
        let norm = 4.0 / FFT_SIZE as f32;
        for (db, bin) in self.bins_db.iter_mut().zip(&self.bins) {
            *db = 20.0 * (bin.norm() * norm + 1e-12).log10();
        }

        // 每个 hop 一次指数滑动平均，越旧的帧权重越小
        let hop_ms = HOP_SIZE as f32 / rate * 1_000.0;
        let alpha = 1.0 - (-hop_ms / SMOOTHING_TAU_MS).exp();
        let bin_hz = rate / FFT_SIZE as f32;
        let nyquist = self.bins.len() - 1;
        for (i, freq) in self.freqs.iter().enumerate() {
            let center = freq / bin_hz;
            // 至少一个 bin 宽的三角形核，稀疏的低频 bin 也能落进来
            let half = (center * LN_2 * self.step_oct).max(1.0);
            let lo = (center - half).ceil().max(1.0) as usize;
            let hi = ((center + half) as usize).min(nyquist);
            let mut sum = 0.0;
            let mut weight = 0.0;
            // `k` 既是 `bins_db` 的下标，又是参与三角核权重的浮点值，
            // 改成 `enumerate` 迭代反而多一层 take/skip；保留下标形式并说明缘由。
            #[allow(clippy::needless_range_loop)]
            for k in lo..=hi {
                let w = 1.0 - (k as f32 - center).abs() / half;
                if w > 0.0 {
                    sum += w * self.bins_db[k];
                    weight += w;
                }
            }
            // 超过 Nyquist 就没有信号了，在未倾斜的下限上待着
            let db = if weight > 0.0 {
                (sum / weight + TILT_DB_PER_OCT * (freq / 1_000.0).log2())
                    .clamp(SPECTRUM_MIN_DB, CURVE_MAX_DB as f32)
            } else {
                SPECTRUM_MIN_DB
            };
            let display = &mut display[i];
            *display = db * alpha + *display * (1.0 - alpha);
        }
    }
}

struct Analyzer {
    pre: TapAnalyzer,
    post: TapAnalyzer,
    scratch: FftScratch,
    /// 每声道来自引擎的 EQ 后峰值，每个 tick 清零。
    post_peak: Arc<AtomicU32>,
    /// 没有新音频的连续 tick 数，超过 COAST_AFTER_FRAMES 才开始衰减。
    empty_frames: u32,
    /// 削波闩的截止时间，由超过满量程的 EQ 后采样点亮。
    clip_until: Option<Instant>,
    idle: bool,
}

impl Analyzer {
    fn new(tap: SpectrumTapConsumer) -> Self {
        let fft = RealFftPlanner::<f32>::new().plan_fft_forward(FFT_SIZE);
        let hann = (0..FFT_SIZE)
            .map(|i| 0.5 * (1.0 - (2.0 * PI * i as f32 / (FFT_SIZE - 1) as f32).cos()))
            .collect();
        // 宽度为 1，显示点共用图表自己的轴映射
        let freqs = (0..SPECTRUM_POINTS)
            .map(|i| x_to_freq(i as f32 / (SPECTRUM_POINTS - 1) as f32, 1.0))
            .collect();
        let tap_analyzer = |ring| TapAnalyzer {
            ring,
            window: Vec::with_capacity(FFT_SIZE * 2),
            filled: false,
            display: vec![SPECTRUM_MIN_DB; SPECTRUM_POINTS],
        };
        Self {
            pre: tap_analyzer(tap.pre),
            post: tap_analyzer(tap.post),
            post_peak: tap.post_peak,
            scratch: FftScratch {
                input: fft.make_input_vec(),
                bins: fft.make_output_vec(),
                scratch: fft.make_scratch_vec(),
                bins_db: vec![SPECTRUM_MIN_DB; FFT_SIZE / 2 + 1],
                fft,
                hann,
                freqs,
                step_oct: (MAX_FREQ / MIN_FREQ).log2() / (SPECTRUM_POINTS - 1) as f32,
            },
            idle: false,
            empty_frames: 0,
            clip_until: None,
        }
    }

    fn rings_have_data(&self) -> bool {
        self.pre.ring.slots() > 0 || self.post.ring.slots() > 0
    }

    /// 平滑后的显示曲线加削波闩；冻结或已完全落到下限时为 None。
    fn tick(&mut self, rate: u32, frame_ms: u64) -> Option<(Vec<f32>, Vec<f32>, bool)> {
        let pre_fresh = drain(&mut self.pre);
        let post_fresh = drain(&mut self.post);
        let post_peak = f32::from_bits(self.post_peak.swap(0, Ordering::Relaxed));
        let now = Instant::now();
        if post_peak > CLIP_THRESHOLD {
            self.clip_until = Some(now + CLIP_HOLD);
        }
        let clipping = self.clip_until.is_some_and(|until| until > now);
        if pre_fresh || post_fresh {
            self.empty_frames = 0;
        } else if self.idle {
            return None;
        } else {
            self.empty_frames = self.empty_frames.saturating_add(1);
            // 两次引擎推送之间窗内音频没变，曲线保持不动
            if self.empty_frames < COAST_AFTER_FRAMES {
                return None;
            }
        }
        let rate = if rate == 0 {
            DEFAULT_RATE_HZ
        } else {
            rate as f32
        };

        let coasting = self.empty_frames >= COAST_AFTER_FRAMES;
        let mut live = false;
        // 每个 tick 的衰减权重，按当前 tick 节奏复刻 hop 侧的平滑
        let alpha = 1.0 - (-(frame_ms as f32) / SMOOTHING_TAU_MS).exp();
        for (tap, fresh) in [(&mut self.pre, pre_fresh), (&mut self.post, post_fresh)] {
            if fresh {
                // 相隔一个 hop 的滑动窗口，所以突发会被完整分析
                while tap.window.len() >= FFT_SIZE {
                    self.scratch
                        .compute(&tap.window[..FFT_SIZE], rate, &mut tap.display);
                    tap.window.drain(..HOP_SIZE);
                    tap.filled = true;
                }
                // 零填充的部分窗口，直到第一个完整窗口落地
                if !tap.filled && !tap.window.is_empty() {
                    self.scratch.compute(&tap.window, rate, &mut tap.display);
                }
                live = true;
            } else if coasting {
                live |= coast(&mut tap.display, alpha);
            }
            // 惰行宽限期内一个非新鲜的抽头会让曲线保持不动，兄弟抽头仍让帧保持活跃
        }

        if live {
            self.idle = false;
            return Some((
                self.pre.display.clone(),
                self.post.display.clone(),
                clipping,
            ));
        }
        // 最后一帧空曲线，让图表停止绘制
        self.idle = true;
        Some((Vec::new(), Vec::new(), false))
    }
}

/// 把环形缓冲里装的东西搬进抽头的窗口；有内容到达时为 true。
fn drain(tap: &mut TapAnalyzer) -> bool {
    let available = tap.ring.slots();
    if available == 0 {
        return false;
    }
    let Ok(chunk) = tap.ring.read_chunk(available) else {
        return false;
    };
    let (first, second) = chunk.as_slices();
    tap.window.extend_from_slice(first);
    tap.window.extend_from_slice(second);
    chunk.commit_all();
    true
}

/// 没有新音频到达时向下限做 EMA；完全落到下限时返回 false。
fn coast(display: &mut [f32], alpha: f32) -> bool {
    let mut moving = false;
    for db in display {
        let decayed = SPECTRUM_MIN_DB + (*db - SPECTRUM_MIN_DB) * (1.0 - alpha);
        // 把余量直接对齐，让分析器可以转入空闲
        *db = if decayed - SPECTRUM_MIN_DB < 0.25 {
            SPECTRUM_MIN_DB
        } else {
            moving = true;
            decayed
        };
    }
    moving
}

#[cfg(test)]
mod tests {
    use super::*;
    use meliora_playback::dsp::spectrum::{SpectrumTap, spectrum_tap};

    fn push_sine(tap: &mut SpectrumTap, frequency: f64, frames: usize) {
        let plane: Vec<f64> = (0..frames)
            .map(|i| (2.0 * std::f64::consts::PI * frequency * i as f64 / 48_000.0).sin())
            .collect();
        tap.push_pre(std::slice::from_ref(&plane), frames);
    }

    #[test]
    fn sine_peaks_at_its_frequency() {
        let (mut tap, consumer) = spectrum_tap();
        consumer.viewers.fetch_add(1, Ordering::Relaxed);
        let mut analyzer = Analyzer::new(consumer);

        let mut frame = None;
        // EMA 大约需要四个时间常数才能收敛到峰值
        for _ in 0..64 {
            push_sine(&mut tap, 1_000.0, 2_048);
            frame = analyzer.tick(48_000, FRAME_MS);
        }
        let (pre, post, _) = frame.unwrap();

        let peak = pre
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| a.total_cmp(b))
            .map(|(i, _)| i)
            .unwrap();
        let peak_freq = analyzer.scratch.freqs[peak];
        assert!(
            (peak_freq - 1_000.0).abs() < 100.0,
            "peak at {peak_freq} Hz, expected 1 kHz"
        );
        // 满量程正弦在倾斜补偿后接近 0 dB
        assert!(pre[peak] > -10.0, "peak at {} dB", pre[peak]);
        assert!(post.iter().all(|db| *db == SPECTRUM_MIN_DB));
    }

    #[test]
    fn bursts_are_analyzed_in_overlapping_hops() {
        let (mut tap, consumer) = spectrum_tap();
        consumer.viewers.fetch_add(1, Ordering::Relaxed);
        let mut analyzer = Analyzer::new(consumer);

        // 突发前半段有音调，后半段静音
        let tone: Vec<f64> = (0..FFT_SIZE)
            .map(|i| (2.0 * std::f64::consts::PI * 1_000.0 * i as f64 / 48_000.0).sin())
            .collect();
        let silence = vec![0.0; FFT_SIZE];
        tap.push_pre(std::slice::from_ref(&tone), FFT_SIZE);
        tap.push_pre(std::slice::from_ref(&silence), FFT_SIZE);
        analyzer.tick(48_000, FRAME_MS);

        let peak = analyzer
            .pre
            .display
            .iter()
            .cloned()
            .fold(f32::MIN, f32::max);
        assert!(
            peak > SPECTRUM_MIN_DB + 10.0,
            "tone went unanalyzed, peak at {peak} dB"
        );
    }

    #[test]
    fn above_nyquist_stays_on_the_floor() {
        let (mut tap, consumer) = spectrum_tap();
        consumer.viewers.fetch_add(1, Ordering::Relaxed);
        let mut analyzer = Analyzer::new(consumer);

        // 24 kHz 时 bin 只到 12 kHz，14 kHz 以上的点核为空
        for _ in 0..32 {
            push_sine(&mut tap, 1_000.0, 2_048);
            analyzer.tick(24_000, FRAME_MS);
        }
        for (freq, db) in analyzer.scratch.freqs.iter().zip(&analyzer.pre.display) {
            if *freq > 14_000.0 {
                assert!((*db - SPECTRUM_MIN_DB).abs() < 0.01, "{freq} Hz at {db} dB");
            }
        }
    }

    #[test]
    fn display_points_share_the_graph_axis() {
        use crate::ui::equalizer::mapping::freq_to_x;

        let (_tap, consumer) = spectrum_tap();
        let analyzer = Analyzer::new(consumer);
        let freqs = &analyzer.scratch.freqs;
        let xs: Vec<f32> = freqs.iter().map(|freq| freq_to_x(*freq, 700.0)).collect();
        let step = xs[1] - xs[0];
        for pair in xs.windows(2) {
            assert!((pair[1] - pair[0] - step).abs() < 1e-3);
        }
        assert_eq!(xs[0], 0.0);
        assert!((xs[SPECTRUM_POINTS - 1] - 700.0).abs() < 1e-2);
    }

    #[test]
    fn brief_gaps_hold_the_curve_still() {
        let (mut tap, consumer) = spectrum_tap();
        consumer.viewers.fetch_add(1, Ordering::Relaxed);
        let mut analyzer = Analyzer::new(consumer);

        for _ in 0..64 {
            push_sine(&mut tap, 1_000.0, 2_048);
            analyzer.tick(48_000, FRAME_MS);
        }
        let held = analyzer
            .pre
            .display
            .iter()
            .cloned()
            .fold(f32::MIN, f32::max);

        // 短于 COAST_AFTER_FRAMES 的间隙既不发布也不衰减
        for _ in 1..COAST_AFTER_FRAMES {
            assert!(analyzer.tick(48_000, FRAME_MS).is_none());
        }
        assert_eq!(
            analyzer
                .pre
                .display
                .iter()
                .cloned()
                .fold(f32::MIN, f32::max),
            held
        );

        // 被拉长的间隙会启动衰减
        let (pre, ..) = analyzer.tick(48_000, FRAME_MS).unwrap();
        let decayed = pre.iter().cloned().fold(f32::MIN, f32::max);
        assert!(
            decayed < held - 1.0,
            "decayed to {decayed} dB from {held} dB"
        );
    }

    #[test]
    fn post_peaks_above_full_scale_latch_clipping() {
        let (mut tap, consumer) = spectrum_tap();
        consumer.viewers.fetch_add(1, Ordering::Relaxed);
        let mut analyzer = Analyzer::new(consumer);

        let loud = vec![1.5; 2_048];
        tap.push_post(std::slice::from_ref(&loud), 2_048, true);
        let (.., clipping) = analyzer.tick(48_000, FRAME_MS).unwrap();
        assert!(clipping, "over-full-scale post audio did not latch");

        // 保持期过后，安静的音频会释放这个闩
        analyzer.clip_until = Some(Instant::now() - Duration::from_millis(1));
        let quiet = vec![0.5; 2_048];
        tap.push_post(std::slice::from_ref(&quiet), 2_048, true);
        let (.., clipping) = analyzer.tick(48_000, FRAME_MS).unwrap();
        assert!(!clipping, "clip latch never released");
    }

    #[test]
    fn full_scale_audio_does_not_latch_clipping() {
        let (mut tap, consumer) = spectrum_tap();
        consumer.viewers.fetch_add(1, Ordering::Relaxed);
        let mut analyzer = Analyzer::new(consumer);

        // 满量程正弦碰到 1.0 但从不超出
        let plane: Vec<f64> = (0..2_048)
            .map(|i| (2.0 * std::f64::consts::PI * 1_000.0 * i as f64 / 48_000.0).sin())
            .collect();
        for _ in 0..8 {
            tap.push_post(std::slice::from_ref(&plane), 2_048, true);
            let (.., clipping) = analyzer.tick(48_000, FRAME_MS).unwrap();
            assert!(!clipping, "full-scale sine latched the clip indicator");
        }
    }

    #[test]
    fn resampler_scale_overshoot_does_not_latch_clipping() {
        let (mut tap, consumer) = spectrum_tap();
        consumer.viewers.fetch_add(1, Ordering::Relaxed);
        let mut analyzer = Analyzer::new(consumer);

        // 超出满量程 0.4 dB，正是 sinc 重采样器会产生的那种采样间峰值
        tap.push_post(&[vec![1.05; 2_048]], 2_048, true);
        let (.., clipping) = analyzer.tick(48_000, FRAME_MS).unwrap();
        assert!(!clipping, "small overshoot latched the clip indicator");
    }

    #[test]
    fn one_hot_channel_latches_clipping() {
        let (mut tap, consumer) = spectrum_tap();
        consumer.viewers.fetch_add(1, Ordering::Relaxed);
        let mut analyzer = Analyzer::new(consumer);

        // 一只硬声像到极端的、超过满量程的声道在单声道环形缓冲里平均成 0.75
        tap.push_post(&[vec![1.5; 2_048], vec![0.0; 2_048]], 2_048, true);
        let (.., clipping) = analyzer.tick(48_000, FRAME_MS).unwrap();
        assert!(clipping, "per-channel clip hidden by the mono downmix");
    }

    #[test]
    fn dry_rings_coast_to_the_floor_and_go_quiet() {
        let (mut tap, consumer) = spectrum_tap();
        consumer.viewers.fetch_add(1, Ordering::Relaxed);
        let mut analyzer = Analyzer::new(consumer);

        for _ in 0..64 {
            push_sine(&mut tap, 1_000.0, 2_048);
            analyzer.tick(48_000, FRAME_MS);
        }
        // 从 0 dB 惰行衰减到下限，tau 250 ms 需要约 45 帧，再加上那一帧空的
        let mut frames: Vec<_> = (0..160)
            .filter_map(|_| analyzer.tick(48_000, FRAME_MS))
            .collect();
        assert!(frames.len() >= 40, "only {} frames", frames.len());
        let (pre, post, _) = frames.pop().unwrap();
        assert!(pre.is_empty() && post.is_empty());
        assert!(analyzer.tick(48_000, FRAME_MS).is_none());
    }

    #[test]
    fn parked_ticks_decay_at_the_same_wall_clock_rate() {
        let (mut tap, consumer) = spectrum_tap();
        consumer.viewers.fetch_add(1, Ordering::Relaxed);
        let mut analyzer = Analyzer::new(consumer);

        for _ in 0..64 {
            push_sine(&mut tap, 1_000.0, 2_048);
            analyzer.tick(48_000, FRAME_MS);
        }
        // 停放的 tick 一次跑约 7.5 倍长，所以同样的衰减只需约 7.5 分之一的 tick 数
        let mut frames: Vec<_> = (0..30)
            .filter_map(|_| analyzer.tick(48_000, PARKED_FRAME_MS))
            .collect();
        let (pre, post, _) = frames.pop().unwrap();
        assert!(pre.is_empty() && post.is_empty());
    }
}
