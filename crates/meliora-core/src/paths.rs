use std::{
    borrow::Cow,
    ffi::OsStr,
    path::{Path, PathBuf},
    sync::OnceLock,
};

use directories::ProjectDirs;

static PROJECT_DIRS: OnceLock<ProjectDirs> = OnceLock::new();

fn dirs_for(org: &str, app: &str) -> ProjectDirs {
    ProjectDirs::from("org", org, app).expect("couldn't generate project dirs")
}

pub fn project_dirs() -> &'static ProjectDirs {
    PROJECT_DIRS.get_or_init(|| dirs_for("", "meliora"))
}

pub fn data_dir() -> PathBuf {
    project_dirs().data_dir().to_path_buf()
}

pub fn log_dir() -> PathBuf {
    log_dir_in(
        project_dirs(),
        std::env::var_os("MELIORA_LOG_DIR").as_deref(),
    )
}

/// 把旧 `li-ming1/meliora` 命名遗留的数据目录与日志目录迁到当前 `meliora`
/// 名下。新目录已存在时重跑即空操作；任一源目录缺失则整段搬迁跳过。
/// 每棵搬迁失败的目录树各返回一条记录，供 `main` 在 logger 起来后统一
/// 打日志（本函数运行在 `logging::init` 之前）。
pub fn migrate_legacy_li_ming1_dirs() -> Vec<std::io::Error> {
    migrate_legacy_dirs_from("li-ming1", "meliora")
}

/// 把旧 `mailliw/hummingbird` 命名遗留的数据目录与日志目录迁到当前
/// `meliora` 名下。新目录已存在时重跑即空操作；任一源目录缺失则整段搬迁跳过。
/// 每棵搬迁失败的目录树各返回一条记录，供 `main` 在 logger 起来后统一
/// 打日志（本函数运行在 `logging::init` 之前）。
pub fn migrate_legacy_dirs() -> Vec<std::io::Error> {
    migrate_legacy_dirs_from("mailliw", "hummingbird")
}

/// 两个旧目录迁移共用的实现：把 `org/app` 的数据目录与本地数据目录搬到当前
/// `meliora` 名下。两棵树都会尝试，各自的失败分别返回。
fn migrate_legacy_dirs_from(org: &str, app: &str) -> Vec<std::io::Error> {
    let legacy = dirs_for(org, app);
    let mut failures = Vec::new();
    if let Err(err) = migrate_tree(legacy.data_dir(), &data_dir()) {
        failures.push(err);
    }
    if let Err(err) = migrate_tree(legacy.data_local_dir(), &log_dir_for_current()) {
        failures.push(err);
    }
    failures
}

fn log_dir_for_current() -> PathBuf {
    log_dir_in(project_dirs(), None)
}

fn migrate_tree(old: &Path, new: &Path) -> std::io::Result<()> {
    if !old.is_dir() || new.exists() {
        return Ok(());
    }
    if let Some(parent) = new.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if std::fs::rename(old, new).is_err() {
        // 跨卷搬迁时回退到"先复制再删除"
        if let Err(err) = copy_recursive(old, new) {
            // 复制中途失败会留下半成品 `new`；删掉它，下次启动才会重试而非
            // 永久跳过搬迁。整体删除是安全的：上面的 `new.exists()` 门槛保证
            // 此处没有任何既有内容。
            let _ = std::fs::remove_dir_all(new);
            return Err(err);
        }
        let _ = std::fs::remove_dir_all(old);
    }
    Ok(())
}

fn copy_recursive(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_recursive(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

fn log_dir_in(dirs: &ProjectDirs, override_dir: Option<&OsStr>) -> PathBuf {
    override_dir
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| default_log_dir(dirs))
}

fn default_log_dir(dirs: &ProjectDirs) -> PathBuf {
    #[cfg(target_os = "linux")]
    {
        dirs.state_dir()
            .unwrap_or_else(|| dirs.data_local_dir())
            .to_path_buf()
    }

    #[cfg(not(target_os = "linux"))]
    {
        dirs.data_local_dir().to_path_buf()
    }
}

/// 剥掉 Windows 扩展长度前缀 `\\?\`：`\\?\UNC\srv\x` → `\\srv\x`，`\\?\C:\x` → `C:\x`。
///
/// 磁盘路径比较（扫描器折叠索引）与给人看的显示串（设置页扫描目录、缺失文件夹
/// 对话框）共用这一个实现；要交回操作系统的路径走 [`strip_verbatim_prefix_path`]
/// （同一规则的 `Path` 前端）。只认 `\\?\` 的写法在 UNC 共享上会剥成 `UNC\srv\x`
/// （丢开头两个反斜杠）——这是 2026-12-04 收敛前四个 UI 副本的共同缺陷。
/// 非 Windows 原样返回。
pub fn strip_verbatim_prefix(path: &str) -> Cow<'_, str> {
    if !cfg!(windows) {
        return Cow::Borrowed(path);
    }
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        Cow::Owned(format!(r"\\{rest}"))
    } else if let Some(rest) = path.strip_prefix(r"\\?\") {
        Cow::Borrowed(rest)
    } else {
        Cow::Borrowed(path)
    }
}

/// [`strip_verbatim_prefix`] 的 `Path` 版，给要交回操作系统的路径用（资源管理器
/// 定位）。不能经 `to_string_lossy` 转一道再调字符串版：非 UTF-8 文件名的单元会
/// 被换成 U+FFFD，资源管理器于是去定位一个不存在的文件。按宽字符判定并去前缀，
/// 非 UTF-8 部分原样保留；无前缀时直接借用（不分配）。非 Windows 原样返回。
///
/// 剥前缀的规则只有上面那一份：两者的结果一致性由
/// `strip_verbatim_prefix_variants_agree` 钉住，改其一必须同步另一个。
pub fn strip_verbatim_prefix_path(path: &Path) -> Cow<'_, Path> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};

        const PREFIX: [u16; 4] = [92, 92, 63, 92]; // `\\?\`
        const UNC: [u16; 4] = [85, 78, 67, 92]; // `UNC\`

        // 先只取前四个单元判前缀：绝大多数路径没有它，这一步不分配。
        let mut units = path.as_os_str().encode_wide();
        let mut head = [0u16; 4];
        for slot in &mut head {
            match units.next() {
                Some(unit) => *slot = unit,
                None => return Cow::Borrowed(path),
            }
        }
        if head != PREFIX {
            return Cow::Borrowed(path);
        }
        let rest: Vec<u16> = units.collect();
        let stripped = if rest.starts_with(&UNC) {
            // `\\?\UNC\srv\x` → `\\srv\x`：补回 UNC 开头两个反斜杠
            let mut out = vec![92, 92];
            out.extend_from_slice(&rest[UNC.len()..]);
            out
        } else {
            rest
        };
        Cow::Owned(PathBuf::from(std::ffi::OsString::from_wide(&stripped)))
    }

    #[cfg(not(windows))]
    {
        Cow::Borrowed(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 字符串版与 `Path` 版是同一条剥前缀规则的两个前端：同一输入必须给出同一
    /// 结果，否则「折叠索引认为相同的两条路径」会在资源管理器定位时走样。
    #[cfg(windows)]
    #[test]
    fn strip_verbatim_prefix_variants_agree() {
        for raw in [
            r"\\?\C:\Music\a.flac",
            r"\\?\UNC\srv\share\a.flac",
            r"C:\Music\a.flac",
            r"\\srv\share\a.flac",
            r"\\?\C:\",
            r"",
            r"\\?\",
            r"\\?\U",
            // 没有 `UNC\` 结尾反斜杠就不是 UNC 形态，按普通路径剥
            r"\\?\UNC",
            r"\\?\UNCDESK\x",
        ] {
            let via_path = strip_verbatim_prefix_path(Path::new(raw));
            assert_eq!(
                via_path.as_ref().to_str(),
                Some(strip_verbatim_prefix(raw).as_ref()),
                "{raw:?}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn strip_verbatim_prefix_path_handles_drive_and_unc() {
        let drive = strip_verbatim_prefix_path(Path::new(r"\\?\C:\Music\a.flac"));
        assert_eq!(drive.as_ref(), Path::new(r"C:\Music\a.flac"));
        let unc = strip_verbatim_prefix_path(Path::new(r"\\?\UNC\srv\share\a.flac"));
        assert_eq!(unc.as_ref(), Path::new(r"\\srv\share\a.flac"));
        // 无前缀：原样借用（不重建 PathBuf）
        let plain = Path::new(r"C:\Music\a.flac");
        assert!(matches!(
            strip_verbatim_prefix_path(plain),
            Cow::Borrowed(_)
        ));
    }

    /// 非 UTF-8 文件名的单元必须原样保留：给资源管理器定位的路径一旦被
    /// `to_string_lossy` 弄成 U+FFFD，就会去开一个不存在的文件。
    #[cfg(windows)]
    #[test]
    fn strip_verbatim_prefix_path_preserves_non_utf8_units() {
        use std::ffi::OsString;
        use std::os::windows::ffi::{OsStrExt, OsStringExt};

        // 孤立代理项 0xD800：合法的 OsString，但不是合法 UTF-16 文本 → to_str() = None
        let raw = OsString::from_wide(&[b'C' as u16, b':' as u16, 0xD800]);
        assert!(raw.to_str().is_none(), "夹具本身必须是非 UTF-8 名字");

        // 无前缀：原样借用
        let plain = PathBuf::from(&raw);
        assert!(matches!(
            strip_verbatim_prefix_path(&plain),
            Cow::Borrowed(_)
        ));

        // 带前缀 + 非 UTF-8：前缀剥掉，孤立代理项仍在
        let mut wide: Vec<u16> = vec![92, 92, 63, 92]; // `\\?\`
        wide.extend(raw.encode_wide());
        let prefixed = PathBuf::from(OsString::from_wide(&wide));
        let stripped = strip_verbatim_prefix_path(&prefixed);
        assert_eq!(stripped.as_ref(), Path::new(&raw));
        // 反证旧路（`to_string_lossy` 再转回 `PathBuf`）确实会毁掉这个名字
        assert!(prefixed.to_string_lossy().contains('\u{FFFD}'));
    }

    #[test]
    fn strip_verbatim_prefix_handles_drive_and_unc() {
        if !cfg!(windows) {
            return;
        }
        assert_eq!(
            strip_verbatim_prefix(r"\\?\C:\Music\a.flac"),
            r"C:\Music\a.flac"
        );
        assert_eq!(
            strip_verbatim_prefix(r"\\?\UNC\srv\share\a.flac"),
            r"\\srv\share\a.flac"
        );
        assert_eq!(
            strip_verbatim_prefix(r"C:\Music\a.flac"),
            r"C:\Music\a.flac"
        );
    }

    #[test]
    fn default_log_dir_uses_platform_default() {
        let dirs = dirs_for("", "meliora");

        #[cfg(target_os = "linux")]
        assert_eq!(
            default_log_dir(&dirs),
            dirs.state_dir().unwrap().to_path_buf()
        );

        #[cfg(not(target_os = "linux"))]
        assert_eq!(default_log_dir(&dirs), dirs.data_local_dir().to_path_buf());
    }

    #[test]
    fn log_dir_prefers_environment_override() {
        let dirs = dirs_for("", "meliora");
        let override_dir = std::env::temp_dir().join("meliora-log-override");

        assert_eq!(
            log_dir_in(&dirs, Some(override_dir.as_os_str())),
            override_dir,
        );
    }

    #[test]
    fn empty_log_dir_override_is_ignored() {
        let dirs = dirs_for("", "meliora");

        assert_eq!(
            log_dir_in(&dirs, Some(OsStr::new(""))),
            default_log_dir(&dirs),
        );
    }

    #[cfg(windows)]
    #[test]
    fn copy_fallback_failure_removes_partial_destination() {
        use std::os::windows::fs::OpenOptionsExt;

        let base = std::env::temp_dir().join("meliora-mig-test-partial");
        let old = base.join("old");
        let new = base.join("new");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(old.join("nested")).unwrap();
        std::fs::write(old.join("a.txt"), b"a").unwrap();
        let locked = old.join("nested").join("locked.bin");
        std::fs::write(&locked, b"locked").unwrap();

        // 以无共享标志打开并持有该文件，既拒绝 `old` 的改名（其下有打开的子孙），
        // 也拒绝该文件自身的复制，从而把 migrate_tree 逼进一次中途失败的
        // "先复制再删除"尝试
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&locked)
            .unwrap();

        let err = migrate_tree(&old, &new).expect_err("mid-copy failure should propagate");
        drop(lock);
        assert!(
            !new.exists(),
            "half-built destination must be removed so the next start can \
             retry (copy error: {err})"
        );
        assert!(old.is_dir());

        // 锁释放后，下一次启动即可完成搬迁
        migrate_tree(&old, &new).unwrap();
        assert!(new.join("a.txt").exists());
        assert!(new.join("nested").join("locked.bin").exists());
        assert!(!old.exists());

        let _ = std::fs::remove_dir_all(&base);
    }
}
