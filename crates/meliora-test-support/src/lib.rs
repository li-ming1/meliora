//! 测试支撑件（bin 与各 member 共用的 dev-dependency）：
//! 临时目录、分配计数守卫、固定种子 LCG 和内存合成音频夹具。
//! 库扫描相关夹具由 `meliora_library::testing` 提供。

#![warn(clippy::undocumented_unsafe_blocks)]

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        LazyLock, Mutex, Once,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use camino::Utf8PathBuf;

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// 删不掉的临时目录。`create_test_pool` 返回 `(TestDir, SqlitePool)`，元组按声明序
/// 析构，所以 `TestDir` 先 drop、sqlx 连接池的句柄还开着——Windows 上 `remove_dir_all`
/// 必然失败。改元组顺序要动 145 处调用点，故改为挂起重试：失败先登记，下一次
/// `TestDir::new` 时再删（那时上一个连接池早已关闭）；进程结束前最后那批没人认领，
/// 由 [`sweep_orphaned_test_dirs`] 在下一个进程开工时扫掉。
///
/// 2026-12-19 实测：此前只有进程内重试、跨进程从不认领，%TEMP% 里积了 **3011 个目录 /
/// 929MB**（3.5 天）。残留量是每轮全量测试的尾部累积，不是常量——进程内重试只能
/// 抖掉中途失败的那些，收尾时最后那批永远等不到下一次 `TestDir::new`。
static PENDING_CLEANUP: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// 目录名里的归属标记。有了它，跨进程扫树不必猜前缀，也不可能误删别人的临时目录。
/// 不用「目录内放哨兵文件」：有测试会扫描 `TestDir` 根目录（`claimed_folder_holds_audio`），
/// 多一个文件就改变了被测输入。
const TESTDIR_MARKER: &str = "-meliora-td-";

/// 跨进程残留的清扫门槛：并发跑的另一份测试进程，其目录总是新鲜的，留 30 分钟余量
/// 就不会被误删；连跑多轮时残留也按这个窗口收敛，不再无限增长。
const ORPHAN_MIN_AGE: Duration = Duration::from_secs(30 * 60);

fn retry_pending_cleanup() {
    let Ok(mut pending) = PENDING_CLEANUP.lock() else {
        return;
    };
    pending.retain(|path| fs::remove_dir_all(path).is_err());
}

/// 扫掉上个进程遗留的测试目录。只认带 [`TESTDIR_MARKER`] 的目录名，且只删超过
/// `min_age` 的——拿不到时间戳时按「新鲜」处理，宁可不删、不误删。
fn sweep_orphaned_test_dirs(root: &Path, min_age: Duration) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let marked = path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().contains(TESTDIR_MARKER));
        if !marked {
            continue;
        }
        let stale = fs::metadata(&path)
            .and_then(|meta| meta.modified())
            .map(|modified| modified.elapsed().unwrap_or_default() >= min_age)
            .unwrap_or(false);
        if stale {
            let _ = fs::remove_dir_all(&path);
        }
    }
}

/// 每个进程只扫一次：`TestDir::new` 一轮全量测试要调上百次，每次都遍历 %TEMP%
/// 反而拖慢测试。
fn sweep_orphaned_test_dirs_once() {
    static SWEPT: Once = Once::new();
    SWEPT.call_once(|| sweep_orphaned_test_dirs(&std::env::temp_dir(), ORPHAN_MIN_AGE));
}

pub mod alloc_guard {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    thread_local! {
        static COUNTING: Cell<bool> = const { Cell::new(false) };
        static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
    }

    pub struct CountingAllocator;

    fn record() {
        if COUNTING.with(Cell::get) {
            ALLOCATIONS.with(|count| count.set(count.get() + 1));
        }
    }

    /// 在挂起分配计数的情况下运行 `f`。
    ///
    /// 这是为了阻止其他库的分配被算进 Meliora 自己的解码/转换路径。
    pub fn exempt<T>(f: impl FnOnce() -> T) -> T {
        let was_counting = COUNTING.with(Cell::get);
        COUNTING.with(|counting| counting.set(false));
        let result = f();
        COUNTING.with(|counting| counting.set(was_counting));
        result
    }

    // SAFETY: 所有方法原样转交 `System`（标准库默认分配器），只额外读线程本地
    // 计数器；`System` 满足 GlobalAlloc 契约，转发不改变指针/布局语义。
    unsafe impl GlobalAlloc for CountingAllocator {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            record();
            // SAFETY: `layout` 的有效性由 GlobalAlloc 调用契约保证，原样转交 `System`。
            unsafe { System.alloc(layout) }
        }

        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            record();
            // SAFETY: 同上，`layout` 由调用方按契约给出。
            unsafe { System.alloc_zeroed(layout) }
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            record();
            // SAFETY: 契约保证 `ptr` 来自本分配器、`layout`/`new_size` 合法，原样转交。
            unsafe { System.realloc(ptr, layout, new_size) }
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            // 这些暂时不关心
            // SAFETY: 契约保证 `ptr` 与 `layout` 来自同一分配器的分配，原样转交。
            unsafe { System.dealloc(ptr, layout) }
        }
    }

    pub fn count_allocations<T>(f: impl FnOnce() -> T) -> (T, u64) {
        ALLOCATIONS.with(|count| count.set(0));
        COUNTING.with(|counting| counting.set(true));
        let result = f();
        COUNTING.with(|counting| counting.set(false));
        (result, ALLOCATIONS.with(Cell::get))
    }
}

pub struct TestDir {
    path: PathBuf,
}

impl TestDir {
    pub fn new(prefix: &str) -> Self {
        retry_pending_cleanup();
        sweep_orphaned_test_dirs_once();
        // 每个测试进程唯一：崩溃/被杀留下的残留目录不能带着旧内容复用（Windows
        // 可能拒绝删除，因为 SQLite 句柄尚未关闭）
        static RUN_ID: LazyLock<u32> = LazyLock::new(rand::random);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("{prefix}{TESTDIR_MARKER}{}-{id}", *RUN_ID));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }

    pub fn utf8_path(&self) -> Utf8PathBuf {
        Utf8PathBuf::from_path_buf(self.path.clone()).unwrap()
    }

    pub fn utf8_join(&self, name: &str) -> Utf8PathBuf {
        Utf8PathBuf::from_path_buf(self.path.join(name)).unwrap()
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        if fs::remove_dir_all(&self.path).is_ok() {
            return;
        }
        if let Ok(mut pending) = PENDING_CLEANUP.lock() {
            pending.push(self.path.clone());
        }
    }
}

/// 固定种子的 LCG（Knuth MMIX 常数）：测试与基准里「形状各异但可复现」的输入
/// 都从这里取。不碰运行时随机（失败按种子复现），也不为此引第三方依赖。
///
/// 2026-12-05 之前同一段常数有 6 份手抄，取法还不统一（整个状态、高 32 位、再截
/// 成字节、带取模）。这里是唯一一份，各输出映射与被收编的副本逐位相同——那些
/// 测试里的金标准哈希与基准字节流因此一个都不用改。
pub struct Lcg(u64);

impl Lcg {
    pub const fn new(seed: u64) -> Self {
        Self(seed)
    }

    /// 推进一步，返回整个 64 位状态。
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0
    }

    /// 状态右移 33 位后的低 32 位。
    pub fn next_u32(&mut self) -> u32 {
        (self.next_u64() >> 33) as u32
    }

    /// 状态右移 33 位后的低 8 位。
    pub fn next_u8(&mut self) -> u8 {
        (self.next_u64() >> 33) as u8
    }

    /// `[0, bound)` 内的整数；`bound` 为 0 时恒为 0（不推进状态）。
    pub fn next_below(&mut self, bound: u64) -> u64 {
        if bound == 0 {
            return 0;
        }
        u64::from(self.next_u32()) % bound
    }

    /// 以 `percent`% 的概率为真（`percent` ≥ 100 恒真，为 0 恒假）。
    pub fn chance(&mut self, percent: u8) -> bool {
        self.next_u32() % 100 < u32::from(percent)
    }

    /// `len` 字节的确定性序列，每字节一次 [`Self::next_u8`]。
    pub fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| self.next_u8()).collect()
    }
}

/// 原本放在已删除的 `assets/tests/audio-fixtures` 目录里的音频夹具，改为在内存中
/// 合成。
///
/// 每个容器都从一个手工构造、符合规范的最小"外壳"开始（只有音频帧结构/元数据
/// 块），再用 lofty 自己的标签写入器挂上元数据，因此合成出的字节会走生产所用的
/// 那条读取路径往返。不附带任何二进制夹具文件。
pub mod audio_fixtures {
    use std::io::Cursor;

    use lofty::config::WriteOptions;
    use lofty::file::{AudioFile, TaggedFileExt};
    use lofty::id3::v2::Id3v2Tag;
    use lofty::picture::{MimeType, Picture, PictureType};
    use lofty::prelude::ItemKey;
    use lofty::tag::{Tag, TagExt, TagType};

    /// 返回具名夹具的合成字节。
    ///
    /// `cover.jpg` 是文件夹封面图。每个 `fixture.*` 曲目都带测试要断言的元数据：
    /// 完整那套（title/artist/album artist/album/genre/track 2 of 9/disc 1 of
    /// 3/ISRC/MusicBrainz album id/ReplayGain），并且每个容器都嵌入封面；日期在
    /// `flac/ogg/m4a/wav/aiff/opus`，歌词在 `flac/ogg/m4a/opus`（ID3 的 USLT 帧
    /// 不会被 lofty 归一化成 `Lyrics`，所以 MP3/AAC/WAV/AIFF 从来不暴露歌词，
    /// 与被删除的旧夹具一致）。
    pub fn fixture(name: &str) -> Vec<u8> {
        let (shell, tag_type, id3v23) = match name {
            "fixture.mp3" => (mp3_shell(), TagType::Id3v2, true),
            "fixture.aac" => (aac_shell(), TagType::Id3v2, true),
            "fixture.wav" => (wav_shell(), TagType::Id3v2, false),
            "fixture.aiff" => (aiff_shell(), TagType::Id3v2, false),
            "fixture.flac" => (flac_shell(), TagType::VorbisComments, false),
            "fixture.ogg" => (ogg_vorbis_shell(), TagType::VorbisComments, false),
            "fixture.opus" => (opus_shell(), TagType::VorbisComments, false),
            "fixture.m4a" => (mp4_shell(), TagType::Mp4Ilst, false),
            "cover.jpg" => return cover_jpeg(),
            other => panic!("unknown audio fixture: {other}"),
        };

        let with_date = matches!(
            name,
            "fixture.flac"
                | "fixture.ogg"
                | "fixture.m4a"
                | "fixture.wav"
                | "fixture.aiff"
                | "fixture.opus"
        );
        let with_lyrics = matches!(
            name,
            "fixture.flac" | "fixture.ogg" | "fixture.m4a" | "fixture.opus"
        );

        attach_tag(shell, tag_type, with_date, with_lyrics, id3v23)
    }

    /// 16x16 封面图，编码为 JPEG，供标签与文件夹封面文件使用。
    pub fn cover_jpeg() -> Vec<u8> {
        let image = image::RgbImage::from_pixel(16, 16, image::Rgb([20, 120, 200]));
        let mut encoded = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(image)
            .write_to(&mut encoded, image::ImageFormat::Jpeg)
            .unwrap();
        encoded.into_inner()
    }

    fn attach_tag(
        shell: Vec<u8>,
        tag_type: TagType,
        with_date: bool,
        with_lyrics: bool,
        id3v23: bool,
    ) -> Vec<u8> {
        let mut tag = Tag::new(tag_type);
        tag.insert_text(ItemKey::TrackTitle, "Test Track".to_string());
        tag.insert_text(ItemKey::TrackArtist, "Test Artist".to_string());
        tag.insert_text(ItemKey::AlbumArtist, "Test Album Artist".to_string());
        tag.insert_text(ItemKey::AlbumTitle, "Test Album".to_string());
        tag.insert_text(ItemKey::Genre, "Test Genre".to_string());
        tag.insert_text(ItemKey::TrackNumber, "2".to_string());
        tag.insert_text(ItemKey::TrackTotal, "9".to_string());
        tag.insert_text(ItemKey::DiscNumber, "1".to_string());
        tag.insert_text(ItemKey::DiscTotal, "3".to_string());
        tag.insert_text(ItemKey::Isrc, "QZHB12400001".to_string());
        tag.insert_text(
            ItemKey::MusicBrainzReleaseId,
            "12345678-1234-4234-9234-123456789abc".to_string(),
        );
        tag.insert_text(ItemKey::ReplayGainTrackGain, "-3.21 dB".to_string());
        tag.insert_text(ItemKey::ReplayGainTrackPeak, "0.987654".to_string());
        tag.insert_text(ItemKey::ReplayGainAlbumGain, "-4.56 dB".to_string());
        tag.insert_text(ItemKey::ReplayGainAlbumPeak, "0.876543".to_string());
        if with_date {
            tag.insert_text(ItemKey::RecordingDate, "1995-06-24".to_string());
        }
        if with_lyrics {
            tag.insert_text(ItemKey::Lyrics, "[00:00.00] Test lyrics".to_string());
        }
        tag.push_picture(
            Picture::unchecked(cover_jpeg())
                .pic_type(PictureType::CoverFront)
                .mime_type(MimeType::Jpeg)
                .build(),
        );

        let mut file = Cursor::new(shell);
        let options = if id3v23 {
            WriteOptions::new().use_id3v23(true)
        } else {
            WriteOptions::new()
        };
        if tag_type == TagType::Id3v2 {
            // lofty 0.25.1 的统一 Tag -> ID3v2 转换会静默丢弃
            // `ItemKey::MusicBrainzReleaseId`（它的 TXXX 分支没列这个键，而通用
            // 回退只处理 4 字符帧 id），所以 MusicBrainz 的 TXXX 帧要手工加。
            // 读取端经 "MusicBrainz Album Id" 条目把它映射回来。
            let mut id3 = Id3v2Tag::from(tag);
            id3.insert_user_text(
                "MusicBrainz Album Id".to_string(),
                "12345678-1234-4234-9234-123456789abc".to_string(),
            );
            id3.save_to(&mut file, options)
                .expect("synthesized id3v2 tag must be writable");
        } else {
            let mut tagged = lofty::probe::Probe::new(&mut file)
                .guess_file_type()
                .expect("synthesized container shell must be guessable")
                .read()
                .expect("synthesized container shell must be readable");
            tagged.insert_tag(tag);
            tagged
                .save_to(&mut file, options)
                .expect("synthesized tag must be writable");
        }
        file.into_inner()
    }

    /// 四个 MPEG-1 Layer III 帧（44.1 kHz、128 kbps、单声道、零负载）。
    fn mp3_shell() -> Vec<u8> {
        let mut out = Vec::new();
        for _ in 0..4 {
            out.extend_from_slice(&[0xFF, 0xFB, 0x90, 0xC0]);
            // 帧长：144 * 128000 / 44100 = 417 字节（无填充）
            out.resize(out.len() + 413, 0);
        }
        out
    }

    /// ADTS 流：MPEG-4、AAC-LC、44.1 kHz（索引 4）、立体声、无 CRC。
    fn aac_shell() -> Vec<u8> {
        const PAYLOAD: usize = 100;
        let frame_len: u16 = 7 + PAYLOAD as u16;

        let mut out = Vec::new();
        for _ in 0..3 {
            out.extend_from_slice(&[0xFF, 0xF1]);
            out.push(0x48); // profile 01 (LC) | freq idx 0100 | private 0 | ch[2]
            out.push(0x80 | ((frame_len >> 11) as u8)); // ch[1:0] + flags + len[12:11]
            out.push((frame_len >> 3) as u8); // len[10:3]
            out.push((((frame_len & 0x7) as u8) << 5) | 0x1F); // len[2:0] + buffer fullness
            out.push(0xFC); // buffer fullness + one frame per ADTS packet
            out.resize(out.len() + PAYLOAD, 0);
        }
        out
    }

    /// 最小 RIFF/WAVE：一个 PCM fmt 块加一个小的静音 data 块。
    fn wav_shell() -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(b"WAVE");
        body.extend_from_slice(b"fmt ");
        body.extend_from_slice(&16u32.to_le_bytes());
        body.extend_from_slice(&1u16.to_le_bytes()); // PCM
        body.extend_from_slice(&2u16.to_le_bytes()); // channels
        body.extend_from_slice(&44_100u32.to_le_bytes()); // sample rate
        body.extend_from_slice(&176_400u32.to_le_bytes()); // byte rate
        body.extend_from_slice(&4u16.to_le_bytes()); // block align
        body.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
        body.extend_from_slice(b"data");
        body.extend_from_slice(&8u32.to_le_bytes());
        body.extend_from_slice(&[0u8; 8]);

        let mut out = Vec::with_capacity(8 + body.len());
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend(body);
        out
    }

    /// 最小 FORM/AIFF：一个 COMM 块加一个小的静音 SSND 块。
    fn aiff_shell() -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(b"AIFF");
        body.extend_from_slice(b"COMM");
        body.extend_from_slice(&18u32.to_be_bytes());
        body.extend_from_slice(&2u16.to_be_bytes()); // channels
        body.extend_from_slice(&44_100u32.to_be_bytes()); // sample frames (1 s)
        body.extend_from_slice(&16u16.to_be_bytes()); // sample size
        body.extend_from_slice(&[0x40, 0x0E, 0xAC, 0x44, 0, 0, 0, 0, 0, 0]); // 44100 Hz, 80-bit float
        body.extend_from_slice(b"SSND");
        body.extend_from_slice(&16u32.to_be_bytes()); // offset + block size + data
        body.extend_from_slice(&0u32.to_be_bytes()); // offset
        body.extend_from_slice(&0u32.to_be_bytes()); // block size
        body.extend_from_slice(&[0u8; 8]); // silence

        let mut out = Vec::with_capacity(8 + body.len());
        out.extend_from_slice(b"FORM");
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        out.extend(body);
        out
    }

    /// 只有元数据的 FLAC：`fLaC` 标记 + STREAMINFO（1 秒的 16-bit 立体声
    /// 44.1 kHz，好让元数据里的时长可用）+ 一个空的 PADDING 块。
    fn flac_shell() -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"fLaC");
        // STREAMINFO（类型 0），内容 34 字节，不是最后一块
        out.extend_from_slice(&[0, 0, 0, 34]);
        let mut streaminfo = [0u8; 34];
        streaminfo[0..2].copy_from_slice(&4096u16.to_be_bytes()); // min blocksize
        streaminfo[2..4].copy_from_slice(&4096u16.to_be_bytes()); // max blocksize
        // min/max 帧长保持 0（未知）；MD5 保持 0（未知）
        let packed = (44_100u64 << 44) | (1u64 << 41) | (15u64 << 36) | 44_100u64; // rate/ch/bps/total samples
        streaminfo[10..18].copy_from_slice(&packed.to_be_bytes());
        out.extend_from_slice(&streaminfo);
        // PADDING（类型 1），空，最后一块
        out.extend_from_slice(&[0x81, 0, 0, 0]);
        // 一个裸帧头，没有 subframe。symphonia 在打开时要把 packet 解析器同步到
        // 第一个音频帧，所以只有元数据的流会撞到 EOF 并让 probe 失败。这里用
        // fixed-blocksize 策略：帧号 0、块长码 0xC（即 STREAMINFO 钉住的 4096）、
        // 44.1 kHz / 2 ch / 16 bits、CRC-8 覆盖前面的字节。
        let header = [0xFF, 0xF8, 0xC9, 0x18, 0x00];
        out.extend_from_slice(&header);
        out.push(crc8(&header));
        out
    }

    /// CRC-8，用 ATM/CCITT 多项式（0x07，初值 0），FLAC 帧头正是用它校验的。
    fn crc8(data: &[u8]) -> u8 {
        let mut crc = 0u8;
        for &byte in data {
            crc ^= byte;
            for _ in 0..8 {
                crc = if crc & 0x80 != 0 {
                    (crc << 1) ^ 0x07
                } else {
                    crc << 1
                };
            }
        }
        crc
    }

    /// Ogg Vorbis，带三个强制的头部包（identification、comment、setup 占位）。
    /// lofty 会校验前两个签名。
    fn ogg_vorbis_shell() -> Vec<u8> {
        let mut ident = Vec::new();
        ident.extend_from_slice(b"\x01vorbis");
        ident.extend_from_slice(&0u32.to_le_bytes()); // vorbis version
        ident.push(2); // channels
        ident.extend_from_slice(&44_100u32.to_le_bytes()); // sample rate
        ident.extend_from_slice(&0i32.to_le_bytes()); // bitrate max
        ident.extend_from_slice(&96_000i32.to_le_bytes()); // bitrate nominal
        ident.extend_from_slice(&0i32.to_le_bytes()); // bitrate min
        ident.push(0xB8); // blocksize 2048/256
        ident.push(1); // framing bit

        let mut comment = Vec::new();
        comment.extend_from_slice(b"\x03vorbis");
        comment.extend_from_slice(&7u32.to_le_bytes());
        comment.extend_from_slice(b"meliora");
        comment.extend_from_slice(&0u32.to_le_bytes()); // comment count
        comment.push(1); // framing bit

        let mut setup = Vec::new();
        setup.extend_from_slice(b"\x05vorbis");
        setup.extend_from_slice(&[0; 4]);

        let mut out = Vec::new();
        ogg_page(&mut out, &ident, true, 0);
        ogg_page(&mut out, &comment, false, 1);
        ogg_page(&mut out, &setup, false, 2);
        out
    }

    /// Ogg Opus，带两个强制的头部包。
    fn opus_shell() -> Vec<u8> {
        let mut head = Vec::new();
        head.extend_from_slice(b"OpusHead");
        head.push(1); // version
        head.push(2); // channels
        head.extend_from_slice(&312u16.to_le_bytes()); // pre-skip
        head.extend_from_slice(&48_000u32.to_le_bytes()); // input sample rate
        head.extend_from_slice(&0i16.to_le_bytes()); // output gain
        head.push(0); // channel mapping family

        let mut tags = Vec::new();
        tags.extend_from_slice(b"OpusTags");
        tags.extend_from_slice(&7u32.to_le_bytes());
        tags.extend_from_slice(b"meliora");
        tags.extend_from_slice(&0u32.to_le_bytes()); // comment count

        let mut out = Vec::new();
        ogg_page(&mut out, &head, true, 0);
        ogg_page(&mut out, &tags, false, 1);
        out
    }

    /// 单包 Ogg 页，CRC 正确。
    fn ogg_page(out: &mut Vec<u8>, packet: &[u8], bos: bool, sequence: u32) {
        assert!(
            packet.len() < 255,
            "this builder emits single-segment pages"
        );

        let mut page = Vec::with_capacity(28 + packet.len());
        page.extend_from_slice(b"OggS");
        page.push(0); // stream structure version
        page.push(if bos { 0x02 } else { 0 }); // header type flags
        page.extend_from_slice(&0u64.to_le_bytes()); // granule position
        page.extend_from_slice(&0x1D_C0_DEu32.to_le_bytes()); // bitstream serial
        page.extend_from_slice(&sequence.to_le_bytes());
        page.extend_from_slice(&0u32.to_le_bytes()); // CRC placeholder
        page.push(1); // segment count
        page.push(packet.len() as u8); // segment table
        page.extend_from_slice(packet);

        let crc = ogg_crc(&page);
        page[22..26].copy_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&page);
    }

    /// Ogg 的 CRC：多项式 0x04c11db7，MSB 优先，末尾不取反。
    fn ogg_crc(data: &[u8]) -> u32 {
        let mut crc = 0u32;
        for &byte in data {
            crc ^= u32::from(byte) << 24;
            for _ in 0..8 {
                crc = if crc & 0x8000_0000 != 0 {
                    (crc << 1) ^ 0x04C1_1DB7
                } else {
                    crc << 1
                };
            }
        }
        crc
    }

    /// 最小 MP4：`ftyp` 加一个含音频轨骨架的 `moov`
    /// （`trak > mdia > hdlr(soun) + mdhd`）。lofty 的标签写入器在保存时会补上
    /// `udta > meta > ilst` 这棵树。
    fn mp4_shell() -> Vec<u8> {
        fn atom(ident: &[u8; 4], content: &[u8]) -> Vec<u8> {
            let mut out = Vec::with_capacity(8 + content.len());
            out.extend_from_slice(&((8 + content.len()) as u32).to_be_bytes());
            out.extend_from_slice(ident);
            out.extend_from_slice(content);
            out
        }

        let mut ftyp_content = Vec::new();
        ftyp_content.extend_from_slice(b"isom"); // major brand
        ftyp_content.extend_from_slice(&0x200u32.to_be_bytes()); // minor version
        ftyp_content.extend_from_slice(b"isom"); // compatible brand
        let ftyp = atom(b"ftyp", &ftyp_content);

        let mut hdlr_content = Vec::new();
        hdlr_content.extend_from_slice(&[0; 8]); // version/flags + pre-defined
        hdlr_content.extend_from_slice(b"soun"); // handler type
        let hdlr = atom(b"hdlr", &hdlr_content);

        let mut mdhd_content = Vec::new();
        mdhd_content.extend_from_slice(&[0; 4]); // version 0 + flags
        mdhd_content.extend_from_slice(&[0; 8]); // creation + modification time
        mdhd_content.extend_from_slice(&44_100u32.to_be_bytes()); // timescale
        mdhd_content.extend_from_slice(&44_100u32.to_be_bytes()); // duration (1 s)
        mdhd_content.extend_from_slice(&0x55C4u16.to_be_bytes()); // language "und"
        mdhd_content.extend_from_slice(&[0; 2]); // pre-defined
        let mdhd = atom(b"mdhd", &mdhd_content);

        let mut mdia_content = hdlr;
        mdia_content.extend_from_slice(&mdhd);
        let mdia = atom(b"mdia", &mdia_content);
        let trak = atom(b"trak", &mdia);
        let moov = atom(b"moov", &trak);

        let mut out = ftyp;
        out.extend_from_slice(&moov);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::{Lcg, TestDir};
    use std::{fs, time::Duration};

    /// 序列钉死：收编进来的各处测试带着金标准哈希与基准字节流，常数或输出映射
    /// 一旦被动，先在这里翻。
    #[test]
    fn sequence_is_pinned_to_the_replaced_copies() {
        let mut rng = Lcg::new(1);
        assert_eq!(
            [
                rng.next_u64(),
                rng.next_u64(),
                rng.next_u64(),
                rng.next_u64(),
            ],
            [
                7_806_831_264_735_756_412,
                9_396_908_728_118_811_419,
                11_960_119_808_228_829_710,
                7_062_582_979_898_595_269,
            ]
        );
        // 三种输出映射读的是同一步状态
        assert_eq!(Lcg::new(1).next_u32(), 908_834_774);
        assert_eq!(Lcg::new(1).next_u8(), 214);
        assert_eq!(
            Lcg::new(0x5eed_2026).bytes(6),
            [114, 23, 191, 129, 187, 241]
        );
    }

    /// 不变量：有界取值永远落在界内。反例形态：`bound` 直接拿去取模而没处理 0
    /// （除零 panic），或者映射写成了 `<= bound`（越界一格）。
    #[test]
    fn bounded_values_stay_in_range_for_every_bound() {
        let mut rng = Lcg::new(0x5eed_2026);
        for bound in 1..=64u64 {
            for _ in 0..64 {
                assert!(rng.next_below(bound) < bound);
            }
        }
        assert_eq!(rng.next_below(0), 0);
    }

    #[test]
    fn chance_is_never_at_zero_and_always_at_hundred() {
        let mut rng = Lcg::new(7);
        assert!(!(0..200).any(|_| rng.chance(0)));
        assert!((0..200).all(|_| rng.chance(100)));
        assert!((0..64).any(|_| rng.chance(50)));
        assert!((0..64).any(|_| !rng.chance(50)));
    }

    #[test]
    fn same_seed_replays_and_different_seeds_diverge() {
        assert_eq!(Lcg::new(42).bytes(32), Lcg::new(42).bytes(32));
        assert_ne!(Lcg::new(42).bytes(32), Lcg::new(43).bytes(32));
    }

    /// 跨进程清扫的两条安全线：无归属标记的目录绝不碰，带标记但新鲜的目录也不碰
    /// （那可能是并发跑的另一份测试进程）。
    #[test]
    fn sweep_removes_only_stale_marked_dirs() {
        let root = TestDir::new("sweep-root");
        let marked = root.join(&format!("x{}1-0", super::TESTDIR_MARKER));
        let foreign = root.join("someone-else-1-0");
        fs::create_dir_all(&marked).unwrap();
        fs::create_dir_all(&foreign).unwrap();
        fs::write(marked.join("library.db"), b"x").unwrap();

        // 门槛归零：刚建出来的也算过期，只验证标记筛选与删除动作
        super::sweep_orphaned_test_dirs(root.path(), Duration::ZERO);
        assert!(!marked.exists(), "带归属标记的目录应被扫掉");
        assert!(foreign.exists(), "无标记目录不得删除");

        fs::create_dir_all(&marked).unwrap();
        super::sweep_orphaned_test_dirs(root.path(), Duration::from_secs(3600));
        assert!(marked.exists(), "新鲜的带标记目录必须保留");
    }
}
