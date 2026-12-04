pub mod errors;
// 在线音源（酷狗）共用的下载 IO 层。
#[cfg(feature = "online_sources")]
pub mod download;
// 在线音源（酷狗等）使用的 HTTP(S) range 请求媒体源。
#[cfg(feature = "online_sources")]
pub mod http_source;
// 占位形态：播放层的非门控签名（OnlineRefresh / 刷新钩子 / open_stream 参数）
// 引用 MediaUrlRefresh 类型名，online_sources 缺席时模块无真实实现，只需
// 保持类型名与形态（真身见门控侧 http_source.rs:79）。2026-10-06 台账挂账，
// 2026-10-25 清偿——默认 feature 集从"编不过"恢复可编译。
#[cfg(not(feature = "online_sources"))]
pub mod http_source {
    use std::{path::PathBuf, sync::Arc};
    pub type MediaUrlRefresh = Arc<dyn Fn() -> Option<PathBuf> + Send + Sync>;
}
pub mod lofty;
pub mod lookup_table;
pub mod metadata;
pub mod pipeline;
// 远程音源与解码器之间的后台预取。
#[cfg(feature = "online_sources")]
pub mod prefetch;
// 在线音源透明本地磁盘缓存。
#[cfg(feature = "online_sources")]
pub mod audio_cache;
pub mod symphonia;
pub mod text;
pub mod traits;

/// 媒体流式传输共用的 client。连接池让顺序读取保持廉价；
/// 不设整体请求超时，因为一次开放尾的 range 响应要贯穿整首曲子保持打开。
///
/// 属主是 `media` 域而不是 `http_source`：它同时服务流式源、整曲下载与音频缓存，
/// 住在 `http_source` 里会让 `audio_cache` 反向依赖 `http_source` 形成同级模块环
/// （2026-12 模块图扫描）。调优参数的缘由见 `http_source` 的历史注释。
#[cfg(feature = "online_sources")]
static HTTP_CLIENT: std::sync::LazyLock<zed_reqwest::Client> = std::sync::LazyLock::new(|| {
    zed_reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        // 流式传输每首歌换一次主机；不显式设上限时，连接池默认 90 秒空闲
        // keep-alive 且每台主机不限空闲连接数（每条都钉住 hyper 的读缓冲）。
        .pool_max_idle_per_host(1)
        .pool_idle_timeout(std::time::Duration::from_secs(30))
        .user_agent(concat!("Meliora/", env!("CARGO_PKG_VERSION")))
        .build()
        .unwrap_or_else(|error| {
            // 与其他 HTTP client 保持一致：后端拒绝这套调优参数时，
            // 应降级为默认配置，而不是中断播放。
            tracing::warn!(%error, "media: falling back to the default HTTP client");
            zed_reqwest::Client::new()
        })
});

/// 共享 client 的只读访问器：零散的冷路径请求（下载、缓存）复用同一份 rustls
/// 配置与连接池，而不是每次调用重建。client 刻意不带总超时（流式 range
/// 响应要保持打开整曲时长），调用处必须自带 per-request timeout。
#[cfg(feature = "online_sources")]
pub fn shared_http_client() -> &'static zed_reqwest::Client {
    &HTTP_CLIENT
}

/// 音频缓存（audio_cache）与图像缓存（http_source）共用同一条写盘计数闸：累计到
/// 阈值后在阻塞池跑一次有界清扫，跑完重置计数并放开闸。两处曾各写一份逐字节等价
/// 的分支（阈值 / 单飞 / 重置），这种细节分两份就是改一处忘另一处的起点。
///
/// 两个原子量要求 `&'static`：它们会被搬进 `RUNTIME.spawn`，两侧传入的都是模块级
/// static，结构上守恒。
#[cfg(feature = "online_sources")]
pub(crate) fn record_write_and_prune(
    writes_since_prune: &'static std::sync::atomic::AtomicU64,
    prune_running: &'static std::sync::atomic::AtomicBool,
    threshold: u64,
    prune: fn(),
) {
    use std::sync::atomic::Ordering;

    let writes = writes_since_prune.fetch_add(1, Ordering::Relaxed) + 1;
    if writes < threshold {
        return;
    }
    // 已有清扫在跑就直接跳过；清扫结束时计数会被重置。
    if prune_running.swap(true, Ordering::Relaxed) {
        return;
    }
    crate::RUNTIME.spawn(async move {
        let _ = crate::RUNTIME.spawn_blocking(prune).await;
        writes_since_prune.store(0, Ordering::Relaxed);
        prune_running.store(false, Ordering::Relaxed);
    });
}

use std::{borrow::Cow, path::Path};

/// 所有内置 provider 都声明支持的扩展名；两者解析同一批格式。
pub const SUPPORTED_EXTENSIONS: &[&str] = &[
    "ogg", "oga", "aac", "flac", "wav", "mp3", "m4a", "aiff", "opus",
];

/// 图像解码的维度上限（最长边）。4 倍于 4096 源档的余量，正常封面/背景/artwork
/// 远达不到。
const IMAGE_MAX_DIMENSION: u32 = 16384;
/// 图像解码的分配上限。盖住 4096² RGBA（67MB）的 3.8 倍余量；`ImageReader` 默认
/// 是 `no_limits`（vendor/image-trim/src/io/image_reader_type.rs:133），几十 KB
/// 畸形 PNG 声称 65535² 会触发 ~17GB 分配直接 abort（panic=abort 下内存看门狗/
/// 硬上限阀门全部失效）。
const IMAGE_MAX_ALLOC_BYTES: u64 = 256 * 1024 * 1024;

/// 不可信字节（CDN 封面、外挂 artwork、内嵌封面）的统一解码上限。
/// `Limits` 是 `#[non_exhaustive]`，只能从默认值改字段。
pub fn image_decode_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(IMAGE_MAX_DIMENSION);
    limits.max_image_height = Some(IMAGE_MAX_DIMENSION);
    limits.max_alloc = Some(IMAGE_MAX_ALLOC_BYTES);
    limits
}

/// 带维度/分配上限的图像解码，语义同 `image::load_from_memory`；不可信字节的
/// 解码入口一律走这里而不是裸 `load_from_memory`。
pub fn decode_image_limited(data: &[u8]) -> image::ImageResult<image::DynamicImage> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(data)).with_guessed_format()?;
    reader.limits(image_decode_limits());
    reader.decode()
}

/// `path` 承载的是 HTTP(S) URL 而非文件系统位置。
/// 无条件可用：队列元数据与可用性检查都会查它，与编译进哪个在线音源
/// feature 无关。
pub fn is_http_path(path: &Path) -> bool {
    let Some(text) = path.as_os_str().to_str() else {
        return false;
    };
    let bytes = text.as_bytes();
    (bytes.len() >= 7 && bytes[..7].eq_ignore_ascii_case(b"http://"))
        || (bytes.len() >= 8 && bytes[..8].eq_ignore_ascii_case(b"https://"))
}

/// 日志用的媒体路径脱敏：在线流 URL 的路径段本身就是取流能力（拿到即可下载，
/// 直至过期），整条写进轮转日志等于把凭据放进用户可能分享的文件——只保留
/// `scheme://host/….ext`。本地路径原样返回：那是用户自己的文件，排查时恰恰
/// 需要全貌。与 reqwest 错误的 `without_url()`（token 在 query 里）同一卫生
/// 口径。
///
/// 不用于封面 URL：封面路径的尺寸档位（`/stdmusic/2048/`，4096 档已于
/// 2026-11-14 移除）是"背景还是糊"类投诉的判读依据（AGENTS.md 沉浸页背景图
/// 内存契约），且不构成取流能力。
pub fn redact_media_path(path: &str) -> Cow<'_, str> {
    // 前缀判定必须按字节比较：str 数字切片（path[..7]）在非 char boundary
    // 处 panic——本地路径如 D:\音乐\x.mp3 的字节 7 落在多字节字符中间，而
    // release panic=abort 下任何线程 panic 都是全进程终止。与上方
    // is_http_path 字节比较同口径；命中分支的 prefix_len 落在 ASCII 边界，
    // 后续 &path[prefix_len..] 切片安全。
    let bytes = path.as_bytes();
    let prefix_len = if bytes.len() >= 7 && bytes[..7].eq_ignore_ascii_case(b"http://") {
        7
    } else if bytes.len() >= 8 && bytes[..8].eq_ignore_ascii_case(b"https://") {
        8
    } else {
        return Cow::Borrowed(path);
    };
    let rest = &path[prefix_len..];
    let host_end = rest.find('/').unwrap_or(rest.len());
    let host = &rest[..host_end];
    let last_segment = rest[host_end..].rsplit('/').next().unwrap_or_default();
    let stem = last_segment.split(['?', '#']).next().unwrap_or_default();
    let ext = stem.rsplit('.').find(|_| stem.contains('.')).filter(|ext| {
        !ext.is_empty() && ext.len() <= 5 && ext.bytes().all(|b| b.is_ascii_alphanumeric())
    });
    let scheme = &path[..prefix_len];
    match ext {
        Some(ext) => Cow::Owned(format!("{scheme}{host}/….{ext}")),
        None => Cow::Owned(format!("{scheme}{host}/…")),
    }
}

#[cfg(test)]
mod tests {
    use super::redact_media_path;

    #[test]
    fn local_paths_pass_through_unchanged() {
        assert_eq!(
            redact_media_path(r"D:\music\a b.flac"),
            r"D:\music\a b.flac"
        );
        assert_eq!(redact_media_path("/music/sub/a.flac"), "/music/sub/a.flac");
        // 多字节本地路径：字节 7 落在『乐』（字节 6-8）中间，旧代码的 str
        // 数字切片在此 panic；字节比较原样放行
        assert_eq!(redact_media_path(r"D:\音乐\x.mp3"), r"D:\音乐\x.mp3");
        assert_eq!(redact_media_path(""), "");
    }

    #[test]
    fn http_urls_keep_only_host_and_extension() {
        // 路径段（日期目录、两级哈希、文件名里的 id 串）全部是取流能力的一部分
        let redacted = redact_media_path(
            "http://fs.youthandroid2.kugou.com/202610212019/9483acfe5242699b1431979c16589b2d/v3/e3b2a274db3fdde5644b9f2c4c1dd70f/yp/full/ap3116_us840978440_df6ooy58w0ayivrdm0ciwe7r9l_pi411_mx722192798_quflac_pa967177915_ct410100_s2016918262.flac",
        );
        assert_eq!(redacted, "http://fs.youthandroid2.kugou.com/….flac");
    }

    #[test]
    fn https_query_string_and_extensionless_segments() {
        assert_eq!(
            redact_media_path("https://example.com/a/b?token=secret"),
            "https://example.com/…"
        );
        assert_eq!(redact_media_path("http://host/noext/path"), "http://host/…");
        assert_eq!(redact_media_path("http://host"), "http://host/…");
        // 尾段无点号（或"点号在中间段"）时不得把整段当扩展名
        assert_eq!(
            redact_media_path("http://host/a/verylongsegment.mp3/file"),
            "http://host/…"
        );
    }

    #[test]
    fn error_text_embeds_redacted_url_not_full_stream_url() {
        // http_source.rs 错误构造口径：整串 URL 经 redact_media_path 后才嵌
        // 入 anyhow 文本——取流 URL 全文（路径段即凭据）不得落进错误链，
        // MediaError 包装与下游 ?err Debug 字段都原样携带，日志层截不住。
        let text = "https://fs.example.com/20261021/aabbcc/sig_mx722192798.flac?sign=secret";
        let err = anyhow::anyhow!(
            "failed to open '{}': request failed",
            redact_media_path(text)
        );
        let rendered = format!("{err}");
        assert!(rendered.contains("https://fs.example.com/….flac"));
        assert!(!rendered.contains("aabbcc"));
        assert!(!rendered.contains("sig_mx722192798"));
        assert!(!rendered.contains("sign=secret"));

        // 本地路径原样语义保留（排查需要全貌）
        let local = r"D:\music\a b.flac";
        let err = anyhow::anyhow!("invalid track URL '{}': x", redact_media_path(local));
        assert!(format!("{err}").contains(local));
    }
}
