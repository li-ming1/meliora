# 架构规范静态门禁（AGENTS.md 里「已确立」的契约转成机器可执行约束）。
#
# 为什么需要这个脚本：项目历轮审计（34 轮冗余狩猎、12.7 万行逐行读、Phase
# B0-B5 拆分）确立了一批边界契约，但它们当时只被**人工 grep 验证过一次**——
# 没有任何东西阻止下一次改动重新引入同样的熵。本脚本是那批结论的复利形态：
# 每条规则对应一条已写进 AGENTS.md 的契约，命中即失败并指向契约出处。
#
# 纪律：只收录「当前全绿 + 违反必然是真缺陷」的规则。宁可少一条，也不要一条
# 需要 allowlist 维护、或会把合法写法判红的规则（那种规则会被绕过，然后整道
# 门禁一起失效）。
#
# 依赖：仅 Python 3.11+ 标准库（tomllib），无需编译、无需工具链，CI 与本地
# 都是秒级。用法：
#   python tools/check_architecture.py
# 退出码 0 = 全绿，1 = 有违规（逐条打印 rule / 位置 / 说明）。

import datetime
import json
import os
import pathlib
import re
import sqlite3
import sys
import tomllib

ROOT = pathlib.Path(__file__).resolve().parent.parent
SRC = ROOT / "src"
CRATES = ROOT / "crates"
TRANSLATIONS = ROOT / "translations"
ASSETS = ROOT / "assets"
MIGRATIONS = ROOT / "migrations"
QUERIES = ROOT / "queries"

# 六 member 的 Cargo 包名（扫描清单，也是成员集合的唯一权威来源：目录名与
# 包名一一对应，两者不符即配置错误）。
MEMBER_DIRS = sorted(p.name for p in CRATES.iterdir() if (p / "Cargo.toml").is_file())

# 允许的 crate 间依赖边。key 可以依赖 value 中的任何一项（单向向下）。
# 这条链就是 AGENTS.md「边界契约」的机器形态：上层依赖下层，反向边一律违规
# ——cargo 本身不禁止反向边（ui-core 加进 playback 的 deps 是合法 TOML），
# 所以这是**唯一**能拦住分层倒置的地方。
ALLOWED_INTERNAL_DEPS = {
    "meliora-test-support": set(),
    "meliora-core": {"meliora-test-support"},
    "meliora-settings": {"meliora-core", "meliora-test-support"},
    "meliora-library": {"meliora-core", "meliora-settings", "meliora-test-support"},
    # playback 使用 library 的媒体夹具仅限 dev-dependencies。
    "meliora-playback": {"meliora-core", "meliora-settings", "meliora-test-support"},
    "meliora-ui-core": {
        "meliora-core",
        "meliora-settings",
        "meliora-library",
        "meliora-playback",
        "meliora-test-support",
    },
}

failures: list[str] = []


def fail(rule: str, location: str, detail: str) -> None:
    failures.append(f"[{rule}] {location}: {detail}")


def _is_build_artifact(parts: tuple[str, ...]) -> bool:
    """仓库相对路径（已按目录拆开）是否落在构建产物目录里。

    只看**目录名**（名为 `target` / `target-*` 的目录，或顶层 `tmp`），不能用子串：
    旧写法 `"/target" in rel` 把 `crates/meliora-library/src/scan/discover/targeted.rs`
    （文件名以 `target` 开头）一起排掉了——825 行的生产文件对全部走 `rust_files`
    的规则不可见（2026-12-05 实测：它没有模块文档，`module-docs` 却一直绿）。
    """
    directories = parts[:-1]
    return parts[0] == "tmp" or any(
        part == "target" or part.startswith("target-") for part in directories
    )


def rust_files(*roots: pathlib.Path):
    """产出 (path, text)，跳过构建产物目录（判据见 `_is_build_artifact`）。"""
    for root in roots:
        for path in sorted(root.rglob("*.rs")):
            if _is_build_artifact(path.relative_to(ROOT).parts):
                continue
            yield path, path.read_text(encoding="utf-8", errors="replace")


def load_manifest(path: pathlib.Path) -> dict:
    with path.open("rb") as handle:
        return tomllib.load(handle)


# ---------------------------------------------------------------- 规则 1：分层


def _dependencies(manifest: dict, workspace: dict, section: str):
    """遍历通用及平台依赖，解析为 Cargo 引用名与实际包名。"""
    for table in (manifest, *manifest.get("target", {}).values()):
        for alias, spec in table.get(section, {}).items():
            if isinstance(spec, dict) and spec.get("workspace"):
                spec = workspace.get("dependencies", {}).get(alias)
            package = spec.get("package", alias) if isinstance(spec, dict) else alias
            yield alias, package


def check_layering() -> None:
    """crates/* 之间的依赖只能沿 ALLOWED_INTERNAL_DEPS 向下。

    涵盖两类真实故障：加反了方向的边（playback → ui-core，越界即出现循环
    风险的入口），以及新增 member 却忘了登记分层（会静默变成无人约束的孤岛）。
    """
    root_manifest = load_manifest(ROOT / "Cargo.toml")
    declared = {p.split("/")[-1] for p in root_manifest["workspace"]["members"]}
    if declared != set(MEMBER_DIRS):
        fail(
            "layering",
            "Cargo.toml",
            f"workspace members {sorted(declared)} 与 crates/ 目录 {MEMBER_DIRS} 不符",
        )

    for name in MEMBER_DIRS:
        manifest = load_manifest(CRATES / name / "Cargo.toml")
        package = manifest["package"]["name"]
        if package != name:
            fail("layering", f"crates/{name}/Cargo.toml", f"包名 {package} 与目录名不符")
            continue
        if package not in ALLOWED_INTERNAL_DEPS:
            fail(
                "layering",
                f"crates/{name}/Cargo.toml",
                f"未登记分层：请在 tools/check_architecture.py 的 ALLOWED_INTERNAL_DEPS 里声明 {package}",
            )
            continue
        allowed = ALLOWED_INTERNAL_DEPS[package]
        # 构建脚本同样能引入反向依赖。测试夹具允许跨层，单独的 dev 依赖不进生产图。
        for section in ("dependencies", "build-dependencies"):
            for alias, dep in _dependencies(manifest, root_manifest["workspace"], section):
                if dep.startswith("meliora-") and dep not in allowed:
                    fail(
                        "layering",
                        f"crates/{name}/Cargo.toml [{section}] {alias}",
                        f"{package} 依赖 {dep}：不在允许的分层边内（{sorted(allowed) or '无内部依赖'}）",
                    )


# ---------------------------------------------------------------- 规则 2：feature


def check_feature_forwarding() -> None:
    """根 feature 必须转发到每一个声明同名 feature 的 member，且不得转发到
    没声明的 member。

    真实故障类：给某 member 新增 `kugou` 门控却忘了根转发 → 该 member 的门控
    代码在交付构建里恒不编译（2026-11-29 边界核查时靠人工发现，正是本规则
    要永久封死的那一类）。
    """
    root = load_manifest(ROOT / "Cargo.toml")
    root_features = root.get("features", {})
    packages = dict(_dependencies(root, root["workspace"], "dependencies"))
    member_features = {
        name: set(load_manifest(CRATES / name / "Cargo.toml").get("features", {}))
        for name in MEMBER_DIRS
    }
    for feature, entries in sorted(root_features.items()):
        # 同一个包可有多个 feature。只有实际启用同名开关才满足转发契约。
        forwarded: dict[str, set[str]] = {}
        for entry in entries:
            alias, sep, target = entry.partition("/")
            if sep and alias in packages:
                forwarded.setdefault(packages[alias], set()).add(target)
        for name in MEMBER_DIRS:
            if feature in member_features[name] and feature not in forwarded.get(name, set()):
                fail(
                    "feature-forwarding",
                    "Cargo.toml",
                    f"feature {feature} 未转发到 {name}（该 member 声明了同名 feature，"
                    f"缺转发会让它的门控代码在交付构建里恒不编译）",
                )
            if name in forwarded and feature not in member_features[name]:
                fail(
                    "feature-forwarding",
                    "Cargo.toml",
                    f"feature {feature} 转发到 {name}，但该 member 没有声明 {feature}",
                )


# ---------------------------------------------------------------- 规则 3/4：i18n

# 键字面量的唯一形态：`tr!("KEY")` / `trn!("KEY", ...)` / `tr_noop!("KEY", ...)`。
# 全仓无动态键（第一参数恒为字符串字面量），所以静态集合就是完整集合——这条
# 前提一旦被打破，本规则会开始漏检，故新的动态键必须改回字面量形态。
# tr_noop! 是「只声明不渲染」的形态：键的消费方是 assets/commands.json 的
# name_key（命令面板按数据取键），代码里没有 tr! 调用点。
TR_KEY = re.compile(r'\btr(?:n|_noop)?!\s*\(\s*"([A-Za-z0-9_]+)"')


def code_translation_keys() -> dict[str, str]:
    keys: dict[str, str] = {}
    for path, text in rust_files(SRC, CRATES):
        for match in TR_KEY.finditer(text):
            rel = path.relative_to(ROOT).as_posix()
            line = text.count("\n", 0, match.start()) + 1
            keys.setdefault(match.group(1), f"{rel}:{line}")
    return keys


def load_json(name: str) -> dict:
    return json.loads((TRANSLATIONS / name).read_text(encoding="utf-8"))


def check_i18n_keys() -> None:
    """en.json 与代码里的 tr!/trn! 键必须双向一致。

    「代码用了但 en.json 没有」= 该键在所有语言里都退化成默认串（构建期也可能
    只给一条弱告警）；「en.json 有但代码不用」= 死词条，会一直跟着字体子集化
    和翻译工作量走。两个方向都是 SSOT 漂移，都要拦。
    """
    used = code_translation_keys()
    defined = load_json("en.json")
    for key in sorted(set(used) - set(defined)):
        fail("i18n-keys", used[key], f"tr! 引用的键 {key} 在 translations/en.json 里不存在")
    for key in sorted(set(defined) - set(used)):
        fail("i18n-keys", "translations/en.json", f"词条 {key} 没有任何 tr!/trn! 引用")


def check_i18n_coverage() -> None:
    """全语言键集必须 ⊆ en，且 en 与 zh-CN 必须完全相等。

    证据口径（AGENTS.md i18n 运行时完整度审计）：en/zh-CN 是 450/450 的完整
    语言，其余七门只覆盖 181-238 键——补齐属于产品决策（人工翻译成本），故这里
    只锁两件事：**支持的两种语言不许漏新键**，**任何语言不许有 en 里没有的
    孤儿键**（孤儿键是真正没人维护的脏数据）。
    """
    en = set(load_json("en.json"))
    for path in sorted(TRANSLATIONS.glob("*.json")):
        if path.stem in {"en", "meta"}:
            continue
        keys = set(json.loads(path.read_text(encoding="utf-8")))
        for key in sorted(keys - en):
            fail("i18n-coverage", f"translations/{path.name}", f"孤儿键 {key}（en.json 中不存在）")
    if "zh-CN" in {p.stem for p in TRANSLATIONS.glob("*.json")}:
        missing = en - set(load_json("zh-CN.json"))
        for key in sorted(missing):
            fail("i18n-coverage", "translations/zh-CN.json", f"缺词条 {key}")


# ---------------------------------------------------------------- 规则 5：占位


def check_no_placeholders() -> None:
    """生产代码里不许出现 todo!/unimplemented!（当前全仓为 0，保持为 0）。

    这不是风格洁癖：这两个宏会在用户手上 panic，而 release 构建是
    panic=abort——一次占位就是一次进程死亡。
    """
    pattern = re.compile(r"\b(todo!|unimplemented!)\s*\(")
    for path, text in rust_files(SRC, CRATES):
        for lineno, line in enumerate(text.splitlines(), 1):
            stripped = line.lstrip()
            if stripped.startswith(("//", "///", "//!")):
                continue
            if pattern.search(line):
                fail("no-placeholders", path.relative_to(ROOT).as_posix(), f"第 {lineno} 行：{stripped[:80]}")


# ---------------------------------------------------------------- 规则 6：清单


INHERITED_FIELDS = ("version", "edition", "license")


def check_manifest_ssot() -> None:
    """版本/edition/license 只许在 [workspace.package] 定义一次。

    真实故障类：发布时 bump 版本要改七个清单（RELEASING.md 曾逐条列出），漏
    一个 member 就会出现「同一个仓库里两个版本号」。继承（X.workspace = true）
    把这件事变成一处改动，本规则防止有人手滑写回字面量。
    """
    workspace_package = load_manifest(ROOT / "Cargo.toml").get("workspace", {}).get("package", {})
    for field in INHERITED_FIELDS:
        if field not in workspace_package:
            fail("manifest-ssot", "Cargo.toml", f"[workspace.package] 缺少 {field}")
    manifests = [("Cargo.toml", load_manifest(ROOT / "Cargo.toml"))] + [
        (f"crates/{name}/Cargo.toml", load_manifest(CRATES / name / "Cargo.toml")) for name in MEMBER_DIRS
    ]
    for rel, manifest in manifests:
        package = manifest.get("package", {})
        for field in INHERITED_FIELDS:
            value = package.get(field)
            if not (isinstance(value, dict) and value.get("workspace") is True):
                fail(
                    "manifest-ssot",
                    rel,
                    f"[package].{field} 必须是 `{field}.workspace = true`（字面量会与 "
                    f"[workspace.package] 形成第二个真相源）",
                )


# ---------------------------------------------------------------- 规则 7：死断言


def check_no_dead_asserts() -> None:
    """生产代码里不许出现 `debug_assert*!`（当前全仓为 0，保持为 0）。

    本仓只有 release 构建（src/main.rs 的门控实证），`debug_assert*!` 在
    整个构建矩阵里永不触发——它把一条不变量伪装成已校验，而实际上零成本
    零效果。真实教训：EQ 极点稳定性、slider 交互控件缺 `.id()`（鼠标处理
    全部静默失效）都靠这种死断言「守着」。正确形态是裸 `assert!`（真需要
    在生产环境生效）或换成可执行测试（不该在热路径上跑）。
    """
    pattern = re.compile(r"\bdebug_assert(_eq|_ne)?!\s*\(")
    for path, text in rust_files(SRC, CRATES):
        for lineno, line in enumerate(text.splitlines(), 1):
            stripped = line.lstrip()
            if stripped.startswith(("//", "///", "//!")):
                continue
            if pattern.search(line):
                fail(
                    "no-dead-asserts",
                    path.relative_to(ROOT).as_posix(),
                    f"第 {lineno} 行：{stripped[:80]}",
                )


# ---------------------------------------------------------------- 规则 8：env 台账

# 架构台账只在本机维护（不进 git）：优先读仓库根的 GOVERNANCE.local.md，兼容旧的
# GOVERNANCE.local.md 布局。两者都不存在时（CI、别人的 clone）依赖它的四条规则
# 跳过并在汇总里列出——覆盖率损失必须显式，不能靠 FileNotFoundError 崩掉整个门禁。
GOVERNANCE_CANDIDATES = (ROOT / "GOVERNANCE.local.md", ROOT / "docs" / "GOVERNANCE.md")
SKIPPED_RULES: list[str] = []


def _governance_text() -> str | None:
    for candidate in GOVERNANCE_CANDIDATES:
        if candidate.is_file():
            return candidate.read_text(encoding="utf-8")
    return None


def _skip_governance(rule: str) -> None:
    if rule not in SKIPPED_RULES:
        SKIPPED_RULES.append(rule)

# 所有环境变量读取形态：`env!("X")` / `option_env!("X")` / `option_env("X")`（build.rs
# 的取指包装）/ `env::var("X")` / `std::env::set_var|remove_var("X")`。名字走形参
# 的助手（dummy.rs 的 `env::var(name)`）靠下面的 MELIORA_ 字面量扫描兼顶。
ENV_READ = re.compile(
    r'\b(?:option_)?env!?\(\s*"([A-Z][A-Z0-9_]+)"'
    r'|\benv::(?:var|set_var|remove_var)\(\s*"([A-Z][A-Z0-9_]+)"'
)
MELIORA_LITERAL = re.compile(r'"(MELIORA_[A-Z0-9_]+)"')
# 文档里用反引号引用开关名（台账表格与正文同形）。
MELIORA_TICKED = re.compile(r"`(MELIORA_[A-Z0-9_]+)`")
# 不属本仓命名空间的 env 名字：Cargo 自身的（CARGO_*/RUSTC_*）与本仓显式接受互操作
# 的两个（RUST_LOG 是 tracing 生态约定，NO_COLOR 是跨应用约定）。
ENV_FOREIGN_PREFIXES = ("RUST_LOG", "NO_COLOR", "CARGO_", "RUSTC_", "RUSTUP_")


def build_scripts():
    """产出 (path, text) 给根与 member 的 build.rs（构建期 env 也走同一本台账）。"""
    scripts = [ROOT / "build.rs", *sorted(CRATES.glob("*/build.rs"))]
    for path in scripts:
        if path.is_file():
            yield path, path.read_text(encoding="utf-8", errors="replace")


def check_env_doc() -> None:
    """环境变量名字必须（1）以 `MELIORA_` 起头，（2）在 `GOVERNANCE.local.md` 有登记。

    缘由：env 是本仓唯一的「无类型外部接口」——名字打错一位不报错，开关静默
    不生效（或者更糟：取值回落默认值，故障现场看起来像功能坏了）。反向也是
    真缺陷：台账里写着一个已经不存在的开关，排障时会沿着不存在的杠杆查半天。
    2026-12-03 实测两个名字不带前缀（`DEVICE_PROVIDER` 是生产开关却未登记，
    `HB_DUMMY_*` 还是前身项目 hummingbird 的遗留前缀），故加此规则锁住。
    """
    governance_text = _governance_text()
    if governance_text is None:
        _skip_governance("env-doc")
        return
    documented = set(MELIORA_TICKED.findall(governance_text))
    table = set(re.findall(r"^\| `([A-Z][A-Z0-9_]+)` \|", governance_text, re.MULTILINE))

    read_names: dict[str, str] = {}
    for path, text in [*rust_files(SRC, CRATES), *build_scripts()]:
        rel = path.relative_to(ROOT).as_posix()
        for left, right in ENV_READ.findall(text):
            name = left or right
            read_names.setdefault(name, rel)
        for name in MELIORA_LITERAL.findall(text):
            read_names.setdefault(name, rel)

    for name, location in sorted(read_names.items()):
        if not name.startswith("MELIORA_") and not name.startswith(ENV_FOREIGN_PREFIXES):
            fail(
                "env-doc",
                location,
                f"`{name}` 不带 `MELIORA_` 前缀（本仓开关的命名空间）",
            )
        if name.startswith("MELIORA_") and name not in documented:
            fail(
                "env-doc",
                location,
                f"`{name}` 未登记在 GOVERNANCE.local.md §4 开关台账",
            )

    for name in sorted(table):
        if name not in read_names:
            fail(
                "env-doc",
                "GOVERNANCE.local.md",
                f"§4 台账里的 `{name}` 在代码里没有读取点（文档幽灵）",
            )


# ---------------------------------------------------------------- 规则 9：单运行时

# 仓里唯一的 tokio 运行时定义。成员里的 `tokio::task::spawn_blocking` 跑的就是它的
# 阻塞池（在它的任务里调用），所以那里不需要额外约束。
RUNTIME_ANCHOR = "crates/meliora-core/src/lib.rs"
SECOND_RUNTIME = re.compile(r"Builder::new_multi_thread|Runtime::new\(\)")


def check_single_runtime() -> None:
    """全仓只允许一个多线程运行时，且必须是 `meliora_core::RUNTIME`（lib.rs:10）。

    缘由：多建一个运行时 = 多一套线程池 + 定时器 + 阻塞池。它不会报错、不会
    变慢到能看见，只会把「谁在跑这段阻塞活」的核算变假——本仓的内存探针、
    零分配声明的线程归属、以及 `spawn_blocking` 的背压预算全部假定只有一个
    池。单线程运行时（`new_current_thread`）不在管制范围：它常被基准和一次性
    脚本局部使用，不会扩张常驻线程。
    """
    for path, text in rust_files(SRC, CRATES):
        rel = path.relative_to(ROOT).as_posix()
        if rel == RUNTIME_ANCHOR:
            continue
        for lineno, line in enumerate(text.splitlines(), 1):
            stripped = line.lstrip()
            if stripped.startswith(("//", "///", "//!")):
                continue
            if SECOND_RUNTIME.search(line):
                fail(
                    "single-runtime",
                    rel,
                    f"第 {lineno} 行：{stripped[:80]}（运行时只能建在 {RUNTIME_ANCHOR}）",
                )


# ---------------------------------------------------------------- 规则 10：JSON 动作名

# 内置命令面板与默认键位表（两块都 include_str! 进二进制）。
ACTION_JSONS = (ROOT / "assets" / "commands.json", ROOT / "assets" / "keybinds.json")


def iter_actions(node) -> list[str]:
    """递归取出所有 `"action": "ns::Name"` 的值（两个文件的布局不同，不依赖 schema）。"""
    found: list[str] = []
    if isinstance(node, dict):
        for key, value in node.items():
            if key == "action" and isinstance(value, str):
                found.append(value)
            found.extend(iter_actions(value))
    elif isinstance(node, list):
        for value in node:
            found.extend(iter_actions(value))
    return found


def iter_name_keys(node) -> list[str]:
    """递归取出所有 `"name_key": "ACTION_X"` 的值（同 `iter_actions` 的口径）。"""
    found: list[str] = []
    if isinstance(node, dict):
        for key, value in node.items():
            if key == "name_key" and isinstance(value, str):
                found.append(value)
            found.extend(iter_name_keys(value))
    elif isinstance(node, list):
        for value in node:
            found.extend(iter_name_keys(value))
    return found


# 支持的三个桌面目标（与 CI 的非 Windows 矩阵 + 本机一致）。
DESKTOP_PLATFORMS = ("macos", "linux", "windows")


def iter_key_bindings(node) -> list[dict]:
    """递归取出所有同时带 `"key"` 与 `"action"` 的对象（`keybinds.json` 的一行绑定）。"""
    found: list[dict] = []
    if isinstance(node, dict):
        if isinstance(node.get("key"), str) and isinstance(node.get("action"), str):
            found.append(node)
        for value in node.values():
            found.extend(iter_key_bindings(value))
    elif isinstance(node, list):
        for value in node:
            found.extend(iter_key_bindings(value))
    return found


def _binding_platforms(spec: str | None) -> tuple[str, ...]:
    """`platform` 字段适用的目标：缺省 = 全部；`macos` 只此一家；`!macos` 是其余。"""
    if spec is None:
        return DESKTOP_PLATFORMS
    negated = spec.startswith("!")
    name = spec[1:] if negated else spec
    return tuple(p for p in DESKTOP_PLATFORMS if (p != name) == negated)


def _normalized_keystroke(key: str, target: str) -> str:
    """gpui `Keystroke::parse` 的口径：`secondary` 在 macOS 是 platform（cmd）修饰键，其余目标是 ctrl。

    所以 `cmd-x`（限 macos）与 `secondary-x` 在 macOS 上是**同一个按键**——按键名要按
    目标归一之后才能比较两条绑定是不是同一个。
    """
    return "-".join(
        ("cmd" if target == "macos" else "ctrl") if part == "secondary" else part
        for part in key.lower().split("-")
    )


def check_json_actions() -> None:
    """`commands.json` / `keybinds.json` 里的 action 名必须对应一个真实的 Rust 动作。

    缘由：这两块 JSON 是随二进制硬编码的数据，不是用户配置——写错一个字母的
    后果是**静默的功能消失**：键位表里打错 → 那个键按下什么也不发生；命令面板
    打错 → `build_action` 在 `src/ui/command_palette.rs:289` 直接 panic
    （release 是 panic=abort，一次拼写错误就换一次进程死亡）。CamelCase 叶子名
    在 `actions!(ns, [...])` 里必然是源码的一个整词，所以「叶子名在 Rust 源码
    里不存在」就是拼错的可靠信号。
    """
    sources = "\n".join(text for _, text in rust_files(SRC, CRATES))
    for path in ACTION_JSONS:
        rel = path.relative_to(ROOT).as_posix()
        try:
            data = json.loads(path.read_text(encoding="utf-8"))
        except json.JSONDecodeError as err:
            fail("json-actions", rel, f"JSON 解析失败：{err}")
            continue
        for action in iter_actions(data):
            leaf = action.rsplit("::", 1)[-1]
            if not re.search(rf"\b{re.escape(leaf)}\b", sources):
                fail(
                    "json-actions",
                    rel,
                    f"`{action}` 的叶子标识符 `{leaf}` 在 Rust 源码里不存在（拼错？）",
                )
        # 标签口径：`name_key` 必须有 Rust 侧的 `tr!`/`tr_noop!` 声明。
        # 只写在 JSON 里的键永远不会被 i18n 生成器扫进 en.json（生成器只扫 Rust），
        # 于是命令面板那次 `I18N_MANAGER.lookup` 只能拿到裸键名——界面直接显示
        # `ACTION_FOO`，而 i18n-keys / i18n-coverage 两条规则都看不见它。
        used = code_translation_keys()
        for key in iter_name_keys(data):
            if key not in used:
                fail(
                    "json-actions",
                    rel,
                    f"`name_key` {key} 没有任何 tr!/tr_noop! 声明（界面会显示裸键名）",
                )
        # 同一个绑定只声明一次：按目标归一化按键后（`_normalized_keystroke`），
        # `目标 + 按键 + action + context` 四者都相同就是同一绑定的两行。2026-12-05 的
        # `keybinds.json` 里就有两行：`cmd-right`/`cmd-left`（限 macos）与
        # `secondary-right`/`secondary-left` 在 macOS 上逐字段等价——第二行是死配置，
        # 而读的人会以为存在两个绑定。
        seen: dict[tuple[str, str, str, str], int] = {}
        for index, binding in enumerate(iter_key_bindings(data), 1):
            for target in _binding_platforms(binding.get("platform")):
                identity = (
                    target,
                    _normalized_keystroke(binding["key"], target),
                    binding["action"],
                    binding.get("context") or "",
                )
                if identity in seen:
                    fail(
                        "json-actions",
                        rel,
                        f"第 {index} 条绑定与第 {seen[identity]} 条在 {target} 上完全等价"
                        f"（`{binding['key']}` → `{binding['action']}`，context "
                        f"`{binding.get('context')}`）：同一个绑定只声明一次",
                    )
                else:
                    seen[identity] = index


# ---------------------------------------------------------------- 规则 11：门禁自文档

def check_gate_doc() -> None:
    """每条规则都得在 `GOVERNANCE.local.md` §1 同时有「防什么」与「反证」两行。

    缘由：本仓的门禁纪律是「只验证绿的规则等于没规则」——一条规则必须能被故意
    触发成红，否则它可能只是正则写错了、永远命中零处。但这份纪律本身以前只靠
    人记得：新加规则时忘了写反证行，没人会发现。这里用一条最轻的机械检查把它
    钉住：规则名在 §1 的表格行里至少出现两次（定义 + 反证），且表格里不得出现
    不存在的规则名（幽灵行）。
    """
    text = _governance_text()
    if text is None:
        _skip_governance("gate-doc")
        return
    # 只扫 §1：文档别处的表格（模块依赖图、状态所有权地图）第一列也是反引号
    # 标识符，全文扫描会把它们当成幽灵规则名。
    section = text.split("\n## 2.", 1)[0]
    named = re.findall(r"^\| `([a-z][a-z0-9-]*)` \|", section, re.MULTILINE)
    counts: dict[str, int] = {}
    for name in named:
        counts[name] = counts.get(name, 0) + 1

    implemented = {
        rule.__name__.removeprefix("check_").replace("_", "-") for rule in RULES
    }
    for name, count in sorted(counts.items()):
        if name not in implemented:
            fail(
                "gate-doc",
                "GOVERNANCE.local.md",
                f"表格里的 `{name}` 不是已实现的规则（幽灵行）",
            )
    for name in sorted(implemented):
        count = counts.get(name, 0)
        if count < 2:
            fail(
                "gate-doc",
                "GOVERNANCE.local.md",
                f"规则 `{name}` 缺反证行（§1 只出现 {count} 次，需要定义 + 反证各一行）",
            )


# ---------------------------------------------------------------- 规则 12：profile 同步


def check_profile_parity() -> None:
    """`release-fat` 必须只是 `release` 的「lto=fat」版——两张 package 表逐键全等。

    缘由：cargo 的自定义 profile **不继承 package overrides**（文档化限制），
    `Cargo.toml` 里的两张表是从 release 整体复制改名的。漏改一次的后果是**静默
    回到 opt-level 3**：2026-11-06 实测 z 档把 exe 从 33,064,960 压到
    32,687,616 B（−377,344 B），漏同步就平白丢掉这 1.14%，而构建、测试、运行
    全部正常，没人会发现。AGENTS.md 把「两处同步」写成人工约定——这里改成机器检查。
    """
    manifest = load_manifest(ROOT / "Cargo.toml").get("profile", {})
    release = manifest.get("release")
    fat = manifest.get("release-fat")
    if release is None or fat is None:
        fail("profile-parity", "Cargo.toml", "缺少 [profile.release] 或 [profile.release-fat]")
        return

    if fat.get("inherits") != "release":
        fail("profile-parity", "Cargo.toml", "[profile.release-fat] 必须 inherits = \"release\"")
    extra = set(fat) - {"inherits", "lto", "package"}
    for key in sorted(extra):
        fail(
            "profile-parity",
            "Cargo.toml",
            f"[profile.release-fat] 只允许覆盖 lto，多出 `{key}`（应继承 release）",
        )

    release_packages = release.get("package", {})
    fat_packages = fat.get("package", {})
    for key in sorted(set(release_packages) | set(fat_packages)):
        if release_packages.get(key) != fat_packages.get(key):
            fail(
                "profile-parity",
                "Cargo.toml",
                f"package 表项 `{key}` 不一致（cargo 不继承 package overrides，必须整体复制）",
            )


# ---------------------------------------------------------------- 规则 13：模块循环


# 测试助手模块（`#[doc(hidden)] pub mod testing`）天然被各模块引用，自己也要用被测
# 模块的类型；把它算进生产依赖图会永久制造一个假环。它是测试域的入口，不是生产依赖。
_CYCLE_EXEMPT_NODES = {"testing"}

# 原始字符串的起始（`r"` / `r#"` / `br"` / `cr##"` …）；结束标记是同个数的 `#`。
_RAW_STRING_HEAD = re.compile(r'(?:br|cr|r)(#*)"')
_IDENT_CHAR = re.compile(r"[A-Za-z0-9_]")
_MOD_HEAD = re.compile(
    r"^\s*(?:pub(?:\([a-z]+\))?\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*(\{|;)"
)
# 开头是这些关键字的条目，边界才界定得可靠（`;` 或按花括号配对）
_ITEM_HEAD = re.compile(
    r"^\s*(?:pub(?:\([a-z]+\))?\s+)?(?:async\s+|unsafe\s+|extern\s+\"[^\"]*\"\s+)*"
    r"(?:mod|fn|impl|struct|enum|union|trait|use|static|const|type|macro_rules!)\b"
)
_CFG_TOKEN = re.compile(r'\s*("(?:[^"\\]|\\.)*"|[A-Za-z_][A-Za-z0-9_.]*|[(),=!])')


def _cfg_eval(tokens: list[str], pos: list[int]):
    """cfg 条件的三值求值（按 `test = 假`）：其余谓词（feature / target_os / …）一律「未知」。

    返回 `True` / `False` / `None`（未知）。`all` 有一个假即假，`any` 有一个真即真，
    其余含未知则未知。token 流不完整时抛 `IndexError`，由调用方按生产处理。
    """
    token = tokens[pos[0]]
    pos[0] += 1
    if token == "(":
        value = _cfg_eval(tokens, pos)
        pos[0] += 1  # 跳过 ")"
        return value
    if (
        token in ("not", "any", "all")
        and pos[0] < len(tokens)
        and tokens[pos[0]] == "("
    ):
        pos[0] += 1
        args = []
        while True:
            args.append(_cfg_eval(tokens, pos))
            if pos[0] >= len(tokens) or tokens[pos[0]] != ",":
                pos[0] += 1  # 跳过 ")"
                break
            pos[0] += 1
        if token == "not":
            return None if args[0] is None else not args[0]
        if token == "all":
            if any(arg is False for arg in args):
                return False
            return None if None in args else True
        if any(arg is True for arg in args):
            return True
        return None if None in args else False
    # 原子：`name = "value"` / `name != "value"` 一律未知，裸 `test` 为假，其余裸谓词未知
    if pos[0] < len(tokens) and tokens[pos[0]] in ("=", "!"):
        pos[0] += 2
        return None
    return False if token == "test" else None


def _cfg_implies_test(line: str) -> bool:
    """这一行的 `#[cfg(..)]` 是否**蕴含** `test`——test 关掉时整条条件必为假。

    不能用「条件里含 test」判断：`not(test)`、`any(feature = "online", not(test))`
    都是生产代码，`any(test, ..)` 在 test 关掉时也仍可能成立。解析不了的条件按
    生产处理（不豁免）。只认单行写法的属性。
    """
    match = re.match(r"^\s*#\[cfg\((.*)\)\]\s*$", line)
    if not match:
        return False
    text = match.group(1).strip()
    tokens: list[str] = []
    position = 0
    while position < len(text):
        found = _CFG_TOKEN.match(text, position)
        if found is None:
            return False
        tokens.append(found.group(1))
        position = found.end()
    try:
        return _cfg_eval(tokens, [0]) is False
    except IndexError:
        return False


def _blank_spans(src: str):
    """按词法产出注释与字符串/字符字面量的 `(起始, 结束, 种类)`：区间半开，种类为 `comment` 或 `literal`。

    必须按词法走，不能用一条正则：`'"'` 会被当成字符串开头，`r"C:\\"` 里紧贴收尾
    引号的反斜杠会被当成转义——两种情形都会一路吞到下一个引号，把中间的代码连
    同花括号一起抹掉，测试模块的边界随之算错（2026-12-05 实测：测试区判定受影响
    的 7 个文件里，测试行被当成生产行的有之，反之亦然）。抹掉
    （`_strip_comments_and_strings`）与只取字符串字面量（`_string_literals`）共用这一份词法。
    """
    length = len(src)
    i = 0
    while i < length:
        ch = src[i]
        raw = (
            _RAW_STRING_HEAD.match(src, i)
            if ch in "bcr" and (i == 0 or not _IDENT_CHAR.match(src[i - 1]))
            else None
        )
        start = i
        if src.startswith("//", i):
            end = src.find("\n", i)
            end = length if end < 0 else end
            kind = "comment"
        elif src.startswith("/*", i):
            depth, j = 1, i + 2
            while j < length and depth:
                if src.startswith("/*", j):
                    depth, j = depth + 1, j + 2
                elif src.startswith("*/", j):
                    depth, j = depth - 1, j + 2
                else:
                    j += 1
            end, kind = j, "comment"
        elif raw is not None:
            closing = '"' + raw.group(1)
            end = src.find(closing, raw.end())
            end = length if end < 0 else end + len(closing)
            kind = "literal"
        elif ch == '"':
            j = i + 1
            while j < length and src[j] != '"':
                j += 2 if src[j] == "\\" else 1
            end, kind = min(j + 1, length), "literal"
        elif ch == "'" and i + 1 < length and (src[i + 1] == "\\" or (i + 2 < length and src[i + 2] == "'")):
            # 字符字面量（`'x'` / `'\\n'` / `'\\u{…}'`）；`'a` 这种后面不是 `'` 的是生命周期，原样保留
            j = i + 2
            if src[j - 1] == "\\" and j < length and src[j] == "u" and src[j + 1 : j + 2] == "{":
                j = src.find("}", j)
                j = length if j < 0 else j + 1
            end, kind = min(j + 1, length), "literal"
        else:
            i += 1
            continue
        yield start, end, kind
        i = end


def _strip_comments_and_strings(src: str) -> str:
    """把注释、字符串与字符字面量替换成空白；换行数不变，结果与原文逐行对齐。"""
    out: list[str] = []
    last = 0
    for start, end, _kind in _blank_spans(src):
        out.append(src[last:start])
        out.append("\n" * src.count("\n", start, end) or " ")
        last = end
    out.append(src[last:])
    return "".join(out)


def _string_literals(src: str) -> list[tuple[int, str]]:
    """字符串与字符字面量的 `(起始行号, 原文片段)`，按出现次序；行号指向片段在原文里的第一行。"""
    return [
        (src.count("\n", 0, start), src[start:end])
        for start, end, kind in _blank_spans(src)
        if kind == "literal"
    ]


def _comment_lines(src: str) -> list[tuple[int, str]]:
    """注释的 `(起始行号, 原文片段)`，按出现次序；跨行注释按物理行切开，每行一项。"""
    out: list[tuple[int, str]] = []
    for start, end, kind in _blank_spans(src):
        if kind == "comment":
            first = src.count("\n", 0, start)
            out.extend(
                (first + offset, line)
                for offset, line in enumerate(src[start:end].split("\n"))
            )
    return out


def _after_attributes(lines: list[str], index: int) -> int:
    """`lines[index]` 是属性时，返回其后第一条目行的行号（属性之间可能还夹着别的属性或文档注释）。"""
    follow = index + 1
    while follow < len(lines) and lines[follow].lstrip().startswith(("#[", "///")):
        follow += 1
    return follow


def _test_gated_mod(
    lines: list[str], index: int
) -> tuple[int, str, str] | None:
    """`lines[index]` 是纯测试门控的 `#[cfg]` 时，返回其后 `mod` 声明的 `(行号, 模块名, "{" 或 ";")`。"""
    follow = _after_attributes(lines, index)
    head = _MOD_HEAD.match(lines[follow]) if follow < len(lines) else None
    return (follow, head.group(1), head.group(2)) if head else None


def _block_end(bare: list[str], start: int) -> int:
    """从 `start` 行按花括号配对找到块尾行号；`bare` 须已剥掉注释与字面量。"""
    depth = 0
    for k in range(start, len(bare)):
        depth += bare[k].count("{") - bare[k].count("}")
        if depth <= 0:
            return k
    return len(bare) - 1


def _test_gated_item_end(bare: list[str], lines: list[str], index: int) -> int | None:
    """`lines[index]` 是纯测试门控的属性时，返回它所标注条目的末行号。

    只界定开头是条目关键字的项（`fn` / `use` / `impl` / `static` / `mod` / …）：在圆括号
    深度为 0 处先遇到 `;` 即到此为止，先遇到 `{` 即按花括号配对到块尾。其余形态
    （结构体字段、match 分支上的门控）边界不可靠，返回 `None`，调用方按生产行保留。
    """
    start = _after_attributes(lines, index)
    if start >= len(lines) or not _ITEM_HEAD.match(lines[start]):
        return None
    paren = 0
    for k in range(start, len(bare)):
        for ch in bare[k]:
            if ch == "(":
                paren += 1
            elif ch == ")":
                paren -= 1
            elif paren <= 0 and ch == ";":
                return k
            elif paren <= 0 and ch == "{":
                return _block_end(bare, k)
    return len(bare) - 1


def _production_line_numbers(lines: list[str]) -> list[int]:
    """纯测试门控的条目之外的原始行号。

    测试里的反向引用与夹具不算生产代码。返回行号而不是文本，是为了让需要报
    「第几行」的规则在剥掉测试块之后仍指向原文件的位置。门控条件由
    `_cfg_implies_test` 判定（`#[cfg(not(test))]` 是生产代码）；声明式
    （`#[cfg(test)] mod x;`）的子模块文件本身由 `_cfg_test_module_files` 识别。
    """
    bare = _strip_comments_and_strings("\n".join(lines)).split("\n")
    kept: list[int] = []
    i = 0
    while i < len(lines):
        end = (
            _test_gated_item_end(bare, lines, i) if _cfg_implies_test(lines[i]) else None
        )
        if end is not None:
            i = end + 1
            continue
        kept.append(i)
        i += 1
    return kept


def _drop_cfg_test_blocks(src: str) -> str:
    """丢掉 `#[cfg(test)] mod tests { .. }` 这类整块：测试里的反向引用不是生产环。"""
    lines = src.splitlines()
    return "\n".join(lines[i] for i in _production_line_numbers(lines))


def _module_file_candidates(parent: pathlib.Path, name: str) -> list[str]:
    """`mod name;` 在 2018+ 版式下的落点：根文件（`lib.rs` / `main.rs` / `mod.rs`）找同目录，
    其余文件只找自己的同名子目录。平铺与目录形式都算，存在即命中。"""
    directory = parent.parent
    if parent.stem in ("lib", "main", "mod"):
        files = [directory / f"{name}.rs", directory / name / "mod.rs"]
    else:
        nested = directory / parent.stem
        files = [nested / f"{name}.rs", nested / name / "mod.rs"]
    return [path.relative_to(ROOT).as_posix() for path in files if path.is_file()]


def _cfg_test_module_files() -> set[str]:
    """被纯测试门控的 `mod x;` 声明的子模块文件——按文件名规则看是生产文件，实际只进测试构建。

    本仓的 `scan/discover.rs` 的 `helpers`、`src/main.rs` 的 `test_support`、各 `*_bench`
    等都是这种模块级门控。门控条件经 `_cfg_implies_test` 判定，`#[cfg(not(test))] pub mod`
    这种「生产专用」声明不算。按 `#[cfg(test)]` 行范围切测试区间的脚本看不到它们
    （GOVERNANCE §3「审计方法陷阱」）；这里按声明直接认出来，供各规则当测试文件处理。
    """
    declared: set[str] = set()
    for path, text in rust_files(SRC, CRATES):
        lines = text.split("\n")
        for index, line in enumerate(lines):
            if not _cfg_implies_test(line):
                continue
            head = _test_gated_mod(lines, index)
            if head and head[2] == ";":
                declared.update(_module_file_candidates(path, head[1]))
    return declared


_CFG_TEST_MODULE_FILES: set[str] | None = None


def _is_test_file(rel: str) -> bool:
    global _CFG_TEST_MODULE_FILES
    if _CFG_TEST_MODULE_FILES is None:
        _CFG_TEST_MODULE_FILES = _cfg_test_module_files()
    return (
        rel.endswith("/tests.rs")
        or "/tests/" in rel
        or rel in _CFG_TEST_MODULE_FILES
    )


# `pub mod x;`（可带可见性修饰）；`#[doc(hidden)]` 之后的第一个条目。
_DOC_HIDDEN_MOD = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*;")
DOC_HIDDEN_ATTRIBUTE = re.compile(r"^\s*#\[\s*doc\s*\(\s*hidden\s*\)\s*\]")


def _doc_hidden_module_files() -> set[str]:
    """`#[doc(hidden)] pub mod x;` 声明的子模块文件——不进公开 API 的跨 crate 测试夹具。

    本仓只有 `crates/meliora-library/src/testing.rs` 一处：它没有 `#[cfg(test)]` 门控
    （别的 crate 的测试要经普通依赖取用），所以按编译面它是生产代码，按调用方它只有
    测试。`no-inline-sql` 关心的是「应用路径上的语句是否在 schema 检查面内」，对不上号，
    该规则按测试文件处理它；其余规则不动（它们关的是别的性质）。
    """
    declared: set[str] = set()
    for path, text in rust_files(SRC, CRATES):
        lines = text.split("\n")
        for index, line in enumerate(lines):
            if not DOC_HIDDEN_ATTRIBUTE.match(line):
                continue
            follow = _after_attributes(lines, index)
            head = _DOC_HIDDEN_MOD.match(lines[follow]) if follow < len(lines) else None
            if head:
                declared.update(_module_file_candidates(path, head.group(1)))
    return declared


# 分组导入先吃完整棵 use 树，避免把中间路径或同名的顶层模块当作依赖。
_PATH_IDENT = r"(?:r#)?[A-Za-z_]\w*"
_CRATE_REF = re.compile(
    r"\buse\s+crate\s*::(?P<tree>[^;]+);"
    rf"|\bcrate\s*::\s*(?P<path>{_PATH_IDENT}(?:\s*::\s*{_PATH_IDENT})*)"
)


def _import_paths(tree: str):
    """展开 use crate::a::{b::{self, X as Y}, c::*}，按花括号恢复父路径。"""
    prefixes = [()]
    parts = []
    for token in re.findall(rf"\bas\s+{_PATH_IDENT}|{_PATH_IDENT}|[{{}},*]", tree):
        if token == "{":
            prefixes.append(prefixes[-1] + tuple(parts))
            parts.clear()
        elif token in (",", "}"):
            if parts:
                yield prefixes[-1] + tuple(parts)
                parts.clear()
            if token == "}" and len(prefixes) > 1:
                prefixes.pop()
        elif token in ("self", "*"):
            yield prefixes[-1] + tuple(parts)
            parts.clear()
        elif not re.match(r"as\s", token):
            parts.append(token.removeprefix("r#"))
    if parts:
        yield prefixes[-1] + tuple(parts)


def _module_targets(text: str, nodes: set[str]) -> set[str]:
    """按最长已知模块前缀解析生产代码的绝对路径，成员与根应用共用。"""
    targets = set()
    for match in _CRATE_REF.finditer(text):
        tree, path = match.groups()
        paths = _import_paths(tree) if tree else [re.split(r"\s*::\s*", path)]
        for parts in paths:
            for end in range(len(parts), 0, -1):
                module = "::".join(part.removeprefix("r#") for part in parts[:end])
                if module in nodes:
                    targets.add(module)
                    break
    return targets


def _module_node(relative: pathlib.Path) -> str | None:
    """相对 crate/src 的文件路径映射到一、二级模块。"""
    parts = relative.with_suffix("").parts
    if parts[0] in ("lib", "main"):
        return None
    if len(parts) == 2 and parts[1] in ("mod", "lib", "main"):
        return parts[0]
    return "::".join(parts[:2])


def _module_graph(crate_dir: pathlib.Path) -> tuple[set[str], dict[str, set[str]]]:
    """一个 member 的模块级依赖图：节点 = `src` 下的一/二级模块，边 = 生产代码里去重后的 `crate::` 引用。

    根 bin 不在此列（`ui::app` 是组装根，星形引用是设计）。测试文件（含模块级
    `#[cfg(test)] mod x;` 声明的子模块）与 `vendor/` 不进图；`testing` 这类测试域入口
    留作节点但不出边（`_CYCLE_EXEMPT_NODES`）。
    """
    src = crate_dir / "src"
    files = [
        p
        for p in src.rglob("*.rs")
        if "vendor" not in p.parts
        and not _is_test_file(p.relative_to(ROOT).as_posix())
    ]
    nodes = {n for p in files if (n := _module_node(p.relative_to(src)))}
    edges: dict[str, set[str]] = {}
    for path in files:
        me = _module_node(path.relative_to(src))
        if me is None or me in _CYCLE_EXEMPT_NODES:
            continue
        text = _drop_cfg_test_blocks(
            _strip_comments_and_strings(path.read_text(encoding="utf-8"))
        )
        targets = _module_targets(text, nodes) - _CYCLE_EXEMPT_NODES - {me}
        if targets:
            edges.setdefault(me, set()).update(targets)
    return nodes, edges


def print_module_graph() -> None:
    """打印 member 与根应用的模块图规模，供治理记录复算。"""
    for crate_dir in sorted((ROOT / "crates").iterdir()):
        if not (crate_dir / "src").is_dir():
            continue
        nodes, edges = _module_graph(crate_dir)
        print(f"{crate_dir.name}\t{len(nodes)} 节点\t{sum(len(v) for v in edges.values())} 边")
    edges = _bin_module_graph()
    print(f"meliora (bin)\t{len(edges)} 节点\t{sum(len(v) for v in edges.values())} 边")


_BIN_MOD_RE = re.compile(
    r'(?:(?:#\[path\s*=\s*"([^"]+)"\])\s*)?'
    r'(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z0-9_]+)\s*;'
)


def _bin_module_graph() -> dict[str, set[str]]:
    """bin（`src/main.rs`）的完整模块路径依赖图。

    与 `_module_graph` 的一/二级粗节点不同，bin 用完整模块路径：
    `ui::library::kugou_playlists` 与 `ui::library` 是不同节点，装配层一旦
    引入环，报出的就是具体的一对文件模块。测试文件与 `#[cfg(test)]` 块与
    member 图一样排除（`_drop_cfg_test_blocks`）。
    """
    modules: dict[tuple[str, ...], pathlib.Path] = {}
    seen: set[pathlib.Path] = set()

    def visit(path: pathlib.Path, prefix: tuple[str, ...]) -> None:
        path = path.resolve()
        if path in seen:
            return
        seen.add(path)
        if prefix:
            modules[prefix] = path
        raw = path.read_text(encoding="utf-8", errors="replace")
        text = _drop_cfg_test_blocks(_strip_comments_and_strings(raw))
        # `#[path = "..."] mod x;` 的路径字面量会被字符串剥离抹掉，从原文抓。
        path_names: set[str] = set()
        for match in re.finditer(
            r'#\[path\s*=\s*"([^"]+)"\]\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z0-9_]+)\s*;',
            raw,
        ):
            name = match.group(2)
            path_names.add(name)
            child = (path.parent / match.group(1)).resolve()
            if not child.is_file():
                continue
            try:
                rel = child.relative_to(ROOT).as_posix()
            except ValueError:
                continue
            if not _is_test_file(rel):
                visit(child, prefix + (name,))
        for match in _BIN_MOD_RE.finditer(text):
            name = match.group(2)
            if name in path_names:
                continue
            for rel in _module_file_candidates(path, name):
                if _is_test_file(rel):
                    continue
                visit(ROOT / rel, prefix + (name,))
                break

    visit(ROOT / "src" / "main.rs", ())

    nodes = {"::".join(key) for key in modules}
    edges: dict[str, set[str]] = {}
    for prefix, path in modules.items():
        raw = path.read_text(encoding="utf-8", errors="replace")
        text = _drop_cfg_test_blocks(_strip_comments_and_strings(raw))
        me = "::".join(prefix)
        edges[me] = _module_targets(text, nodes) - {me}
    return edges


def _find_sccs(edges: dict[str, set[str]]) -> list[list[str]]:
    """迭代式 Tarjan：返回全部强连通分量（节点须在 `edges` 里，哪怕无出边）。"""
    index: dict[str, int] = {}
    low: dict[str, int] = {}
    stack: list[str] = []
    on_stack: set[str] = set()
    counter = 0
    components: list[list[str]] = []
    for start in sorted(edges):
        if start in index:
            continue
        work = [(start, iter(sorted(edges.get(start, ()))))]
        while work:
            node, it = work[-1]
            if node not in index:
                index[node] = low[node] = counter
                counter += 1
                stack.append(node)
                on_stack.add(node)
            advanced = False
            for nxt in it:
                if nxt not in index:
                    work.append((nxt, iter(sorted(edges.get(nxt, ())))))
                    advanced = True
                    break
                if nxt in on_stack:
                    low[node] = min(low[node], index[nxt])
            if advanced:
                continue
            work.pop()
            if work:
                parent = work[-1][0]
                low[parent] = min(low[parent], low[node])
            if low[node] == index[node]:
                comp: list[str] = []
                while True:
                    item = stack.pop()
                    on_stack.discard(item)
                    comp.append(item)
                    if item == node:
                        break
                components.append(comp)
    return components


def check_module_cycles() -> None:
    """检查 member 与 bin 生产代码的 crate:: 路径循环，包含分组导入。

    共享 use 树展开器保持嵌套路径前缀，别名与通配符按所属模块计边。
    注释、字符串和测试项由统一词法与 cfg 处理排除。self::、super:: 及
    未限定名称的引用尚未解析，图中零环只表示当前扫描范围内没有循环。
    member 用一/二级粗节点（`_module_graph`）；bin 用完整模块路径
    （`_bin_module_graph`，`ui::app` 这类组装根的星形引用允许，双向环不允许）。
    两段共用 `_find_sccs`。
    """
    for crate_dir in sorted((ROOT / "crates").iterdir()):
        if not (crate_dir / "src").is_dir():
            continue
        _, edges = _module_graph(crate_dir)

        # Tarjan（迭代式，避免深递归爆栈）。
        for comp in _find_sccs(edges):
            if len(comp) > 1:
                rel = crate_dir.name
                fail(
                    "module-cycles",
                    f"crates/{rel}/src",
                    "模块级循环：" + " ↔ ".join(sorted(comp)),
                )

    # bin 装配层用完整模块路径图（member 用一/二级粗节点）：`ui::app` 这类
    # 组装根的星形引用允许，双向环不允许。
    for comp in _find_sccs(_bin_module_graph()):
        if len(comp) > 1:
            fail(
                "module-cycles",
                "src",
                "bin 模块级循环：" + " ↔ ".join(sorted(comp)),
            )


def check_doc_paths() -> None:
    """GOVERNANCE §1/§7/§9 里反引号引用的文件必须真实存在。

    概念→文件索引（§7）与运行时拓扑（§9）是 Locality of Change 的唯一入口；
    它们的价值全在「指得准」——文件被拆走/改名后索引默默指空，下个 agent
    按索引找不到权威实现，整个机制就退化成谣言。只扫这三节：历史叙事里
    的旧路径是有意保留的，不能判红。
    """
    text = _governance_text()
    if text is None:
        _skip_governance("doc-paths")
        return
    sections = re.split(r"^## \d+\. ", text, flags=re.M)
    heads = re.findall(r"^## (\d+)\. ", text, flags=re.M)
    live = ""
    for number, body in zip(heads, sections[1:]):
        if number in ("1", "7", "9"):
            live += body
    # 只认「看起来是仓库相对路径」的反引号片段（必须带 `/`：裸文件名如 en.json
    # 无法定位），去掉可能的 :行号 后缀。
    token = re.compile(r"`([A-Za-z0-9_][A-Za-z0-9_.-]*/[A-Za-z0-9_./-]*\.(?:rs|toml|json|py|yml|yaml|md|rc|reference|x?html))(?::\d+(?:-\d+)?)?`")
    # 机器本地文件（.gitignore 覆盖，CI 上本就不存在）与构建产物。
    skip_prefixes = ("target/", "%", "D:/", "C:/")
    skip_exact = {
        "build-release.cmd",
        "check-release.cmd",
        "clippy-release.cmd",
        ".cargo/config.toml",
    }
    for match in token.finditer(live):
        rel = match.group(1)
        if rel.startswith(skip_prefixes) or rel in skip_exact or "<" in rel or "*" in rel:
            continue
        if not (ROOT / rel).exists():
            fail("doc-paths", f"GOVERNANCE.local.md → {rel}", "索引指向的文件不存在（拆分/改名后漏改）")


def check_no_mojibake() -> None:
    """源与文档不得含 U+FFFD 替换字符。

    防什么：编码事故（非 UTF-8 工具回写、跨代码页剪切粘贴）会把中文注释里
    单个字符静默换成 `\ufffd`——编译、渲染、grep 全部正常，只有人读到才发现。
    """
    pruned = {"target", ".git", "vendor", "node_modules"}
    for current, dirs, files in os.walk(ROOT):
        dirs[:] = [d for d in dirs if d not in pruned and not d.startswith("target-")]
        for name in files:
            if not name.endswith((".rs", ".md", ".toml", ".json", ".py")):
                continue
            path = pathlib.Path(current) / name
            text = path.read_text(encoding="utf-8", errors="ignore")
            if "\ufffd" not in text:
                continue
            bad = [str(i) for i, line in enumerate(text.splitlines(), 1) if "\ufffd" in line]
            fail("no-mojibake", path.relative_to(ROOT).as_posix(), f"第 {'/'.join(bad[:5])} 行含替换字符")


# ---------------------------------------------------------------- 规则 16：内嵌资源

# rust-embed 把 `assets/` 以 `!bundled:` 前缀挂给 gpui 的 svg 加载器；路径是字符串
# 字面量，错一个字母不会编译失败，只会在运行时静默丢图（控件区域变空）。
BUNDLED_REF = re.compile(r'"!bundled:([^"]+)"')


def check_bundled_assets() -> None:
    """`!bundled:` 引用的资源文件必须存在于 `assets/`。

    缘由：图标与图片路径走字符串（`crates/meliora-ui-core/src/components/icons.rs`
    的 `pub const` 名单），rust-embed 的目录嵌入对缺失文件一声不响——改名或删文件
    只做了一边，结果是控件区域全空，而构建、测试、门禁全部正常。
    """
    for path, text in rust_files(SRC, CRATES):
        rel = path.relative_to(ROOT).as_posix()
        for match in BUNDLED_REF.finditer(text):
            asset = match.group(1)
            # 前缀/格式串（`!bundled:icons/`、`format!("!bundled:{p}")`）不是具体文件名，跳过：
            # 它们描述的是命名空间，不是一笔资源引用。
            if "{" in asset or asset.endswith("/"):
                continue
            if not (ASSETS / asset).exists():
                line = text.count("\n", 0, match.start()) + 1
                fail(
                    "bundled-assets",
                    f"{rel}:{line}",
                    f"`!bundled:{asset}` 指向的文件不存在（运行时静默丢图）",
                )


# ---------------------------------------------------------------- 规则 17：字体族名

FONT_FAMILY_REF = re.compile(r'\.font_family\(\s*"([^"]+)"\s*\)')


def check_font_families() -> None:
    """`.font_family("X")` 里的字面量必须对应一个内嵌字体。

    缘由：族名是字符串，拼错不报错——gpui 静默回落到系统字体（与字体子集化漏跑
    的混排是同一类不可见退化，AGENTS.md 已把这个现象列入维护红线）。可内嵌的
    族名取自 `assets/fonts/*.ttf` 的文件名前缀（`Inter-Bold.ttf` → `Inter`），
    所以不存在需要手工维护的允许清单。
    """
    fonts_dir = ASSETS / "fonts"
    bundled = {
        re.sub(r"[\s-]", "", path.stem.split("-")[0]).lower()
        for path in fonts_dir.glob("*.ttf")
    }
    if not bundled:
        fail("font-families", fonts_dir.relative_to(ROOT).as_posix(), "找不到任何 .ttf，规则失效")
    for path, text in rust_files(SRC, CRATES):
        rel = path.relative_to(ROOT).as_posix()
        for match in FONT_FAMILY_REF.finditer(text):
            family = match.group(1)
            if re.sub(r"[\s-]", "", family).lower() not in bundled:
                line = text.count("\n", 0, match.start()) + 1
                fail(
                    "font-families",
                    f"{rel}:{line}",
                    f"`.font_family(\"{family}\")` 不是内嵌字体族（静默回落系统字体）",
                )


# ---------------------------------------------------------------- 规则 18：模块文档

# 「哪些文件/行算测试代码」的判定统一在规则 13 小节（`_is_test_file` /
# `_production_line_numbers`），本规则与规则 20/21 共用同一份定义。

# 大文件是读者（人也是 agent）进入一个子系统时的第一站。没有 `//!` 模块文档的文件只能靠
# 通读实现推断职责——这正是「深模块」的反面：接口就是文件本身，而它没有描述。
MODULE_DOC_LINE_THRESHOLD = 500
MODULE_DOC_WINDOW = 40

def check_module_docs() -> None:
    """生产 `.rs` 文件 ≥500 行必须在开头（前 40 行）有 `//!` 模块文档。

    缘由：2026-12-04 普查发现 27 个 ≥500 行文件完全没有模块文档，读者/agent 只能通读
    实现才知道它是什么、契约在哪。文档头是**最便宜的深模块接口**：职责、不变量、实测
    数字与「不要动」都写在水面上。阈值 500 是刻意的——小文件靠名字与类型自解释，大文件
    不行；当前全部合规，新增大文件不写文档即红。测试文件例外（`tests.rs` / `tests/` 与
    模块级 `#[cfg(test)] mod x;` 声明的子模块，判定见 `_is_test_file`）：它们的接口是测试名。
    """
    for path, text in rust_files(SRC, CRATES):
        rel = path.relative_to(ROOT).as_posix()
        if _is_test_file(rel):
            continue
        lines = text.splitlines()
        if len(lines) < MODULE_DOC_LINE_THRESHOLD:
            continue
        if not any(line.lstrip().startswith("//!") for line in lines[:MODULE_DOC_WINDOW]):
                fail(
                    "module-docs",
                    rel,
                    f"{len(lines)} 行的生产文件没有 `//!` 模块文档（前 {MODULE_DOC_WINDOW} 行内）",
                )


# ---------------------------------------------------------------- 规则 19：feature 门控字段

# 字段上的 feature 门控属性：`#[cfg(feature = "..")]`、any/not/all 组合与 `cfg_attr`。
_CFG_FEATURE_ATTR = re.compile(
    r"^\s*#\[cfg(?:_attr)?\(\s*(?:not\(|any\(|all\()?[^()\]]*\bfeature\b"
)
# 结构体字段行：有缩进的 `pub? 名字: 类型`。函数签名（`fn x(` / `let x: T`）与
# `Self {` 都不匹配；捕获组是可见性前缀（私有字段为 None）。
_FIELD_DECL = re.compile(r"^\s+(pub(?:\([a-z]+\))?\s+)?[A-Za-z_][A-Za-z0-9_]*\s*:")
# 向上找所属声明时，遇到的第一个条目关键字或闭花括号即停。
_ITEM_START = re.compile(
    r"^\s*(?:(?:pub(?:\([a-z]+\))?\s+)?(?:struct|enum|union|impl|fn|mod|trait|use|macro_rules!)\b|\})"
)
_STRUCT_DECL = re.compile(
    r"^\s*(pub|pub\(crate\)|pub\(super\))?\s*struct\s+([A-Za-z_][A-Za-z0-9_]*)"
)


def _item_attributes(lines: list[str], decl_index: int) -> list[str]:
    """紧贴第 `decl_index` 行声明上方的属性行（跳过文档注释）。"""
    attrs: list[str] = []
    index = decl_index - 1
    while index >= 0 and lines[index].lstrip().startswith(("#[", "///")):
        attrs.append(lines[index].strip())
        index -= 1
    return attrs


def _struct_fields(lines: list[str], decl_index: int) -> list[tuple[bool, bool]]:
    """花括号结构体的字段清单：`(是否按 feature 门控, 是否 pub)`，按声明顺序。"""
    fields: list[tuple[bool, bool]] = []
    gated = False
    for line in lines[decl_index + 1 :]:
        stripped = line.strip()
        if stripped in ("}", "};"):
            break
        if _CFG_FEATURE_ATTR.match(line):
            gated = True
        elif stripped.startswith(("#[", "///")):
            continue
        elif field := _FIELD_DECL.match(line):
            fields.append((gated, field.group(1) is not None))
            gated = False
    return fields


def check_cfg_field_guard() -> None:
    """字段按 cargo feature 门控、且未门控字段全是 `pub` 的 `pub struct` 必须
    `#[non_exhaustive]`。

    真实故障类（2026-12-03 实测）：`RefreshContext` 有一个按 feature 门控的私有字段，
    被另一个 member 用 struct literal 构造；门控字段在某个 feature 组合下消失，那个
    组合里 literal 突然多写/少写一个字段——只有 `--features online_sources` 单开时
    编不过，常用组合与当时的 CI 全绿。`#[non_exhaustive]` 让外部只能走构造函数，
    新增或门控字段就再也打不穿别处的 literal。

    只管外部「在某些组合下构造得了」的形态：`pub(crate)`/私有的 struct，或只要有
    一个未门控的私有字段，外部任何组合都写不出 literal，`#[non_exhaustive]` 是多余的
    （`QueueItemData`、`PlaybackThread` 属于后者）。enum 的结构体变体不在范围内。
    """
    for path, text in rust_files(CRATES):
        rel = path.relative_to(ROOT).as_posix()
        lines = text.split("\n")
        gated: dict[int, int] = {}
        for index, line in enumerate(lines[:-1]):
            if not _CFG_FEATURE_ATTR.match(line):
                continue
            field_index = index + 1
            while field_index < len(lines) and lines[field_index].lstrip().startswith(("#[", "///")):
                field_index += 1
            if field_index >= len(lines) or not _FIELD_DECL.match(lines[field_index]):
                continue
            owner = index
            while owner >= 0 and not _ITEM_START.match(lines[owner]):
                owner -= 1
            decl = _STRUCT_DECL.match(lines[owner]) if owner >= 0 else None
            if decl and decl.group(1) == "pub":
                gated.setdefault(owner, field_index)
        for decl_index, field_index in sorted(gated.items()):
            ungated = [is_pub for is_gated, is_pub in _struct_fields(lines, decl_index) if not is_gated]
            # 只要有一个未门控的私有字段，外部在任何 feature 组合下都写不出 literal。
            if not all(ungated):
                continue
            if any(attr.startswith("#[non_exhaustive]") for attr in _item_attributes(lines, decl_index)):
                continue
            fail(
                "cfg-field-guard",
                f"{rel}:{decl_index + 1}",
                f"`pub struct {_STRUCT_DECL.match(lines[decl_index]).group(2)}` 的字段按 "
                f"feature 门控（第 {field_index + 1} 行）却没有 `#[non_exhaustive]`："
                "门控字段在别的 feature 组合下消失，会把其它 crate 的 struct literal 打穿",
            )


# ---------------------------------------------------------------- 规则 20：裸锁 unwrap

# 只拦致命形态：取锁后裸 `unwrap()`。带参的 `unwrap_or_else(|e| e.into_inner())` 是非致命的
# 手工毒化恢复——它唯一合法的落点是 `crates/meliora-core/src/sync.rs` 的 `*_recovered` 助手
# 本体；把别处的同形写法也判红需要按文件豁免 sync.rs，那正是「规则不得需要 allowlist」
# 的门槛，故不纳入（别处目前零同形写法）。
# 注入反证教训（2026-12-05）：初版把 `_or_else` 也写成空参 `()` 而漏报带参形态，
# 改对之后又命中助手本体——两步才落到现在这个既无漏报又无豁免的边界。
LOCK_UNWRAP = re.compile(r"\.(?:lock|read|write)\(\)\s*\.\s*unwrap\(\)")


def check_no_lock_unwrap() -> None:
    """生产代码里不许取锁后裸 `unwrap`（当前全仓为 0，保持为 0）。

    release 构建是 panic=abort：生产路径上一次毒化就是一次进程死亡，而毒化只
    说明「持锁线程 panic 过」，锁里的数据结构通常仍然可用——所以六 member 与 bin
    遇到 poison 一律不 unwrap：多数经 `lock_recovered` / `read_recovered` 这类助手
    （唯一实现：`crates/meliora-core/src/sync.rs`）取回数据继续用，少数内联成
    `let Ok(guard) = x.lock() else { … }` 放弃这次操作。测试代码里裸 unwrap 合法
    （毒化即测试失败，本来就要红），故只看剥离 `#[cfg(test)]` 块之后的生产部分。
    """
    for path, text in rust_files(SRC, CRATES):
        rel = path.relative_to(ROOT).as_posix()
        if _is_test_file(rel):
            continue
        # 注释与字符串先抹掉再匹配（替换保持换行数，两个数组逐行对齐）。
        lines = text.split("\n")
        code = _strip_comments_and_strings(text).split("\n")
        for index in _production_line_numbers(lines):
            if LOCK_UNWRAP.search(code[index]):
                fail(
                    "no-lock-unwrap",
                    f"{rel}:{index + 1}",
                    f"{lines[index].strip()[:80]}（生产代码取锁走 `*_recovered` 助手，毒化不致命化）",
                )


# ---------------------------------------------------------------- 规则 21：未来日期

ISO_DATE = re.compile(r"(?<!\d)(20\d\d-\d\d-\d\d)(?!\d)")
# 除 Rust 之外会写日期标注的文本面：文档、门禁脚本、清单、工作流。
DATE_DOC_SUFFIXES = (".md", ".py", ".toml", ".yml", ".yaml")
# vendor 是第三方代码，它的日期不是本仓的断言；.zcode 是本地草稿目录。
DATE_PRUNED_DIRS = {"target", ".git", "vendor", "node_modules", ".zcode"}
# 容差一天：CI 按 UTC 计日，UTC+8 的作者在 0-8 点提交的「当天」比 CI 看到的日期大一天。
FUTURE_DATE_TOLERANCE_DAYS = 1


def check_no_future_dates() -> None:
    """日期标注不得晚于「今天 + 一天」。

    缘由：2026-12-03/04 两轮治理把日期写超前了 1~2 天（27 处，其中 7 处是未来日期，
    见提交 c2de898）。本仓文档的写法约束是「每行必须可验证」，而 AGENTS.md 里多条
    契约靠日期先后判定谁取代谁——一个还没到的日期既无法验证，又会打乱取代顺序。
    测试夹具里的远期日期（会员到期日之类）是数据不是断言，故 Rust 只看生产部分。
    """
    limit = (
        datetime.date.today() + datetime.timedelta(days=FUTURE_DATE_TOLERANCE_DAYS)
    ).isoformat()

    def scan(rel: str, text: str, only_production: bool = False) -> None:
        lines = text.split("\n")
        indices = _production_line_numbers(lines) if only_production else range(len(lines))
        for index in indices:
            for label in ISO_DATE.findall(lines[index]):
                if label > limit:
                    fail("no-future-dates", f"{rel}:{index + 1}", f"日期标注 {label} 还没到（写日期前先看系统时钟）")

    for path, text in rust_files(SRC, CRATES):
        rel = path.relative_to(ROOT).as_posix()
        if not _is_test_file(rel):
            scan(rel, text, only_production=True)
    for path, text in build_scripts():
        scan(path.relative_to(ROOT).as_posix(), text, only_production=True)
    for current, dirs, files in os.walk(ROOT):
        dirs[:] = [d for d in dirs if d not in DATE_PRUNED_DIRS and not d.startswith("target-")]
        for name in files:
            if not name.endswith(DATE_DOC_SUFFIXES):
                continue
            path = pathlib.Path(current) / name
            scan(path.relative_to(ROOT).as_posix(), path.read_text(encoding="utf-8", errors="ignore"))


# ---------------------------------------------------------------- 规则 22：测试函数必须在测试门控内

# `#[test]` / `#[tokio::test]` / `#[gpui::test(…)]`；`test_case` 之类不算（`\b` 后不得接标识符字符）。
TEST_ATTRIBUTE = re.compile(r"^\s*#\[\s*(?:[A-Za-z_][A-Za-z0-9_]*::)*test\b")


def check_tests_gated() -> None:
    """带测试属性的函数只能出现在测试门控内（`#[cfg(test)]` 模块、测试专用条目、模块级测试文件）。

    门控外的测试照样能跑——非测试构建里编译器会丢弃带 `#[test]` 的函数——但它对所有
    「剥掉 `#[cfg(test)]` 再检查」的规则和扫描来说都是生产代码。2026-12-05 实测：5 个
    文件里 8 个测试被追加在 `mod tests { … }` 的右花括号之后（往文件末尾追加时落到了
    模块外面），其中 3 个文件的正则扫描统计因此失真。
    """
    for path, text in rust_files(SRC, CRATES):
        rel = path.relative_to(ROOT).as_posix()
        if _is_test_file(rel):
            continue
        lines = text.split("\n")
        for index in _production_line_numbers(lines):
            line = lines[index]
            if not line.lstrip().startswith("//") and TEST_ATTRIBUTE.match(line):
                fail(
                    "tests-gated",
                    f"{rel}:{index + 1}",
                    f"{line.strip()[:80]}（测试函数在 `#[cfg(test)]` 门控之外，移进 `mod tests`）",
                )


# ---------------------------------------------------------------- 规则 23：台账不记源码行号

# 反引号里的「路径:行号」：完整路径、裸文件名，或省略路径的 `:768/774` 简写。
_LEDGER_LINE_REF = re.compile(
    r"`(?::\d+|[\w.\-/…]+\.(?:rs|sql|yml|yaml|toml|py|md|json|txt|cmd|sh):\d+)[^`\n]*`"
)
_LEDGER_REF_EXISTS: dict[str, bool] = {}

# Rust 注释里的同一形态：不要求反引号包裹（注释里多半是裸写）。
_CODE_LINE_REF = re.compile(r"[\w.\-/…]+\.(?:rs|sql|yml|yaml|toml|py|md|json|txt|cmd|sh):\d+")


def _ledger_ref_points_at_repo(path: str) -> bool:
    """行号引用的路径是否指向仓库里的真实文件。

    裸文件名按 `src/`、`crates/`、`tools/`、`assets/` 下有没有同名文件算；省略前缀的
    写法（`…/x.rs`）无法核对，按指向仓库处理。反证表里引用的探针文件不在仓库里，
    所以不拦——它们的位置本来就写成 `N:`。Rust 注释里指向上游源码的行号（gpui 的
    `window.rs`）同理不拦。
    """
    if path not in _LEDGER_REF_EXISTS:
        if path.startswith(("…", "...")):
            _LEDGER_REF_EXISTS[path] = True
        elif "/" not in path:
            _LEDGER_REF_EXISTS[path] = any(
                any(directory.rglob(path))
                for directory in (SRC, CRATES, ROOT / "tools", ROOT / "assets")
            )
        else:
            _LEDGER_REF_EXISTS[path] = (ROOT / path).exists()
    return _LEDGER_REF_EXISTS[path]


def check_no_source_line_refs() -> None:
    """台账与 Rust 注释里不得用「路径:行号」指向仓库内的源码——写「文件 + 符号」。

    本文件的写法约束是「每行必须可验证」，而行号在代码挪动后静默指空。2026-12-05
    清理台账时 80 处行号引用（108 个行号）里大多数已经指错（同一条记录里的符号早已
    下移几十行），还有 3 条「扫过」记录连内容都跟着失实（路径写错、把测试函数里的
    线程算成生产线程）。Rust 注释是同一条纪律的另一半：2026-12-06 扩面时现存 5 处
    行号全部与现状不符（偏差 3 到 136 行，其中一处已经落进另一个函数体）。只拦指向
    仓库内文件的引用——指向上游源码的行号无从按本仓库核对，不拦。
    """
    text = _governance_text()
    if text is None:
        _skip_governance("no-source-line-refs")
        return
    for lineno, line in enumerate(text.split("\n"), 1):
        for match in _LEDGER_LINE_REF.finditer(line):
            path = re.split(r":\d", match.group(0), maxsplit=1)[0].lstrip("`")
            if not path or _ledger_ref_points_at_repo(path):
                fail(
                    "no-source-line-refs",
                    f"GOVERNANCE.local.md:{lineno}",
                    f"{match.group(0)}（行号会静默指空，改写成「文件 + 符号」）",
                )
    for path, src in rust_files(SRC, CRATES):
        rel = path.relative_to(ROOT).as_posix()
        for lineno, comment in _comment_lines(src):
            for match in _CODE_LINE_REF.finditer(comment):
                target = re.split(r":\d", match.group(0), maxsplit=1)[0]
                if _ledger_ref_points_at_repo(target):
                    fail(
                        "no-source-line-refs",
                        f"{rel}:{lineno + 1}",
                        f"{match.group(0)}（行号会静默指空，改写成「文件 + 符号」）",
                    )


# ---------------------------------------------------------------- 规则 24：SQL 对现形 schema

# 本仓的 SQL 全部走 sqlx 的运行时接口（无 `.sqlx`、无编译期 `query!` 宏）。于是
# `queries/` 里一条语句引用了迁移已经改名/删掉的列时，编译、测试、其余门禁全部
# 正常——直到那条路径在运行期第一次执行才报 `ColumnNotFound`；冷路径（比如只在
# 监视触发的重扫里才跑的语句）可以带着这个错误发版。Python 标准库自带 SQLite：
# 回放迁移 + 逐条预编译就是零成本的编译期替身（预编译解析全部名字但不执行，对
# 空库同样成立）。
#
# sqlx 在跑迁移之前自己建的表。`queries/windows_fix_checksums.sql` 面向它，而它
# 不来自任何迁移文件（DDL 逐字取自 sqlx-sqlite 的 `migrate.rs`）。
SQLX_MIGRATIONS_DDL = """
CREATE TABLE IF NOT EXISTS _sqlx_migrations (
    version BIGINT PRIMARY KEY,
    description TEXT NOT NULL,
    installed_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
    success BOOLEAN NOT NULL,
    checksum BLOB NOT NULL,
    execution_time BIGINT NOT NULL
);
"""

# `include_str!("…/queries/x.sql")` 的字符串字面量尾巴；按 `queries/` 之后的相对路径对账。
_SQL_INCLUDE_REF = re.compile(r'(queries/[\w./-]+\.sql)')


def _sql_strip_comments(sql: str) -> str:
    """剥掉行注释与块注释；引号/反引号/方括号里的内容原样保留，换行数不变。"""
    out: list[str] = []
    quote: str | None = None
    i, n = 0, len(sql)
    while i < n:
        ch = sql[i]
        if quote:
            out.append(ch)
            if ch == quote:
                if i + 1 < n and sql[i + 1] == quote:
                    out.append(quote)
                    i += 1
                else:
                    quote = None
            i += 1
            continue
        if ch in "'\"`[":
            quote = ch
        elif sql[i : i + 2] == "--":
            end = sql.find("\n", i)
            if end < 0:
                break
            out.append("\n")
            i = end + 1
            continue
        elif sql[i : i + 2] == "/*":
            end = sql.find("*/", i + 2)
            if end < 0:
                break
            out.append("\n" * sql.count("\n", i, end + 2))
            i = end + 2
            continue
        out.append(ch)
        i += 1
    return "".join(out)


def _sql_split_statements(sql: str) -> list[str]:
    """按引号之外的 `;` 切语句（sqlx 的 `execute` 对多条语句逐条预编译）。"""
    out: list[str] = []
    buf: list[str] = []
    quote: str | None = None
    i, n = 0, len(sql)
    while i < n:
        ch = sql[i]
        if quote:
            buf.append(ch)
            if ch == quote:
                if i + 1 < n and sql[i + 1] == quote:
                    buf.append(quote)
                    i += 1
                else:
                    quote = None
        elif ch in "'\"`[":
            quote = ch
            buf.append(ch)
        elif ch == ";":
            if "".join(buf).strip():
                out.append("".join(buf).strip())
            buf = []
        else:
            buf.append(ch)
        i += 1
    if "".join(buf).strip():
        out.append("".join(buf).strip())
    return out


def _sql_normalize_params(stmt: str) -> tuple[str, int]:
    """引号之外：`{}`（调用点 `format!` 出的占位符列表）→ `?`，`$N` → `?N`。

    返回归一后的语句与参数个数。`?N` 是带下标的位置参数，SQLite 原生支持，语义
    与 `$N` 一致（同一个下标重复出现只占一个参数）——这样参数个数直接由下标得出，
    不必依赖绑定器的报错文案反推。
    """
    out: list[str] = []
    quote: str | None = None
    i, n = 0, len(stmt)
    highest = 0
    auto = 0
    while i < n:
        ch = stmt[i]
        if quote:
            out.append(ch)
            if ch == quote:
                if i + 1 < n and stmt[i + 1] == quote:
                    out.append(quote)
                    i += 1
                else:
                    quote = None
            i += 1
            continue
        if ch in "'\"`[":
            quote = ch
        elif stmt[i : i + 2] == "{}":
            out.append("?")
            auto += 1
            i += 2
            continue
        elif ch in "$?":
            numbered = re.match(r"[$?](\d+)", stmt[i:])
            if numbered:
                out.append("?" + numbered.group(1))
                highest = max(highest, int(numbered.group(1)))
                i += numbered.end()
                continue
            if ch == "?":
                auto += 1
        out.append(ch)
        i += 1
    return "".join(out), max(highest, auto)


def _migrated_schema() -> sqlite3.Connection:
    """按 sqlx 的次序（文件名前缀的版本号）回放全部迁移，得到现形 schema 的内存库。"""
    connection = sqlite3.connect(":memory:")
    for path in sorted(MIGRATIONS.glob("*.sql"), key=lambda p: (p.name.split("_", 1)[0], p.name)):
        try:
            connection.executescript(path.read_text(encoding="utf-8"))
        except sqlite3.Error as err:
            fail(
                "sql-schema",
                path.relative_to(ROOT).as_posix(),
                f"迁移无法回放（应用启动时 `migrate!().run()` 会在同一处失败）：{err}",
            )
    connection.executescript(SQLX_MIGRATIONS_DDL)
    return connection


def check_sql_schema() -> None:
    """`queries/` 的每条语句必须能对「回放全部迁移后的 schema」预编译，且没有孤儿文件。

    缘由：见本小节顶部。孤儿检查是同一枚硬币的另一面——没人 `include_str!` 的 SQL
    文件是死数据，读的人却会以为它在服役（2026-12-04 人工查过一次是零，这里把那次
    结论钉住）。两条断言当前都全绿。

    第三条断言只管模板文件（语句里有 `{}`、调用点用 `format!` 填 IN 的绑定槽）：
    注释里不得再出现 `{}`。`format!` 数的是整个字符串里的花括号对，注释里那一对会
    让占位符个数多出一个——实参对不上，运行到那条查询才 panic，编译期与预编译都看不出来
    （2026-12-05 迁入内联 SQL 时差点写进去）。
    """
    connection = _migrated_schema()
    referenced: set[str] = set()
    for _, text in rust_files(SRC, CRATES):
        referenced.update(_SQL_INCLUDE_REF.findall(text))
    for path in sorted(QUERIES.rglob("*.sql")):
        rel = path.relative_to(ROOT).as_posix()
        raw = path.read_text(encoding="utf-8")
        code = _sql_strip_comments(raw)
        statements = _sql_split_statements(code)
        if not statements:
            fail("sql-schema", rel, "空文件（没有可执行的语句）")
        for index, statement in enumerate(statements, 1):
            where = rel if len(statements) == 1 else f"{rel}（第 {index}/{len(statements)} 条语句）"
            normalized, count = _sql_normalize_params(statement)
            try:
                connection.execute("EXPLAIN " + normalized, tuple([None] * count))
            except sqlite3.Error as err:
                fail(
                    "sql-schema",
                    where,
                    f"预编译失败：{err} ｜ 起始：`{' '.join(statement.split())[:60]}`",
                )
        if rel not in referenced:
            fail("sql-schema", rel, "没有任何 `include_str!` 引用（孤儿 SQL 文件）")
        hidden = raw.count("{}") - code.count("{}")
        if "{}" in code and hidden:
            fail(
                "sql-schema",
                rel,
                f"模板文件的注释里出现了 {hidden} 处 `{{}}`：调用点的 `format!` 会把它算成"
                "占位符，实参个数对不上——运行到这条查询才 panic（注释里改写成文字描述）",
            )


# ---------------------------------------------------------------- 规则 25：复数词条的空形态


def check_i18n_plurals() -> None:
    """复数词条（`trn!`，JSON 里是「形态 → 文本」的映射）不得「部分形态为空」。

    缘由：生成器给尚未翻译的词条写空串占位。`tr_load!` 宏在编译期把**整条全空**的
    词条丢弃，运行时回落英文——AGENTS.md「缺键优雅回落英文」的契约靠的就是这一步。
    但只要有一个形态非空，整条词条就是活的，空的形态会原样进二进制：`cntp_i18n` 的
    `I18nManager::lookup` 对复数词条走的是单独一支（`PluralEntry`），把该计数档解析
    成空串后**直接返回**，不经过单形态词条那两处「结果为空就换下一个来源」的回落——
    界面上就是一个空标签，而开发时常用的 en / zh-CN 两门语言完全看不出来。
    2026-12-05 全量比对九门语言：占位符集合逐形态一致、零部分空；113 个空串单形态词条
    与 4 个全空复数词条都是合法的「未翻译」标记，不报。
    """
    for path in sorted(TRANSLATIONS.glob("*.json")):
        if path.stem == "meta":
            continue
        for key, value in load_json(path.name).items():
            if not isinstance(value, dict):
                continue
            empty = sorted(form for form, text in value.items() if text == "")
            if empty and len(empty) != len(value):
                fail(
                    "i18n-plurals",
                    f"translations/{path.name}",
                    f"复数词条 {key} 的形态 {empty} 为空而同词条其它形态非空——这些计数档"
                    "运行时渲染成空标签且不回落英文（整条全空才是合法的未翻译标记）",
                )


# ---------------------------------------------------------------- 规则 26：生产代码不内联对表读写的 SQL

# 大写关键字后跟一个标识符或 `{}` 占位符：`FROM t` / `INTO t` / `UPDATE t SET` / `JOIN t` /
# `TABLE t` / `FROM {}`（调用点 `format!` 填表名的模板）。
# 只认大写关键字——本仓语句一律如此（`queries/` 全量），而界面文案与日志里的自然语言
# （「remove from playlist」）不会因此误报。PRAGMA / SAVEPOINT / RELEASE 这类不提表名的
# 控制语句与 schema 无关，留在调用处，不拦。
INLINE_SQL_REF = re.compile(r"\b(?:FROM|INTO|UPDATE|JOIN|TABLE)\s+[A-Za-z_{]")


def check_no_inline_sql() -> None:
    """生产代码的字符串字面量里不得内联「对表读写」的 SQL——语句住进 `queries/`。

    缘由：`sql-schema` 只检查 `queries/` 目录。一条语句内联在 Rust 字符串里，就等于把它
    移出了检查面：迁移改列名之后编译、测试、其余门禁全绿，冷路径要到运行期首次执行
    才报 `ColumnNotFound`。2026-12-05 把当时的 10 条全部迁入之后，应用路径上的内联 SQL
    为零——这条规则让零保持为零（再写一条内联语句，门禁当场报出位置）。
    测试代码（`#[cfg(test)]` 区、测试文件）与 doc-hidden 测试夹具模块里的造数语句不拦。
    已知盲区：小写关键字、不提表名的语句（本来也与 schema 无关）、完全不经字面量拼出的语句。
    """
    hidden = _doc_hidden_module_files()
    for path, text in rust_files(SRC, CRATES):
        rel = path.relative_to(ROOT).as_posix()
        if _is_test_file(rel) or rel in hidden:
            continue
        production = set(_production_line_numbers(text.split("\n")))
        for line, literal in _string_literals(text):
            if line in production and INLINE_SQL_REF.search(literal):
                fail(
                    "no-inline-sql",
                    f"{rel}:{line + 1}",
                    f"{literal.strip()[:70]}（对表读写的语句放进 `queries/`，"
                    "否则不在 `sql-schema` 检查面内）",
                )


# ---------------------------------------------------------------- 规则 27：重复路径段


def check_no_duplicated_path_segment() -> None:
    """`a::a::` 形态的路径（多段路径前缀重复）一律报红。

    真实故障类：2026-12-12 的批量重构把 `crate::ui::library::{…}` 改成了
    `crate::ui::library::library::{…}`（E0433，编译期才炸）。批量替换脚本
    重复拼接前缀是反复出现的人工错误。`a::a::X` 要求真的存在一个同名嵌套
    子模块，本仓没有这种布局，命中必为笔误。`super::super` / `self::self` /
    `crate::crate` 是合法形态，排除；`…::library::library as _;` 这种两段形态
    按设计不报（可以是对同名条目的合法导入）。注释与字符串先剥离，文档里的
    示例不算。

    **已知边界**：下文拼接形态（`meliora_meliora_test_support`，Phase B3 的
    真实前科）故意不纳入——`update_update_settings` 这类「动词+宾语同名」的
    合法名字会让它误报（2026-12-12 实测），而规则不得需要 allowlist。
    """
    pattern = re.compile(r"\b([A-Za-z_][A-Za-z0-9_]*)::\1::")
    for path, text in rust_files(SRC, CRATES):
        rel = path.relative_to(ROOT).as_posix()
        for lineno, line in enumerate(_strip_comments_and_strings(text).splitlines(), 1):
            for match in pattern.finditer(line):
                if match.group(1) in ("super", "self", "crate"):
                    continue
                fail(
                    "no-duplicated-path-segment",
                    f"{rel}:{lineno}",
                    f"{match.group(0)}（路径前缀重复，几乎必然是拼接笔误）",
                )


# ---------------------------------------------------------------- 规则 28：图像回收漏斗

DROP_IMAGE_CALL = re.compile(r"\.drop_image\s*\(")
# `window.drop_image` 的唯一合法落点（契约见 AGENTS.md「图集复位阀门」与 RECLAIM_DELAY）。
DROP_IMAGE_FUNNEL_FILE = "crates/meliora-ui-core/src/util.rs"


def check_drop_image_funnel() -> None:
    """生产代码的 `.drop_image(` 只允许一处，且必须在回收漏斗文件里。

    缘由：gpui 的场景缓存会回放已录制的绘制原语，原语里的瓦片 id 指向图集；
    `drop_image` 立刻释放图集页，若某个「跳过重绘」的视图随后回放旧场景，
    `texture()` 就会对空槽位 unwrap——2026-09-08 的崩溃类（AGENTS.md「图集
    复位阀门」）。结构性防线是：全进程唯一调用点 `reclaim_images_from_app`
    只经 `cx.defer` 在帧间批量回收，并受回收漏斗年龄门保护。任何新的直接调用
    都同时绕开这两层（帧间时机 + 年龄门），到达即真缺陷，故当前计数必须恰为
    1；漏斗若被整体移走，规则也报红提醒同步更新本常量，而不是静默失明。
    """
    hits: list[str] = []
    for path, text in rust_files(SRC, CRATES):
        rel = path.relative_to(ROOT).as_posix()
        if _is_test_file(rel):
            continue
        lines = text.split("\n")
        code = _strip_comments_and_strings(text).split("\n")
        for index in _production_line_numbers(lines):
            if DROP_IMAGE_CALL.search(code[index]):
                hits.append(f"{rel}:{index + 1}")
    if not hits:
        fail(
            "drop-image-funnel",
            DROP_IMAGE_FUNNEL_FILE,
            "找不到 `window.drop_image` 的唯一回收漏斗调用点（漏斗被移走/改写？"
            "先对照 AGENTS.md 的悬空场景崩溃类契约，再同步本规则）",
        )
        return
    unexpected = [hit for hit in hits if not hit.startswith(f"{DROP_IMAGE_FUNNEL_FILE}:")]
    for hit in unexpected:
        fail(
            "drop-image-funnel",
            hit,
            "`window.drop_image` 的直接调用绕开回收漏斗的帧间批量与年龄门，"
            "会重新打开 2026-09-08 的悬空场景崩溃类；唯一落点应为 "
            f"{DROP_IMAGE_FUNNEL_FILE} 的 reclaim_images_from_app",
        )
    funnel_hits = len(hits) - len(unexpected)
    if funnel_hits > 1:
        fail(
            "drop-image-funnel",
            DROP_IMAGE_FUNNEL_FILE,
            f"回收漏斗文件里出现 {funnel_hits} 处 `.drop_image` 调用（契约是唯一一处）",
        )


# ---------------------------------------------------------------- 规则 29：回收年龄门

RECLAIM_AGE_GATE_FILE = "crates/meliora-ui-core/src/components/managed_image.rs"
BACKDROP_FADE_FILE = "src/ui/immersive.rs"


def _duration_literal_ms(path: pathlib.Path, name: str) -> int | None:
    """解析 `const <name>: Duration = Duration::from_secs/millis(<n>);` 的毫秒值。"""
    text = path.read_text(encoding="utf-8", errors="replace")
    code = _strip_comments_and_strings(text)
    match = re.search(
        rf"const\s+{name}\s*:\s*Duration\s*=\s*Duration::from_(secs|millis)\((\d+)\)\s*;",
        code,
    )
    if match is None:
        return None
    value = int(match.group(2))
    return value * 1000 if match.group(1) == "secs" else value


def check_reclaim_age_gate() -> None:
    """封面回收年龄门必须大于沉浸页背景淡出时长（跨文件常量排序）。

    缘由：`RECLAIM_DELAY_LARGE`（大图短门）必须始终严格大于 `BACKDROP_FADE`：
    crossfade 期间旧背景元素仍在绘制，若瓦片在淡出结束前被回收，gpui 的场景
    缓存回放旧精灵时 `texture()` 会对空图集槽位 unwrap（2026-09-08 崩溃类）。
    ui-core 里的既有测试只能以 400ms 字面量镜像这个约束（依赖方向决定它看不到
    bin 的常量），因此把背景淡出调大到超过年龄门时没有任何机器保护。两个常量
    现在都是简单字面量；形态改变时本规则报红要求同步更新，而不是静默失明。
    """
    large = _duration_literal_ms(ROOT / RECLAIM_AGE_GATE_FILE, "RECLAIM_DELAY_LARGE")
    fade = _duration_literal_ms(ROOT / BACKDROP_FADE_FILE, "BACKDROP_FADE")
    if large is None or fade is None:
        fail(
            "reclaim-age-gate",
            f"{RECLAIM_AGE_GATE_FILE} / {BACKDROP_FADE_FILE}",
            "找不到或解析不了 RECLAIM_DELAY_LARGE / BACKDROP_FADE 的 Duration 字面量；"
            "两个常量必须保持 `Duration::from_secs/millis(<n>)` 形态，否则先同步本规则",
        )
        return
    if large <= fade:
        fail(
            "reclaim-age-gate",
            RECLAIM_AGE_GATE_FILE,
            f"RECLAIM_DELAY_LARGE={large}ms 不大于 BACKDROP_FADE={fade}ms；"
            "淡出中的旧背景瓦片会被提前回收，重开 2026-09-08 的悬空场景崩溃类",
        )


RULES = (
    check_layering,
    check_feature_forwarding,
    check_i18n_keys,
    check_i18n_coverage,
    check_no_placeholders,
    check_manifest_ssot,
    check_no_dead_asserts,
    check_env_doc,
    check_single_runtime,
    check_json_actions,
    check_gate_doc,
    check_profile_parity,
    check_module_cycles,
    check_doc_paths,
    check_no_mojibake,
    check_bundled_assets,
    check_font_families,
    check_module_docs,
    check_cfg_field_guard,
    check_no_lock_unwrap,
    check_no_future_dates,
    check_tests_gated,
    check_no_source_line_refs,
    check_sql_schema,
    check_i18n_plurals,
    check_no_inline_sql,
    check_no_duplicated_path_segment,
    check_drop_image_funnel,
    check_reclaim_age_gate,
)


def main() -> int:
    # Windows 默认用 ANSI 代码页写 stdout，中文告警会被终端按 UTF-8 解码成乱码；
    # 固定 UTF-8 输出才能让 agent 与 CI 都直接看懂失败原因。
    if sys.stdout.encoding and sys.stdout.encoding.lower() not in ("utf-8", "utf8"):
        sys.stdout.reconfigure(encoding="utf-8")
    if sys.argv[1:] == ["--graph"]:
        print_module_graph()
        return 0
    for rule in RULES:
        rule()
    if failures:
        print(f"架构门禁失败（{len(failures)} 条）：")
        for line in failures:
            print("  " + line)
        return 1
    if SKIPPED_RULES:
        print(
            f"架构门禁跳过 {len(SKIPPED_RULES)} 条（GOVERNANCE 台账不在本机）："
            + "、".join(SKIPPED_RULES)
        )
    print(f"架构门禁通过（{len(RULES) - len(SKIPPED_RULES)} 条规则）。")
    return 0


if __name__ == "__main__":
    sys.exit(main())
