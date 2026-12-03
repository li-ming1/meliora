use std::{
    fs,
    path::Path,
    sync::{Mutex, MutexGuard},
};

use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use crate::{
    dsp::spectrum::spectrum_tap,
    events::PlaybackEvent,
    thread::audio_engine::{AudioEngine, EngineCycleResult},
};
use meliora_core::sync::RecoveredMutex;
use meliora_library::testing::register_test_media_providers;

pub fn engine_lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    // 测试间互斥；前序测试 panic 使锁毒化后仍以 into_inner 恢复，套件继续
    // 运行（与 devices/dummy.rs 的锁惯例一致）。
    LOCK.lock_recovered()
}

pub fn configure_dummy_device(rate: u32, bit_format: &str, channels: u16) {
    // 这些变量由 dummy 提供者在设备构造时读取（engine.initialize 那一步）；
    // 在创建引擎之前于本线程直接设置即可，无并发读写之争。清理清单兜底
    // 上个测试遗留的故障/严格格式 knob（error_handling.rs 的兜底纪律所指）。
    unsafe {
        std::env::set_var("MELIORA_DEVICE_PROVIDER", "dummy");
        std::env::set_var("MELIORA_DUMMY_SAMPLE_RATE", rate.to_string());
        std::env::set_var("MELIORA_DUMMY_BIT_FORMAT", bit_format);
        std::env::set_var("MELIORA_DUMMY_CHANNELS", channels.to_string());
        std::env::remove_var("MELIORA_DUMMY_BOUNDED_FRAMES");
        std::env::remove_var("MELIORA_DUMMY_DRAIN_FRAMES");
        std::env::remove_var("MELIORA_DUMMY_DIE_AFTER_FRAMES");
        std::env::remove_var("MELIORA_DUMMY_PERSISTENT_FAULT");
        std::env::remove_var("MELIORA_DUMMY_STRICT_FORMAT");
    }
}

pub fn configure_bounded_device(capacity: usize, drain: usize) {
    unsafe {
        std::env::set_var("MELIORA_DUMMY_BOUNDED_FRAMES", capacity.to_string());
        std::env::set_var("MELIORA_DUMMY_DRAIN_FRAMES", drain.to_string());
    }
}

pub fn configure_device_death(frames: usize) {
    unsafe {
        std::env::set_var("MELIORA_DUMMY_DIE_AFTER_FRAMES", frames.to_string());
    }
    meliora_core::devices::dummy::arm_device_death();
}

/// 模拟默认设备热插拔后的格式变更：改写 dummy 的采样率/声道 env。引擎由测试
/// 单线程驱动，set_var 发生在周期之间，而设备只在 create_stream 时读 env，
/// 无竞态（同 [`configure_dummy_device`] 的既有声明）。
pub fn configure_hotplug_format(rate: u32, channels: u16) {
    unsafe {
        std::env::set_var("MELIORA_DUMMY_SAMPLE_RATE", rate.to_string());
        std::env::set_var("MELIORA_DUMMY_CHANNELS", channels.to_string());
    }
}

/// 新建一个已在 dummy 设备上播放 `path` 的音频引擎，并返回事件接收端
/// （供断言 SampleRateChanged 等播放事件）。
pub fn engine_playing_with_events(path: &Path) -> (AudioEngine, UnboundedReceiver<PlaybackEvent>) {
    register_test_media_providers();

    let (events_tx, events_rx) = unbounded_channel();
    let mut engine = AudioEngine::new(events_tx, spectrum_tap().0);
    engine.initialize().expect("engine initialization failed");
    engine.set_volume(1.0).expect("failed to set volume");
    engine
        .set_replaygain(1.0)
        .expect("failed to set ReplayGain");
    engine
        .open(path, false, None)
        .expect("failed to open the generated test WAV");
    (engine, events_rx)
}

/// 新建一个已在 dummy 设备上播放 `path` 的音频引擎。
pub fn engine_playing(path: &Path) -> AudioEngine {
    engine_playing_with_events(path).0
}

/// 反复调用 `process_cycle` 直到 EOF；遇到致命错误、或 EOF 始终不来就 panic。
/// 返回值是返回 Eof 那一轮的 0 起序号（即 EOF 之前完成的周期数，不含该轮）。
pub fn run_to_eof(engine: &mut AudioEngine, max_cycles: usize) -> usize {
    for cycle in 0..max_cycles {
        match engine.process_cycle() {
            EngineCycleResult::Eof => return cycle,
            // 退避窗内的静默无产出：对 run_to_eof 与 NothingToDo 同义（继续轮询）。
            EngineCycleResult::Continue
            | EngineCycleResult::NothingToDo
            | EngineCycleResult::DeviceBackoff => {}
            EngineCycleResult::FatalError(msg) => panic!("fatal engine error: {msg}"),
        }
    }
    panic!("engine did not reach EOF within {max_cycles} cycles");
}

/// [`write_wav`] 写入 RIFF `fmt ` 块时使用的 WAVE 格式标记。
const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;

pub fn xorshift64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

pub fn constant_signal(frames: usize, channels: usize, value: i16) -> Vec<i16> {
    vec![value; frames * channels]
}

pub fn i16_test_signal(frames: usize, channels: usize) -> Vec<i16> {
    const EDGES: [i16; 6] = [0, i16::MAX, i16::MIN, 1, -1, i16::MIN + 1];
    let mut state = 0x243F_6A88_85A3_08D3;
    (0..frames * channels)
        .map(|i| {
            EDGES
                .get(i)
                .copied()
                .unwrap_or_else(|| (xorshift64(&mut state) & 0xFFFF) as u16 as i16)
        })
        .collect()
}

pub fn f32_test_signal(frames: usize, channels: usize) -> Vec<f32> {
    const EDGES: [f32; 6] = [0.0, 1.0, -1.0, f32::EPSILON, -f32::EPSILON, 0.5];
    let mut state = 0x4528_21E6_38D0_1377;
    (0..frames * channels)
        .map(|i| {
            EDGES.get(i).copied().unwrap_or_else(|| {
                (xorshift64(&mut state) as u32 as i32) as f32 / (i32::MAX as f32 + 1.0)
            })
        })
        .collect()
}

pub fn write_wav_i16(path: &Path, rate: u32, channels: u16, interleaved: &[i16]) {
    let mut data = Vec::with_capacity(interleaved.len() * 2);
    for sample in interleaved {
        data.extend_from_slice(&sample.to_le_bytes());
    }
    write_wav(
        path,
        WAVE_FORMAT_PCM,
        16,
        rate,
        channels,
        &data,
        interleaved.len(),
    );
}

pub fn write_wav_f32(path: &Path, rate: u32, channels: u16, interleaved: &[f32]) {
    let mut data = Vec::with_capacity(interleaved.len() * 4);
    for sample in interleaved {
        data.extend_from_slice(&sample.to_le_bytes());
    }
    write_wav(
        path,
        WAVE_FORMAT_IEEE_FLOAT,
        32,
        rate,
        channels,
        &data,
        interleaved.len(),
    );
}

fn write_wav(
    path: &Path,
    format_tag: u16,
    bits: u16,
    rate: u32,
    channels: u16,
    data: &[u8],
    samples: usize,
) {
    let block_align = channels * bits / 8;
    let byte_rate = rate * u32::from(block_align);
    // fmt 块 + data 块头 +（浮点格式时）fact 块
    let fact_len: u32 = if format_tag == WAVE_FORMAT_IEEE_FLOAT {
        12
    } else {
        0
    };
    let riff_len = 4 + 24 + fact_len + 8 + data.len() as u32;

    let mut out = Vec::with_capacity(riff_len as usize + 8);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_len.to_le_bytes());
    out.extend_from_slice(b"WAVE");

    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&format_tag.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());

    if format_tag == WAVE_FORMAT_IEEE_FLOAT {
        let frames = samples as u32 / u32::from(channels);
        out.extend_from_slice(b"fact");
        out.extend_from_slice(&4u32.to_le_bytes());
        out.extend_from_slice(&frames.to_le_bytes());
    }

    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(data);

    fs::write(path, out).expect("failed to write test WAV");
}
