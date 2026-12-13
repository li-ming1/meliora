//! 酷狗 UI 胶水层，供设置分区、搜索面板与歌单页共用：把 JSON 解析成朴素结构体、
//! 渲染二维码图片，以及队列/播放辅助函数。整体受 `kugou` cargo feature 门控。

pub mod download;

pub use download::download_track_ui;

/// 酷狗曲目行本地化后的「下载」标签。只定义一次，i18n 生成器因此绝不会看到
/// 重复的 `KUGOU_DOWNLOAD` 键。
pub fn download_label() -> cntp_i18n::I18nString {
    tr!("KUGOU_DOWNLOAD", "Download")
}

use std::{
    path::PathBuf,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use cntp_i18n::tr;
use gpui::{App, SharedString};
use serde_json::Value;

use crate::ui::{
    library::context_menus::{play_now, queue_item},
    online_common::{
        PlayIntent, claim_fetch, i64_field, parse_pointer_list, settle_fetch, string_field,
        write_pending_fetches,
    },
    online_track_row::OnlineTrackDisplay,
};
use meliora_core::sync::RecoveredRwLock;
use meliora_core::{
    kugou,
    online_sources::kugou::same_kugou_track,
    toasts::{Toast, emit_toast},
};
use meliora_playback::queue::{DataSource, OnlineIdentity, QueueItemData, QueueItemUIData};
use meliora_settings::SettingsGlobal;

// ①步下沉：流注册表（stream map）、播放 URL 获取与 liked 缓存已搬至
// `meliora_core::online_sources::kugou`（A-1 第①步，playback/stats 不再反向依赖
// crate::ui），此处按原可见性再导出，保证 ui 侧全部既有调用点零改动；
// ②步收编（trait 化）时清理这些再导出。
pub use meliora_core::online_sources::kugou::{
    KugouTrackInfo, extract_song_url, fetch_stream_url, liked_set_contains,
    online_track_matching_path, remember_online_track,
};
pub(crate) use meliora_core::online_sources::kugou::{
    LIKED_SET_INIT, fetch_liked_entries, liked_fileids, liked_generation, liked_load_lock,
    liked_set, refresh_liked_set_from_service, store_liked_entries,
};

/// 单个用户歌单。
#[derive(Clone, Debug)]
pub struct KugouPlaylistInfo {
    pub global_collection_id: String,
    /// `/v4/get_list_all_file` 端点用来取本歌单歌曲的数字 `listid`。
    pub listid: i64,
    pub name: SharedString,
    pub count: i64,
}

/// `/ocean/v6/rank/list` 返回的一条榜单条目。抓取时带 `withsong: 0`，
/// 所以条目不含歌曲预览——只有名字和封面。
#[derive(Clone, Debug)]
pub struct KugouRank {
    pub rankid: i64,
    pub name: SharedString,
    pub cover_url: SharedString,
}

/// 歌词服务的搜索关键词：「标题 艺人」，曲目没有艺人时只用标题。
fn lyric_search_keyword(track: &KugouTrackInfo) -> String {
    if track.artist.is_empty() {
        track.title.to_string()
    } else {
        format!("{} {}", track.title, track.artist)
    }
}

/// 第一个同时带这两个字段的 `/candidates` 条目的 `(id, accesskey)`；
/// 服务没有可用候选时为 `None`。
fn first_lyric_candidate(search_body: &Value) -> Option<(String, String)> {
    search_body
        .pointer("/candidates")
        .and_then(Value::as_array)
        .and_then(|items| {
            items.iter().find_map(|candidate| {
                let id = candidate.get("id").and_then(Value::as_str)?;
                let accesskey = candidate.get("accesskey").and_then(Value::as_str)?;
                Some((id.to_string(), accesskey.to_string()))
            })
        })
}

/// 经 `search_lyric` → `lyric_krc`（卡拉OK，含逐字时间戳与译文）为在线曲目取回
/// 可用的歌词，卡拉OK载荷缺失或解密后为空时回退到 `lyric_lrc`。返回应当展示的
/// 歌词来源，服务里这首歌没有歌词时返回 `None`；抓取错误会记录并返回 `None`。
///
/// 这些 HTTP 调用必须在 Tokio 运行时上跑：reqwest 的 DNS 解析器在没有 reactor
/// 运行的时候被 poll 会 panic（"there is no reactor running"），例如从 gpui 的
/// 主线程执行器上调用。那个 panic 会崩掉整个应用，所以请求和所有其他酷狗调用
/// 一样包在 `RUNTIME::spawn` 里。
pub async fn fetch_online_lyric(track: &KugouTrackInfo) -> Option<OnlineLyric> {
    let client = kugou::shared_client();
    let track = track.clone();

    match meliora_core::RUNTIME
        .spawn(async move {
            let keyword = lyric_search_keyword(&track);

            // 在歌词服务里搜索候选
            let search = client
                .search_lyric(&track.hash, &keyword, track.duration)
                .await
                .map_err(|err| err.to_string())?;

            let Some((id, accesskey)) = first_lyric_candidate(&search.body) else {
                return Ok(None);
            };

            // 优先 KRC：在这里解密，然后把明文交上去，UI 侧就不必再解密一次
            let krc = client
                .lyric_krc(&id, &accesskey)
                .await
                .map_err(|err| err.to_string())?;
            if let Some(plain) = crate::ui::lyrics::krc::decrypt_krc(&krc) {
                return Ok(Some(OnlineLyric::Krc(plain)));
            }

            let lrc = client
                .lyric_lrc(&id, &accesskey)
                .await
                .map_err(|err| err.to_string())?;
            Ok::<_, String>((!lrc.is_empty()).then_some(OnlineLyric::Lrc(lrc)))
        })
        .await
    {
        Ok(Ok(lyric)) => lyric,
        Ok(Err(err)) => {
            tracing::debug!("kugou: lyric fetch failed: {err}");
            None
        }
        Err(err) => {
            tracing::debug!("kugou: lyric fetch task failed: {err}");
            None
        }
    }
}

/// 抓取到的在线歌词：普通 LRC 文本，或解密后的 KRC 明文。
#[derive(Clone)]
pub enum OnlineLyric {
    Lrc(String),
    Krc(String),
}

impl OnlineLyric {
    /// 供歌词面板纯文本回退分支使用的可读文本（一行带时间的歌词都解析不出来
    /// 时才用）。
    pub fn describe(&self) -> String {
        match self {
            OnlineLyric::Lrc(text) | OnlineLyric::Krc(text) => text.clone(),
        }
    }
}

/// 在后台领取今日份的免费酷狗 VIP（尽力而为，发射后不管）。登录后调用，
/// 让账号能播整曲；未登录时是空操作。和其他所有酷狗调用一样跑在 Tokio
/// 运行时上。
pub fn claim_daily_vip_async() {
    meliora_core::RUNTIME.spawn(async move {
        // 启动错峰：领取是启动期最不紧急的请求；先让出一下，让扫描/更新器的
        // 流量先走。客户端构造（会话文件读取 + TLS 客户端建立）一并放在错峰
        // 之后——此前它在 spawn 前同步执行，把首帧前的启动装配线程也搭了进去
        // （2026-11-28 启动路径审计；`KugouClient::new` 不可 panic，挪移零
        // 失败模式差异，OnceLock 让其余消费点仍惰性初始化）。
        tokio::time::sleep(Duration::from_secs(2)).await;
        let client = kugou::shared_client();
        use meliora_core::kugou::api::VipClaimOutcome;
        match client.ensure_daily_vip().await {
            VipClaimOutcome::Claimed => {
                tracing::info!("kugou: daily VIP claimed");
                emit_toast(Toast::success(tr!(
                    "KUGOU_VIP_CLAIMED",
                    "Daily VIP claimed"
                )));
            }
            VipClaimOutcome::AlreadyClaimed => {
                tracing::debug!("kugou: VIP already claimed for today");
            }
            VipClaimOutcome::NotLoggedIn => {
                tracing::debug!("kugou: skipping daily VIP claim (not logged in)");
            }
            VipClaimOutcome::Failed { reason } => {
                tracing::warn!("kugou: daily VIP claim failed: {reason}");
                // 每日领取正是维持会员身份的东西；它失败（通常是登录已过期）
                // 恰恰是用户需要当场知道的事，而不是日后才发现 VIP 通道已经死了。
                emit_toast(Toast::warning(tr!(
                    "KUGOU_VIP_CLAIM_FAILED",
                    "Daily VIP claim failed"
                )));
            }
        }
    });
}

/// 从缓存的 `/v1/get_union_vip` 载荷拼出一行简短可读的 VIP 状态，
/// 例如 "VIP · till 2026-08-24" 或 "No VIP"。还没有缓存详情时回退到 "No VIP"。
pub fn vip_status_line() -> SharedString {
    let Some(detail) = kugou::shared_client().vip_detail() else {
        // 本键的带默认值定义点只有这一处；后文重复出现一律走无默认引用形式
        // （i18n 生成器 last-wins，重复定义会在每次构建打 error 噪声）。
        return tr!("KUGOU_NO_VIP", "No VIP").into();
    };

    // 生效的产品住在 `data.busi_vip[]` 下；本端点顶层的 `is_vip` 即便 `busi_vip`
    // 条目正生效也仍为 0，所以会员身份靠扫描产品数组来判定。
    let products = detail
        .pointer("/data/busi_vip")
        .or_else(|| detail.get("busi_vip"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let active: Vec<_> = products
        .iter()
        .filter(|item| item.get("is_vip").and_then(Value::as_i64) == Some(1))
        .collect();
    if active.is_empty() {
        return tr!("KUGOU_NO_VIP").into();
    }

    // 到期日优先取 "concept"（svip）那个产品，取不到再回退到第一个生效的。
    let preferred = active
        .iter()
        .find(|item| item.get("product_type").and_then(Value::as_str) == Some("svip"))
        .unwrap_or(&active[0]);
    let end = preferred
        .get("vip_end_time")
        .and_then(Value::as_str)
        .map(str::to_string);

    match end {
        Some(end) => tr!("KUGOU_VIP_TILL", "VIP · till {{end}}", end = end).into(),
        None => "VIP".into(),
    }
}

/// 艺人的返回形态取决于端点：要么是纯字符串（web 搜索端点上的 `Singer`），
/// 要么是对象数组。
fn artist_field(value: &Value) -> String {
    match value
        .get("Artist")
        .or_else(|| value.get("singer"))
        .or_else(|| value.get("singerinfo"))
        .or_else(|| value.get("author_name"))
        // 酷狗旧端点常见的全小写形态（四轮审计 G7：榜单条目拼写未经实测，
        // 多认一个候选只在其余全部落空时才生效）
        .or_else(|| value.get("singername"))
    {
        Some(Value::String(s)) if !s.is_empty() => return s.clone(),
        Some(Value::Array(items)) => {
            let names: Vec<String> = items
                .iter()
                .filter_map(|item| {
                    item.get("ArtistName")
                        .or_else(|| item.get("name"))
                        .or_else(|| item.get("Name"))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .collect();
            if !names.is_empty() {
                return names.join(", ");
            }
        }
        _ => {}
    }
    string_field(value, &["Singer", "SingerName", "singer_name", "artist"])
}

fn title_field(value: &Value) -> String {
    let mut title = string_field(
        value,
        &["SongName", "songname", "OriSongName", "name", "Name"],
    );
    if title.is_empty() {
        let filename = string_field(value, &["filename", "FileName"]);
        if let Some(stripped) = filename.strip_suffix(".mp3") {
            title = stripped.to_string();
        }
    }
    title
}

/// 专辑名。搜索端点是顶层 `AlbumName` 字符串，歌单（`/v4`）端点嵌在
/// `albuminfo`（无下划线）对象里，榜单（/openapi/kmr/v2/rank/audio）条目嵌在
/// `album_info`（下划线）对象里——与封面提取的 `/album_info/sizable_cover`
/// 同源，两个对象拼写都要认。
fn album_field(value: &Value) -> String {
    for key in ["albuminfo", "album_info"] {
        if let Some(info) = value.get(key).and_then(Value::as_object)
            && let Some(name) = info.get("name").and_then(Value::as_str)
            && !name.is_empty()
        {
            return name.to_string();
        }
    }
    string_field(value, &["AlbumName", "album_name"])
}

fn duration_field(value: &Value) -> i64 {
    let duration = i64_field(value, &["Duration", "duration"]);
    if duration == 0 {
        // 有些端点报的是毫秒而不是秒
        let timelength = i64_field(value, &["Timelength", "timelength", "timelen"]);
        if timelength > 0 {
            return timelength / 1000;
        }
    }
    duration
}

/// 从曲目记录取专辑封面 URL。酷狗 CDN 链接里带一个字面的 `{size}` 占位符
/// （例如 `http://imge.kugou.com/stdmusic/{size}/...`），我们把它替换成固定宽度，
/// 图片才能直接加载。
fn cover_url_field(value: &Value) -> SharedString {
    let raw = string_field(value, &["Image", "img", "cover", "album_pic", "pic"]);
    if raw.is_empty() {
        return SharedString::default();
    }
    SharedString::from(raw.replace("{size}", "256"))
}

/// 混歌曲目 id 在搜索、歌单与榜单端点里的各种候选拼写
/// （PascalCase 旧写法 vs snake_case JSON）。
const MIX_SONG_ID_KEYS: &[&str] = &[
    "MixSongID",
    "mixsong_id",
    "album_audio_id",
    "SongID",
    "mixsongid",
];
const ALBUM_ID_KEYS: &[&str] = &["AlbumID", "album_id"];

/// 解析搜索（`/data/lists`）与歌单（`/data/songs`）端点的曲目数组。没有 hash 的
/// 条目会被跳过。
pub fn parse_tracks(body: &Value, list_pointer: &str) -> Vec<KugouTrackInfo> {
    parse_pointer_list(body, list_pointer, |item| {
        let hash = string_field(item, &["FileHash", "hash"]);
        if hash.is_empty() {
            return None;
        }
        Some(KugouTrackInfo::new(
            SharedString::from(title_field(item)),
            SharedString::from(artist_field(item)),
            SharedString::from(album_field(item)),
            duration_field(item),
            hash,
            i64_field(item, MIX_SONG_ID_KEYS),
            i64_field(item, ALBUM_ID_KEYS),
            cover_url_field(item),
        ))
    })
}

/// 载荷变形哨兵（契约 5，照 `liked_entries_raw` 的先例）：`/data/info` 缺失或
/// 非数组 = 取数失败而非列表为空。同一端点（playlist_tracks）的成功响应恒带
/// 该数组（空歌单也是空数组），缺失即服务端/网络故障——建视图的取数落成空
/// Vec 会把瞬时故障表述成 "This playlist is empty" 且无重试入口。
pub fn require_tracks_payload(body: &Value) -> Result<(), kugou::KugouError> {
    if body
        .pointer("/data/info")
        .and_then(Value::as_array)
        .is_some()
    {
        Ok(())
    } else {
        Err(kugou::KugouError::local(
            "playlist tracks payload malformed (/data/info missing)",
        ))
    }
}

/// 解析榜单列表（`/data/info`）。没有 rankid 的条目会被跳过。
pub fn parse_ranks(body: &Value) -> Vec<KugouRank> {
    parse_pointer_list(body, "/data/info", |item| {
        let rankid = i64_field(item, &["rankid"]);
        if rankid == 0 {
            return None;
        }
        // 榜单端点把封面放在 `img_9` 下，且带 `{size}` 占位符
        let raw_cover = string_field(item, &["img_9", "album_img_9"]);
        let cover_url = if raw_cover.is_empty() {
            cover_url_field(item)
        } else {
            SharedString::from(raw_cover.replace("{size}", "256"))
        };
        Some(KugouRank {
            rankid,
            name: SharedString::from(string_field(item, &["rankname", "name"])),
            cover_url,
        })
    })
}

/// 解析单个曲目对象，容忍搜索、歌单与榜单端点之间的 schema 差异。榜单的音频数据
/// 住在 `deprecated` 下（hash + 毫秒时长），封面在 `album_info` 下。
fn parse_track(item: &Value) -> KugouTrackInfo {
    let audio = item.get("deprecated").unwrap_or(item);
    let album_cover = item
        .pointer("/album_info/sizable_cover")
        .or_else(|| item.get("sizable_cover"))
        .and_then(Value::as_str)
        // 有些端点在封面路径里留下 {size} 占位符
        .map(|url| SharedString::from(url.replace("{size}", "256")))
        .unwrap_or_default();
    // 时长：搜索/歌单端点用秒；榜单把 `deprecated.duration` 装成毫秒，
    // 每日推荐的 `time_length` 用秒
    let duration = {
        let secs = duration_field(item);
        if secs > 0 {
            secs
        } else {
            let deprecated_ms = i64_field(audio, &["Duration", "duration"]);
            if deprecated_ms > 0 {
                deprecated_ms / 1000
            } else {
                i64_field(item, &["time_length"])
            }
        }
    };
    let artist = {
        let direct = artist_field(item);
        if !direct.is_empty() {
            direct
        } else {
            item.get("authors")
                .and_then(Value::as_array)
                .map(|authors| {
                    authors
                        .iter()
                        .filter_map(|a| a.get("author_name").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join(" / ")
                })
                .unwrap_or_default()
        }
    };
    KugouTrackInfo::new(
        SharedString::from(title_field(item)),
        SharedString::from(artist),
        SharedString::from(album_field(item)),
        duration,
        string_field(audio, &["FileHash", "hash"]),
        i64_field(item, MIX_SONG_ID_KEYS),
        i64_field(item, ALBUM_ID_KEYS),
        if album_cover.is_empty() {
            cover_url_field(audio)
        } else {
            album_cover
        },
    )
}

/// 解析单个榜单的歌曲（`/data/songlist`）。
pub fn parse_rank_tracks(body: &Value) -> Vec<KugouTrackInfo> {
    parse_pointer_list(body, "/data/songlist", |item| {
        let track = parse_track(item);
        (!track.hash.is_empty()).then_some(track)
    })
}

/// 解析每日推荐曲目（`/data/song_list`）。
pub fn parse_recommend_tracks(body: &Value) -> Vec<KugouTrackInfo> {
    parse_pointer_list(body, "/data/song_list", |item| {
        let track = parse_track(item);
        (!track.hash.is_empty()).then_some(track)
    })
}

/// 解析用户歌单列表（`/data/info`）。
pub fn parse_playlists(body: &Value) -> Vec<KugouPlaylistInfo> {
    parse_pointer_list(body, "/data/info", |item| {
        let id = match item.get("global_collection_id") {
            Some(Value::String(s)) if !s.is_empty() => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            _ => string_field(item, &["global_collection_id", "specialid"]),
        };
        if id.is_empty() {
            return None;
        }
        Some(KugouPlaylistInfo {
            global_collection_id: id,
            listid: i64_field(item, &["listid", "list_create_listid"]),
            name: SharedString::from(string_field(item, &["name", "Name"])),
            count: i64_field(item, &["count", "total", "m_count"]),
        })
    })
}

async fn fetch_play_url(
    client: &kugou::KugouClient,
    track: &KugouTrackInfo,
    quality: &str,
) -> Option<String> {
    fetch_stream_url(
        client,
        &track.hash,
        track.mix_song_id,
        track.album_id,
        quality,
        // 用户点歌没有外层总预算，维持网关 30s 档（实时档是给播放钩子的 6s 预算
        // 准备的，见 REALTIME_URL_REQUEST_TIMEOUT）。
        None,
    )
    .await
}

/// 队列去重的同曲判定：条目身份是酷狗且与目标曲目同曲（`same_kugou_track`，0 哨兵的
/// 口径只在那一处）。绝不能让 0 参与匹配：否则任意两条无 id 曲目会互配，后取回的 URL
/// 经 `replace_path` 写到别的歌的队列行上、播错音频。
fn queue_item_is_same_kugou_track(id: &OnlineIdentity, mix_song_id: i64) -> bool {
    matches!(
        id,
        OnlineIdentity::Kugou { mix_song_id: existing, .. }
            if same_kugou_track(*existing, mix_song_id)
    )
}

fn play_track(cx: &mut App, track: &KugouTrackInfo, intent: PlayIntent) {
    let quality = cx
        .global::<SettingsGlobal>()
        .model
        .read(cx)
        .playback
        .online_quality
        .as_str()
        .to_string();
    let track = track.clone();
    cx.spawn(async move |cx| {
        // 合并对同一首歌的并发点击：只有第一次点击会抓取并入队；同一窗口内的
        // 后续点击直接丢弃（claim_fetch，与在线胶水层共用）。0 是无 id 哨兵，不能
        // 当去重键——那会把所有无 id 曲目的点击并进同一趟抓取；此时退化为不去重，
        // 连点最多多付一次抓取与一条队列条目（可见、可删），不会写错歌。
        let merge_clicks = track.mix_song_id != 0;
        if merge_clicks {
            let mut dedup = write_pending_fetches();
            if !claim_fetch(&mut dedup, track.mix_song_id, intent, Instant::now()) {
                return;
            }
        }
        tracing::info!(
            title = %track.title,
            hash = %track.hash,
            "kugou play_track: fetching play URL"
        );

        let client = kugou::shared_client();
        let fetch_track = track.clone();
        let request = meliora_core::RUNTIME
            .spawn(async move { fetch_play_url(&client, &fetch_track, &quality).await })
            .await;

        let Some(url) = request.ok().flatten() else {
            // 只清掉「已在途」标记：失败的抓取必须能在下一次点击时重试。未参与
            // 合并（id=0）时不碰表——只在参与了去重时才动它的条目。
            if merge_clicks {
                write_pending_fetches().in_flight.remove(&track.mix_song_id);
            }
            tracing::warn!(hash = %track.hash, "kugou play_track: no playable URL in response");
            emit_toast(Toast::warning(tr!(
                "KUGOU_NO_URL",
                "KuGou returned no playable URL for this track"
            )));
            return;
        };
        tracing::info!(
            hash = %track.hash,
            url = %meliora_core::media::redact_media_path(&url),
            "kugou play_track: got play URL"
        );

        // 记住 URL → 曲目的映射，歌词视图才能给正在跑的 HTTP 流解析歌词
        remember_online_track(url.clone(), track.clone());

        cx.update(|cx| {
            // 重复点击同一曲目绝不能在队列里堆出重复条目：这首在线曲目的条目
            // 若已存在，就地刷新它（会过期的）URL 并跳转过去。
            let queue_data = cx
                .global::<crate::ui::models::Models>()
                .queue
                .read(cx)
                .data
                .clone();
            // 条目身份走结构化 OnlineIdentity 而非 URL 文本解析：`find("_mx")`
            // 取首次出现的启发式对 URL 布局脆弱，误判会把新 URL 经 replace_path
            // 写到别的歌上。远古会话恢复的条目 identity=None，不命中只是多插
            // 一条而非错写（一次性迁移边界，可接受）。
            let existing = queue_data.read_recovered().iter().position(|item| {
                item.online_identity()
                    .is_some_and(|id| queue_item_is_same_kugou_track(id, track.mix_song_id))
            });

            if let Some(index) = existing {
                // 在写锁下重新检查（自上面那次读以来队列可能已变化）：只有该索引
                // 处的条目仍是同一首曲目时才刷新，否则一次交错的变更会让这个 URL
                // 落到别的歌上。
                let mut guard = queue_data.write_recovered();
                let entries = Arc::make_mut(&mut guard);
                let same_track = entries.get(index).is_some_and(|item| {
                    item.online_identity()
                        .is_some_and(|id| queue_item_is_same_kugou_track(id, track.mix_song_id))
                });
                let replaced = same_track
                    && entries
                        .get_mut(index)
                        .map(|item| item.replace_path(PathBuf::from(&url)))
                        .is_some();
                if !replaced {
                    tracing::warn!(
                        index,
                        "kugou play_track: queue item changed before URL refresh"
                    );
                }

                if replaced {
                    if matches!(intent, PlayIntent::Now) {
                        cx.global::<meliora_playback::interface::PlaybackInterface>()
                            .jump(index);
                    }
                    return;
                }
                // 身份已经漂移：往下走，插入一个全新条目
            }

            let item = online_queue_item(url, &track);

            match intent {
                PlayIntent::Now => play_now(cx, item),
                PlayIntent::Queue => queue_item(cx, item),
            }
        });

        if merge_clicks {
            let mut dedup = write_pending_fetches();
            settle_fetch(&mut dedup, track.mix_song_id, intent, Instant::now());
        }
    })
    .detach();
}

/// 取 `track` 的播放 URL 并开始播放。
pub fn play_track_now(cx: &mut App, track: &KugouTrackInfo) {
    play_track(cx, track, PlayIntent::Now);
}

fn online_queue_item(url: String, track: &KugouTrackInfo) -> QueueItemData {
    QueueItemData::with_ui_data(
        PathBuf::from(url),
        QueueItemUIData {
            album_id: None,
            name: Some(track.title.clone()),
            artist_name: Some(track.artist.clone()),
            source: DataSource::Metadata,
            // 端点缺时长时 `duration_field` 返回 0；`Some(0)` 会让 known_duration
            // 固定为 0、永不进入 pending，队列行永久显示 0:00。0 必须映射为未知。
            duration: (track.duration > 0).then_some(track.duration),
            cover_url: (!track.cover_url.is_empty()).then(|| track.cover_url.clone()),
        },
    )
    .with_online_identity(OnlineIdentity::Kugou {
        hash: track.hash.clone(),
        mix_song_id: track.mix_song_id,
        album_id: track.album_id,
    })
}

/// 「加入喜欢」响应体的成功判定：`error_code=0` 且 `status=1`。缓存 insert 与
/// toast 分两步消费同一个判定（insert 要先过串行锁，见 like_track_with_result）。
fn like_response_ok(body: &Value) -> bool {
    body.get("error_code").and_then(Value::as_i64) == Some(0)
        && body.get("status").and_then(Value::as_i64) == Some(1)
}

/// 把 `track` 加入酷狗「我喜欢」歌单（listid 2）并把结果做成 toast。
/// 请求和其他所有酷狗调用一样跑在 Tokio 运行时上。
///
/// `on_result` 收到服务端结果（成功 = true），供乐观 UI 在失败时回滚；回调在
/// UI 线程的 `cx.update` 里执行。点赞入口只有这一种形态——回滚机制只有一套，
/// 不得再加不报结果的包装（2026-12-12 把两个发现视图的最后两个调用点迁走后删除）。
pub fn like_track_with_result(
    cx: &mut App,
    track: &KugouTrackInfo,
    on_result: impl FnOnce(bool, &mut App) + 'static,
) {
    let track = track.clone();
    cx.spawn(async move |cx| {
        // 契约 3 双防线之 generation 侧（开工前捕获）：换号落在请求在途期间的
        // 话，spawn 会拿新账号 token 把歌加进新账号的喜欢列表，旧账号的 hash
        // 也会污染已清空的本地集合。失配整单放弃（R29 补齐存量写入点的第二道）。
        let generation = liked_generation();
        let client = kugou::shared_client();
        let name = track.title.to_string();
        let hash = track.hash.clone();
        let album_id = track.album_id;
        let mixsongid = track.mix_song_id;
        let request = if liked_generation() != generation {
            tracing::warn!(hash = %hash, "kugou like cancelled: account switched mid-flight");
            Ok(Err(kugou::KugouError::local("account switched")))
        } else {
            meliora_core::RUNTIME
                .spawn(async move {
                    client
                        .playlist_add_songs(2, &[(name, hash, album_id, mixsongid)])
                        .await
                })
                .await
        };

        // 先判定结果：本地缓存的 insert 要在 async 上下文里经串行锁
        // （liked_load_lock）落地，而 toast 的 cx.update 是同步闭包，两步拆开。
        let liked = matches!(&request, Ok(Ok(response)) if like_response_ok(&response.body));
        if liked {
            // 锁序（A1）：不持锁直接 insert 会被在途整份抓取完成后的整表替换抹掉
            // 刚点亮的 hash（INIT 已 true，不会自动重拉）——insert 必须等锁释放后
            // 落地，与整表替换串行化。
            let _guard = liked_load_lock().lock().await;
            // 世代比对与 insert 同持 set 写守卫（invalidate 的清空+递增也持同一
            // 把锁——两条路径由此真正互斥，照 store_liked_entries 的原子点）。
            let mut set = liked_set().write_recovered();
            if liked_generation() == generation {
                set.insert(track.hash.clone());
            }
        }

        cx.update(|cx| {
            on_result(liked, cx);
            match request {
                Ok(Ok(response)) => {
                    if liked {
                        emit_toast(Toast::success(tr!(
                            "KUGOU_LIKE_ADDED",
                            "Added to your KuGou liked songs"
                        )));
                    } else {
                        let err = response
                            .body
                            .get("error_msg")
                            .or_else(|| response.body.get("errmsg"))
                            .and_then(Value::as_str)
                            .unwrap_or("unknown error")
                            .to_string();
                        emit_toast(Toast::warning(tr!(
                            "KUGOU_LIKE_FAILED",
                            "Could not like track: {{err}}",
                            err = err
                        )));
                    }
                }
                Ok(Err(err)) => {
                    emit_toast(Toast::warning(tr!(
                        "KUGOU_LIKE_FAILED",
                        err = err.to_string()
                    )));
                }
                Err(err) => {
                    emit_toast(Toast::error(tr!(
                        "KUGOU_LIKE_TASK_FAILED",
                        "Like request failed: {{err}}",
                        err = err.to_string()
                    )));
                }
            }
        });
    })
    .detach();
}

/// 取 `track` 的播放 URL 并追加到队列。
pub fn queue_track(cx: &mut App, track: &KugouTrackInfo) {
    play_track(cx, track, PlayIntent::Queue);
}

/// 在后台发起一次收藏集刷新。用户打开酷狗「我喜欢」歌单时调用，让播放栏的星标
/// 对这些曲目立刻准确。
///
/// 由 `online_common::prime_online_liked_cache` 内联而来（2026-10-15）：共享体的
/// 两个闭包参数从来只是注入本模块自己的锁与刷新函数，只剩一个提供方之后它们
/// 就是纯间接层（§12）。
pub fn prime_liked_cache() {
    meliora_core::RUNTIME.spawn(async {
        // 启动分阶段：等过首帧窗口再发出这次整份收藏列表的预热，与更新器的
        // 启动延迟同一纪律——这是后台预热，不是首帧工作。
        tokio::time::sleep(Duration::from_secs(2)).await;
        // 与 `online_track_is_liked` 里的惰性加载用同一把锁，这样两个入口
        // 不可能各自把整份收藏列表抓一遍。
        let _guard = liked_load_lock().lock().await;
        refresh_liked_set_from_service().await;
    });
}

/// `hash` 是否已在用户的酷狗「我喜欢」列表里。缓存一旦预热就用它；只有第一次
/// 才回退到网络刷新。并发的首次查询合并为一次抓取：后来者在 `liked_load_lock`
/// 上等待，然后读第一个加载者产出的结果；加载失败时不置初始化旗标，
/// 让后续查询重试。
pub async fn online_track_is_liked(hash: &str) -> bool {
    let hash = hash.to_string();
    if !LIKED_SET_INIT.load(Ordering::Relaxed) {
        let _guard = liked_load_lock().lock().await;
        // 在锁下重新检查：把缓存预热好的那次查询可能已在我们等待期间完成。
        if !LIKED_SET_INIT.load(Ordering::Relaxed) {
            refresh_liked_set_from_service().await;
        }
    }
    liked_set_contains(&hash)
}

/// 把 `track` 从用户的酷狗「我喜欢」列表里移除并把结果做成 toast。
/// 请求和其他所有酷狗调用一样跑在 Tokio 运行时上。
///
/// `on_result` 收到服务端结果（成功 = true），供乐观 UI 在失败时回滚。
pub fn unlike_track_with_result(
    cx: &mut App,
    track: &KugouTrackInfo,
    on_result: impl FnOnce(bool, &mut App) + 'static,
) {
    let track = track.clone();
    cx.spawn(async move |cx| {
        // 契约 3 双防线之 generation 侧（开工前捕获）：换号落在 fileid 解析或
        // 请求在途期间的话，playlist_remove_songs 会拿新账号 token 去删旧账号
        // 解析出的 fileid——把那首歌从新账号的喜欢列表里删掉。失配整单放弃
        // （R29 补齐存量写入点的第二道）。
        let generation = liked_generation();
        let client = kugou::shared_client();
        let hash = track.hash.clone();
        // fileid 通常就在上一次整份收藏抓取预热好的缓存里；只有未命中
        // （此后在别的设备上点过赞，或缓存从未预热）才要付一次新的分页抓取。
        //
        // 先把缓存查找绑到一个局部变量上：若直接作 `match` 的 scrutinee，
        // RwLock 守卫这个临时量会活过整个 match——穿过 `None` 分支里那次网络
        // `.await`——于是整次抓取期间收藏状态的写入方都会被饿死
        // （clippy::await_holding_lock）。
        let cached = liked_fileids().read_recovered().get(&hash).copied();
        let fileid = match cached {
            Some(fid) => Some(fid),
            None => {
                // 未命中才付整份分页抓取。锁序（A1）：抓取 + 整表替换与
                // refresh_liked_set_from_service / like_track_with_result 的缓存改动共用
                // liked_load_lock 串行——不持锁的整表替换会抹掉并发落地的单点
                // 改动；等锁期间也可能已有别的路径把 fileid 预热好，锁下重查
                // （重查结果同样绑局部：守卫作 scrutinee 会活过 else 分支的
                // `.await`，饿死抓取期间的写入方）。
                let _guard = liked_load_lock().lock().await;
                let warmed = liked_fileids().read_recovered().get(&hash).copied();
                match warmed {
                    Some(fid) => Some(fid),
                    None => {
                        // 世代在抓取开工前捕获：抓取期间发生换号/登出则整份丢弃
                        // （A1 世代守卫，见 store_liked_entries）。
                        let generation = liked_generation();
                        fetch_liked_entries().await.and_then(|entries| {
                            let found = entries.iter().find(|(h, _)| *h == hash).map(|(_, f)| *f);
                            store_liked_entries(entries, generation);
                            found
                        })
                    }
                }
            }
        };

        let request = if liked_generation() != generation {
            tracing::warn!(hash = %hash, "kugou unlike cancelled: account switched mid-flight");
            Ok(Err(kugou::KugouError::local("account switched")))
        } else {
            match fileid {
                Some(fid) => meliora_core::RUNTIME
                    .spawn(async move { client.playlist_remove_songs(2, &[fid]).await })
                    .await
                    .map(|result| result.map(|_| true)),
                // 在抓到的分页里没找到（或抓取本身失败、没产出候选）；按移除成功处理。
                // 列表超出 10 页抓取窗口时服务端可能仍留着这条收藏，所以在日志里留痕。
                None => {
                    tracing::warn!(
                        hash = %hash,
                        "kugou unlike: fileid not found in fetched liked pages; \
                         treating as already removed (cache may be incomplete)"
                    );
                    Ok(Ok(true))
                }
            }
        };

        // 先判定结果：本地缓存的 remove 要在 async 上下文里经串行锁落地，
        // toast 的 cx.update 是同步闭包，两步拆开。
        let removed = matches!(&request, Ok(Ok(_)));
        if removed {
            // 锁序（A1）：remove 也要与在途整份抓取串行——抓取的快照早于服务端
            // 移除时，整表替换会把刚移除的 hash 写回来（星标复亮）。
            let _guard = liked_load_lock().lock().await;
            // 世代比对与 remove 同持 set 写守卫（invalidate 的清空+递增也持同一
            // 把锁——两条路径由此真正互斥，照 store_liked_entries 的原子点）。
            let mut set = liked_set().write_recovered();
            if liked_generation() == generation {
                set.remove(&hash);
                liked_fileids().write_recovered().remove(&hash);
            }
        }

        cx.update(|cx| {
            on_result(removed, cx);
            match request {
                Ok(Ok(_)) => emit_toast(Toast::success(tr!(
                    "KUGOU_LIKE_REMOVED",
                    "Removed from your KuGou liked songs"
                ))),
                Ok(Err(err)) => emit_toast(Toast::warning(tr!(
                    "KUGOU_LIKE_REMOVED_FAILED",
                    "Could not unlike track: {{err}}",
                    err = err.to_string()
                ))),
                Err(err) => emit_toast(Toast::error(tr!(
                    "KUGOU_UNLIKE_TASK_FAILED",
                    "Unlike request failed: {{err}}",
                    err = err.to_string()
                ))),
            }
        });
    })
    .detach();
}

impl OnlineTrackDisplay for KugouTrackInfo {
    fn title(&self) -> &SharedString {
        &self.title
    }
    fn artist(&self) -> &SharedString {
        &self.artist
    }
    fn album(&self) -> &SharedString {
        &self.album
    }
    fn cover_url(&self) -> &SharedString {
        &self.cover_url
    }
    fn duration_secs(&self) -> i64 {
        self.duration
    }
    fn download_label() -> cntp_i18n::I18nString {
        download_label()
    }
    fn artist_album_label(&self) -> Option<&SharedString> {
        self.cached_artist_album_label()
    }
    fn duration_label(&self, pad_minutes: bool) -> SharedString {
        self.cached_duration_label(pad_minutes).clone()
    }
    fn detail_label(&self) -> SharedString {
        self.cached_detail_label().clone()
    }
}

/// `parse_tracks` 成本基准。为什么存在：每个在线页面都把它的 JSON 投影成
/// `KugouTrackInfo`，而且是在 `this.update(cx, …)` **里面**——即 gpui 主线程
/// （`ui/library/kugou_playlists.rs` 的分页取曲与单曲解析、`ui/search/model.rs`
/// 的在线搜索；榜单页另走 `parse_rank_tracks`，它也在主线程）——
/// 只有网络 `.json()` 那一跳在线程外。准则 §3 禁止在渲染线程上解析，但 §1 禁止
/// 没有数字就动手，所以这里把它测出来。两种 schema 框住现实：乐观的一种是每个
/// 字段都在第一个候选键上命中，悲观的一种是把候选列表走到最后一种拼写
/// （且 `duration` 以毫秒的*数字字符串*送达，迫使解析一次）。
#[cfg(test)]
mod parse_costs {
    use super::*;

    const PAGE: usize = 100;
    const ROUNDS: usize = 300;

    /// 填充键用来顶替真实酷狗曲目对象里除了我们读的那些之外还带的约 20 个字段：
    /// 它们决定对象 map 的规模，而 `BTreeMap` 的查找开销正是随这个规模变化的。
    const FILLER: &[&str] = &[
        "KSR_DECODE",
        "MVhash",
        "PubTime",
        "ownercount",
        "sourceid",
        "typesong",
        "res_groupid",
        "ftitle",
        "FNVAudio",
        "a_id",
        "user_id",
        "is_vip",
        "pay_type",
        "album_status",
        "singerId",
        "bytes",
        "_nr",
        "_rk",
    ];

    fn object(pairs: &[(&str, Value)]) -> Value {
        let mut map = serde_json::Map::new();
        for (key, value) in pairs {
            map.insert((*key).to_owned(), value.clone());
        }
        for (i, key) in FILLER.iter().enumerate() {
            map.insert((*key).to_owned(), Value::String(format!("v{i}")));
        }
        Value::Object(map)
    }

    fn text(value: impl Into<String>) -> Value {
        Value::String(value.into())
    }

    fn number(value: i64) -> Value {
        Value::Number(value.into())
    }

    fn fixture(pascal: bool) -> Value {
        let cover = "http://imgtest.kugou.com/get?cover={size}&hash=abc";
        let items = (0..PAGE)
            .map(|i| {
                if pascal {
                    let artist = Value::Array(vec![object(&[(
                        "ArtistName",
                        text(format!("歌手 {}", i % 40)),
                    )])]);
                    object(&[
                        ("FileHash", text("9ae8bf8fa997c0c4bc68fa6342cb85b7")),
                        ("SongName", text(format!("轨道 {i} 的歌名"))),
                        ("Artist", artist),
                        ("AlbumName", text(format!("专辑 {}", i % 12))),
                        ("Duration", number(180 + i as i64)),
                        ("Image", text(cover)),
                        ("MixSongID", number(1_000_000 + i as i64)),
                        ("AlbumID", number(500_000 + i as i64)),
                    ])
                } else {
                    object(&[
                        ("hash", text("9ae8bf8fa997c0c4bc68fa6342cb85b7")),
                        ("name", text(format!("轨道 {i} 的歌名"))),
                        ("author_name", text(format!("歌手 {}", i % 40))),
                        ("album_name", text(format!("专辑 {}", i % 12))),
                        ("timelength", text(format!("{}", (180 + i) * 1000))),
                        ("pic", text(cover)),
                        ("mixsongid", number(1_000_000 + i as i64)),
                        ("album_id", number(500_000 + i as i64)),
                    ])
                }
            })
            .collect::<Vec<_>>();
        let mut info = serde_json::Map::new();
        info.insert("info".to_owned(), Value::Array(items));
        let mut data = serde_json::Map::new();
        data.insert("data".to_owned(), Value::Object(info));
        Value::Object(data)
    }

    fn report(label: &str, body: &Value) {
        let mut microseconds = Vec::with_capacity(ROUNDS);
        let mut items = 0usize;
        for round in 0..ROUNDS {
            let started = std::time::Instant::now();
            let parsed = parse_tracks(body, "/data/info");
            let elapsed = started.elapsed().as_micros() as u64;
            items += parsed.len();
            // 第 0 轮跑在冷的分配器/分支布局上。
            if round > 0 {
                microseconds.push(elapsed);
            }
        }
        microseconds.sort_unstable();
        let at = |p: usize| microseconds[microseconds.len() * p / 100];
        println!(
            "parse_tracks page={PAGE} schema={label} min={}us p50={}us p95={}us max={}us items={items}",
            at(0),
            at(50),
            at(95),
            microseconds[microseconds.len() - 1],
        );
    }

    #[test]
    #[ignore = "cost bench: JSON projection of one online page, explicit run only"]
    fn report_online_page_parse_costs() {
        report("pascal_first_hit", &fixture(true));
        report("snake_last_hit", &fixture(false));
    }
}

#[cfg(test)]
mod queue_dedup_tests {
    use super::*;

    fn identity(mix_song_id: i64) -> OnlineIdentity {
        OnlineIdentity::Kugou {
            hash: format!("hash-{mix_song_id}"),
            mix_song_id,
            album_id: 0,
        }
    }

    /// 0 是端点省略 id 时的哨兵：两条无 id 曲目绝不互配——否则后取回的 URL 会经
    /// `replace_path` 写到别的歌的队列行上（播错音频），这正是该守卫要堵的洞。
    #[test]
    fn zero_mix_song_id_never_matches() {
        // 双方任一侧是 0 都不互配（含 0==0：两条不同的无 id 曲目）。
        assert!(!queue_item_is_same_kugou_track(&identity(0), 0));
        assert!(!queue_item_is_same_kugou_track(&identity(0), 42));
        assert!(!queue_item_is_same_kugou_track(&identity(42), 0));
        // 非 0 且相等才命中；不相等不命中。
        assert!(queue_item_is_same_kugou_track(&identity(42), 42));
        assert!(!queue_item_is_same_kugou_track(&identity(42), 43));
    }
}

#[cfg(test)]
mod parse_fixtures {
    //! 解析纯函数的 fixture 钉子：服务端字段/pointer 变更时，榜单/歌单/推荐
    //! 「静默渲染为空」这类事故在这里第一时间爆红（十五轮测试缺口矩阵的高危项）。
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_tracks_reads_search_shape_skips_hashless_and_parses_string_ids() {
        let body = json!({
            "data": { "lists": [
                {
                    "FileHash": "ABC123",
                    "SongName": "歌名",
                    "Singer": "歌手",
                    "AlbumName": "专辑",
                    "Duration": 245,
                    "MixSongID": 42,
                    // AlbumID 在部分端点是数字字符串，i64_field 需接住
                    "AlbumID": "77",
                    "Image": "http://cover/{size}.jpg"
                },
                { "SongName": "无 hash 的条目必须被丢弃" }
            ]}
        });
        let tracks = parse_tracks(&body, "/data/lists");
        assert_eq!(tracks.len(), 1, "无 hash 条目应被跳过");
        let t = &tracks[0];
        assert_eq!(t.hash, "ABC123");
        assert_eq!(t.title, "歌名");
        assert_eq!(t.artist, "歌手");
        assert_eq!(t.album, "专辑");
        assert_eq!(t.duration, 245);
        assert_eq!(t.mix_song_id, 42);
        assert_eq!(t.album_id, 77);
        assert_eq!(t.cover_url, "http://cover/256.jpg");
    }

    #[test]
    fn parse_ranks_skips_rankid_zero_and_replaces_cover_size() {
        let body = json!({
            "data": { "info": [
                { "rankid": 0, "rankname": "坏条目" },
                { "rankid": 5, "rankname": "飙升榜", "img_9": "http://x/{size}.png" }
            ]}
        });
        let ranks = parse_ranks(&body);
        assert_eq!(ranks.len(), 1);
        assert_eq!(ranks[0].rankid, 5);
        assert_eq!(ranks[0].name, "飙升榜");
        assert_eq!(ranks[0].cover_url, "http://x/256.png");
    }

    #[test]
    fn parse_rank_tracks_reads_deprecated_layer() {
        // 榜单条目：hash/毫秒时长在 deprecated 层，封面在 album_info（G1 修复的
        // album_field 也要能从这里取到专辑名），歌手走 authors 兜底
        let body = json!({
            "data": { "songlist": [
                {
                    "deprecated": { "FileHash": "RANKHASH", "Duration": 245000 },
                    "album_info": { "sizable_cover": "http://c/{size}.jpg", "name": "榜单专辑" },
                    "authors": [ { "author_name": "榜单歌手" } ],
                    "name": "榜单歌名",
                    "mixsongid": 99,
                    "album_id": 7
                },
                { "name": "无 hash" }
            ]}
        });
        let tracks = parse_rank_tracks(&body);
        assert_eq!(tracks.len(), 1);
        let t = &tracks[0];
        assert_eq!(t.hash, "RANKHASH");
        assert_eq!(t.title, "榜单歌名");
        assert_eq!(t.artist, "榜单歌手");
        assert_eq!(t.album, "榜单专辑");
        assert_eq!(t.duration, 245, "毫秒→秒");
        assert_eq!(t.mix_song_id, 99);
        assert_eq!(t.cover_url, "http://c/256.jpg");
    }

    #[test]
    fn parse_recommend_tracks_reads_time_length_shape() {
        let body = json!({
            "data": { "song_list": [
                {
                    "songname": "推荐曲",
                    "author_name": "推荐歌手",
                    "time_length": 200,
                    "hash": "RH",
                    "sizable_cover": "http://r/256.jpg"
                }
            ]}
        });
        let tracks = parse_recommend_tracks(&body);
        assert_eq!(tracks.len(), 1);
        let t = &tracks[0];
        assert_eq!(t.hash, "RH");
        assert_eq!(t.title, "推荐曲");
        assert_eq!(t.artist, "推荐歌手");
        assert_eq!(t.duration, 200);
    }

    #[test]
    fn parse_playlists_handles_id_shapes_and_skips_idless() {
        let body = json!({
            "data": { "info": [
                { "global_collection_id": "gid123", "listid": 9, "name": "我的歌单", "count": 12 },
                // 数字形态的 id
                { "global_collection_id": 456, "name": "数字 id 歌单" },
                // gid 缺失时回退 specialid
                { "specialid": "sp789", "name": "specialid 歌单" },
                // 两处都没有：丢弃
                { "name": "无 id" }
            ]}
        });
        let playlists = parse_playlists(&body);
        assert_eq!(playlists.len(), 3);
        assert_eq!(playlists[0].global_collection_id, "gid123");
        assert_eq!(playlists[0].listid, 9);
        assert_eq!(playlists[0].count, 12);
        assert_eq!(playlists[1].global_collection_id, "456");
        assert_eq!(playlists[2].global_collection_id, "sp789");
    }

    /// 端点变形容错（架构契约 5）：每个字段认它在各端点出现过的全部拼写与形态，认不出
    /// 时给「未知」（空串 / 0），而不是把载荷里别的字段当成它。少认一个候选的后果是
    /// 那个端点的曲目静默缺字段（榜单条目专辑落空、全小写端点艺人为空），无报错。
    #[test]
    fn field_extractors_accept_every_documented_shape() {
        // 艺人：纯字符串 / 对象数组（三种 name 拼写）/ 全小写的 singername / 兜底键
        assert_eq!(artist_field(&json!({"Singer": "甲"})), "甲");
        assert_eq!(artist_field(&json!({"singer": "甲"})), "甲");
        assert_eq!(
            artist_field(
                &json!({"singerinfo": [{"name": "甲"}, {"Name": "乙"}, {"ArtistName": "丙"}]})
            ),
            "甲, 乙, 丙"
        );
        assert_eq!(artist_field(&json!({"singername": "甲"})), "甲");
        assert_eq!(artist_field(&json!({"SingerName": "甲"})), "甲");
        // 数组里一个名字都取不到：不把数组里的别的字段当成艺人
        assert_eq!(artist_field(&json!({"singer": [{"nope": 1}]})), "");

        // 专辑：搜索端点的顶层字符串 / 歌单端点的 albuminfo / 榜单端点的 album_info
        assert_eq!(album_field(&json!({"AlbumName": "专辑"})), "专辑");
        assert_eq!(album_field(&json!({"albuminfo": {"name": "专辑"}})), "专辑");
        assert_eq!(
            album_field(&json!({"album_info": {"name": "专辑"}})),
            "专辑"
        );
        // 空名字不算命中，继续往后找
        assert_eq!(
            album_field(&json!({"album_info": {"name": ""}, "AlbumName": "专辑"})),
            "专辑"
        );
        assert_eq!(album_field(&json!({"album_info": "不是对象"})), "");

        // 时长：秒优先；秒缺省时按毫秒换算
        assert_eq!(duration_field(&json!({"Duration": 245})), 245);
        assert_eq!(duration_field(&json!({"Timelength": 245_000})), 245);
        assert_eq!(
            duration_field(&json!({"Duration": 245, "Timelength": 9_000})),
            245
        );

        // 标题：文件名兜底时去掉 .mp3 后缀
        assert_eq!(title_field(&json!({"songname": "歌"})), "歌");
        assert_eq!(title_field(&json!({"FileName": "歌.mp3"})), "歌");
    }

    #[test]
    fn online_queue_item_maps_zero_duration_to_unknown() {
        let unknown = KugouTrackInfo::new(
            "t".into(),
            "a".into(),
            "b".into(),
            0,
            "HASH".into(),
            1,
            2,
            "".into(),
        );
        assert_eq!(
            online_queue_item("https://example/x.mp3".into(), &unknown).known_duration(),
            None,
            "缺字段的 0 秒必须映射为未知，而不是永久 0:00"
        );

        let known = KugouTrackInfo::new(
            "t".into(),
            "a".into(),
            "b".into(),
            125,
            "HASH".into(),
            1,
            2,
            "".into(),
        );
        assert_eq!(
            online_queue_item("https://example/x.mp3".into(), &known).known_duration(),
            Some(125)
        );
    }
}
