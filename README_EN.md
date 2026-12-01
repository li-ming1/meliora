<div align="center">

<img src="assets/images/logo.png" width="110" alt="Meliora">

# Meliora

A fast, fluid desktop music player — for your local library and online streaming.

&nbsp;&nbsp;[**Download**](https://github.com/li-ming1/meliora/releases)&nbsp;&nbsp;·&nbsp;&nbsp;[简体中文](README.md)&nbsp;&nbsp;

[![License](https://img.shields.io/badge/License-Apache%202.0-blue)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-stable-orange)](https://www.rust-lang.org)
[![Platform](https://img.shields.io/badge/Platform-Windows%20%7C%20macOS%20%7C%20Linux-4a90d9)]()

</div>

---

Meliora is a continuation and rewrite of [hummingbird](https://github.com/hummingbird-player/hummingbird). It keeps the local music library and playback capabilities, and adds online services for KuGou Music (online catalog, charts, playlists, QR-code login, online streaming and downloading).

> **⚠️ Disclaimer**
>
> This project is a third-party music client developed based on publicly available APIs. It is intended solely for personal learning and technical research.
>
> - **Data source**: All music data is obtained through public interfaces; this project does not store or distribute any audio files
> - **Copyright**: Music content belongs to the original platforms and copyright holders. Please respect intellectual property and support licensed music
> - **Usage restrictions**: Commercial use or any illegal activity with this project is prohibited
> - **Liability**: Any legal disputes or losses arising from the use of this project are the sole responsibility of the user
> - **Dispute resolution**: If the official music platforms consider this project inappropriate, please contact us via Issues

## Features

### Local Library

- Scan and manage your local music library, with automatic folder watching and incremental updates
- Rich metadata parsing (via [lofty](https://crates.io/crates/lofty)): ID3v2, FLAC, MP4, and more
- Embedded cover-art extraction and caching, with Album / Artist / Track browsing
- Playlist management: create, reorder, drag-and-drop, import/export
- ReplayGain loudness normalization
- Lyrics support: LRC / KRC word-by-word karaoke

### Playback

- Multi-format decoding (via [Symphonia](https://crates.io/crates/symphonia)): MP3, FLAC, AAC, ALAC, OGG, WAV, and more
- Parametric equalizer (up to 16 custom bands) with real-time spectrum visualization
- High-quality resampling ([Rubato](https://crates.io/crates/rubato))
- Play queue management and session persistence

### Immersive Mode

Press `F`, flip the sidebar toggle next to the lyrics button, or double-click the now-playing cover to enter a fullscreen immersive player where the current cover fills the entire screen (`Esc` exits):

- **Full-bleed cover backdrop**: resampled precisely to the window's device pixels (2048px source preferred, median denoise, thresholded sharpening) — as sharp as the vinyl-disc label; track changes crossfade the backdrop over 400ms, and a prefetched next track swaps in with zero decode wait
- **Vinyl disc + following lyrics**: lyrics follow playback line by line; scroll to browse freely, with automatic return after you stop; KRC word-by-word highlighting with translation lines
- **Per-track accent color**: extracted automatically from the cover to tint the lyrics; animations degrade gracefully when the system "reduce motion" setting is on

### Online Services (features)

- KuGou Music (`kugou`): VIP privileges granted on QR-code login; search, playlists, charts, online streaming and downloading

### UI & System

- System tray (Windows / macOS): closing the main window hides it to the tray, quick playback controls from the tray, tooltip showing the current track; optional start-minimized-to-tray

- Natively rendered UI (GPUI), responsive layout, light and dark themes
- System media controls: Windows SMTC, macOS Now Playing, Linux MPRIS
- Supports Windows / macOS / Linux

## Screenshots

![Light theme](screenshots/light.png)

![Dark theme](screenshots/dark.png)

![Immersive mode](screenshots/immersive.png)

## Building

### Prerequisites

- Rust toolchain `stable` (pinned to `stable-x86_64-pc-windows-msvc` on Windows, see `rust-toolchain.toml`)
- **Windows**: VS2026 MSVC C++ toolchain, Windows SDK and CMake (`opusic-sys` links native audio-processing libs; icon embedding also needs `rc.exe` from the SDK)
- **Linux / macOS**: GPUI platform dependencies (X11/Wayland or AppKit, system font libraries, etc.) — see [gpui-ce](https://github.com/gpui-ce/gpui-ce)

A standard toolchain installation builds out of the box. If yours has a non-standard layout (e.g. VS2022 not registered with vswhere, SDK/CMake outside default locations), write your real paths into a local copy of [.cargo/config.toml.example](.cargo/config.toml.example) and [build-release.cmd.example](build-release.cmd.example) (these hold private paths and are not committed).

### Base build (local playback)

The default build enables no online features — suitable for a pure local library:

```bash
cargo build --release
```

### Enabling online services

Online services are opt-in via features; append them to your build command:

```bash
# KuGou (recommended)
cargo build --release --features kugou
```

### Feature reference

| feature | purpose |
|---|---|
| `kugou` | KuGou Music online service (QR-code login, search, playlists, charts, streaming and downloading); pulls in `online` + `online_sources` |
| `online` | Base dependency for online services (HTTP client) |
| `online_sources` | Shared online-track plumbing: HTTP-range streaming, cover cache, online queue items; auto-enabled by the provider features above |
| `console` | [tokio-console](https://github.com/tokio-rs/console) runtime diagnostics |

Note: `default = []` — a plain build includes none of the features above.

### Windows build

The in-repo `build-release.cmd` does not exist in a fresh clone — it is the maintainer's machine-specific script, excluded by `.gitignore`; only the template [build-release.cmd.example](build-release.cmd.example) is committed:

- With a standard toolchain layout, build directly with cargo (icon embedding needs `rc.exe` from the Windows SDK, which a standard install discovers automatically):

```bash
cargo build --release --features kugou
```

- Only a non-standard layout (e.g. VS not registered with vswhere, SDK/CMake outside default locations) needs the script: copy the template to `build-release.cmd` and, together with [.cargo/config.toml.example](.cargo/config.toml.example) (copied to `.cargo/config.toml`), fill the placeholders with your real local paths, then run `.\build-release.cmd` — it prepends those paths to PATH and builds a release (defaults to `--features kugou`).

### Run & data

- Data directory: `%APPDATA%\meliora\data\` (settings.json, library.db, playback session, ...)
- Log file: `%LOCALAPPDATA%\meliora\data\meliora.log`
- Full reset: quit the app, then delete both `meliora` folders above

## Acknowledgments

This project references the following open-source projects:

| Project | Purpose |
|---|---|
| [MakcRe/KuGouMusicApi](https://github.com/MakcRe/KuGouMusicApi) | Reference implementation for the KuGou Music API; the endpoints in `crates/meliora-core/src/kugou/` mirror it |
| [hummingbird-player/hummingbird](https://github.com/hummingbird-player/hummingbird) | The predecessor of this project; Meliora is a continuation and rewrite of its codebase |

In addition, the UI icons come from [Tabler Icons](https://tabler.io/icons) (MIT License, see `assets/icons/LICENSE`).

## ⭐ Support the project

If you find this project helpful, give us a Star! Your support keeps us improving.

[![GitHub stars](https://img.shields.io/github/stars/li-ming1/meliora?style=social)](https://github.com/li-ming1/meliora)

## ✅ Feedback

For any questions or suggestions, feel free to open an [issue](https://github.com/li-ming1/meliora/issues) or [pull request](https://github.com/li-ming1/meliora/pulls).

## License

This project is released under the **Apache License 2.0**. See [LICENSE](LICENSE).

When using the online services (KuGou Music), please comply with the terms of the respective platforms and applicable law. This project is for learning and communication purposes only.
