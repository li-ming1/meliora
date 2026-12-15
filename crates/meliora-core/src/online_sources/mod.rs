//! 共享在线源层：provider 注册表（流 URL → 曲目）、播放 URL 的获取/刷新与各 provider 自己
//! 的数据类型，UI 与播放/统计线程都用它。
//!
//! A-1 第①步下沉：与 provider 无关的管线从 `crate::ui` 搬出来，让 playback/stats 依赖这一层
//! 而不再回调 UI。第②步加上 [`OnlineSourceProvider`] trait + 编译期注册表，于是共享管线按
//! trait 分派而不是 match identity 枚举。本模块绝不能依赖 `crate::ui` 或 `crate::playback`。

pub mod cover_art;
#[cfg(feature = "kugou")]
pub mod kugou;
mod provider;
pub mod refresh;
// 流注册表持久化设施（与 provider 无关；每个 provider 各持一份实例）。
pub mod stream_registry;

pub use provider::{
    OnlineDisplay, OnlineIdentity, OnlineSourceProvider, OnlineTrackMatch, RefreshContext,
};
pub use refresh::{identify_path, providers, refresh_online_url};
