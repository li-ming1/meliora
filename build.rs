use std::{collections::hash_map::DefaultHasher, env, hash::Hasher, io, path::PathBuf};

use anyhow::{Context as _, Result};

fn option_env(var: &str) -> Option<Result<String>> {
    println!("cargo:rerun-if-env-changed={var}");
    Some(std::env::var(var))
        .filter(|res| !matches!(res, Err(std::env::VarError::NotPresent)))
        .map(|res| res.with_context(|| format!("invalid environment variable '{var}'")))
}

fn version_id_from_git() -> Result<String> {
    println!("cargo:rerun-if-changed=.git/logs/HEAD");
    let git = std::process::Command::new("git")
        .arg("--git-dir=.git")
        .args(["rev-parse", "HEAD"])
        .output()
        .context("failed to run git: is it installed?")?;
    if git.status.success()
        && let output = git.stdout.trim_ascii_end()
        && output.iter().all(u8::is_ascii_hexdigit)
        && let Ok(sha) = std::str::from_utf8(output)
    {
        Ok(sha[..7].to_owned())
    } else {
        anyhow::bail!(
            "git returned an error: `git rev-parse HEAD` exited with {}\
            \n== stdout ==\n{}\n== stderr ==\n{}",
            git.status,
            String::from_utf8_lossy(&git.stdout),
            String::from_utf8_lossy(&git.stderr),
        );
    }
}

fn main() -> Result<()> {
    // [mem] 探针经裸 extern 块调 mimalloc 统计 API（mi_process_info /
    // mi_collect）；符号位于静态链接的 mimalloc.lib，其对象带 DLL 风格
    // 导出装饰，MSVC 对每次引用发 LNK4217/LNK4286 remark。导入本身正是
    // 我们要的——压掉 remark，而不是砍 feature。这两个是 MSVC-only
    // flag：其它链接器会把它们当文件路径，构建直接失败（macOS/Linux
    // CI 腿实测）。
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/IGNORE:4217");
        println!("cargo:rustc-link-arg-bins=/IGNORE:4286");
    }

    // 可选的本地 .env：从不自动创建，只有手动建了才会被读取。
    // rerun-if-changed 必须无条件发射：cargo 只核对上一轮实际发射过的路径，
    // 门在 if let Ok 里会让 .env 的"从无到有"对构建完全不可见（创建后要等
    // 某次无关重编才被读到）。缺失路径由 cargo 按最近存在祖先目录的 mtime
    // 追踪，dev 场景代价可接受。
    println!("cargo:rerun-if-changed=.env");
    if let Ok(envfile) = std::fs::read_to_string(".env") {
        dotenvy::from_read(envfile.as_bytes())?;
        let mut vars = dotenvy::from_read_iter(envfile.as_bytes());
        while let Some((key, _)) = vars.next().transpose()? {
            println!("cargo:rustc-env={key}={}", std::env::var(&key)?);
        }
    }

    // 把应用图标嵌进 Windows exe
    // 本 build.rs 已发射多条 rerun 指令（i18n 生成器），embed-resource
    // 依赖的"无指令则扫描全包"默认随之失效，图标资源必须显式追踪；
    // rc 编译失败必须上抛，静默吞掉会拿旧图标出包。
    if std::env::var("CARGO_CFG_WINDOWS").is_ok() {
        println!("cargo:rerun-if-changed=assets/icon.rc");
        println!("cargo:rerun-if-changed=assets/app.ico");
        embed_resource::compile("assets/icon.rc", embed_resource::NONE)
            .manifest_required()
            .context("failed to compile assets/icon.rc")?;
    }

    // 生成翻译（构建时重写 translations/meta.json 的行号引用，出现 diff 属正常）。
    // Phase 0 拆分后 tr! 键分布在多个 workspace member：generator 只扫
    // `<manifest>/src` 且每次**擦除重建** en.json（上游 TODO 自证该语义），所以
    // 这里按 manifest 逐个生成——member 先在自己目录产出片段（其 tr! 编译期
    // 校验读自己的片段），根 crate 再把全部片段并回共享目录。单 build.rs 内
    // 顺序执行无竞态；合并键冲突以根扫描为准（tr! 默认串一致，冲突即缺陷）。
    // 合并结果就是 tr_load!（根侧 proc-macro）读到的完整运行时词条表。
    let path: PathBuf = env::var("CARGO_MANIFEST_DIR")
        .expect("CARGO_MANIFEST_DIR is not set")
        .into();

    // tr! 键分布在多个 member：逐 manifest 生成片段后合并进根共享目录
    // （成员顺序无关紧要——合并键冲突以根扫描为准）。
    const MEMBERS: &[&str] = &[
        "crates/meliora-core",
        "crates/meliora-library",
        "crates/meliora-playback",
        "crates/meliora-ui-core",
    ];
    cntp_i18n_gen::generate_default(&path);
    let mut member_manifests = Vec::new();
    for member in MEMBERS {
        println!("cargo:rerun-if-changed={member}/src");
        let manifest = path.join(member);
        cntp_i18n_gen::generate_default(&manifest);
        member_manifests.push(manifest);
    }
    merge_member_i18n(&path, &member_manifests).context("failed to merge member translations")?;

    // 翻译词条指纹：tr_load! 是 proc-macro，在宏展开期读盘，stable 的 dep-info
    // 不追踪 proc-macro 的文件读取，而生成器只发射 rerun-if-changed=src——纯翻译
    // 提交原本静默丢失。逐文件发射 rerun-if-changed 只能让 build.rs 重跑，重跑后
    // 输出不变则主 crate 仍 fresh，故再把词条内容哈希注入 rustc-env：值变即失效
    // 主 crate 指纹，tr_load! 才会重新展开读入新词条。meta.json 是生成器产物
    // （含 src 行号引用，随源码变动重写），排除以免无谓重编，且照常不被本段改写。
    // 注意：新增词条文件不自带 rerun 指令，需 touch 现有词条或改动代码触发。
    let mut translations: Vec<(String, PathBuf)> = std::fs::read_dir(path.join("translations"))
        .context("failed to read translations directory")?
        .collect::<io::Result<Vec<_>>>()?
        .into_iter()
        .map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            (name, entry.path())
        })
        .filter(|(name, file)| {
            file.is_file()
                && std::path::Path::new(name)
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("json"))
                && !name.eq_ignore_ascii_case("meta.json")
        })
        .collect();
    translations.sort();
    let mut stamp = DefaultHasher::new();
    for (name, file) in &translations {
        println!("cargo:rerun-if-changed=translations/{name}");
        stamp.write(
            &std::fs::read(file).with_context(|| format!("failed to read translation '{name}'"))?,
        );
    }
    println!("cargo:rustc-env=MELIORA_I18N_STAMP={:016x}", stamp.finish());

    // 渠道优先级：环境变量 > package/RELEASE_CHANNEL 文件 > 内置 `stable`
    let channel = option_env("MELIORA_RELEASE_CHANNEL").unwrap_or_else(|| {
        match std::fs::read_to_string("package/RELEASE_CHANNEL") {
            Ok(channel) => {
                println!("cargo:rerun-if-changed=package/RELEASE_CHANNEL");
                Ok(channel.trim_ascii_end().to_owned())
            }
            Err(_) => Ok("stable".to_owned()),
        }
    });

    // 按渠道取括号内的版本标识（dev→git sha、stable→release、flake→nix 提供的 sha），
    // 拼进 MELIORA_VERSION_STRING 尾部
    channel.and_then(|kind| {
        let id = option_env("MELIORA_VERSION_ID");
        let (suffix, mut id) = match &*kind {
            "" | "dev" => ("-dev", id.unwrap_or_else(version_id_from_git)?),
            "stable" => ("", id.unwrap_or_else(|| Ok("release".to_owned()))?),
            "flake" => ("-flake", id.context("nix didn't provide git sha")??),
            other => anyhow::bail!("invalid release channel '{other}'"),
        };
        if !id.is_empty() {
            id = format!(" ({id})");
        }
        println!(
            "cargo:rustc-env=MELIORA_VERSION_STRING={}{suffix}{id}",
            std::env::var("CARGO_PKG_VERSION")?,
        );
        Ok(())
    })
}

/// 把 member 生成的 en.json / meta.json 片段并进根 translations/ 目录：
/// generator 每次按单 manifest 擦除重建，多 manifest 场景由这里补齐缺键。
/// 写盘格式逐字节复刻 generator（to_string_pretty + CRLF 转义归一 + 无尾换行），
/// 保证输入不变时输出字节不变，不产生每次构建的 git diff 抖动。
fn merge_member_i18n(root: &std::path::Path, members: &[std::path::PathBuf]) -> Result<()> {
    for name in ["en.json", "meta.json"] {
        for member in members {
            merge_one(root, member, name)?;
        }
    }
    Ok(())
}

fn merge_one(root: &std::path::Path, member: &std::path::Path, name: &str) -> Result<()> {
    use serde_json::Value;

    let member_file = member.join("translations").join(name);
    let root_file = root.join("translations").join(name);
    let read_map = |file: &std::path::Path| -> Result<serde_json::Map<String, Value>> {
        let text = std::fs::read_to_string(file)
            .with_context(|| format!("failed to read {}", file.display()))?;
        serde_json::from_str(&text).with_context(|| format!("failed to parse {}", file.display()))
    };
    let mut merged = read_map(&root_file)?;
    let member_map = read_map(&member_file)?;
    for (key, value) in member_map {
        merged.entry(key).or_insert(value);
    }
    let serialized = serde_json::to_string_pretty(&Value::Object(merged))?;
    std::fs::write(&root_file, serialized.replace("\r\n", "\n").as_bytes())
        .with_context(|| format!("failed to write {}", root_file.display()))?;
    Ok(())
}
