//! 原子替换文件——全仓唯一的「写临时文件 → 落盘 → rename 就位」实现。
//!
//! # 缘由（为什么是深模块）
//!
//! 2026-12-05 之前这套收尾在 9 个文件里手写了 10 份，各份对「rename 前要不要
//! `sync_all`」理解不一：设置（两处）、凭据、播放会话、app_data、音频缓存共 6 份有，
//! 流映射缓存、封面缓存、整曲下载、扫描检查点 4 份没有。其中三份的注释把「rename 前
//! 先落盘」叫作「全仓原子写标准」，但标准只活在各自的副本里——同一个缺陷（NTFS 上
//! rename 的元数据可以先于数据落盘，断电后读到截断文件）于是被分别发现、分别修了
//! 三遍（`05fa66cc41` / `a212dad067` / `20600b088a`），另外四份始终没轮到。现在次序
//! 由构造保证：调用方拿不到「没落盘就 rename」的路径。
//!
//! # 契约
//!
//! - **目标文件要么是旧内容、要么是完整的新内容**：新内容写进同目录的临时文件
//!   （同卷 rename），`sync_all` 之后才 rename。
//! - **任何失败都保持目标原样**：创建之后的写入出错、落盘出错、rename 出错、调用方
//!   提前返回、调用方 panic——临时文件都被清掉（[`StagedFile`] 的 `Drop`）。
//! - rename 之前句柄已关闭：Windows 上源文件不处于打开状态。
//!
//! # 不保证的（已知边界，与被替换的 10 份实现口径一致）
//!
//! - 不创建父目录：目录不存在时 [`StagedFile::create`] 返回 `NotFound`；需要的话由
//!   调用方先 `create_dir_all`。
//! - Unix 上不 fsync 父目录：掉电后 rename 本身可能丢失（回到旧内容），不会损坏。
//! - 并发写同一个目标要由调用方串行化，或者给临时文件名带唯一后缀（设置文件的防抖
//!   写盘带代纪，见 `meliora-settings` 的 `write_settings_file`）。
//!
//! **不走本模块的一次替换**：更新器替换自身可执行文件（根 bin `updater.rs` 的
//! `swap_install`）——正在运行的镜像不能被覆盖，只能先改名留备份、换入新文件、失败
//! 回滚，是带回滚的两次改名；它的暂存文件在交换前由自己 `sync_all`。
//!
//! 改前先看：三种用法对应三种写入形态——整块字节用 [`write`]；拿得到 writer 的流式
//! 写入（压缩流）用 [`StagedFile`] 加 [`StagedFile::finish`]；句柄不归本模块管的流式
//! 写入（tokio 的网络体）先自己写完临时文件，再交给 [`commit`] 收尾。

use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// 默认临时文件后缀：目标文件名之后追加（`app_data.json` → `app_data.json.tmp`）。
pub const DEFAULT_TMP_SUFFIX: &str = ".tmp";

/// 临时文件路径：目标文件名之后追加 `suffix`（不用 `with_extension`——那会替换掉
/// 目标原有的扩展名）。
pub fn tmp_path_for(target: &Path, suffix: impl AsRef<OsStr>) -> PathBuf {
    let mut name = target.file_name().unwrap_or_default().to_os_string();
    name.push(suffix.as_ref());
    target.with_file_name(name)
}

/// 已创建、尚未就位的临时文件。实现 [`Write`]；写完后调 [`Self::finish`] 落盘并 rename。
/// 不调 `finish` 就 drop（提前返回、`?` 传播、panic）等于放弃这次写入。
#[must_use = "没有调用 `finish` 的 StagedFile 在 drop 时会删除临时文件，目标保持原样"]
pub struct StagedFile {
    target: PathBuf,
    tmp: PathBuf,
    file: Option<File>,
    finished: bool,
}

impl StagedFile {
    /// 在 `target` 的同目录创建临时文件（已存在则截断）。父目录不存在时返回 `NotFound`。
    pub fn create(target: &Path, suffix: impl AsRef<OsStr>) -> io::Result<Self> {
        Self::open(target, suffix, false)
    }

    /// 同 [`Self::create`]，但 Unix 上以 `0600` 创建——凭据类文件带 token，不应被同机
    /// 其他用户读到。Windows 的用户目录 ACL 已足够，与 [`Self::create`] 无差别。
    pub fn create_private(target: &Path, suffix: impl AsRef<OsStr>) -> io::Result<Self> {
        Self::open(target, suffix, true)
    }

    fn open(target: &Path, suffix: impl AsRef<OsStr>, private: bool) -> io::Result<Self> {
        let tmp = tmp_path_for(target, suffix);
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        #[cfg(not(unix))]
        let _ = private;
        let file = options.open(&tmp)?;
        Ok(Self {
            target: target.to_path_buf(),
            tmp,
            file: Some(file),
            finished: false,
        })
    }

    /// 临时文件的路径。
    pub fn tmp_path(&self) -> &Path {
        &self.tmp
    }

    /// 落盘、关闭句柄、rename 到目标。成功后目标文件即完整的新内容；失败时目标原样、
    /// 临时文件已清掉。错误文案带阶段（`sync before rename: …` / `rename into place: …`）。
    pub fn finish(mut self) -> io::Result<()> {
        let result = match self.file.take() {
            Some(file) => file
                .sync_all()
                .map_err(|err| io::Error::new(err.kind(), format!("sync before rename: {err}"))),
            None => Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "staged file already finished",
            )),
        }
        // 上面的 `file` 在 match 臂结束时 drop：Windows 上 rename 源文件时它不处于打开状态
        .and_then(|()| {
            fs::rename(&self.tmp, &self.target)
                .map_err(|err| io::Error::new(err.kind(), format!("rename into place: {err}")))
        });
        self.finished = result.is_ok();
        result
    }
}

impl Write for StagedFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self.file.as_mut() {
            Some(file) => file.write(buf),
            None => Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "staged file already finished",
            )),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self.file.as_mut() {
            Some(file) => file.flush(),
            None => Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "staged file already finished",
            )),
        }
    }
}

impl Drop for StagedFile {
    /// 没走到 `finish` 的成功分支就清掉临时文件：写入出错、提前返回、panic 走的是同一条路。
    fn drop(&mut self) {
        if !self.finished {
            let _ = fs::remove_file(&self.tmp);
        }
    }
}

/// 把 `bytes` 原子写入 `target`（临时文件名 = 目标文件名 + [`DEFAULT_TMP_SUFFIX`]）。
pub fn write(target: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut staged = StagedFile::create(target, DEFAULT_TMP_SUFFIX)?;
    staged.write_all(bytes)?;
    staged.finish()
}

/// 把**已经写完**的临时文件 `tmp` 落盘并 rename 到 `target`；失败时 `tmp` 被清掉。
///
/// 给句柄不归本模块管的流式写入方收尾用（网络体先由 tokio 的 writer 写完 `tmp`）。
/// `sync_all` 必须用写模式句柄：Windows 的 `FlushFileBuffers` 对只读句柄返回拒绝访问。
pub fn commit(tmp: &Path, target: &Path) -> io::Result<()> {
    let result = OpenOptions::new()
        .write(true)
        .open(tmp)
        .and_then(|file| file.sync_all())
        .map_err(|err| io::Error::new(err.kind(), format!("sync before rename: {err}")))
        .and_then(|()| {
            fs::rename(tmp, target)
                .map_err(|err| io::Error::new(err.kind(), format!("rename into place: {err}")))
        });
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use meliora_test_support::{Lcg, TestDir};

    fn only_entry_names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn write_replaces_content_and_leaves_no_temp_file() {
        let dir = TestDir::new("atomic-file-replace");
        let target = dir.join("state.json");
        std::fs::write(&target, b"old").unwrap();

        write(&target, b"new").unwrap();

        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        assert_eq!(only_entry_names(dir.path()), ["state.json"]);
    }

    #[test]
    fn write_creates_missing_file() {
        let dir = TestDir::new("atomic-file-create");
        let target = dir.join("state.json");

        write(&target, b"fresh").unwrap();

        assert_eq!(std::fs::read(&target).unwrap(), b"fresh");
        assert_eq!(only_entry_names(dir.path()), ["state.json"]);
    }

    #[test]
    fn dropped_without_finish_keeps_old_file_and_removes_temp() {
        // 反例形态：调用方写到一半 `?` 提前返回——没有这条例外，半截临时文件留在盘上，
        // 目标却被误以为已更新
        let dir = TestDir::new("atomic-file-abandon");
        let target = dir.join("state.json");
        std::fs::write(&target, b"old").unwrap();

        let mut staged = StagedFile::create(&target, DEFAULT_TMP_SUFFIX).unwrap();
        staged.write_all(b"half-writ").unwrap();
        drop(staged);

        assert_eq!(std::fs::read(&target).unwrap(), b"old");
        assert_eq!(only_entry_names(dir.path()), ["state.json"]);
    }

    #[test]
    fn panic_while_staging_keeps_old_file_and_removes_temp() {
        // 反例形态：清理只写在 `finish` 的错误分支里——调用方 panic 时临时文件永久残留
        let dir = TestDir::new("atomic-file-panic");
        let target = dir.join("state.json");
        std::fs::write(&target, b"old").unwrap();

        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut staged = StagedFile::create(&target, DEFAULT_TMP_SUFFIX).unwrap();
            staged.write_all(b"half-writ").unwrap();
            panic!("caller panicked mid-write");
        }));
        assert!(outcome.is_err(), "闭包应当 panic");

        assert_eq!(std::fs::read(&target).unwrap(), b"old");
        assert_eq!(only_entry_names(dir.path()), ["state.json"]);
    }

    #[test]
    fn rename_failure_keeps_old_file_and_removes_temp() {
        // 目标是一个已存在的目录：rename 文件覆盖目录在 Windows 与 Unix 上都失败
        let dir = TestDir::new("atomic-file-rename-fail");
        let target = dir.join("occupied");
        std::fs::create_dir(&target).unwrap();

        let err = write(&target, b"new").unwrap_err();

        assert!(
            err.to_string().starts_with("rename into place:"),
            "错误应指明阶段：{err}"
        );
        assert!(target.is_dir());
        assert_eq!(only_entry_names(dir.path()), ["occupied"]);
    }

    #[test]
    fn missing_parent_directory_is_an_error_not_a_panic() {
        let dir = TestDir::new("atomic-file-no-parent");
        let target = dir.join("no-such-dir/state.json");

        assert_eq!(
            write(&target, b"x").unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[cfg(unix)]
    #[test]
    fn private_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = TestDir::new("atomic-file-private");
        let target = dir.join("credentials.json");

        let mut staged = StagedFile::create_private(&target, DEFAULT_TMP_SUFFIX).unwrap();
        staged.write_all(b"token").unwrap();
        staged.finish().unwrap();

        assert_eq!(
            std::fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn commit_finalizes_a_prewritten_temp_file() {
        let dir = TestDir::new("atomic-file-commit");
        let target = dir.join("track.flac");
        std::fs::write(&target, b"old").unwrap();
        let tmp = tmp_path_for(&target, ".part7");
        std::fs::write(&tmp, b"complete new body").unwrap();

        commit(&tmp, &target).unwrap();

        assert_eq!(std::fs::read(&target).unwrap(), b"complete new body");
        assert_eq!(only_entry_names(dir.path()), ["track.flac"]);
    }

    #[test]
    fn commit_with_missing_temp_keeps_target_and_reports_error() {
        let dir = TestDir::new("atomic-file-commit-missing");
        let target = dir.join("track.flac");
        std::fs::write(&target, b"old").unwrap();

        assert!(commit(&dir.join("track.flac.part7"), &target).is_err());

        assert_eq!(std::fs::read(&target).unwrap(), b"old");
        assert_eq!(only_entry_names(dir.path()), ["track.flac"]);
    }

    #[test]
    fn concurrent_writers_with_distinct_suffixes_do_not_collide() {
        // 反例形态：两代写盘共用固定临时名——后到者截断前者正在写的文件，交错写
        let dir = TestDir::new("atomic-file-suffixes");
        let target = dir.join("settings.json");
        let mut first = StagedFile::create(&target, ".tmpgen1").unwrap();
        let mut second = StagedFile::create(&target, ".tmpgen2").unwrap();
        assert_ne!(first.tmp_path(), second.tmp_path());

        second.write_all(b"second").unwrap();
        second.finish().unwrap();
        first.write_all(b"first").unwrap();
        drop(first);

        assert_eq!(std::fs::read(&target).unwrap(), b"second");
        assert_eq!(only_entry_names(dir.path()), ["settings.json"]);
    }

    #[test]
    fn tmp_path_for_appends_after_the_whole_file_name() {
        let target = Path::new("/data/dir/scan_record.hsr");
        assert_eq!(
            tmp_path_for(target, DEFAULT_TMP_SUFFIX),
            PathBuf::from("/data/dir/scan_record.hsr.tmp")
        );
        assert_eq!(
            tmp_path_for(target, ".tmpflush12"),
            PathBuf::from("/data/dir/scan_record.hsr.tmpflush12")
        );
    }

    #[test]
    fn arbitrary_payloads_round_trip_without_residue() {
        // 不变量：任意字节内容写后读回逐字节相等，且目录里只剩目标文件。
        // 反例形态：某条失败路径漏清临时文件——盘上积累 `*.tmp`，没人报错。
        let mut lcg = Lcg::new(0x5eed_2026_1205);
        for round in 0..64u32 {
            let dir = TestDir::new(&format!("atomic-file-property-{round}"));
            let target = dir.join("payload.bin");
            if round % 3 == 0 {
                // 一部分轮次带旧内容：验证「替换」而不只是「创建」
                std::fs::write(&target, b"stale").unwrap();
            }
            let len = lcg.next_below(4097) as usize;
            let payload = lcg.bytes(len);

            write(&target, &payload).unwrap();

            assert_eq!(std::fs::read(&target).unwrap(), payload, "第 {round} 轮");
            assert_eq!(
                only_entry_names(dir.path()),
                ["payload.bin"],
                "第 {round} 轮"
            );
        }
    }
}
