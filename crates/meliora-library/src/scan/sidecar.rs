//! 扫描旁文件的契约与命名规则，供目录发现、歌词读取、封面处理和监听共用。
//! 候选与存在性只描述已经获得的信息，目录观察的同步与扫描调度由发现阶段持有。

use camino::{Utf8Path, Utf8PathBuf};
use rustc_hash::FxHashMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FolderArtCandidate {
    pub(crate) path: Utf8PathBuf,
    pub(crate) rank: u8,
}

pub(crate) type FolderArtObservationMap = FxHashMap<Utf8PathBuf, Option<FolderArtCandidate>>;

/// 关于某曲目 `.krc`/`.lrc` sidecar 的目录列举知识，随事件一起携带，好让解码那一趟跳过
/// 对列举已证明不存在的文件做探测。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidecarLyrics {
    /// 没有目录级的 sidecar 知识支撑这个路径（定向扫描、直接传入的文件目标）——
    /// 解码那一趟保留自己的探测。
    Unknown,
    /// 列举（或对符号链接的直接 stat）找到了这个 sidecar。
    Present,
    /// 列举证明曲目旁边没有 sidecar。
    Absent,
}

// 同时存在多张可识别的文件夹图片时，排名数值小的胜出
const RANK_COVER: u8 = 1;
const RANK_FOLDER: u8 = 2;
const RANK_FRONT: u8 = 3;

/// 被认作文件夹封面的图片扩展名，匹配时忽略大小写。
const FOLDER_ART_EXTENSIONS: [&str; 3] = ["jpg", "jpeg", "png"];

pub(crate) fn folder_art_rank(stem: &str) -> Option<u8> {
    match stem.to_ascii_lowercase().as_str() {
        "cover" => Some(RANK_COVER),
        "folder" => Some(RANK_FOLDER),
        "front" => Some(RANK_FRONT),
        _ => None,
    }
}

/// 扩展名与文件名片段都表明它是文件夹封面时给出排名，否则 `None`。
pub(crate) fn is_folder_art_name(stem: &str, extension: &str) -> Option<u8> {
    if FOLDER_ART_EXTENSIONS
        .iter()
        .any(|supported| extension.eq_ignore_ascii_case(supported))
    {
        folder_art_rank(stem)
    } else {
        None
    }
}

/// 曲目同名 sidecar 歌词：`.krc`（酷狗逐字，优先）存在时用它，否则回退 `.lrc`。
pub fn sidecar_lyrics_path(path: &Utf8Path) -> Option<Utf8PathBuf> {
    let stem = path.file_stem()?;
    let parent = path.parent()?;
    let krc_candidate = parent.join(format!("{}.krc", stem));
    if krc_candidate.exists() {
        return Some(krc_candidate);
    }
    Some(parent.join(format!("{}.lrc", stem)))
}

/// sidecar 歌词扩展名判断。大小写口径须与目录发现的文件名归一一致。
/// 大小写敏感的文件系统上只认小写扩展名，否则 `lyrics_timestamps` 的键对不上，
/// sidecar 会被静默判为 Absent（Windows/macOS 走大小写不敏感分支）。
pub(crate) fn is_lyrics_sidecar_name(path: &Utf8Path, case_insensitive: bool) -> bool {
    path.extension().is_some_and(|extension| {
        extension == "lrc"
            || extension == "krc"
            || (case_insensitive
                && (extension.eq_ignore_ascii_case("lrc") || extension.eq_ignore_ascii_case("krc")))
    })
}
