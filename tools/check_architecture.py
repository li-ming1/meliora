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

import json
import pathlib
import re
import sys
import tomllib

ROOT = pathlib.Path(__file__).resolve().parent.parent
SRC = ROOT / "src"
CRATES = ROOT / "crates"
TRANSLATIONS = ROOT / "translations"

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
    "meliora-playback": {
        "meliora-core",
        "meliora-settings",
        "meliora-library",
        "meliora-test-support",
    },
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


def rust_files(*roots: pathlib.Path):
    """产出 (path, text)。跳过 target/tmp 与任何构建产物目录。"""
    for root in roots:
        for path in sorted(root.rglob("*.rs")):
            rel = path.relative_to(ROOT).as_posix()
            if rel.startswith(("target", "tmp/")) or "/target" in rel:
                continue
            yield path, path.read_text(encoding="utf-8", errors="replace")


def load_manifest(path: pathlib.Path) -> dict:
    with path.open("rb") as handle:
        return tomllib.load(handle)


# ---------------------------------------------------------------- 规则 1：分层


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
        # 运行期依赖全查：[dependencies] + 每个 [target.<cfg>.dependencies]。
        # 平台节必须一起查——macOS/Linux 专属依赖只在对应节里，漏查等于给
        # 非 Windows 平台留了一条无人看守的分层边。
        tables = [manifest.get("dependencies", {})]
        for cfg in (manifest.get("target") or {}).values():
            tables.append(cfg.get("dependencies", {}))
        for section in tables:
            for dep in sorted(section):
                if dep.startswith("meliora-") and dep not in allowed:
                    fail(
                        "layering",
                        f"crates/{name}/Cargo.toml",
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
    root_features = load_manifest(ROOT / "Cargo.toml").get("features", {})
    member_features = {
        name: set(load_manifest(CRATES / name / "Cargo.toml").get("features", {}))
        for name in MEMBER_DIRS
    }
    for feature, entries in sorted(root_features.items()):
        forwarded = {
            entry.split("/")[0]
            for entry in entries
            if isinstance(entry, str) and entry.startswith("meliora-") and "/" in entry
        }
        for name in MEMBER_DIRS:
            if feature in member_features[name] and name not in forwarded:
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


RULES = (
    check_layering,
    check_feature_forwarding,
    check_i18n_keys,
    check_i18n_coverage,
    check_no_placeholders,
    check_manifest_ssot,
    check_no_dead_asserts,
)


def main() -> int:
    # Windows 默认用 ANSI 代码页写 stdout，中文告警会被终端按 UTF-8 解码成乱码；
    # 固定 UTF-8 输出才能让 agent 与 CI 都直接看懂失败原因。
    if sys.stdout.encoding and sys.stdout.encoding.lower() not in ("utf-8", "utf8"):
        sys.stdout.reconfigure(encoding="utf-8")
    for rule in RULES:
        rule()
    if failures:
        print(f"架构门禁失败（{len(failures)} 条）：")
        for line in failures:
            print("  " + line)
        return 1
    print(f"架构门禁通过（{len(RULES)} 条规则）。")
    return 0


if __name__ == "__main__":
    sys.exit(main())
