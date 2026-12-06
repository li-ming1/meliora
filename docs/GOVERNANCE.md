# 治理台账：门禁 / 任务池 / 决策索引

本文件是降熵循环的**唯一活文档**。它的写法约束：

- **不复制 AGENTS.md 的结论**。AGENTS.md 是架构契约的权威来源（各轮定案、
  实测数字、"不要动"清单都在那里）。这里只记「怎么防止规则被违反」、
  「还有什么没做」、「扫过为什么判定不用改」。
- **每行必须可验证**。任务池条目必须带证据（文件路径、实测数字、或一次可
  复现的失败），否则不进池子。
- 同一份事实只在这里出现一次。历史叙事留在 AGENTS.md 与 git log 里。

## 1. 机器门禁（Enforceable Architecture）

```bash
python tools/check_architecture.py     # 本地，秒级，无工具链、无编译
```

CI 在 `.github/workflows/check.yml` 的 `architecture-gate` job 里强制跑同一份
脚本。规则清单（每条都对应 AGENTS.md 里已确立的契约）：

| 规则 | 拦住的真实故障 | 契约出处 |
|---|---|---|
| `layering` | member 之间加反方向的依赖边（如 playback → ui-core）；新增 member 忘了登记分层 | AGENTS.md §边界契约 |
| `feature-forwarding` | 根 feature 漏转发某 member → 该 member 的门控代码在交付构建里恒不编译 | AGENTS.md §feature 透传 |
| `i18n-keys` | tr!/trn!/tr_noop! 引用的键在 en.json 缺失（静默退化成默认串）；en.json 里的死词条 | AGENTS.md §i18n 多 manifest 机制 |
| `i18n-coverage` | 受支持语言（en/zh-CN）漏新键；任何语言出现 en 里没有的孤儿键 | AGENTS.md §i18n 运行时完整度审计 |
| `no-placeholders` | `todo!`/`unimplemented!` 进生产代码（release 是 panic=abort，一次占位 = 一次进程死亡） | 本仓当前实测计数 = 0 |
| `manifest-ssot` | 版本/edition/license 写回字面量，形成第二个真相源（发布 bump 漏改某个 member） | RELEASING.md §1 |
| `no-dead-asserts` | `debug_assert*!` 进生产代码——本仓只有 release 构建，它永不触发，却把不变量伪装成已校验（EQ 极点、slider 缺 `.id()` 都靠这种死断言「守着」） | AGENTS.md「编译规则」（release-only） |
| `env-doc` | env 名字偏离 `MELIORA_` 命名空间；代码里的开关未登记台账（名字打错一位就静默不生效）；台账里的开关已不存在（排障时追已不存在的杠杆） | 本文件 §4 |
| `single-runtime` | 除 `crates/meliora-core/src/lib.rs` 的 `RUNTIME` 外再建多线程运行时——多一套线程池/定时器/阻塞池，「阻塞活跑在哪个池」的核算与零分配声明的线程归属全部变假 | AGENTS.md「`RUNTIME` 是全仓 spawn/spawn_blocking 锚点」 |
| `json-actions` | `assets/commands.json`/`keybinds.json` 里的 action 名拼错——键位静默失效，命令面板直接 panic（release 是 panic=abort）；`name_key` 只在 JSON 里声明则界面显示裸键名；同一个绑定声明两次（按目标归一化按键后 `目标 + 按键 + action + context` 全同——`cmd-x` 限 macos 与 `secondary-x` 在 macOS 上是同一个按键），第二行是死配置 | AGENTS.md「编译期红线」（两块 JSON 都被 `include_str!`）+ i18n 生成器只扫 Rust |
| `gate-doc` | 新规则只写了实现却没写反证行——「没被触发过红的规则」可能只是正则写错、永远命中零处，而没人会发现 | 本文件 §1 的「反证」表 |
| `profile-parity` | `release-fat` 的两张 package 表与 `release` 跑偏——cargo 不继承 package overrides，漏同步就静默回到 opt-level 3（2026-11-06 实测的 −377KB 白丢），而构建/测试/运行全部正常 | Cargo.toml [profile.release-fat] 注释 + AGENTS.md「改 opt 档两处同步」 |
| `module-cycles` | member 内部模块级互相引用成环——Rust 编译器不管这件事，同一子系统内两个模块互指后既不能单独理解也不能单独测试，而每次构建都正常 | 本文件 §3「模块依赖图」实测记录（唯一真生产环已修） |
| `doc-paths` | §1/§7/§9 反引号引用的仓库路径指向已不存在的文件——拆分/改名后概念索引默默指空，Locality of Change 的入口失效 | AGENTS.md §member 拆分验收三件套（文档路径核对） |
| `no-mojibake` | 源/文档里出现 U+FFFD 替换字符——编码事故把中文注释的单个字符静默换掉，编译、渲染、grep 全部正常，只有人读到才发现 | 本仓注释约定（全仓中文）+ AGENTS.md「注释一律中文」 |
| `bundled-assets` | `!bundled:` 引用的图标/图片文件被改名或删除——rust-embed 对缺失文件一声不响，控件区域全空而构建与测试全绿 | AGENTS.md「编译期红线」（`assets/` 由 rust-embed 嵌入）+ `icons.rs` 的字符串常量名单 |
| `font-families` | `.font_family("X")` 的族名拼错或字体文件被改名——gpui 静默回落系统字体，界面出现不易察觉的混排 | AGENTS.md「内嵌字体已按 UI 九语言字符集子集化」维护红线 |
| `module-docs` | ≥500 行的生产文件没有 `//!` 模块文档——读者（人/agent）只能通读实现才能知道这个子系统是什么、契约在哪，Locality of Change 的入口失效 | AGENTS.md「注释语言与写法」 |
| `cfg-field-guard` | 字段按 feature 门控、未门控字段全是 `pub` 的 `pub struct` 没加 `#[non_exhaustive]`——某个 feature 组合下别的 crate 能用 struct literal 构造它，换个组合就编不过，而常用组合与当时的 CI 全绿（`RefreshContext` 事故同型） | 本节「结构守卫」（`RefreshContext::new` 先例） |
| `no-lock-unwrap` | 生产代码里裸 `.lock()/.read()/.write().unwrap()`——release 是 panic=abort，一次毒化就是一次进程死亡，而毒化只说明「持锁线程 panic 过」，数据通常仍可用 | 本文件 §3「锁毒化策略全仓唯一」（`*_recovered` 助手） |
| `no-future-dates` | 文档/注释里出现还没到的日期标注（容差一天）——本文件的写法约束是「每行必须可验证」，AGENTS.md 里多条契约又靠日期先后判定谁取代谁；两轮治理曾把日期整体写超前 1~2 天（27 处，`c2de898`） | 本文件开头「每行必须可验证」 |
| `tests-gated` | `#[test]` 函数落在 `#[cfg(test)]` 门控之外——非测试构建里编译器会丢弃它，照样能编能跑，但对所有「剥掉测试区再检查」的规则和扫描它都是生产代码；往文件末尾追加测试时最容易落到 `mod tests { … }` 的右花括号后面（2026-12-05 实测 5 个文件 8 个） | 本节「反证纪律」依赖的测试区判定（§3「审计方法陷阱」同源） |
| `no-source-line-refs` | 台账**与 Rust 注释**里用「路径:行号」指向仓库内的源码——行号在代码挪动后静默指空，而本文件的写法约束是「每行必须可验证」（台账：2026-12-05 清理时 80 处里大多数已指错，3 条「扫过」记录连内容都跟着失实；注释：2026-12-06 扩面时现存 5 处全部已指错，其中一处已经落进另一个函数体） | 本文件开头「每行必须可验证」；AGENTS.md「台账里指向源码一律写文件 + 符号，不记行号」 |
| `sql-schema` | `queries/` 的语句引用了迁移已改名/删掉的表或列。本仓的 SQL 全走 sqlx 运行时接口（无 `.sqlx`、无编译期 `query!` 宏），这种失配下编译、测试、其余门禁全部正常，冷路径查询要到运行期**首次执行**才报 `ColumnNotFound`；迁移自身坏掉同理（应用启动时 `migrate!().run()` 才炸）；没人 `include_str!` 的 SQL 文件是死数据；模板文件（`{}` 模板）的**注释**里再出现 `{}`——调用点的 `format!` 会把它算成占位符，实参个数对不上，运行到那条查询才 panic | AGENTS.md「sqlx 红线机制实证」（queries 全是 AssertSqlSafe 运行时 SQL）；零孤儿是 §3 量过的现状，这里钉住 |
| `i18n-plurals` | 复数词条「部分形态为空」。生成器写的空串是「未翻译」占位：整条全空时 `tr_load!` 在编译期丢弃、运行时回落英文；但只要有一个形态非空，空的形态原样进二进制，运行时复数分支把它解析成空串后**直接返回、不回落**，该计数档在界面上是一个空标签（开发常用的 en / zh-CN 下看不出来） | AGENTS.md「i18n 运行时完整度审计」的「缺键优雅回落英文」——本规则守住这条契约在复数词条上的成立前提 |
| `no-inline-sql` | 生产代码的字符串字面量里内联「对表读写」的 SQL——语句不在 `queries/` 就不在 `sql-schema` 的检查面内：迁移改列名后编译、测试、其余门禁全绿，冷路径要到运行期首次执行才报 `ColumnNotFound`；建表 DDL 出现在 Rust 字符串里（schema 只许住在 `migrations/`）同拦 | 本文件 §3「`queries/` 零孤儿」的规则边界（应用路径上的内联 SQL 于 2026-12-05 归零，这里钉住） |

**新增规则的门槛**：当前全绿、违反必然是真缺陷、不需要 allowlist 维护。
宁缺勿滥——一条需要 allowlist 或会把合法写法判红的规则会被绕过，然后整道
门禁一起失效。

**反证纪律**：每条规则都做过「注入真违规 → 必须红 → 复原 → 必须绿」的
反证（2026-12-03 首批 8/8；2026-12-04 追加四条后 12/12，同日再追加 `module-cycles`
后 13/13、`doc-paths` 后 14/14、`bundled-assets`/`font-families` 后 16/16、
`module-docs` 后 18/18；2026-12-05 追加 `cfg-field-guard`、`no-lock-unwrap`、
`no-future-dates` 后 21/21，同日再追加 `tests-gated` 后 22/22、`no-source-line-refs` 后 23/23。`env-doc` 的三个方向各注入一次：无前缀名、未登记开关、
台账有幽灵，三条同时报红）。新增规则同样要做，只验证"绿"的规则等于没规则。
2026-12-05 再追加 `sql-schema` 后 24/24（五个方向 + 放行基线各注入一次，见下表末两行）、
`i18n-plurals` 后 25/25；同日给 `json-actions` 补了重复绑定方向的反证；同日追加 `no-inline-sql` 后 26/26。

### 二十六条规则的注入反证（每条都实测能红，不是纸面规则）

规则写错的最差形态是**静默永绿**（扫描写法只匹配到零处，于是永远通过）。下面每条都用
「注入一处真违规 → 必须报红 → 删掉注入行复原 → 必须转绿」验过（2026-12-03 全量 8/8）：

| 规则 | 注入手法 | 实测输出 |
|---|---|---|
| `layering` | 给 `meliora-core` 加一条 `meliora-settings` 依赖 | `[layering] 不允许的 member 间依赖` |
| `feature-forwarding` | 删根 `Cargo.toml` 的 `"meliora-core/online_sources",` | `feature online_sources 未转发到 meliora-core` |
| `i18n-keys` | 在 `src/main.rs` 追加 `tr!("GATE_SELFTEST_MISSING_KEY", "x")` | 报该键未在 `en.json` 定义 |
| `i18n-coverage` | 在 `translations/en.json` 里多加一个不存在的键 | 报 2 条（缺键 + 未被引用） |
| `no-placeholders` | 在 `src/main.rs` 追加 `todo!("x")` | `src/main.rs: 第 N 行：... todo!` |
| `manifest-ssot` | 把 member 的 `version.workspace = true` 改成 `version = "9.9.9"` | `[package].version 必须是 version.workspace = true` |
| `no-dead-asserts` | 在 `src/main.rs` 追加 `debug_assert!(true);` | `[no-dead-asserts] src/main.rs: 第 N 行` |
| `env-doc` | 分别注入 `MELIORA_FAKE_SWITCH`、`FAKE_PROVIDER`、`MELIORA_GHOST` | 三条同时报红（未改代码 / 未登记台账 / 台账有幽灵） |
| `single-runtime` | 在 `crates/meliora-settings/src/lib.rs` 追加 `fn __probe() { let _ = tokio::runtime::Runtime::new(); }` | `[single-runtime] crates/meliora-settings/src/lib.rs: 第 N 行` |
| `json-actions` | 把 `assets/keybinds.json` 的 `player::PlayPause` 改成 `player::PlayPausee` | `[json-actions] assets/keybinds.json: ...\`PlayPausee\` 在 Rust 源码里不存在` |
| `json-actions` | 把 `assets/commands.json` 的 `ACTION_QUIT` 改成 `ACTION_PHANTOM`（裸键名） | `[json-actions] assets/commands.json: \`name_key\` ACTION_PHANTOM 没有任何 tr!/tr_noop! 声明` |
| `gate-doc` | 删掉本节 `json-actions` 的反证行 | `[gate-doc] docs/GOVERNANCE.md: 规则 json-actions 缺反证行` |
| `profile-parity` | 删掉 Cargo.toml 里 `[profile.release-fat.package]` 的 `flate2 = { opt-level = 3 }` | `[profile-parity] Cargo.toml: package 表项 \`flate2\` 不一致` |
| `module-cycles` | 在 `crates/meliora-ui-core/src/util.rs` 末尾追加 `use crate::components::transition::X;`（`transition` 本已引用 `crate::util`） | `[module-cycles] crates/meliora-ui-core/src: 模块级循环：components::transition ↔ util` |
| `doc-paths` | 在 §9 末尾追加一句反引号引用一个不存在的仓库路径（`nope_selftest.rs` 置于 `crates/meliora-core/src/` 下） | `[doc-paths] docs/GOVERNANCE.md → <注入的假路径>: 索引指向的文件不存在` |
| `bundled-assets` | 在 `crates/meliora-ui-core/src/components/icons.rs` 末尾追加 `pub const X: &str = "!bundled:icons/nope.svg";` | `[bundled-assets] crates/meliora-ui-core/src/components/icons.rs: N: \`!bundled:icons/nope.svg\` 指向的文件不存在` |
| `font-families` | 把 `crates/meliora-ui-core/src/components/tooltip.rs` 里 `tooltip_container` 的 `.font_family("Inter")` 改成 `"Interr"` | `[font-families] ...: \`.font_family("Interr")\` 不是内嵌字体族` |
| `module-docs` | 在 `src/` 下新建一个 500 行的 `__gate_probe.rs`（`pub fn f() {}` × 500，无 `//!`） | `[module-docs] src/__gate_probe.rs: 500 行的生产文件没有 \`//!\` 模块文档` |
| `no-mojibake` | 在 `docs/GOVERNANCE.md` 末尾追加一行内容为 `\ufffd`（字面量转义外的真字符） | `[no-mojibake] docs/GOVERNANCE.md: 第 <行号> 行含替换字符` |
| `cfg-field-guard` | 在 `crates/meliora-core/src/` 下新建一个没有被任何 `mod` 引用的探针文件（`pub struct` 含一个 `pub` 字段 + 一个 `#[cfg(feature = "kugou")]` 字段，无 `#[non_exhaustive]`） | `[cfg-field-guard] crates/meliora-core/src/__gate_probe_cfg_field.rs: N: \`pub struct __GateProbeCfgField\` 的字段按 feature 门控却没有 \`#[non_exhaustive]\`` |
| `cfg-field-guard`（放行方向） | 同法再放三个探针：带一个未门控私有字段的 / 加了 `#[non_exhaustive]` 的 / `pub(crate)` 的 | 三次全绿。`QueueItemData`、`PlaybackThread` 属第一类（全部字段私有，外部写不出 literal）——规则首版曾把它们判红，收紧判据后放行 |
| `no-lock-unwrap` | 新建探针文件：开头一个 `#[cfg(test)] mod tests`（里面就有 `lock().unwrap()`），其后的生产函数里再写一处 `shared.lock().unwrap()` | 只报 1 条：`[no-lock-unwrap] …/__gate_probe_lock.rs: N: let _g = shared.lock().unwrap();`——行号指向生产那行，测试块里的不报；`tests/` 目录下的探针文件也全绿 |
| 测试区判定（规则 13/18/20/21/22 共用的 `_production_line_numbers` / `_is_test_file`） | 探针文件三件（均不被任何 `mod` 引用）：① 测试专用 `fn`（内含 `lock().unwrap()`）在前、生产函数里的 `lock().unwrap()` 居中、`#[cfg(test)] mod tests`（内含 `lock().unwrap()`）收尾；② 一真一假两个模块级声明（`#[cfg(not(test))] pub mod` 与 `#[cfg(test)] pub mod`）各带一个含 `lock().unwrap()` 的子模块文件；③ 未来日期分别写进测试专用 `fn` 与其后的生产注释 | 共 3 条：`[no-lock-unwrap]` 两条（①的居中生产行 + ②里 `not(test)` 子模块的生产行），`[no-future-dates]` 一条（③的生产注释）。测试专用 `fn`、`mod tests` 块、`cfg(test)` 子模块里的都不报 |
| `no-future-dates` | 在 `docs/GOVERNANCE.md` 末尾追加一行含未来日期的探测行；另在探针 `.rs` 的生产注释里写一个未来日期、在其 `cfg(test)` 块里放一个远期的到期时间字符串 | 两处各报红（输出即 `[no-future-dates] <文件>: 行号 日期标注 <注入值> 还没到`，分别指向台账里注入的那一行与探针文件的生产注释）；测试夹具里的远期日期不报。**本行不能照抄注入的日期**——那会让规则对自己的反证行永久报红 |
| `tests-gated` | 在 `crates/meliora-core/src/` 下新建没被任何 `mod` 引用的探针文件：一个 `#[cfg(test)] fn`（合法）之后跟一个门控外的 `#[test] fn` | 只报 1 条：`[tests-gated] crates/meliora-core/src/__gate_probe_stray_test.rs: N: #[test]（测试函数在 \`#[cfg(test)]\` 门控之外…）`，带门控的那个不报 |
| 去注释与字符串（测试区判定与模块图共用的 `_strip_comments_and_strings`） | 探针文件：生产函数里有 `'"'` 字符字面量与 `r"C:\"` 常量，其后的 `#[cfg(test)] mod tests` 依次是带字符串字面量的测试、普通测试、含裸锁 `unwrap` 的测试 | 修复前误报 1 条 `[no-lock-unwrap] …/__gate_probe_strip.rs: N: let _g = shared.lock().unwrap();`，指向的是测试模块里的行——旧实现是一条正则，把 `'"'` 当字符串开头、把 `r"C:\"` 的收尾当成转义，一路吞到下一个引号，`mod tests {` 连同花括号被抹掉，块尾落在第一个测试函数上；换成词法级剥离后零报告。全仓新旧对比：3 个文件 365 行测试此前被当成生产面，反向（生产被当成测试）0 行 |
| `no-source-line-refs` | 在 `docs/GOVERNANCE.md` 末尾追加一行探针，含三种形态：仓库内的真实路径、省略路径的简写、裸文件名，外加一个不存在的探针路径 | 恰报 3 条 `[no-source-line-refs] docs/GOVERNANCE.md: 第 <行号> 行: …（行号会静默指空…）`，三种形态各一；不存在的路径不报。**本行不能照抄真实路径加行号**——那会让规则对自己的反证行永久报红 |
| `no-source-line-refs`（Rust 注释面，2026-12-06 扩面） | 先在未改动的注释上首跑（现成的 5 处存量引用就是注入），再把探针追加进 `crates/meliora-core/src/sync.rs` 与 `crates/meliora-playback/src/tests/harness.rs`：完整仓库路径、裸文件名、上游源码的行号、字符串字面量里的同一形态、不带行号的路径 | 首跑恰报 5 条，位置与 §2「Rust 注释里的路径行号引用」一行所列一致。注入后恰报 3 条：完整路径与裸文件名各一（落在 sync.rs 的同一行）、测试文件里那条一（harness.rs）——测试区与文档注释都在检查面内。不报：上游源码的行号、字符串字面量里的同一形态、不带行号的路径、指向不存在文件的相对路径。两个文件按字节复原后 0 条 |
| `json-actions`（重复绑定方向） | 把已删除的 `cmd-right`（限 macos、`player::Next`）加回 `assets/keybinds.json` 末尾 | 恰 1 条：`第 71 条绑定与第 6 条在 macos 上完全等价`。放行方向：`cmd-j`（macos）与 `ctrl-j`（`!macos`）同 action 同 context——平台不相交，0 条；把合并前的 `cmd-a`（macos、`TextInput`）加回来同样恰 1 条 |
| `sql-schema` | 五个方向各注入一次（进程内只调本规则，每方向不到 1 秒；完整门禁一轮 17 秒，不适合逐方向起进程）：① 给 `queries/scan/get_artist_id.sql` 的 `WHERE` 加一个不存在的列；② 新建一条把 `artist` 表改名的迁移；③ 给两语句文件 `queries/playlist/move_playlist_down.sql` 的**第 2 条**加一个不存在的列；④ 在 `queries/scan/` 下新建一个合法但无人引用的 SQL 文件；⑤ 新建一条语法坏掉的迁移 | ① 恰 1 条：`预编译失败：no such column: artist.nope_col`；② 20 条 `no such table: artist`（旧查询对上新 schema 的真实失配面）；③ 恰 1 条，定位写明 `（第 2/2 条语句）`；④ 恰 1 条孤儿；⑤ 恰 1 条 `迁移无法回放`。放行方向：注入前的干净树 0 条（`{}` 模板、块注释里的 `?`、`$N` 与 `?` 混排、14 条语句的维护脚本全部预编译通过）；已跟踪文件按字节复原后 0 条。**追加 ⑥（2026-12-05）**：给模板文件 `queries/library/find_tracks_by_ids.sql` 的注释里塞一个 `{}` → 恰 1 条 `模板文件的注释里出现了 1 处`，复原后 0 条（非模板文件的注释里出现 `{}` 不报——那条语句不经过 `format!`）。**这条规则首次运行时「全红」过一次**（157 个文件全被报成孤儿）——不是数据问题，是门禁自己的文件枚举器漏掉了引用方 `targeted.rs`，见 §2「门禁把一个生产文件当成构建产物跳过」一行 |
| `i18n-plurals` | 把 `translations/de.json` 里 `ADD_N_TO_QUEUE` 的 `one` 置空、`other` 保留 | 恰 1 条：`复数词条 ADD_N_TO_QUEUE 的形态 ['one'] 为空而同词条其它形态非空`。放行方向：同词条改成整条全空 → 0 条；干净树上 4 个全空复数词条与 113 个空串单形态词条都不报 |
| `no-inline-sql` | 在 `crates/meliora-library/src/db.rs` 的生产区逐个注入九种形态（每次复原） | 报红方向各恰 1 条、定位到注入行：`"SELECT id FROM track"`、`format!` 模板 `"DELETE FROM {}"`、建表 DDL `"CREATE TABLE probe (…)"`。放行方向各 0 条：小写关键字（已知盲区，界面文案与日志里的自然语言因此不误报）、写在注释里、`SAVEPOINT` 这类不提表名的控制语句、写在 `tests.rs` 里、写在 doc-hidden 的 `meliora_library::testing` 夹具模块里、小写文案 `"Remove from playlist"`。**词法重构同批验证**：抹掉注释与字面量改为与「取字符串字面量」共用 `_blank_spans`，对 270 个 Rust 文件 + 4 个边界样本（`'"'`、以反斜杠收尾的原始字符串、嵌套块注释、续行字符串）的抹掉结果与旧实现逐字节相同 |

新增规则必须做同款注入反证再登记到这里——只写扫描不动手注入，等于赌正则写对了。
注入前先把工作区清干净（`git status` 无非本次提交的改动）：2026-12-04 的
反证实验里用 `git checkout -- docs/GOVERNANCE.md` 恢复注入，顺带把当时**还没
提交**的同文件改动一起冲掉了——复原只用「删注入行」，不要整文件回滚。
2026-12-05 起改用脚本化注入：探针放进**没有被任何 `mod` 引用**的新文件（cargo 不
编译它，所以后台有编译在跑时也能做），已跟踪文件则先存字节、`finally` 里按字节
复原并比对。`no-lock-unwrap` 的反证当场抓出两版错误（漏报带参的 `_or_else`；改对后
误报 `sync.rs` 的助手本体）——反证不是仪式。
「测试区」判定修正后（2026-12-05）把依赖它的四条规则全部重证：`module-cycles` 用原手法
（`util.rs` 末尾注入成环引用）照常报红；`module-docs` 用一真一假两个模块级声明各带一个
500 行无 `//!` 的子模块（只报 `not(test)` 那个）；其余两条见上表的「测试区判定」行。

### 验证面陷阱（跑验证命令前先看这里，避免把噪声当回归）

- **member 级 feature 面 ≠ 根 feature 面**：`-p meliora-core --features kugou` 只打开
  该 member 自己的 `kugou`，不含根 `kugou` 隐含的 `online_sources`/`online`。它以前在
  **测试目标**上报 E0425（`crates/meliora-core/src/kugou/live_tests.rs` 的 http_source 用例引用了门控后才有的
  `open_http_media`），`5697a09` 起该面的 lib 与测试目标零错误零告警（2026-12-05 实测，
  2m55s）。**验证交付构建面仍必须经根转发**（`--workspace --features kugou` 会把
  `meliora-core/online_sources` 一并打开）；member 级面只适合跑单个 crate 的快测，
  它的结果不代表交付面。
- **冷 feature 指纹上的 `tr!` 假失败**：workspace + `alloc-guard` 首次构建时
  `meliora-core` 报 17 个 `proc macro panicked`（全是 `KUGOU_IMPORT_*` 键的
  "missing definition"），随后任何一次成功构建把 member 片段重新生成、再跑
  **同一条命令** → 零错误（`852 passed / 31 ignored`）。判读口径：这是 i18n 片段
  生成顺序的噪声，重跑即消失就不要改代码；重跑仍红才是真缺键。
- **`--lib` 在纯 bin 包不存在**（`error: no library targets found`），根包用 `--bin meliora`。
- **全量测试必须带 `--workspace`**（`cargo test --tests` 只作用于默认包，member 的 1/2 测试会静默不跑）。
- **健基线**（1.100.1）：`cargo test --release --features kugou,atlas-probe,alloc-guard --workspace --tests`
  = **919 passed / 32 ignored / 0 failed**（八个测试二进制：bin 153 / core 207 / library 243 /
  playback 162 / settings 30 / test-support 4 / ui-core 120；2026-12-06 实测；Idle + 2 核下编译 16–22 分钟）。
  较 898 的 +18 分两段。**+3（2026-12-06 稍晚，playback 159 → 162）**：批量编辑与单条形式一致性、
  批量移动恒等守卫与真实重建的等价性、批量移动的 undo 保留移动之后路径各一条（另加一条 `#[ignore]`
  的 `move_items` 规模成本探针，被忽略项 31 → 32 即它）。**+16（2026-12-05 夜）**：表格预取分块查询与单行查询的列集对齐 1、
  命令行解析 1、酷狗字段提取 3（bin 148 → 153）；图像解码上限 2、分享链接主机匹配 1（core 202 → 205）；
  歌单整体替换 3、歌单位置隔离与分块上限 2、封面收尾规格属性测试 1、封面离群 1、.lrc 侧车 1
  （library 235 → 243）。**+2（2026-12-06）**：酷狗同曲判定的真值表与流注册表身份规则各一条（core 205 → 207）。
  898 → 之前那一段的构成：`meliora_test_support::Lcg` 四条（test-support 测试目标 0 → 4）、
  `meliora_core::atomic_file` 十一条（Windows 面；core 192 → 202，含删除一条与
  `persist_tests` 重复的流映射去重测试）、封面收尾回归三条（`meliora-library` 232 → 235）、
  退出尾笔交接一条（bin 147 → 148）。864 → 880 那 +16 的构成：`meliora_core::env` 非 UTF-8 口径 1、
  `strip_verbatim_prefix_path` 三条、专辑展示名守卫 1、拖动推送合并闸 9（`meliora-ui-core` 111 → 120）、
  专辑展示名写入规则 2。
- **CI 作业面清单**（`.github/workflows/check.yml`，2026-12-05 现状）：
  `font-subset-check`（字形子集完整）/ `architecture-gate`（26 条规则）/ `fmt`
  （`cargo fmt --all --check`）/ `check`（四非 Windows 目标 × kugou·default 双面，
  另加两个不阻塞的 clippy 面）。
  **故意没有 `cargo test`**——那需要 Windows runner 与 ~30 分钟编译，属预算裁决
  （§2 P3）；因此**逻辑回归的闸只在本机**，提交前跑全量测试仍是人工纪律。

### feature 矩阵必须逐个编过（本机必跑）

根 `[features]` 的七个开关不是「随便组合都能编」——它们是**受支持的构建面**。
CI（`.github/workflows/check.yml`）现编 default / `kugou` / `online_sources` 三个面
（后者只在一个 target 上跑），其余组合靠本机这条命令兜底。2026-12-03 实测
`--features online_sources` 单独打开**编不过**（`RefreshContext` 的私有 `_lifetime`
字段让 `meliora-playback` 的 struct literal 失效），当时 CI 全绿。改 member 的 feature 门控后跑这一组（每项增量 ~30s）：

```cmd
for %f in (online online_sources kugou console alloc-guard atlas-probe) do @cargo check --release --workspace --features %f
cargo check --release --workspace
```

**结构守卫**：跨 member 共享的、字段按 feature 门控的结构体一律加 `#[non_exhaustive]`
+ 构造函数（`RefreshContext::new(..)` 先例）——否则新增/门控一个字段就打穿别处的
struct literal，且只在**单个** feature 组合下暴露。判据由门禁 `cfg-field-guard` 执行：
**未门控字段全是 `pub`** 的 `pub struct` 才有这个风险；只要有一个未门控的私有字段、
或 struct 本身是 `pub(crate)`/私有，外部在任何组合下都写不出 literal，不必加。

## 2. 优化任务池

| 优先级 | 事项 | 证据 | 状态 |
|---|---|---|---|
| — | 版本/edition/license 收敛到 `[workspace.package]` | 改前同一版本号在 7 个清单里各写一份，RELEASING.md 要求逐处手改 | **done** `manifest-ssot` 门禁锁死 |
| — | 架构契约从人工 grep 升格为 CI 门禁 | 34 轮审计的边界结论此前只被手验过一次，无任何防回归 | **done** 26 条规则（§1） |
| — | 格式约定升格为 CI 门禁 | AGENTS.md 只写「提交前跑 fmt」，本轮治理还是得补一个 `style:` 提交来追平存量 | **done** `fmt` job（`cargo fmt --all --check`，秒级） |
| P2 | **「交付」一词同时指本机 fat 构建与 CI thin 发布件** | AGENTS.md 把 `target/release-fat/meliora.exe`（fat LTO，−1.98MB/−5.99%）称作「交付产物」，而 `release.yml` 发布的是 `cargo build --release --locked`（thin LTO）——§8 #12 的重议条件之一被字面触发 | **done（2026-12-05，按推荐取零成本方案）**：两个构建都不动，只改叫法——AGENTS.md 改称「本机交付件」，CI 产物沿用 #12 的「线上发布二进制」。CI 改 fat 不值当（每个目标多花 ~10-12 分钟换 ~2% 体积），仍只等预算批准（#12） |
| P3 | `Missing definition for ACTION_IMPORT_PLAYLIST` 构建告警 | 该键定义在 `src/ui/library.rs` 的内置命令表（带默认串的 `tr!`，正常代码，非宏体内），裸引用在 `src/ui/settings/library.rs` 的库设置页（两处无默认串）；生成器只报后者 | **销项（2026-12-05），本机不可复现**：2026-12-03 触 `build.rs` mtime 强跑生成器 + `cargo check --release --features kugou,atlas-probe`，输出零告警（该告警只在某些增量/全量生成路径出现？）。零运行时影响，不再追 |
| P4 | `finish_drag_move` 队列/歌单两份等价实现 | `src/ui/queue.rs` ↔ `src/ui/library/playlist_view.rs` 的同名函数，文本只差一行注释（`Self` 与 `cx.notify` 的上下文类型不同） | **不改，销项（2026-12-05）**：抽公共函数要为两个视图类型补 trait 上界，`&mut Context<Self>` 的泛型签名比两份 19 行更难读——Deletion Test 判定「删掉这层抽象，复杂性反而消失」。真正的风险是两份漂移，由「改了 dragging 相关代码同时看这两处」的人工纪律盖住；出现只改了一边的行为差异时再议 |
| P4 | UI 间距令牌化 | `design.rs` 有完整刻度（HAIRLINE/XS/SM/MD/LG/XL/2XL），但 MD/XL/2XL 零引用——UI 里仍有裸 `px(12.0)` 类字面量 | **todo，未立项**：纯视觉回归风险工程（改一个像素就动版式），收益是可读性而非正确性。令牌本身是书面规范，保留 |
| P4 | B6+ UI 视图下沉（bin 43k 行） | AGENTS.md §B6+ 已定顺序与红线（immersive/queue 最后碰） | **todo，等真实痛点**——不属于本轮 |
| P3 | 七语言词条缺口 56-60% | en/zh-CN 450/450，cs/de/es/fi/ja/sk/vi 仅 181-238 键（AGENTS.md 已量化） | **推荐维持现状（2026-12-05），等一句话确认**：补齐要约 1,750 条人工翻译并重跑字体子集脚本（新字符不在子集里会静默回落系统字体），裁掉语言是减功能。运行时回退链已验证安全（缺键回落 en，不裸键名），不做机器翻译 |
| — | 三条结构性不变量从注释变可执行断言 | 混音矩阵行和、大小写折叠字节/字符变体等价、队列随机操作后结构自洽 | **done** `c2793ff`，见 §6 |
| — | EQ 双二阶系数域下限钳位 | 采样率低于 `MIN_FREQUENCY/0.45` 时 `omega >= pi` ⇒ `a2 >= 1`，极点落在单位圆上 | **done** `3f66067`，测试扫描全定义域 |
| — | 两处静默失败收口 | `PrefetchSource` seek 失败被 `let _` 吞（位置谎报）＋酷狗下载坏文件删不掉时不隔离 | **done** `7ed954a` |
| — | `file_logging_failure_falls_back_to_stderr_only` 与实现矛盾 | 断言 `is_none()`，但临时目录回退分支恒返回 `Some` | **done** `75a4026`：测试固化旧契约，不是行为回归 |
| — | 退出尾笔被 `detach` 后无人等待 | `on_app_quit` 把 storage.save + 统计 + 日志 flush 丢进后台执行器，`main` 以 `app::run()` 收尾即返回 | **done** `a229f93`：双原子量 + `wait_for_exit_flush`（5ms 步进，上限 500ms）。**追记（2026-12-05）**：三种交接情形的测试已补（§6） |
| — | 新设备流上音量/ReplayGain 恢复失败无声 | `device_controller.rs` 的 `.ok()`：换设备后音量可能停满幅而日志无痕迹 | **done** `2abbbff`：改 `warn!` |
| P4 | 托盘动作 `let _ = handle.update(...)` 四处 | `src/tray.rs` 的 `init`（`note_window`）、`show_main_window`（两处）与 `hide_main_window`：闭包只有 `note_window`/显隐标记，失败退化为菜单标签不准，无数据损失 | **不改，销项（2026-12-05）**：加日志反而在壳事件热路径上多一次格式化；失败只是菜单标签不准，下一次动作会纠正。出现「托盘菜单标签持续不准」的反馈时再议 |
| P4 | 扫描事件送不出时仍无限等用户决定 | `crates/meliora-library/src/scan/control.rs` 的 `resolve_missing_folder_action`：发出 `WaitingForMissingFolderDecision` 后在 `command_rx.recv().await` 上无超时地等——等待本身是 UI 驱动的手动确认流程，改它要重设计交互 | **按推荐不改，销项（2026-12-05）**：模态框只有「保留 / 删除」两个出口，页眉有等待提示；加超时等于替用户默认选一边——自动删除会在移动硬盘没插时抹掉库条目，自动保留则让对话框形同虚设。它也不是死锁：等待循环里 `Stop` 按「保留」收尾，设置里把策略改成确定值会立即放行 |
| — | 四道恒不触发的 `debug_assert` | 分布在 `crates/meliora-core/src/devices/mix.rs`、`crates/meliora-core/src/devices/cpal.rs`、`crates/meliora-ui-core/src/components/managed_image.rs`、`crates/meliora-ui-core/src/components/slider.rs` 四个文件（本仓只有 release 构建；原位置见 `3dbd859` 的 diff） | **done** `3dbd859`，并由门禁 `no-dead-asserts` 锁死 |
| — | LRU 序与缓存条目会失步且零测试 | `caching.rs` 195 行、`expect` 两处、无 gpui 测试基座 | **done** `8604847`：序与容量记账抽成纯代数 `LruOrder`，xorshift64 随机流×四容量×500 步压不变量 |
| P3 | CI 只跑 `cargo check`，全量测试依赖本地 | `release.yml`/`check.yml` 均无 `cargo test`；断掉的测试只在开发者本机才暴露 | **按推荐暂不做（2026-12-05）**：CI 没有 Windows runner，加进 CI 测到的是本机用户不跑的平台；全量测试光编译就要 16–40 分钟，再乘四个目标。出现只在 CI 平台上才红的问题、或有非 Windows 用户时再议 |
| P3 | CI 的四个非 Windows 目标不跑 clippy | Windows 上两面 `clippy -- -D warnings` 自 `22fc835` 起全绿，但 Linux/macOS 的 cfg 分支代码从未被 clippy 看过——只在特定目标出现的未使用导入、不可达表达式这类告警无人拦截。本机虽装了 `aarch64-apple-darwin` 的 std，没有交叉 C 工具链，预演不了 | **done（2026-12-05，按推荐）**：`check.yml` 矩阵步追加 kugou 与 default 两面的 `cargo clippy … -- -D warnings`，先标 `continue-on-error`（依赖的检查产物与 `cargo check` 共用，只多出 workspace 各 crate 的一遍检查；job 超时相应放到 40 分钟）；首轮把真告警修完再摘掉 `continue-on-error`。**生效与首轮结果要等下一次推送**，本机预演不了 |
| — | 歌单位置密度不变量的跨路径属性测试 | 数据库层无 `UNIQUE(position)`（批量平移中间态瞬时同位，约束加不上），无洞无重号只靠相对算术维持，而五条写路径（单条/批量追加含目标位、单条改位、单删、批量删）各自独立维护；既有测试全是单路径定点断言 | **done** `ac240b2`：确定性 LCG 走 80 步混合操作，每步断言位置为无洞无重号的连续区间且行序 = 模型序 |
| — | env 开关名字归一 + 台账门禁 | 22 个名字里两个不带 `MELIORA_` 前缀（`DEVICE_PROVIDER`、`HB_DUMMY_*`——后者是前身项目 hummingbird 的遗留前缀），且 `DEVICE_PROVIDER` 是**生产**开关却未登记台账 | **done**：`MELIORA_DEVICE_PROVIDER` / `MELIORA_DUMMY_*`，由 `env-doc` 门禁锁死双向一致 |
| — | 图片缓存清扫（pending 清理 / 卡死超时 / 退出）零测试 | 与音频缓存同型的三条清扫契约只有音频侧有测试：图片侧改坏 `Backdrop` 退役路径或卡死阈值，行为只能靠肉眼 | **done** `c1e7f56`：清扫函数改成可注入 `now`/`is_present`/注入「从不完成」，三条测试固定清扫契约，见 §6 |
| — | `.font_family("X")` 的族名是裸字符串 | 四个调用点（`crates/meliora-ui-core/src/components/tooltip.rs` 的 `tooltip_container`、`window_chrome.rs` 等）拼错不报错——gpui 静默回落系统字体，与「字体子集化漏跑导致混排」同一类不可见退化 | **done** `e99f34c`：`font-families` 门禁（族名从 `assets/fonts/*.ttf` 文件名推导，零允许清单） |
| — | 单文件写入失败后不回滚，半写状态被下一批提交 | `crates/meliora-library/src/scan/execution.rs` 的 `Some(Err)` 只打日志：专辑行已建、曲目行失败 → 零曲目专辑（删专辑的触发器只在删曲目时触发，无清理路径），且不进任何失败计数 | **done** `32115d7`：`abort_batch`（回滚 + 清本批记录/缓存 + 计入 `failures.file`），搬迁失败同款 |
| — | 重复副本拒绝也写扫描记录 | `SkippedDuplicateFolder` 是「旧副本仍在」的临时判定，写记录等于固化——旧副本日后消失时没有任何路径失效这条记录，新副本被后续扫描全部跳过 | **done** `32115d7`：只对真正写库的文件记记录（代价：每次扫描重读被拒文件） |
| — | 单文件搬迁改指整个旧文件夹的专辑认领 | `queries/scan/relocate_album_folder.sql` 按**文件夹**重指，而同专辑其余曲目下次重读时命中 `album_path_still_populated`（认领指向的新文件夹里正好有刚搬走那首）→ 整张专辑被判重复副本 | **done** `32115d7`：`AND NOT EXISTS (SELECT 1 FROM track WHERE folder = $2)`——该文件夹搬空（整目录改名）才跟着走 |
| — | `create_album` 重建专辑时清空发行日期/厂牌/目录号/ISRC | 冲突更新直接写 `EXCLUDED`，与 `update_album_display.sql` 头部「无 tag 不清空」契约矛盾，每次扫描重复（稳态全 NULL） | **done** `5855076`：五列 `COALESCE(EXCLUDED.x, album.x)` |
| P2 | `get_album_id` 的 `mbid != 'none'` 分支让锚定/override 两个分支同时失去约束力 | `queries/scan/get_album_id.sql`：带真 MBID 时后两个条件恒真，`fetch_one` 只取第一行（不报错），`update_album_display` 把展示歌手改成最后扫描到的那条 → 两次扫描之间来回翻 | **done `337a18a` + 展示名写入规则（2026-12-05，按推荐，§8 #16）**：选行改为确定性优先级（锚定行 > 本曲 tag 精确一致的 override 行 > 最小 id），测试反证过（去掉 ORDER BY 则 `left:1 right:2` 红），展转已止住。`update_album_display` 此前「谁的展示值最后写谁」，混编专辑的展示歌手仍随扫描顺序翻；现在只认明确的 album-artist tag（可改写），曲目歌手回退值只填空——与 `artist_sort_tag` 同一条规则。两行不合并 |
| P2 | `''` 与 `'X'` 的 `artist_display_override` 把同一专辑劈成两行 | 无 album artist tag 的曲目落 `''`，与 `'X'` 不冲突 → 同专辑两行（一行回退 `Unknown Artist`），专辑级操作被劈开；迁移只合了旧库、写侧仍在产生 | **按推荐不合并，销项（2026-12-05，§8 #16）**：专辑身份含展示名是有意设计（不同的 album-artist tag 就是不同的专辑），合并要改归组语义、动用户库里的行。写侧的分裂来源是强制重扫——`create_album.sql` 按展示值 upsert，混编专辑（明确 tag `X` / 回退值 `Y`）会落成两行（SQL 层用 `sqlite3` 复现过）；普通重扫里带真 MBID 的专辑会把不带 tag 的曲目并进已有行，无 MBID 的仍各行其是。它引发过的硬故障已修 `ca2099d`（`NOT EXISTS` 守卫，撞键即跳过，反证见提交说明） |
| P3 | `get_or_create_artwork` 把 DB 错误抑成 `None` 并记忆化 | `crates/meliora-library/src/scan/artwork/repository.rs` 的 `logged()` 把 `sqlx::Error` 降 `warn!` 返回 `None`，`stage_artwork` 把 `None` 写进 `caches.art_ids` → 一次瞬时错误让该哈希在本次扫描内永久解析为 `None`（同哈希曲目全部无封面，不进 `ScanFailures`） | **done** `d990ee9`：只缓存成功解析出的行（不缓存只多一条哈希查询，同哈希后续曲目重试自愈）。**不改签名**——`Result<Option<i64>>` 要跨四个调用点、收益只是让 DB 错误进 `ScanFailures` 计数，而 log 已具备。**追记（2026-12-05）**：触发器注入的回归测试已补（§6） |
| P3 | 写路径上的同步文件系统 IO | `crates/meliora-library/src/scan/database/tracks.rs` 的 `claimed_folder_holds_audio` 在 async 写入路径直接 `std::fs::metadata` + `read_dir`；挂死的 SMB 会让扫描卡在「正在扫描」（`WORKER_JOIN_TIMEOUT` 只覆盖 `spawn_blocking` 的 join） | **done** `7e5bb37`：改 `tokio::fs` + `tokio::time::timeout`（`FOLDER_PROBE_TIMEOUT` = 5s），超时按「文件夹仍在」保守处理。五条分支测试钉住语义 |
| P4 | 单专辑 finalize 失败后仍提交 | `crates/meliora-library/src/scan/artwork/finalize.rs` 的 `finalize_scan_art` 里逐专辑的 `Err` 只 `error!`，循环结束照常 `tx.commit()`——可能已改部分曲目的 `artwork_id` 而专辑行未同步（下次扫描自愈） | **done** `37eaff6`：`finalize_scan_art` 逐专辑 `SAVEPOINT album_finalize`（成功 RELEASE；失败 ROLLBACK TO + RELEASE 后记 error），孤儿 artwork 清理仍在提交前统一跑。**追记（2026-12-05）**：定点回归 + 按专辑独立性属性测试已补（§6） |
| P4 | 文件夹封面在扫描事务外建行 | `crates/meliora-library/src/scan/artwork.rs` 的 `examine_folder_art` 用独立连接插 artwork（含完整 blob），扫描回滚/崩溃时成无引用孤儿，等下次 `delete_orphan_artwork` 清 | **不改，销项（2026-12-05）**：窗口只在扫描中途崩溃或回滚时出现，留下的孤儿行下次扫描的 `delete_orphan_artwork` 会清；改它要让 `examine_folder_art` 改用扫描事务的连接。孤儿行实际推高库体积（`artwork` 表已占 42%）时再议 |
| — | 列 `ident` 反查是三份平行清单 | `AlbumColumn`/`TrackColumn`/`ArtistColumn` 各自手写 `ident -> 变体` match，与同 impl 的 `ident()`、`all_columns()` 共三份；新增变体漏一处 = 设置静默丢失或可见性菜单遗漏该列 | **done** `6144bb6`：`from_ident` 改为 trait 默认实现（从 `all_columns()` 扫查），三个 match 删除；既有 `table_columns_use_stable_persistence_keys` 直接验证该默认实现 |
| P2 | 缩略图资产收尾用裸 `image::load_from_memory` 解码 | `crates/meliora-ui-core/src/assets/db.rs` 的 `shrink_thumb`：两条直通分支只看头尺寸 ≤128，其余源走裸解码——超长边的源在这里照常解码（裸解码的库默认上限只有 512MiB 分配、没有维度上限，20000×100 这类小字节大尺寸的图能一路缩放成功），与 `meliora_core::media::decode_image_limited` 的「不可信字节一律走带上限入口」契约矛盾 | **done**：改走 `decode_image_limited`；新增 `shrink_thumb_rejects_sources_beyond_decode_limits`（边长 = 上限+1 时 `None`，旧实现会缩放成功） |
| — | 剥 `\\?\` 前缀有四份副本 | `fs_case.rs`（UNC 感知）与三处 UI 显示串（设置页扫描目录、`action_dialog` 详情、`util::reveal_path_for_file_manager`）各一份，后者只认 `\\?\`——UNC 共享被剥成 `UNC\srv\x`（丢开头两个反斜杠），显示串上是真缺陷 | **done** `c35fcee`：统一到 `meliora_core::paths::strip_verbatim_prefix` + 单测；`meliora-test-support` 是分层底部 dev-only 依赖，保留副本并在注释指向权威实现。**追记 `95d9ecc`**：资源管理器定位此前先 `to_string_lossy` 再调字符串版，非 UTF-8 文件名被换成 U+FFFD → 定位到不存在的文件；改走 `Path` 前端 `strip_verbatim_prefix_path`（同一规则，等价测试 `strip_verbatim_prefix_variants_agree` 钉住两者不漂移） |
| — | IN 分块上限 900 写了四次 | `db.rs` 的 `PLAYLIST_IN_CHUNK` 与三个 UI 手拼查询的 `SQL_BIND_CHUNK`/`ROW_PREFETCH_IN_CHUNK` 各一份，互相引用的还是旧路径 | **done** `d94bb1a`：升为 `meliora_library::db::SQL_BIND_CHUNK`，三个副本删除改引用 |
| — | 27 个 ≥500 行生产模块无 `//!` 模块文档 | 模块文档是深模块最便宜的接口：职责、不变量与「改前先看」的契约必须在水面上，否则读者/agent 得通读实现 | **done** `7adfea2`（纯注释，零代码 diff）+ 规则 18 `module-docs`。**追记（2026-12-05）**：这是当时**可见**的 27 个；第 28 个 `crates/meliora-library/src/scan/discover/targeted.rs` 对门禁不可见（见本表末行），枚举器修复后 `module-docs` 立刻报红，已追补 |
| — | 设置页勾选行版式四份、滑条尾沿保存两份 | `interface`/`playback`/`about`/扫描四页各自拼 `label + subtext + pointer + checkbox`（扫描页两份还漏了指针，与其它页不一致）；`controls/replaygain.rs` 的 preamp 自持 `Task` 又实现了一遍 `DebouncedSave`（页面重建时静默丢掉最后一笔） | **done** `46de373`：版式收敛到 `settings::toggling_row()`，防抖收敛到 `settings::debounced_save::DebouncedSave`（模块放宽为 `pub(crate)`） |
| — | `MELIORA_*` 布尔开关三套语义 | `logging.rs` 认 `0/false/off`；`main.rs` 的 `env_override` 只认数字 `0`（`MELIORA_FRAME_TRACE=false` 反向生效，回落默认「开」）；dummy 设备是 `is_ok()`（`=0` 也开） | **done** `747c350`：`meliora_core::env::{flag,num}` 是唯一口径，模块文档就是开关台账；纯解析体单测四条（不回写进程 env）。**追记 `973054b`**：dummy 设备的六个数值 knob 当时还留着本地 `env_parsed`，改走新增的 `env::num_opt`（`num` 的 `Option` 形态：未设 = 无界/永不死） |
| — | clippy `--tests` 面恒有一条 unused import | `src/main.rs` 的 `take_render_tally` 只在 `#[cfg(not(test))]` 探针段使用——`clippy --workspace --tests -- -D warnings` 永远跑不绿，只能不带 `-D warnings` 再人工排除噪声 | **done** `22fc835`：import 与使用处同处门控（同文件 `HashMap` 的既有形态）；两面 `clippy -- -D warnings` 全绿 |
| — | 两条测试各带一个隐含前置条件 | `watch.rs` 的 `album_art_batch_forces_rescan_of_recorded_files` 依赖「别的测试先注册过媒体 provider」（单条跑即 panic）；`kugou/live_tests.rs` 的 http_source 用例在 member 级 `kugou` 面（无 `online_sources`）引用了不存在的 `open_http_media` | **done** `964f383` / `5697a09` |
| — | 「结构守卫」只是书面约定 | `RefreshContext` 事故之后没有任何东西拦住下一个同型 struct | **done** 门禁 `cfg-field-guard`（判据见 §1「结构守卫」） |
| — | 生产代码零裸锁 unwrap 只靠人工扫描 | §3「锁毒化策略全仓唯一」是 2026-12-04 扫出来的结论，没有防回归 | **done** 门禁 `no-lock-unwrap`（剥离 `cfg(test)` 块后的生产面） |
| — | 台账 27 处日期标注超前 1~2 天 | 标 12-05/12-06 的工作实际 12-04 提交、标 12-04 的 12-03 提交（`git blame` 逐行核对），其中 7 处是未来日期——「每行必须可验证」失效，AGENTS.md 靠日期判定契约取代顺序 | **done** `c2de898`（按 blame 追平）+ 门禁 `no-future-dates` |
| — | 拖动推送合并有三份实现，且已经互相漂移 | `knob.rs`、`equalizer/graph.rs`、`slider.rs` 各写一套「合并到约 30 Hz + 去重 + 松手补尾」：常量两份同名同值（`DRAG_PUSH_INTERVAL`），滑条另有一份 `SLIDER_CHANGE_INTERVAL`；规则三样——旋钮是「到点且值变才推、推过且尾值不同才补」，频段图是「松手先清账再无条件补发」（每次拖动结束白跑一遍 DSP 链），滑条是「只按时间节流、不按值去重，松手无条件补发」（同像素内抖动照发播放命令） | **done**：抽 `crates/meliora-ui-core/src/components/drag_push_gate.rs` 的 `DragPushGate<T>`（闸只持状态，时间与间隔由调用方每次传入；9 条单测含 LCG 模型对照与非 `Copy` 载荷），三处改走它，常量归一为 `DRAG_PUSH_INTERVAL`。旋钮语义逐位不变；频段图与滑条获得值去重与尾值去重。滑条的 `change_interval` 仍是逐帧属性——间隔没有存进按 `id` 键控的拖动状态（那会把首帧取值冻住）。按 §3「同族重复出现第三份即真组件」的既有边界立项 |
| — | 门禁脚本的「测试区」判定有洞，模块级测试文件只靠文件名认 | `#[cfg(test)]` 后面不是 `mod` 的条目会让脚本向前扫到下一个 `mod` 行，把中间的生产代码当测试吞掉——20 个文件 4,768 行对剥测试块的规则不可见；`live_tests`、`*_bench`、`discover/helpers` 这类按声明门控的测试文件此前不享受测试文件待遇 | **done**：测试专用条目按 `;`/花括号界定边界 + 按声明识别模块级测试文件（cfg 条件三值求值；首版用「含 `test`」正则把 `not(test)` 声明也算了进去，提交前抓到）；受影响的四条规则全部重证；顺带更正台账「模块依赖图」表的两处转写错误，并加 `--graph` 让该表一条命令可复算 |
| — | 两个跨文件孪生类型各持一份平行实现 | ≥3 字段的 struct 按字段名集合分组（268 个里 7 组同形），其中两组逐字段同型：`src/ui/library/kugou_playlists.rs` 的 `SelectedPlaylist` 与 `src/ui/kugou.rs` 的 `KugouPlaylistInfo`（唯一构造点是 `open_playlist` 的逐字段 clone）；`src/ui/library/playlist_view.rs` 的 `PrefetchedRows` 与三个助手函数 ↔ `src/ui/library_table.rs` 的 `RowCache` 与同名操作（1024 容量 FIFO、代纪不符即拒写，逐行同逻辑） | **done**：`selected` 直接持有 `KugouPlaylistInfo`；歌单视图改用 `RowCache<i64, Track>`（表格侧类型与四个助手放宽为 `pub(crate)`），本地平行实现删除，实例仍按视图各持一份（歌单 `reload` 必须清空并让在途预取失效，不能与表格的静态实例混用）。预取调度（`schedule_row_prefetch` ↔ `prefetch_rows_chunked`）刻意不合并：取行 SQL、窗口参数与生命周期都不同。其余 5 组不是孪生，见 §3 |
| — | 门禁的「去注释与字符串」是一条正则，被 `'"'` 与 `r"C:\"` 带偏 | `tools/check_architecture.py` 的 `_strip_comments_and_strings`：字符字面量 `'"'` 被当成字符串开头、原始字符串里紧贴收尾引号的反斜杠被当成转义，于是一路吞到下一个引号，中间的代码连同花括号被抹掉——测试区判定靠花括号配对找块尾，边界随之算错。触发点在生产代码里就有（`crates/meliora-core/src/media/download.rs` 的文件名清洗、`crates/meliora-core/src/paths.rs` 的 verbatim 前缀、`crates/meliora-library/src/scan/disk.rs` 的挂载点路径） | **done**：改成词法级剥离（行注释、可嵌套块注释、普通/字节/C 字符串、带任意个 `#` 的原始字符串、字符字面量；生命周期不误伤）。全仓新旧对比：3 个文件 365 行测试此前被当成生产面，反向 0 行——没有生产代码因此漏检过。反证见 §1 |
| — | 8 个测试函数落在 `#[cfg(test)]` 门控之外 | 5 个文件（`src/tray/windows.rs`、`crates/meliora-core/src/kugou/client.rs`、`crates/meliora-core/src/media/download.rs`、`crates/meliora-core/src/online_sources/cover_art.rs`、`crates/meliora-library/src/scan/watch.rs`）的测试被追加在 `mod tests { … }` 的右花括号之后——往文件末尾追加时落到了模块外面。非测试构建里编译器丢弃 `#[test]` 函数，所以一切正常；但按门控剥测试区的规则与扫描把它们当生产代码（本次就是因为一条「生产面 `panic!`」计数对不上才追出来） | **done**：移回各自模块（纯搬移，去缩进后逐行一致；搬进模块后缩进变深，rustfmt 把两处调用展开），门禁 `tests-gated` 锁死 |
| — | 台账里 80 处「路径:行号」引用（108 个行号），大多数已指错 | 行号在代码挪动后静默指空，抽查即中（`src/ui/app.rs` 的池任务 join 下移 7 行、`crates/meliora-core/src/media.rs` 的 `redact_media_path` 下移 32 行、`src/ui/library/playlist_view.rs` 的预取调度移动 36 行）；核对时还发现 3 条「扫过」记录内容失实——「四个裸 `std::thread`」里有一只是测试函数里的 `spawn`、「MMCSS 重注册」实为 `src/tray/windows.rs` 的托盘图标重注册、`track_key` 生产者的路径写错；另有 4 行状态挂着「todo」而结论是不改 | **done**：全部改写为「文件 + 符号」（用 git 历史找到每处引用首次写入时所指的行，再映射到现行符号，逐条过目）；失实记录与计数按现行代码更正；4 行销项。门禁 `no-source-line-refs` 锁死 |
| — | 门禁把一个生产文件当成构建产物跳过 | `tools/check_architecture.py` 的 `rust_files` 用子串 `"/target" in rel` 判构建目录，`crates/meliora-library/src/scan/discover/targeted.rs`（文件名以 `target` 开头，825 行）被一起排除——直接走它的 13 条规则（`feature-forwarding`/`no-placeholders`/`no-dead-asserts`/`env-doc`/`single-runtime`/`json-actions`/`bundled-assets`/`font-families`/`module-docs`/`cfg-field-guard`/`no-lock-unwrap`/`no-future-dates`/`tests-gated`）对这个文件全部静默。由 `sql-schema` 的引用对账首先暴露：它引用的两个 SQL 文件被报成孤儿，顺藤摸到文件本身不在枚举结果里 | **done（2026-12-05）**：判据抽成 `_is_build_artifact`，只按目录名（名为 `target` / `target-*` 的目录，或顶层 `tmp`）判断；10 个构造路径两个方向验过。修好后 13 条规则重新覆盖该文件：只有 `module-docs` 报红（真漏项，已补），其余 12 条干净。**教训**：共享的基础设施函数错了，依赖它的规则一起静默，而且表现为「绿」；新规则首次运行若是意外的全红，先怀疑枚举器再怀疑数据 |
| — | SQL 与 schema 的一致性没有任何提交期检查 | 本仓 sqlx 只走运行时接口（无编译期 `query!` 宏），`queries/` 的 157 个文件 / 175 条语句引用了迁移已改名/删掉的列时，编译、测试、其余门禁全绿，冷路径要到运行期首次执行才报 `ColumnNotFound`；迁移自身坏掉也是应用启动才炸 | **done（2026-12-05）**：门禁规则 24 `sql-schema`——Python 标准库的 SQLite 回放 43 个迁移得到现形 schema，逐条语句预编译（解析全部名字但不执行），外加孤儿文件检查。五方向反证见 §1。依赖面：CI 的 `setup-python` 自带 `_sqlite3` |
| P3 | 内联在 Rust 字符串里的生产 SQL 不在 `sql-schema` 检查面内 | `crates/meliora-library/src/db.rs` 的歌单位置维护语句（`SELECT COALESCE(MAX(position), 0) …`、`UPDATE playlist_item SET position …`、分块 `IN ({})` 的计数与删除等 6 条）、`src/ui/library_table.rs` 的三个行查询前缀常量、`crates/meliora-ui-core/src/models.rs` 的 `reload_liked_ids` 歌单成员查询——共 10 条（2026-12-05 用门禁的生产行判定重新清点：此前记的 11 条里有一条在 `playlist.rs` 的测试模块内，不算生产面），语句本体住在 Rust 里，迁移改列名时同样静默失配 | **done（2026-12-05）**：10 条全部迁入，应用路径上的内联 SQL 归零（`meliora_library::testing` 夹具模块的 7 条造数语句不在其内：它没有 `#[cfg(test)]` 门控、也没有生产调用方，规则 `no-inline-sql` 把它按测试文件处理）。`db.rs` 的 6 条 → `queries/playlist/` 新增 6 个文件（两条是 `{}` 模板）；`reload_liked_ids` 改用既有的 `playlist_track_ids.sql`（它本来就是同一条语句的第二份）；表格行预取的三个前缀常量 → `queries/library/find_albums_by_ids.sql` / `find_artists_with_counts_by_ids.sql` 整句模板，曲目那份直接用歌单视图预取已有的 `find_tracks_by_ids.sql`（列集的第三份手抄消失；`PrefetchRow` 少一个 `ID_COLUMN` 常量，`format!` 从三个洞变一个）。列集与各自单行查询的对齐由 `chunk_queries_match_their_single_row_queries` 钉住（§6）。**顺带堵住的坑**：模板文件的注释里写 `{}` 会让 `format!` 多数一个占位符、运行到那条查询才 panic——迁入时差点写进去，门禁 `sql-schema` 加了这条断言（反证 ⑥） |
| — | `keybinds.json` 里同一个绑定写了两遍 | macOS 行 `cmd-right`/`cmd-left`（限 macos）与 `secondary-right`/`secondary-left` 逐字段等价——gpui 的 `Keystroke::parse` 把 `secondary` 在 macOS 解析为 platform 修饰键、其余目标解析为 ctrl。另有一处风格分叉：文本输入的 `cmd-a/v/c/x`（macos）+ `ctrl-a/v/c/x`（`!macos`）四对各写两行，而同文件的应用级绑定早已用 `secondary-*` 单行写法 | **done（2026-12-05）**：删两行冗余，四对合并为 `secondary-a/v/c/x`（76 → 70 行）。行为基线：按 gpui 的解析口径把改前/改后在 macos / linux / windows 上展开成有效绑定集合，「只在旧版」「只在新版」均为空集（macOS 另少 2 条同一绑定的重复登记）。`json-actions` 加重复绑定检查防回归 |
| — | 「缺键回落英文」在复数词条上有个洞 | `tr_load!` 只丢弃**整条全空**的词条；部分空的复数词条是活的，运行时复数分支把它解析成空串后直接返回、不走回落 → 该计数档是空标签。九门语言当前零例，但任何一次补翻译（本表「七语言词条缺口」）都可能手滑写出 | **done（2026-12-05）**：门禁规则 25 `i18n-plurals`，反证见 §1；比对结论见 §3 |
| — | 原子替换文件有 10 份手写实现，对「rename 前要不要落盘」理解不一 | 9 个文件各写一遍「写临时文件 → rename 就位」：设置（两处）、凭据、播放会话、app_data、音频缓存 6 份有 `sync_all`，流映射缓存、封面缓存、整曲下载、扫描检查点 4 份没有。其中三份的注释把「rename 前先落盘」叫作「全仓原子写标准」，但标准只活在各自的副本里——同一个缺陷（NTFS 上 rename 的元数据可先于数据落盘，断电后读到截断文件）被分别发现、分别修了三遍（`05fa66cc41` / `a212dad067` / `20600b088a`），另外四份始终没轮到 | **done（2026-12-05）**：收敛为 `crates/meliora-core/src/atomic_file.rs`——整块字节 `write`、拿得到 writer 的流式写入 `StagedFile`（不调 `finish` 就 drop 即放弃，`Drop` 清临时文件）、句柄不归它管的流式收尾 `commit`。落盘→关句柄→rename 的次序由构造保证；10 处全部迁移，4 处补上 rename 前落盘；调用点净 −88 行，新模块 378 行（约 200 行测试、35 行模块文档）。唯一不走它的替换是更新器的 `swap_install`（带回滚的两次改名，模块文档写明）。取舍见 §8 #17，不变量见 §6 |
| — | 固定种子 LCG 有 6 份手抄 | 同一段 Knuth MMIX 常数出现在 6 个测试模块里，取法四种（整个状态 / 高 32 位 / 再截成字节 / 带取模），常数还分带下划线与不带下划线两种写法——按常数 grep 会漏掉一份 | **done（2026-12-05）**：`meliora_test_support::Lcg`（`next_u64` / `next_u32` / `next_u8` / `next_below` / `chance` / `bytes`）是唯一一份，6 处改引用。序列用金标准钉死（§6），各处既有的金标准哈希与基准字节流逐位不变、一个都没改。xorshift 族（播放 harness、去噪噪声）是造噪声不是造操作流，用途不同不合并。**追记（2026-12-06）**：当时漏了第 7 份——`crates/meliora-playback/src/thread/queue_manager.rs` 随机不变量测试里的嵌套 `pick`（常数跨两行、带下划线分隔，按常数 grep 搜不到），已改引用 `Lcg::next_below`；它在 `bound` 为 0 时不推进状态，操作流自第一次清空队列之后与旧版不同，覆盖面不变 |
| — | 逐 fix 提交的回归覆盖缺口 | 228 个 fix 提交落地时没有带测试（判定法：提交 diff 的生产行是否落在既有测试断言到的符号内）。本表 `d990ee9`、`37eaff6`、`a229f93` 三条「done」当时都只有提交说明自证 | **三批已落（2026-12-05）：17 条定点回归 + 2 条属性测试，见 §6；判读清单上的可测候选已清零（最后一项 `previous_track_entry` 的 0 哨兵随同曲判定收敛一并钉住，见 §2「酷狗同曲判定」一行），剩一组不可测项**：按「回归时是否静默」排序分批补。**首批**（数据完整性与退出丢笔）：封面收尾保存点、暂存失败不记忆化、退出尾笔交接。**反证实测**：把两处修复各自还原后同跑三条，`0 passed / 3 failed`——定点回归在「甲的专辑行已改指多数派」处红，属性测试在第 1 轮的失败专辑处红，暂存回归在 `artwork` 行数 0≠1 处红。退出尾笔那条没做反证：「已安排、尾笔不落」的断言是 `elapsed >= 500ms`，对「立即返回」必然红，靠构造成立。**第二批**（歌单与封面写入、图像解码上限、.lrc 侧车、字段提取）：`533ef6b` / `61f5278` / `297cf63` / `f0b0924` / `7fcaf1a` / `ef49807` / `a63a19d` 各一条到三条，逐条的反例形态见 §6；其中 `533ef6b` 需要先把替换步骤从 UI 闭包里抽出来（下一行）。**第三批**（把没有 fix 提交可引的既有修复钉住）：分享链接主机匹配（`hosted` 的精确主机/真子域判定随 `0a5373b` 首次导入落地，此前零测试）、命令行解析（`299a07b` 取代 clap 时丢了 `--` 与连写短旗标而注释写着「语义对齐旧 clap」——拿旧 clap 的同款定义实测后修掉，见下下行）、封面收尾的书面规格（五条分支此前各有一条定点用例，没有跨形状的属性测试）。**不可测、人工复核**：`3960a27`（清理路径的提交失败）与日志过滤器初始化要注入进程级故障才能构造；解码环形缓冲容量与 gpui 界面类修复需要真实设备或显示器。纪律不变：一行 `min` 钳位、改日志级别、改注释这类改动不立项 |
| — | M3U 导入的「整体替换歌单」步骤内联在 UI 闭包里 | 清空 + 逐条插入 + 提交的事务、保序去重、空结果早退三件事都写在 `import_playlist` 的 `cx.spawn` 闭包内——没有 gpui 上下文就无法构造，数据丢失类修复（`533ef6b`）因此只能靠提交说明自证 | **done（2026-12-05）**：抽成 `crates/meliora-library/src/playlist.rs` 的 `replace_playlist_tracks(pool, playlist_id, track_ids) -> Result<bool>`（空列表 ⇒ `false` 且一行不动；全成或全废；重复 id 只留第一处），`import_playlist` 只剩取路径、解析、调用与广播。三条测试见 §6 |
| — | 手写命令行解析与旧 clap 语义有出入 | `299a07b` 用手写解析取代 clap 时把 `--` 当成未知参数（退出码 2）、连写短旗标（`-hV`）同样被拒，而注释写着「语义对齐旧 clap」；判定内联在读环境变量并直接退出进程的函数里，没有可测的纯函数 | **done（2026-12-05）**：判定抽成 `parse_cli`（纯函数，结果四态）；用 `299a07b` 之前的那份 clap 定义（clap 4.6.6）实测 25 组输入，按实测结果补齐 `--`、连写短旗标、空串报错三点；测试见 §6 |
| — | 酷狗同曲判定（`mix_song_id` 的 0 哨兵）手写了 5 处 | `same_kugou_track` 之前，「非 0 且相等」这条规则分别写在 `crates/meliora-core/src/online_sources/kugou.rs` 的流注册表三处（登记时逐出、刷新时沿用、按 URL 回溯）、`src/ui/kugou.rs` 的队列去重、`src/ui/library/kugou_ranks.rs` 的在播判定里；只有队列去重那一处有测试，流注册表三处直接读写进程级全局注册表（初始化时读真实数据目录、登记会落盘），没有可测的纯函数 | **done（2026-12-06）**：规则收敛为 `same_kugou_track`（唯一实现）；流注册表的三条身份规则抽成 `&[StreamMapEntry]` 上的纯函数 `superseded_by` / `registered_entry` / `entry_for_path`；五个调用点全部改走它；真值表与三条规则的用例见 §6 |
| — | Rust 注释里的「路径:行号」引用不在门禁检查面内 | 台账那一侧 2026-12-05 已清并锁死，注释这一侧同样的写法还有 5 处指向仓库内文件，行号全部已与现状不符（偏差 3~136 行）：`src/ui/queue.rs` 测试模块里引的 `queue_manager.rs` 第 1119 行如今落在 `dequeue_many` 的重建循环里（它指的 `move_items` 在第 1255 行），`crates/meliora-core/src/media.rs` 引的 `http_source.rs` 第 79 行与真身（第 59 行）差 20 行，另三处偏 3~11 行 | **done（2026-12-06）**：5 处全部改写为「文件 + 符号」（`3e33abd`，纯注释——抹掉注释后的 token 列表与改前逐项相同，不触发编译）；门禁 `no-source-line-refs` 扩到 Rust 注释（含测试区与文档注释），只拦指向仓库内文件的引用，反证见 §1。范围外：本机 gitignore 的 `GPUI_HARDCORE_PERFORMANCE.md` 不上 CI；AGENTS.md 与 `patches/UPSTREAM_NOTES.md` 里余下的行号引用指向上游 gpui 源码，或是有意保留的历史记录 |
| P3 | 批量移动的撤销把 URL 刷新盖回旧值 | `UndoAction::MovedMany` 随栈留存整批条目**原件**，而 `move_items` 放回队列的是**克隆体**——两者同 uid 同内容（`QueueItemData` 的 `Clone` 复制 uid），载荷纯属多余，却带来三处代价：① 移动之后落到队列侧的路径刷新（换曲刷新、`replace_current_path` / `replace_next_path`）在撤销时被原件的旧路径盖回；当前曲在场时 `thread.rs` 的 undo 比对 `engine.current_path() != current_path` 成立，拿过期链接重开在播曲目。② 每条记录驻留 k 项直到被逐出——`UNDO_REMOVED_ITEM_CAP` 只管 `Removed`，批移是同型的第二个驻留口子。③ 移动本身在 UI 每帧要读的写锁内多付 k 次 clone。单条路径的 `Moved` 一直只记下标，所以这也是「单条 ≡ 批量」的一个反例。附带：`move_items` 的委托判定在归一之前，`[a, a]` 与 `[a]` 在目标位越界时行为不同（前者钳位、后者 `Unchanged`） | **done（2026-12-06）**：`MovedMany` 只记 pristine 升序下标与目标位，撤销时把目标块里的活条目取出、走 `undo_reinsert_items` 归位；`move_items` 按值放回（不再 clone）；归一后不足两个下标才委托单条。**改前红、改后绿**：两条测试先在生产代码未动的树上全链跑过一遍（`--no-fail-fast`），分别红在「撤销后仍是刷新的 URL」（实得旧路径）与「重复下标的批量移动 vs 单条」（`Moved` 对 `Unchanged`）上，其余 916 条全绿 |

## 3. 扫过、判定「无需改动」的（避免下个 agent 重做同类调查）

- **`#[allow(...)]` 属性清单：无需改动**（2026-12-06，普查时全仓 36 处逐处看过；同日
  新增 1 处见末尾）：
  `clippy::too_many_arguments` 13（版式辅助函数的参数个数）、`dead_code` 6（全部带说明：
  `mi_stats_t` 的全布局镜像、只为给 watcher 保活的字段、完整刻度的模块级放开、测试里的
  对照类型）、`needless_range_loop` 4、`type_complexity` 3、`let_underscore_future` 2（丢弃
  JoinHandle 即脱离托管）、`manual_async_fn` 2（trait 契约要求 `Send` future，只有 RPITIT
  形态能表达）、`type_alias_bounds` 2，`manual_dangling_ptr`（已注明是误报）、
  `arc_with_non_send_sync`、`non_camel_case_types`（FFI 声明）、`unused_assignments`（选择
  网络的固有形态）各 1。没有一处压的是真问题。不加门禁：判断「这个 allow 是否合理」
  要逐处理解代码，写不成不需要 allowlist 的规则。**同日新增**：`clippy::large_enum_variant`
  1 处——`UndoAction` 的 `Removed` 变体四百六十多字节，此前被同样大的 `MovedMany` 掩着，
  后者改成只记下标（§2）后才露出来；不装箱的理由写在该枚举的文档里。
- **生产代码里的 `unsafe`：不加「必须写 SAFETY 注释」的规则**（2026-12-06）：生产面的
  unsafe 出现共 141 处——块/表达式 107、`unsafe fn` 声明 17、FFI 声明 8、objc2 属性 7、
  `unsafe impl` 2。九成以上是无前置条件的薄 FFI 包装（`GetLastError`、`AppendMenuW`、
  `RoInitialize` 这类；`src/tray/windows.rs` 33 处、`src/controllers/macos.rs` 17 处）；非
  平凡的几处（mimalloc 统计结构的堆上归零缓冲、WinRT 套间选择、`NSView` 指针解引用）
  附近的中文注释已写明缘由。强制逐处写 `// SAFETY:` 会得到上百行「无前置条件」——正是
  AGENTS.md 注释规范明令不写的 filler。改到某个 unsafe 块时照旧就地写缘由。
- **日期标注必须取自系统时钟**（2026-12-05）：前两轮把日期整体写超前 1~2 天
  （27 处，`c2de898` 按 `git blame` 追平）。写「某日实测」之前先跑 `date`（或看
  `git log -1 --format=%ad`），不要按对话轮次推算。未来日期由门禁 `no-future-dates`
  拦；只超前一天的（本次 20 处）机器分不出来，只能靠这条纪律。
- **派发入口的 SSOT 核查：无需改动**（2026-12-05）：生产代码里不带 `RUNTIME.`
  前缀的 spawn 共 24 处（`meliora-library` 扫描管线 20、`meliora-playback` 与
  `meliora-settings` 各 1、bin 2），按括号深度回溯逐处看过外层块——全部在
  `async fn` / `async move {…}` 体内，或只被这些函数调用的同步辅助函数里
  （`crates/meliora-library/src/scan/active_scan.rs` 的 `spawn_discover` 闭包、
  `crates/meliora-library/src/scan/watch.rs` 的 `spawn_probe`），即运行时之上的
  再派发：tokio 取当前句柄，与 `meliora_core::RUNTIME` 是同一个运行时（全仓只有
  一处 `Builder::new_multi_thread`，在 `crates/meliora-core/src/lib.rs`；另两处
  `new_current_thread` 都在 `#[cfg(test)]` 里）。UI 线程上没有运行时上下文，裸
  `tokio::spawn` 在 `RUNTIME.block_on` 之外直接 panic——同步侧只能经 `RUNTIME`，
  这条靠运行时性质自守，不值得为它写需要异步上下文分析的门禁。
- **`env::var*` 裸读核查：无需改动**（2026-12-05）：生产代码不经
  `meliora_core::env` 的读取共 7 处（构建脚本读 `CARGO_*` 不计）——3 处是重启
  交接变量的存在性判断（`src/main.rs` 一处、`src/ui/app.rs` 两处），1 处取
  `OsString` 路径（`crates/meliora-core/src/paths.rs` 的日志目录），3 处取字符串
  值（`src/logging.rs` 的 `filter_value`、`crates/meliora-core/src/devices/dummy.rs`
  的位格式、`crates/meliora-playback/src/thread/device_controller.rs` 的设备提供者
  名字）。布尔与数值语义的开关全部走 `meliora_core::env::{flag,num,num_opt}`；
  变量名与 §4 的双向一致由 `env-doc` 门禁守。
- **同字段名集合的 struct 组共 7 组，其中 5 组不是孪生**（2026-12-05，≥3 字段的
  268 个 struct 一次性普查；另 2 组已收敛，见 §2）：`PlaylistEntry` / `M3UEntry`
  （`crates/meliora-library/src/playlist.rs`，解析结果 vs 解析期的可空输入）、
  `Button` / `InteractiveButton`（`crates/meliora-ui-core/src/components/button.rs`，
  `Div` vs `Stateful<Div>` 的类型状态对）、`SpectrumTap` / `SpectrumTapConsumer`
  （`crates/meliora-playback/src/dsp/spectrum.rs`，环形缓冲的生产端与消费端）、
  `EqualizerSettings` 与它的 `Deserialize` 实现里的局部 `Raw`
  （`crates/meliora-settings/src/equalizer.rs`，先宽松反序列化再钳位）、`ScanRecord` /
  `ScanRecordForWrite`（`crates/meliora-library/src/scan/record.rs`，拥有 vs 借用的写出
  视图）——每组的差异恰好落在字段类型上，合并只会抹掉语义。判定只对这 268 个
  成立，新增 struct 不必手工比对（分组脚本一行可复算：按字段名集合分组）。
- **带 feature 门控字段的结构体全仓只有三个**（2026-12-05，门禁 `cfg-field-guard`
  的一次性普查）：`RefreshContext`（已 `#[non_exhaustive]`）、`QueueItemData`、
  `PlaybackThread`。后两个**全部字段私有**，外部在任何 feature 组合下都写不出
  literal，不必加——判定已固化进规则，不要手工重扫；新增同形 `pub struct` 时规则
  直接报。
- **手工毒化恢复只住一处**（2026-12-05）：`crates/meliora-core/src/sync.rs` 里
  `*_recovered` 助手本体（`lock().unwrap_or_else(|e| e.into_inner())` 形态各一处），
  别处零同形写法。门禁 `no-lock-unwrap` 只拦裸 `unwrap`（致命形态）——带参恢复也拦
  就得按文件豁免助手本体，那违反「规则不得需要 allowlist」。
- **`clippy --workspace --tests -- -D warnings` 与不带 `--tests` 的两面全绿**
  （2026-12-05，`22fc835` 之后）：此前测试面恒有一条 unused import 噪声、只能不带
  `-D warnings` 跑再人工排除。此后 clippy 一律带 `-D warnings` 跑，出现任何告警都是
  新引入的。
- **模块文档基线（2026-12-04）**：非测试 Rust 文件 250 个中 **179 个无 `//!` 模块文档**，
  最大的 6 个（`src/ui/queue.rs` 2172 / `crates/meliora-playback/src/thread.rs` 2063 /
  `thread/audio_engine.rs` 1815 / `crates/meliora-ui-core/src/components/palette/finder.rs` 1659 /
  `src/ui/lyrics.rs` 1420 / `components/input.rs` 1401）已补上「所有权 + 不变量 + 交叉引用」头，
  **均不重复文件内已有的 WHAT 说明**，只写看不见的契约（拖拽指纹、五站点次序、几何量化）。
  剩余 173 个多为小文件与叶子模块，逐批补；不要一次性全仓补（churn 大于收益）。

- **panicking 调用审计（2026-12-04）**：非 vendor 的 Rust 生产+测试代码共 529 处 `.unwrap()`、
  72 处 `.expect(`。约九成落在 `*tests.rs` / `testing.rs` / `test_support.rs`（测试夹具，
  panic 即失败，正确写法）。生产侧残余全部属于两类，**无「用户可触发的裸 unwrap」可修项**：
  (1) 内部不变量断言——`crates/meliora-ui-core/src/caching.rs` 的 `hit` / `admit` / `load`
  （缓存条目与 `usage_list` 失步即 panic，零容量在 `load` 入口早退）、`src/ui/app.rs` 的
  `run`（池任务 join 失败）；
  (2) 启动无法继续的硬失败——同在 `run`：字体、四处预加载（app data / 播放会话 / 设置 /
  主题选项）、toast 层；`find_fonts` 失败意味着内嵌字体没进包（打包 bug，不是运行时状态）。
  **Linux-only MPRIS**（`src/controllers/mpris.rs` 的 `broadcast_metadata`、`repeat_state_changed`、
  `playback_state_changed`、`new_file`）的 11 处 `unwrap` 在 zbus
  属性 getter 里，`Result` 无处可传（接口签名是 `-> T`），且本机不编译该目标——改动收益
  低于不可验证的风险，维持现状。

- **扫描写入路径复审（2026-12-04，delegate 只读审计）**：已修见 §2（`32115d7`/`5855076`）。
  **核实过的安全面**：写侧 `location`/`folder` 全部来自同一条 `canonicalize_or_keep` 链，
  查找侧用同一份字符串绑定；`fs_case::paths_equal` 只用于 `album_path` 认领比较（Windows
  大小写语义的刻意选择，有磁盘兜底）；`targeted.rs` 的「失联盘根非 verbatim 前缀查询恒不
  匹配」是注释已定案的已知局限（只延迟清理孤儿行，不会重复入库）；清理分页用 `id > last_id`
  不会因删除跳页，chunk 提交失败不写记录、下次重试；`sqlx` 的 `SqliteConnectOptions` 默认
  `PRAGMA foreign_keys = ON`，`ON DELETE CASCADE` 与 `UPDATE OR IGNORE` 组合不留悬空
  `track_id`；`album_path` 触发器与查询口径都用 `IFNULL(disc_number,-1)`；全仓无任何写
  `artist.bio`/`image` 的代码，`sweep_orphan_artists` 删行幂等；`in_removed_directory` 的
  前缀比较没分隔符边界但方向安全（只会少删）；`missing_paths` 的 `names.contains` 大小写
  敏感但随后 `is_missing` 用 `try_exists` 兜底；`track_number`/`disc_number` 走 `i32::try_from`
  超界落 NULL 不流绕；取消路径的记录合并发生在 `tx.commit()` 返回 `Ok` 之后，不会留下
  「记录已写、数据未提交」的窗口。
- **平台胶水复审（SMTC / MPRIS / 托盘壳，2026-12-04，delegate 只读审计）**：已修
  `T1` 最小化被当可见（`window_visible` 补 `!IsIconic`）、`W1` 缩略图流被 shell 读着就截断
  （改双槽乒乓）、`W4` 声道号 `u64 as u32` 截断（`try_from` 跳过）、`T4` 陈旧句柄（`IsWindow`
  守卫）、`T5` 键盘开菜单（`WM_CONTEXTMENU`）、`M1` 写锁跨 await（两处补 `drop`，与同文件其余
  七个 handler 同形）、`M4` `supported_uri_schemes` 报 `file/http/https` 但 `open_uri` 空实现
  （改报空表 + `NotSupported`）、`M5` `set_rate` 回 OK 而速率恒 1.0（改 `NotSupported`）、
  `M6` 音量只钳上界（`clamp(0.0, 1.0)`）。
  **判定不动**：`W2` SMTC 能力位每次开机设一次就永不更新——要真修得先让 controller 拿到
  「队列有无邻项」，那是扩接口不是修 bug（`can_go_next` 在 MPRIS 侧同样恒等于 `can_control`）；
  `M2` 因此也不广播 `CanGo*`（广播一个恒定量是噪声）；`M3` `position_diff != 1` 猜跳转——
  主线程卡 >1s 会发一条假 `Seeked`，但它携带的是**真实位置**，而改成「标志位只在 MPRIS 发起的
  seek 置位」会把应用内拖进度条的跳转漏报，得不偿失；`T2` 双击托盘在同一 tick 内两次 toggle
  读到变化前状态而相消——后果是「双击不变」，属可接受行为，加权威布尔反而会与任务栏外部
  变化失步；`T3` `SetForegroundWindow` 打在 message-only 窗口上必然失败（菜单「点外面不消失」
  风险）——需**手工验证**才知是否现实存在，未验证前不改。
- **pub 项文档覆盖 36%（1599 项里 578 项有 `///`），这不是缺口**：契约密集区
  恰好最高（meliora-playback 55.2%、meliora-core 45.8%），UI 访问器/组件构造
  最低（meliora-ui-core 28.4%、bin 30.4%）——正好符合本仓注释约定「`///` 只放
  契约、不变量、实测数字，不解释 WHAT（命名已说明）」。**不要为本数字发起
  「补齐文档」战役**：它会把 1000+ 行「返回 X」写进代码，直接违反同一条约定。
- **单表达式转发扫出 34 处，全部是惯例而非浅模块**：`checkbox()`/`modal()`/
  `resizable()`/`header()`/`window_chrome()` 是 gpui 组件构造函数（设计系统统一
  形态），`paths::migrate_legacy_*` 是两个入口落同一参数化实现的 SSOT，
  `dummy::get_*` 是测试旋钮的 env 解析，其余是静态量存取器。**不要再为
  「消除转发层」扫这一族**——`pub fn x() -> X::new(..)` 是可读性投资，不是熵。
- **会话恢复的游标越界（曾疑为缺陷，已实证不是）**：`QueueManager::new`
  用 `session_queue_position.filter(|p| *p < queue_len)` 再 `+1` 作 `queue_next`，
  因此配置里残留的越界 `queue_position` 在构造期就被丢掉，不会把光标卡在
  `cursor_index == None`（表现为「按下一首毫无反应」）。新增恢复路径时保持
  「在 `new` 里过滤而不是在消费侧判空」这一形态。
- **EQ 参数边界钳位（不是每个调用点的职责）**：`Biquad::new` 内对
  `sample_rate/frequency/q/gain` 四个输入全部 `clamp_finite`/`clamp_frequency`
  后才是公式域，所以界外/NaN 设置不可能传到系数计算（也就不会触发
  `3f66067` 新增的单位圆断言）。不要再为“导入的 EQ 设置可能越界”加一层箔位——
  那会变成两处 SSOT。
- **`#[ignore]` 清点（31 处，无死口）**：除 `kugou/live_tests.rs` 的四个联机/扫码
  测试外，全部是计时/成本/规模基准（`bench_`/`report_`/`scale_probe`），
  跑法与裁决口径写在各自 `///` 里。唯一一类“被遗忘的 oracle”已在
  `c2793ff` 修掉（`verify_edge_cases` 原本只被 ignore 基准调用）。
- **会话级 UI 静态量扫过（2026-12 实测）**：`src/ui/settings.rs` 的
  `SETTINGS_ACTIVE_SECTION_INDEX`（`[frame] section=` 探针字段）、
  `src/ui/app.rs` 的 `IMMERSIVE_WAS_MAXIMIZED`（全屏进入前的最大化快照）、
  `src/ui/desktop_lyrics.rs` 的 `LAST_KNOWN_POS` 等全是会话级、不持久化，
  不进 `Models` 是对的（判据见 §7「状态所有权地图」第 4 条）。
- **两对 prune 计数器不是重复实现**：`media/http_source.rs`（封面缓存）与
  `media/audio_cache.rs`（音频缓存）各持一对 `CACHE_WRITES_SINCE_PRUNE` /
  `CACHE_PRUNE_RUNNING`，共用 `media.rs` 的 `record_write_and_prune`——计数器
  必须分（不同目录、不同清扫函数），共享的只是节流算法。
- **`.zcode/` 是会话编排器的草稿目录**（审计快照/脚本/mjs 产物，已被
  `.gitignore:39` 覆盖且零跟踪）。扫仓库时排除，不要当成死代码清理。
- **bug 密度 × 测试密度（2026-12 统计，不要再按“找无测试文件”重跑）**：把全部
  337 个 `fix:` 提交按文件聚合后，member 里**没有任何文件的 fix 次数 ≥ 2 且无测试**
  （最高的 `crates/meliora-playback/src/dsp/equalizer.rs` 1 次 / 35 测试）。
  修复密集区全在 bin 的平台与视图层：`src/main.rs` 30 次 / 6 测试、
  `src/tray/windows.rs` 8/2、`src/controllers/windows.rs` 7/0、
  `src/controllers/mpris.rs` 5/0、`src/tray/macos.rs` 4/0——这些是 WinRT/MPRIS/
  托盘壳的事件回调，**单测拿不到媒体会话或窗口**，属结构性测不到（改这里靠
  CI 三平台 + 真机）；`src/main.rs` 里唯二可测的纯决策点（`HardCapValve`、
  `watchdog_should_collect`）已各自有测试。
- **危险 unwrap 扫过（`parse/find/get/first/last/next/pop/remove/seek().unwrap()`，
  2026-12-05 复算 12 处）**：10 处在 `#[test]` 里；生产面两处都不会 panic——
  `src/ui/library.rs` 的 `render_library_view` 里嵌套的
  `get(key).unwrap_or_else(|| get("albums").unwrap())`
  **不可能 panic**：`Models.split_widths` 由 `storage_data::SPLIT_FRACTION_KEYS`
  （五个键）构造，`LibraryView::split_key()` 的取值域与它相同且 albums 在列；
  `crates/meliora-core/src/kugou/import.rs` 的 `dedupe` 里 `flags.next().unwrap()` 不会
  落空：`flags` 与被过滤的向量等长，闭包恰好被调用那么多次。另有三处启动期不变量用的是
  `.expect`（`crates/meliora-core/src/media/lookup_table.rs` 的 `providers()` 里
  `PROVIDERS.get().expect("media providers not registered")`、`crates/meliora-ui-core/src/keymap.rs`
  的 `parse_default_keybinds` 与 `src/ui/command_palette.rs` 的 `load_builtin_commands` 对
  `include_str!` 内嵌 JSON 的解析）——都是“一旦坏了就不应该继续跑”的 fail-fast。
- **`println!`/`eprintln!` 129/14 处**：绝大多数在 `#[cfg(test)]` 与 `build.rs`
  的一次性输出里；不做门禁（分类成本 > 收益）。生产侧 4 处全在启动/CLI 路径
  （`src/main.rs` 的 `show_fatal_error`、`src/ui/app.rs` 的 `parse_args_and_prepare` 三处），合法。
- **`Box::leak` 4 处**：`src/ui/command_palette.rs` 的 `load_builtin_commands` 里两处是
  `build_action` 要求的 `&'static str`——该函数每进程只调用一次（`CommandPalette::new`），
  约 30 条内建命令 × 2 个字符串，一次性有界；另两处是
  `crates/meliora-core/src/online_sources/stream_registry.rs` 的
  `spawn_persist_failure_rolls_back_for_retry` 与 `persist_serialized_writes_deduped_json_bytes`
  （`#[test]` fixture）。均非泄漏债。
- **`src/ui/settings/stats.rs` 的 `fmt_duration` 是第三份时长格式化**：输出形态与
  `meliora_core::duration` 不同（`1.5 h` / `12 min`，走 `tr!`），只共享 h/m/s
  拆分算术；合并会把两种产品口径塞进一个函数，故保留。
- **设置字段全部有消费点**（2026-12-04）：`crates/meliora-settings/src/**` 的
  51 个 `pub` 字段逐个数到消费处，零死设置。验证面教训：只看 `src/` 会
  把 `SettingsGlobal.initial_corrupt_path` 误判成死字段——它的唯一读者是
  `crates/meliora-ui-core/src/models.rs` 的 `build_models`（转成 `SettingsHealth` 供设置页
  展示），**拆卸后的 member 消费点不在 `src/` 下**。以后做「有没有人用」
  类扫描，面必须是 `src/ + crates/`，否则假阳性。
- **时间轴文本已收敛到唯一实现**（2026-12-04）：`meliora_core::duration::format`
  是 mm:ss / h:mm:ss 的权威来源。沉浸页 6 处（`src/ui/immersive.rs` 底标与
  `CachedTimeText` 闭包）与滑块悬停气泡（`crates/meliora-ui-core/src/components/slider.rs`
  的 `time_preview`）此前各自内联 `{}:{:02}` / hours 分支，现已全部改为调用它
  ——**顺带修了沉浸页的 >1h 显示**（原本 3600s 显示 "60:00"，现在 "1:00:00"）。
  `src/ui/immersive.rs` 里还有三处 `{}:{:02}`，都在
  `stage_labels_and_spectrum_buffer_paired_allocation_bench` 的**旧形状基线**里，
  故意保留——不要当重复实现清掉（新形状那两处已改成调用权威实现，分配计数
  断言仍为 0 的对照结果不变）。
- **「孤儿 pub」清单里有一半是真接口**：`ClearOutcome`、`EdgeScrollConfig`、
  `DragDropState`、`KnobPrepaint`、`ImageReady` 分别出现在 `pub fn` 返回类型
  与 `pub` 结构体字段里，bin 经字段路径消费（`manager.state.is_dragging`），
  类型名不出现在调用点——**只 grep 名字会把它们误判成死代码**，降级还会撞
  E0446 / private-in-public。已收窄的 27 项见 `f46ca89` 提交说明。
- **`queries/` 零孤儿（共享是合法的）**（2026-12-05 复算并更正，内联 SQL 迁入后再次复算）：`include_str!` 对 `queries/` 的引用共 217 处，指向 165 个文件，与磁盘上的 165 个文件一一对上，零孤儿——自 `sql-schema` 起由门禁钉住。**41 个文件被多处引用**（最多的是 `queries/playlist/add_track.sql` 6 处、`queries/playlist/lookup_track_by_location.sql` 4 处、`queries/library/find_tracks_title_asc.sql` 等 4 个排序查询与 `find_tracks_by_ids.sql` 各 3 处）：首版写的「零共享、每条文件恰好一个消费者」不成立，多个调用点共用一条语句正是「文件即查询」的用意，不设门禁。生产代码里内联的 `SELECT/INSERT/UPDATE`
  按归一化（小写 + 折叠空白）分组后跨文件重复只出现在 `#[cfg(test)]` 造数路径，不要为“SQL 重复”立项。**规则边界**：`sql-schema` 只看 `queries/` 目录——所以生产代码里的 SQL 一律住进 `queries/`（2026-12-05 起应用路径上的内联 SQL 为零，见 §2；`meliora_library::testing` 这个 doc-hidden 夹具模块里的 7 条造数语句不算）；再写一条内联语句等于把它移出检查面——规则 `no-inline-sql` 当场报出位置。
- **翻译占位符与空值跨语言比对：零真缺陷**（2026-12-05，九门语言逐词条、复数词条逐形态）：`{{var}}` 占位符集合与 en 不一致 0 处、类型错位（en 是单形态而译文是复数，或反之）0 处、缺 `other` 的复数词条 0 处（`tr_load!` 对此在编译期 panic，本就不静默）。空串共 117 条——113 个单形态 + 4 个全空复数——都是生成器写的「未翻译」占位，宏在编译期丢弃、运行时回落英文。**唯一会出错的形态是「部分空的复数词条」**（如 `one: ""` 配非空 `other`）：运行时复数分支不查空、不回落，该计数档渲染成空标签；当前零例，由门禁 `i18n-plurals` 锁死。译文多出 en 没有的形态是合法的（cs / sk 的 `few`），译文少写某个占位符不必然是缺陷（可能是刻意的）——两者都不设门禁。**审计脚本陷阱**：复数词条的值是嵌套对象，按「词条 → 文本」一层扁平化会只比到最后一个形态，首版脚本因此报了 4 条假阳性。
- **642 个测试函数里无 assertion 的只有 2 处**：都是 `..._does_not_panic` 的概念型测试（“不 panic
  即通过”就是被测契约），保留。扫这类缺口时务必排除 `crates/*/tests/` 集成目录与 `#[ignore]` 基准。
- **ui-core → playback 的耦合已量过，不拆**：ui-core 只有 6 个文件引用 playback，且都只要队列/播放镜像的
  **读取**；把 `queue.rs` 的纯数据类型下沉 core 的前提是拆掉 queue_metadata 旁表（元数据宿主已定为
  ui-core），拆完会出现两处都能构造队列类型 → 违反 SSOT。AGENTS 已记的「不为拆而推翻旁表架构」维持。
- **两份图片缓存清扫保留两份、语义已统一**：HTTP 封面（`crates/meliora-core/src/media/http_source.rs`）
  与音频缓存（`crates/meliora-core/src/media/audio_cache.rs`）各有自己的 `sweep()`（同为 1 分钟 tick 驱动），
  跨 tick 的删除判定已抽成 `is_stale` 一份；`min_age` 是保存时长宽限、`ttl` 从 `COVER_CACHE_TTL`/
  `AUDIO_CACHE_TTL` 起算。两份 `sweep` 保留的理由是缓存目录与键空间不同而不是逻辑不同。
- **`scan/artist_match.rs` 的 bench `println!` 随 `pub mod` 进 release**：
  仅 `#[ignore]` 探针使用，输出 3 行；改成 `#[cfg(test)]` 需要连带调整
  `pub mod` 的可见面，收益仅几 KB，暂不动。
- **`unsafe` 122 处 / `// SAFETY` 9 条**：不做批量补注释——那是百余处纯噪声
  churn（多数是 Win32 FFI 的一行包装，契约在 `tray/*` 与 `desktop_lyrics` 的
  模块文档里）。**不设门禁**，理由记录在此，避免下一轮重复提议。
- **行级冗余**：34 轮审计已吃干净（AGENTS.md 明示「本仓无行级冗余」），不再做
  全库克隆检测。本轮只处理了「同一语义跨层两份实现」这一类（时长格式化、
  缓存清理单飞闸）；同族内的结构性相似（`kugou_playlists↔kugou_ranks`）不动。
- **`todo!`/`unimplemented!` 生产零处**：`no-placeholders` 规则已锁死，无需再查。
- **`design.rs` 的 `SPACE_MD`/`SPACE_XL`/`SPACE_2XL` 零引用**：它们不是死代码而是
  间距梯（2/4/8/12/16/24/32，逐级有文档），删掉三档会在梯子上留洞、把
  `px(12.0)` 字面量请回来。**设计 token 的完整梯子先于调用方存在**，不进死码清单。
- **「test-only `pub fn`」两条已是 `#[cfg(test)]`**：`crates/meliora-library/src/scan/fs_case.rs` 的 `folded_starts_with`
  （字符级基准，bench/等价测试的对照）与 `crates/meliora-playback/src/dsp/equalizer.rs` 的
  `config_response_db`——按名字 grep 会误报为「生产里的测试专用 API」，实际不参与
  release 构建。
- **审计方法陷阱**：`crates/meliora-library/src/scan/discover.rs` 开头的 `#[cfg(test)] mod helpers;`（模块级门控），
  按「`#[cfg(test)]` 行范围」切测试区间的脚本看不到它，会把
  `discover/helpers.rs` 的 6 个 `.unwrap()` 误算成生产危险构造。**模块级门控必须
  先扫 `mod` 声明行**（本仓 `fs_case`、`discover`、`artist_match` 均有此形）。
- **门禁脚本自己的「测试区」判定修过两处（2026-12-05，`_cfg_implies_test` /
  `_test_gated_item_end`）**：① `#[cfg(test)]` 后面不是 `mod` 的条目（测试专用
  `fn` / `use` / `#[global_allocator]`）会向前扫到下一个 `mod` 行，把中间的生产
  代码整段当测试吞掉——20 个文件共 4,768 行（`audio_engine.rs` 1,339、
  `main.rs` 1,200、`equalizer.rs` 580）此前对「剥离测试块」类规则不可见；补上
  之后门禁仍全绿，洞里没有藏着违例。② 模块级测试文件（`#[cfg(test)] mod x;`
  声明的子模块）此前只靠文件名认，本次补上按声明识别；它的首版沿用「条件里含
  `test`」的旧正则，会把 `#[cfg(not(test))] pub mod` 也当成测试声明、让
  `mimalloc_stats.rs` 这类生产文件被豁免——提交前打印识别结果时抓到，改成 cfg
  条件三值求值（`test` 关掉时必为假才算测试门控）。写临时审计脚本时直接复用
  这两个函数，不要再手写切分区间的正则。
- **`crates/meliora-playback/src/queue.rs` 里的 `usize::from(cfg!(feature = "online_sources"))` 是值门控**，
  `--no-default-features` 时存活为 0，保证 `serialize_struct` 的字段计数与
  `serialize_field` 调用次数在两种 cfg 下都对齐。单进程测试覆盖不了这种组合
  （cfg 是编译期的），CI 的 `cargo check (default)` 面是唯一防线——**不要把它
  改写成 `#[cfg]` 分支删减字段**，那会真的制造两套结构。
- **另两处视图内方法重复（`schedule_follow_frame` lyrics:1057↔queue:1794，0.88；
  `toggle_row` about:90↔interface:107，0.85）**：与 `finish_drag_move` 同形——
  抽公共函数需要 `&mut Context<Self>` 泛型加回调 fn 指针，签名比两份 10-19 行更难读；
  它们是「同一种交互在两个兄弟视图上」而非同一职责的分叉，Deletion Test 同样判定
  保留。边界：若将来第三份出现，说明它是个真组件，那时再抽（拖动推送合并正是
  出现第三份后按这条边界抽成了 `components/drag_push_gate.rs`）。
- **同名函数家族扫过一次（2026-12-05，克隆检测的补充镜头——抓的是「已经互相漂移的
  兄弟实现」，拖动推送合并那三份就不是逐字相同的）**：同名 `fn` 出现在 ≥3 个文件
  的共 122 组，去掉 trait 实现（设备/媒体 provider 的 `play`/`pause`/`open`…、
  `HasLikedState` 的 `is_liked`/`set_liked`、表格的 `get_table_key`）、平台壳
  （controllers ×3、tray ×2）、链式构造器（`style`/`id`/`label`）与转发链
  （interface → thread → queue_manager 的 `jump`/`move_items`/`undo`…）后没有第三份
  手写实现。看过的几组都不立项：`compute_follow_target`（三个视图各自的落点几何，
  动画器共用 `scroll_follow::SmoothScrollFollow`）；`toggle_like`（`kugou_playlists`
  与 `kugou_ranks` 两份，差异是有意的——前者多一个 `unliked` 集合，服务「我喜欢的」
  歌单的乐观取消；结果监视器已共用 `kugou_view_common::spawn_like_watcher`）；
  `create_test_dir`（四个测试模块各一行、只差前缀）。
- **`panic!` 6 处全是 fail-fast 意图**：`crates/meliora-core/src/media/lookup_table.rs` 的
  `register_providers`（重复注册）、`src/ui/playback_bridge.rs` 的 `start_broadcast`（双启）、
  `src/ui/library.rs` 的 `make_view`（穷尽臂）、`src/ui/command_palette.rs` 的
  `load_builtin_commands`（未知 action；`assets/commands.json` 是 `include_str!`
  编译期资产，不是外部输入——改名或拼错当场炸比静默缺命令好）。
  **不改、也不加 lint**。
- **`mpris.rs` 的 11 处 `unwrap`**（D-Bus 属性读取）确实会在错误时打死 MPRIS 任务，
  但那是 Linux-only 路径且本机无法验证；处理它需要先在 CI 跑一个 MPRIS 冒烟，
  已超出本轮可验证范围。`app.rs` 的 8 处均在启动路径，失败即无可运行 UI，fail-fast 合理。
- **重试机制不合并（4 处各自形态）**：`src/tray/windows.rs` 的 `reregister_delay`（托盘
  图标丢失后的重注册，指数退避 `REREGISTER_FIRST_DELAY * 2^attempts` 上钳 10s，自带
  梯形测试）、`src/ui/immersive.rs` 的 `BACKDROP_RETRY`（背景换图，固定 500ms 退避
  3 次）、`src/ui/settings/kugou.rs` 的 `PROFILE_FETCH_RETRY_CAP` / `PROFILE_FETCH_RETRY_DELAY`
  （资料拉取，固定 10s 上钳 3 次）。退避形状、阈值与
  执行器（同步 / `background_executor` / tokio）都不同，通用化需引入 trait +
  执行器注入，而每处正文只有 10 行左右——Deletion Test 判定放弃。
- **凭据泄漏渠道已堵在源头**：`KugouError::Http` 的 `From<zed_reqwest::Error>` 走
  `error.without_url()`（`crates/meliora-core/src/kugou/client.rs` 的 `KugouError::from`）——
  reqwest 的 Display 默认会把带 token 的完整 query 写进日志；同样是
  `crates/meliora-core/src/media/http_source.rs` 的 `connect` 与 `send_range_request` 里的
  四个错误点。**新增任何把网络错误写日志/toast 的路径都靠 `without_url` 背书**；
  直接拼 `{url}` 的日志点另有 `meliora_core::media::redact_media_path`
  （`crates/meliora-core/src/media.rs`）兑底。默认过滤器是 `info`，
  非调试场景本来也不会写出 debug 行。
- **`track_key` 的 `kugou:{mix_song_id}` 字符串只有一个生产者**
  （`src/stats/mod.rs` 的 `song_info`；`mix_song_id == 0` 并进 `kugou:0` 是已接受口径，
  见该处注释），全库没有第二个 `starts_with("kugou:")` 式的散落解析——stats 库里的
  键是纯对比不解析。另一处同前缀的 `format!("kugou:{}", track.hash)`
  （`src/ui/controls/info_section.rs` 的 `OnlinePlayingTrack::identity`）是异步回调之间的
  内存比较键，值域是 hash、不落库，与 `track_key` 互不相认。（首版把生产者写成了
  `crates/meliora-core/src/online_sources/mod.rs`，2026-12-05 更正。）
- **`StorageData` 持久化字段集已被逐字段查杀**：`src/ui/storage.rs` 的测试
  `save_and_load_roundtrip_preserves_valid_data` 逐个字段断言（含 table_settings /
  split_fractions / window_information），加上整个结构走 derive，新增字段不可能
  只改一半。**不要用“自动 round-trip”去替换它**（现在的形态在字段遗漏时报错更早）。
- **性能轴本轮零发现（不立项）**：扫了全库 `contains(&…)/iter().any()` 类线性查找
  102 处，热路径（render / 列表行构建）上未发现 O(n²)；命中集中在 `on_action`
  处理器与 HashSet 查词，规模均有界。按 AGENTS 「无 profiling 数据不优化」，不动作。
- **`#[allow(dead_code)]` 全库 33 处，无一隐藏可删代码**：其中 28 处是 sanctioned
  形态 `#[cfg_attr(test, allow(dead_code))]` / `cfg_attr(not(feature…))`（测试构建
  或关 feature 时调用链被编译掉，见 `crates/meliora-ui-core/src/components/managed_image.rs`
  的探针函数 `tile_drop_stats` / `funnel_pending_detail` / `set_memory_pressure`），
  两处是「只靠 Drop 存活」的 watcher 持有者（`crates/meliora-settings/src/lib.rs` 的
  `SettingsGlobal.watcher`、`crates/meliora-ui-core/src/theme.rs` 的 `ThemeWatcher`），
  **这两处删了就会静默断掉 settings/主题热重载**，注释已写明。
  **新代码需要豁免时用 `cfg_attr` 带条件形态并写一句理由，不要裸 `#[allow]`**。
- **`crates/meliora-ui-core/src/design.rs` 的模块级 `#![allow(dead_code)]` 是刻意的**：设计令牌（间距/图标/
  字号梯）按定义先于调用方存在，模块文档已声明它存在的目的就是阻止 UI 里
  撒 `px(12.0)` 字面量。因此**死码扫描在本模块天然静音**——`SPACE_MD/XL/2XL`
  零引用不等于可删（同上文 §2 的令牌梯条目，两处口径一致）。

`#[allow(clippy::*)]` 本仓（vendor 之外）共 25 处，已逐一过目：builder 式长参数（`too_many_arguments`）、多列元组返回（`type_complexity`）、按声道下标循环（`needless_range_loop`）属结构性必要；`let_underscore_future` 两处（`crates/meliora-ui-core/src/components/table.rs` 与 `src/ui/library/playlist_view.rs` 各自的 `schedule_row_prefetch`）是刻意「丢弃 `JoinHandle` 即脱离托管」，已有注释；曾经那处 `borrowed_box`（`crates/meliora-core/src/media/lookup_table.rs`）**已随参数改 `&dyn MediaProvider` 一并删除**（2026-12-04 复核：该文件再无此 allow，不要再当待办）。生产代码 `todo!`/`unimplemented!` 零处。

### 持久化与锁：核实过的容错面（勿重复审计）

- **`settings.json` 载入是按段容错的**：`settings_from_value`（`crates/meliora-settings/src/lib.rs`）逐段 `section_or_default`，只有 `scanning` 段解析失败仍按整体 `Corrupt`
  （保住「扫描器暂停等用户处理」契约）；载入后统一 `Settings::sanitize()` 钳位
  ReplayGain 前置增益（±6dB）与 EQ 参数。异常值有测试：`create_settings_clamps_out_of_range_replaygain_preamp`（100/-100 → 6/-6）
  与 `create_settings_keeps_in_range_replaygain_preamp`（区间内原值）。
- **`app_data.json` 不落热路径**：只在 5 分钟周期任务与退出路径写（`src/ui/app.rs` 的 `run` 里安排），
  列宽拖拽/音量拖动都不回写——不需要防抖层，也不存在每帧 fsync。
- **生产代码零 `.lock().unwrap()` / `.read().unwrap()`**：bin 侧仅 `src/stats/mod.rs`
  测试模块里的 `INFIGHT_LOCK`（串行化在途计数测试）用 unwrap；六 member 统一
  `lock_recovered`（毒化不致命化）。新增锁用点继续走 `lock_recovered`，不要引入 unwrap 形态。
- **AGENTS.md 数值断言语义抽查 12/12 与代码一致**（2026-12-04）：`RECLAIM_DELAY` 5s /
  `RECLAIM_DELAY_LARGE` 1s、`BACKDROP_CACHE_CAP` 2 / `RENDER_CACHE_MAX` 16、
  `BACKDROP_QUEUE_HEADROOM` 2、`BACKDROP_RETRY` 500ms、`BACKDROP_FADE` 400ms、
  `ACCENT_THUMB_PX` 256、`KUGOU_SIZE_LADDER` = ["2048","1280","480"]、
  `SESSION_PERSIST_DEBOUNCE` 500ms、软/硬上限 420/500MB、`HARD_CAP_CONSECUTIVE_SAMPLES` 2、
  `SAMPLE_INTERVAL` 30s、`BACKDROP_PIPELINE_GATE` 1 名额。改这些常量时同步改 AGENTS 对应句。
- **库内路径恒为 UTF-8**（2026-12-05 核实）：扫描器在 `discover/directory.rs` 用
  `Utf8PathBuf::from_path_buf` 收路径，转不了的非 UTF-8 名直接记 error 跳过——所以
  `db::get_track_by_path` 与 M3U 导入里的 `to_string_lossy()` 绑定是无损的；拿一个非
  UTF-8 路径去查库只会落空（库里不可能有），不会错配。这和 `reveal_path_for_file_manager`
  那处不同（那里的路径要交回操作系统，`95d9ecc` 已改走 `Path` 版）——**不要把这两处
  也「修」成别的写法**。

### 热路径与无界增长：核实过的两件事（勿重复审计）

- **渲染热路径零日志**（2026-12-04 全仓扫描 18 处可疑命中逐条回看）：`render`/`paint`
  里出现的 `error!`/`debug!` 全部在**错误分支或事件回调**（队列移除取消、拖放失效、
  导曲失败、`input.rs` 绘制失败），没有任何一条在每帧主路径上；唯一渲染期日志是
  `src/ui/app.rs` 里 `MainWindow::render` 的 `FIRST_FRAME.call_once(|| info!("[startup] first frame"))`。
  已知的「每帧潜在每帧日志」隐患已在 `crates/meliora-ui-core/src/components/knob.rs`
  用 `PAINT_FAILURE_LOGGED` 原子一次性门闩根治（`paint_stroked_path` 的注释保留理由）。
  `crates/meliora-core/src/devices/resample.rs` 的 `process_into` / `flush_into` 里三处 `error!` 在**解码线程**
  （`resample_and_route` → `process_decode_resample`），不是 cpal 回调，所以不违反实时路径
  零分配；真正的回调路径（`cpal.rs` 的混音/欠载计数）只用 `AtomicU64`，形态正确。
- **四处进程级集合缓存都有界**：`crates/meliora-library/src/scan/fs_case.rs` 的
  `CASE_CACHE`（键=目录，规模随目录数、几万曲目量级约 <1MB，会话内只增不减但无需驱逐）；
  `crates/meliora-core/src/media/http_source.rs` 的 `INFLIGHT_COVERS`（RAII 守卫
  `InflightCoverGuard` + `Arc::ptr_eq` 代际比对回收，连任务 abort 路径都盖住——同类新
  缓存应照抄这个形态）；`crates/meliora-core/src/online_sources/cover_art.rs` 的
  `VARIANT_MISSES`（会话级负缓存，键=曲目×档位，设计如此）；
  `src/ui/library/kugou_playlists.rs` 的 `CACHED_PLAYLISTS`（单槽 `Option`）。
- **member 公开面已无死代码**（2026-12-04 全仓引用计数扫描 `pub fn`/`pub const`）：  六个 member 里零引用的只剩 `crates/meliora-ui-core/src/design.rs` 的
  `SPACE_MD`/`SPACE_XL`/`SPACE_2XL` 三个间距令牌——它们是刻意保留的书面刻度
  （§2 已记录），不是漏掉的死代码。新增 `pub fn` 后若无人引用，编译器不报、也
  没有门禁拦，靠同类扫描顺手收窄。
- **注释里的仓库路径引用已扫过**（2026-12-04）：代码注释 17 处 + 文档 160 处，
  路径不存在的只有两类——**真漂移已修**（`src/test_support.rs` 基准模块注释里的
  `src/ui/caching.rs` → `crates/meliora-ui-core/src/caching.rs`；
  `crates/meliora-core/src/media/audio_cache.rs` 的 `kugou_cache_key` 注释里的 `src/kugou/client.rs` →
  `crates/meliora-core/src/kugou/client.rs`），其余的分别是**已删除文件的历史叙事**
  （`assets/tests/audio-fixtures`、AGENTS 里 netease 源摧除清单）、**部分文件名**
  （`migrations/20261020120000` 实际带后缀）、**上游源码路径**（`vendor/image-trim/src/io/image_reader_type.rs`、
  zed 那个 input.rs 的 URL）——这三类都是合法引用，不要当漂移改掉。
- **阻塞文件 IO 不在 async 帧上裸跑**（2026-12-04 扫描 62 处候选）：`std::fs` 在
  `async fn` 体内的命中逐条回看，**几乎全部在 `RUNTIME.spawn_blocking`（或
  `run_blocking_with_permit`）闭包里**，其余在 `#[test]` 体内。真正裸跑的只有
  `src/updater.rs` 的 `cleanup_stale_install_files` 里的 `std::fs::remove_file`（删自己刚替换掉的 exe 旧镜像，
  失败要重试 5 次×2s，微秒级且不在交互路径上）——已判定可接受，不为它抽包装。
  验证时注意：静态扫描看不见闭包边界，命中必须逐一回看，否则会把
  `crates/meliora-ui-core/src/components/managed_image.rs` 的 `retrieve_uncached` 里这类已在阻塞闭包内的读取误判成违规。
- **界面字面量全部都走 `tr!`**（2026-12-04）：全仓 342 处 CJK 字面量逐一看了
  判定规则（非注释、非日志宏、同行带 `Label::new`/`Text::new`/`Button::new`/
  `.text(`/`placeholder`/`SharedString::from`），界面侧命中 **0** 处——剩
  下的全是日志、断言消息、`test_support.rs` 的基准输出与 `tray/windows.rs`
  的字符串容量单测。新增界面文案照旧必须走 `tr!`（`i18n-keys` 反推不到
  一块裸字面量，这条靠人工）。
- **运行时锚点唯一**（2026-12-04 扫过，2026-12-05 按现行代码更正）：生产代码只有一个
  `Runtime`（`crates/meliora-core/src/lib.rs` 的 `RUNTIME`）；另有两只 `new_current_thread`
  均在 `#[ignore]` 基准里（`crates/meliora-library/src/scan/record.rs` 的
  `bench_checkpoint_serialization`、`crates/meliora-library/src/scan/decode_bench.rs` 的
  `report_scan_decode_hot_loops`）。裸 `std::thread` 三条，都是生命周期由媒体/设备
  对象拥有的专用线程：`crates/meliora-core/src/media/prefetch.rs` 的 `with_budget`
  （`media-prefetch`，随在线曲目 drop）、`crates/meliora-playback/src/thread.rs` 的 `start`
  （播放线程）、`crates/meliora-playback/src/thread/audio_engine.rs` 的 `prepare_next`
  （cpal 流线程）；另有一处 `std::thread::scope`
  （`crates/meliora-ui-core/src/components/backdrop_pipeline.rs` 的 `denoise_rgba_parallel`，
  作用域结束即 join）。新增下一条先回看它是不是真需要自己的线程栈。首版写的「四个裸
  `std::thread`」里有一只是 `media/pipeline.rs` 测试函数里的 `spawn`（台账条目首写时它
  就在 `#[cfg(test)]` 模块内），该条作废。
- **锁毒化策略全仓唯一**（2026-12-04 扫出；2026-12-05 补记第二种形态）：生产代码遇到 poison 一律
  **不 panic**，有两种处置形态。其一是 `*_recovered` 助手（按生产行正则计数，2026-12-05 为 175 处）——
  毒化了也取回数据继续用，可信度由各调用点自己的守卫（generation / epoch / 不可变快照）判定；
  其二是 20 处内联的「跳过」形态（`let Ok(guard) = X.lock() else {…}`、`if let Ok(..) = X.lock()`、
  `X.lock().ok()`：`crates/meliora-settings/src/lib.rs` 7 处，`crates/meliora-core/src/media/audio_cache.rs`、
  `crates/meliora-playback/src/thread/queue_manager.rs`、`src/logging.rs`、`src/main.rs`、
  `src/stats/mod.rs`、`src/ui/desktop_lyrics.rs` 各 2 处，`src/ui/app.rs` 1 处）——毒化了就放弃这次操作
  （跳过一次保存、按「不在场」处理）。release 是 panic=abort，持锁线程一 panic 进程就没了，两种形态的
  毒化分支在生产里都走不到，差别只在可展开 panic 的测试进程里可见。**不合并**：两种形态是两种意图
  （用数据 / 放弃操作），把「跳过」改写成「恢复」会悄悄改掉各处写明的失败处置，给「跳过」再包一层
  助手则只是转发。新增共享状态默认用 `lock_recovered`，要「毒化即放弃这次操作」时写内联的跳过形态，
  两种都不得 unwrap。裸 `.lock().unwrap()` 15 处**全在测试代码里**
  （`crates/meliora-playback/src/tests/*`、`crates/meliora-settings/src/lib.rs` 与 `src/stats/mod.rs`
  各自的 `mod tests`、`src/logging.rs` 的 `non_tty_stderr_still_writes_to_log_file`）；生产代码里是零，
  2026-12-05 起由门禁 `no-lock-unwrap` 锁死「生产面为零」（剥离 `#[cfg(test)]` 块之后判定）。
- **生产 `panic!`/`unreachable!` 二十处逐条看过**（2026-12-04）：绝大多数在同
  文件的 `#[cfg(test)]`。生产只剩四处且都是「启动期数据契约」（2026-12-05 复算；
  另有 `meliora-test-support` 的 `fixture` 里一只 `match` 兜底）：
  `crates/meliora-core/src/media/lookup_table.rs` 的 `register_providers`（provider 重复
  注册）、`src/ui/library.rs` 的 `make_view`（`Back` 等分支的编程错误）、
  `src/ui/command_palette.rs` 的 `load_builtin_commands`（内置命令面板的未知 action——
  已由门禁 `json-actions` 从前端锁住）、`src/ui/playback_bridge.rs` 的 `start_broadcast`
  （广播线程双启）。`crates/meliora-ui-core/src/components/managed_image.rs` 的
  `retrieve_uncached` 里三只 `unreachable!()` 是 `(key, provider)` 穷尽匹配里的
  「不该共存」分支，
  新增 key/provider 时必须回看。
- **三条高风险轴线已整轮扫过（2026-12-04，零新命中）**：①**静默失败**（`let _ =` / `.ok()?` / `Err(_) => {}` / `unwrap_or_default()` / fire-and-forget `spawn`）全部落进「已有日志」「良性清理/平台胶水」「文档化保守回退」三类；②**主线程阻塞**——生产代码只有一处 `RUNTIME.block_on`，即 `crates/meliora-ui-core/src/library_access.rs` 的 `blocking_query`（UI 线程直查 DB，自带 `UI_QUERY_SLOW_MICROS` 打点与 `[mem]` 镜像，属已测量并接受的欠账）；`storage.save` 的全部生产调用点（`src/ui/app.rs` 周期落盘/退出 flush）都在 `background_executor` 任务里；③**无界增长**——所有以用户数据为键的进程级集合都有逐出或单槽上限（`INFLIGHT_COVERS`/`PENDING_DOWNLOADS`/导航历史 cap 100/`AUDIO_CACHE` 双阈值）。新代码不得把这三条重新打开；真出现新增项时按上面各条的既有形态判定，不要重做整轮扫描。

### 模块依赖图（2026-12 实测，规则 13 的基线）

用 `crate::a::b` 引用图对每个 crate 做 SCC（强连通分量）扫描，节点 = `src` 下的
一/二级模块。实测（剥离 `#[cfg(test)]` 块、剔除测试文件之后；`python tools/check_architecture.py --graph` 一条命令复算，2026-12-05）：

| crate | 节点 | 边 | 生产环 |
|---|---|---|---|
| meliora-core | 43 | 36 | 0（修复前 1） |
| meliora-settings | 6 | 0 | 0 |
| meliora-library | 18 | 14 | 0（`testing` 节点豁免） |
| meliora-playback | 12 | 2 | 0 |
| meliora-ui-core | 51 | 40 | 0 |

- **数字以 `--graph` 为准**：首版（`40860dc`）登记的 core 39 边 / library 29 边，在
  同一提交上用规则自身逻辑复算不出（37 / 18，其余三行吻合），2026-12-05 已更正；
  此后的增减来自新增模块（`components::drag_push_gate`）与测试文件不再进图。
- **修掉的唯一真环**：`media::audio_cache ↔ media::http_source`。音频缓存要用
  进程级共用 HTTP client（原先住在 `http_source`），而 `http_source` 的整曲缓存
  回调又指向 `audio_cache`。client 与其访问器已提到 `crates/meliora-core/src/media.rs`
  （与 `record_write_and_prune` 同居——那里本来就是「两个缓存域共用一份实现」的
  先例）。
- **三类噪声，不要当环修**：① `#[cfg(test)] mod tests/bench` 里的反向引用
  （典型：`session_io` 的 bench 用 `kugou::client::KugouSession`）——扫描器已剥离；
  ② 测试助手模块 `testing`（`#[doc(hidden)] pub mod testing`）被各模块引用、自己也
  引用被测类型，它是测试域入口，节点豁免；③ 根 bin 的 `ui::app` 是组装根，
  `tray`/`updater`/各视图与它互指是星形装配，不是熵——规则只看 member。
- **重新测量法**：`python tools/check_architecture.py`（`module-cycles` 无输出即 0 环）。
  该规则只保证成员内部不成环；member 之间的方向已由 `layering` 规则管。

## 4. 运行时开关（env）

以前要回答「有哪些开关」得在四个 crate 里 grep `MELIORA_`——这张表是唯一权威列表，
新增/删除开关时同时改这里与实现点。

**布尔开关取值约定**：`0` / `false` / `off` 为关，其余非空值为开，空值等同于未设。
解析器本身只有一份：`crates/meliora-core/src/env.rs` 的 `flag()` / `num()` / `num_opt()`（默认值由调用方给，
数值 `0` 是合法值）。2026-12-04 当时只把 `MELIORA_LOG_LOCATION` 改成了这约定，
`main.rs` 的 `env_override` 与 dummy 设备仍是各自的口径（`MELIORA_FRAME_TRACE=false`
反向回落默认「开」）——已在本轮真的收敛。（`MELIORA_RESTART_HANDOFF` 是交接令牌不是开关，
按设计取「存在」语义。）

下表不写行号：「读取点」写文件与函数名，行号会随每次改动失效（历史条目里的行号已陈旧）。

| 开关 | 含义 | 默认 | 读取点 |
|---|---|---|---|
| `MELIORA_FRAME_TRACE` | `[frame]` 帧耗时探针 + 渲染归属计数（两者同开关） | 开 | `src/main.rs` 手探循环，`env::flag` |
| `MELIORA_MEMORY_HARD_CAP_MB` | 硬上限阀门阀值（MiB，测试用） | 500 | `src/main.rs` 手探循环，`env::num` |
| `MELIORA_MEMORY_HARD_CAP_MIN_UPTIME_SECS` | 阀门最小存活守卫（测试防启动循环） | 300 | `src/main.rs` 手探循环，`env::num` |
| `MELIORA_LOG` | 日志过滤器（优先于 `RUST_LOG`） | 内置默认过滤 | `src/logging.rs` 的 `filter_value()` |
| `MELIORA_LOG_LOCATION` | 每行日志附 `/file:line`（gpui 回调定位用） | 关 | `src/logging.rs` 的 `init`，`env::flag` |
| `MELIORA_LOG_DIR` | 日志目录覆盖 | `%LOCALAPPDATA%\meliora\data` | `crates/meliora-core/src/paths.rs` |
| `MELIORA_RESTART_HANDOFF` | 交接令牌：替换进程存在即等待旧实例释放互斥量 | 未设 | `src/main.rs`（常量）+ `src/ui/app.rs`、`meliora-playback` 消费 |
| `MELIORA_DEVICE_PROVIDER` | 音频设备提供者（`cpal` / `dummy`，未知值回落 `cpal` 并告警） | `cpal` | `crates/meliora-playback/src/thread/device_controller.rs`（名字直读 `env::var`，不是布尔/数值） |

**构建期（非运行时）**：`MELIORA_RELEASE_CHANNEL`（发布渠道，优先级见 AGENTS.md）、
`MELIORA_VERSION_STRING`（`env!` 进二进制，打包时注入）、`MELIORA_VERSION_ID`（版本标识，
根 `build.rs` 用 `option_env` 读，缺失则回落）。
**仅测试**：`MELIORA_THUMB_BENCH_DIR`（`#[ignore]` 的封面缓存基准夹具目录，
`crates/meliora-ui-core/src/assets/db.rs` 的 `bench_thumb_miss_costs`）；`MELIORA_DUMMY_*` 家族（dummy 设备提供者的
测试旋钮，`crates/meliora-core/src/devices/dummy.rs` 读、`crates/meliora-playback/src/tests/harness.rs`
设置；数值项走 `env::num`/`env::num_opt`、布尔项走 `env::flag`，与生产开关同一套解析）：`MELIORA_DUMMY_SAMPLE_RATE`、`MELIORA_DUMMY_BIT_FORMAT`、`MELIORA_DUMMY_CHANNELS`、
`MELIORA_DUMMY_BUFFER_SIZE`、`MELIORA_DUMMY_BOUNDED_FRAMES`、`MELIORA_DUMMY_DRAIN_FRAMES`、
`MELIORA_DUMMY_DIE_AFTER_FRAMES`、`MELIORA_DUMMY_PERSISTENT_FAULT`、`MELIORA_DUMMY_STRICT_FORMAT`。

## 5. 同名异值常量：扫过，零真缺陷

全库 `const NAME: T = VALUE;` 按名字分组（剔除长度 <8 与单文件内局部常量），
跨文件且取值不同的只剩两组，均属合法差异：

- `ROW_HEIGHT`：`src/ui/library/files_view/file_row.rs` = 32.0（文件树行）
  vs `crates/meliora-ui-core/src/components/table/table_item.rs` = 36.0（表格行）——
  两个不同组件的行高，不是同一语义。
- `TRACKS_PER_PAGE`：`src/ui/library/kugou_playlists.rs` = 100 vs `src/ui/library/kugou_ranks.rs` = 30——
  不同接口的分页大小（排行接口本来就限定 30）。

**不设门禁**：当前就两组且都是合法差异，加规则必带 allowlist，违反
「规则不得需要 allowlist」门槛。若将来某对同名常量真的漂移，重新跑上面的
分组脚本即可（两分钟）。

**反向（同值异名）2026-12-05 扫过一次**：按「语义后缀 + 类型 + 取值」给全库常量
分组（后缀取 DEBOUNCE/TIMEOUT/DELAY/INTERVAL/CAP/MAX/MIN/LIMIT/RETRY/PERIOD/
TTL/AGE/WINDOW/CHUNK/SIZE/THRESHOLD/HEADROOM），不同名字同组的有 10 组。其中 9 组
是不同概念的巧合取值，不动：音频缓存与图片缓存的最大年龄（各 30 天）、会话持久化
与设置落盘的防抖（各 500ms）、四对互不相关的超时（15s/30s/5s）、两对 30s 轮询、
两对容量（16/200）、两对 TTL（30 分钟）。唯一真重复是 33ms 的拖动推送间隔，已收敛为
`DRAG_PUSH_INTERVAL`（§2）。**不要把这 9 组「统一成一个常量」**——取值相同不代表
概念相同。

## 6. 不变量台账（哪些「注释里的承诺」已经能被机器证伪）

只收录**已落地为断言**的不变量；每条附反例形态，因为「写成一句话」不等于「能被证伪」。

| 不变量 | 位置 | 反例形态（它到底拦什么） |
|---|---|---|
| 任意布局对的混音矩阵每输出行 `Σ\|w\| <= 1`（满幅不削顶），且 `taps` 与 `rows` 非零集合逐位一致 | `crates/meliora-core/src/devices/mix.rs` | 新加一条不经 `SURROUND_ATTENUATION` 的转换行（7.1→mono 全 1.0 相加 = 5.5）；单对布局测试捕捉不到 |
| 双二阶极点恒在单位圆内、幅频响应处处有限（5 种滤波器×12 采样率×8 频点×5 Q×5 增益×32 个 ω） | `crates/meliora-playback/src/dsp/equalizer.rs` | `omega >= pi` 时 `sin <= 0` ⇒ `alpha < 0` ⇒ `a2 >= 1`（实测 1+2.4e-15，直流累积） |
| 大小写折叠的字节变体与字符变体在边界输入上等价 | `crates/meliora-library/src/scan/fs_case.rs` | 分量边界从「`/` 或 `\`」改成只认 `/`：Windows 反斜杠路径的定向重扫静默退化 |
| 队列任意变更后：`queue_next <= len`、洗牌镜像与队列等长且同批 uid、队列内 uid 唯一 | `crates/meliora-playback/src/thread/queue_manager.rs` | `cursor_index` 用 `checked_sub` 静默吸收越界，所以「停止（0）」与「越界」位级不可区分；重复 uid 让行永不刷新（无 panic 无日志） |
| LRU 序恒为缓存键的一个排列：等长、不超容量、命中后键在最前、无幽灵键 | `crates/meliora-ui-core/src/caching.rs`（`LruOrder`） | 冷命中重排只 `push_front` 忘了 `remove` ⇒ 序长 > 容量 ⇒ 下次逐出弹掉重复键，再命中时 `expect` 在 release 下 panic（崩溃不是静默） |
| 歌单 `position` 恒为一段无洞无重号的连续整数区间，行序 = 模型序（五条写路径交错 80 步） | `crates/meliora-library/src/db/tests.rs`（`mixed_playlist_mutations_...`） | 批量追加块算错偏移（`new_position + offset`）或 renumber 漏掉一段 ⇒ 位置出现洞/重号：歌单行序静默错乱，无 panic 无日志 |
| 缓存清扫契约：正常项清 `pending`、卡死项超时作废、退出时全量清 `pending` 且逐出 `Backdrop` | `crates/meliora-ui-core/src/components/managed_image.rs`（三条清扫测试） | 清扫漏掉某形态 ⇒ `funnel_pending` 单调爬升（`[mem]` 探针里看得见，但 UI 只表现为内存不回落，无错误路径） |
| 最小化的窗口不算可见（托盘 toggle 决策与菜单标签同一口径） | `src/tray/windows.rs`（`treat_as_visible`） | 只问 `IsWindowVisible`：最小化窗口仍返回 true ⇒ 第一次点托盘图标走「隐藏」，用户看到「点了没反应」 |
| 软顶 purge 节流真值表：线内恒不 collect、上升沿无视干燥立即响应、上次实回收 > 0 时逐采样、干燥期只每第 4 采样重试 | `src/main.rs`（`watchdog_throttle_truth_table`） | 把上升沿从判据里去掉（或让干燥旗标短路它）⇒ 管线刚释放的 churn 页整整一个采样无人回收，越线判定在 purge 缺席下执行 → 误重启（2026-11-22 第 10 次重启同构） |
| 列持久化键三向一致：`ident()` 字符集/唯一性、`all_columns()` 全集、`from_ident()` round-trip（三个表） | `src/ui/library_table.rs`（`table_columns_use_stable_persistence_keys`） | 新变体漏进 `all_columns()` ⇒ 可见性菜单静默少一列；`ident` 改字 ⇒ 用户列宽/列序/排序静默重置 |
| `app_data.json` 可容缺：`{}` 载入等于默认值，任意嵌套对象缺字段只补缺省且不丢同层其它字段 | `crates/meliora-ui-core/src/storage_data.rs`（`empty_object_loads_as_defaults` / `partial_nested_objects_keep_other_fields`） | 新增字段漏 `#[serde(default…)]` ⇒ 旧配置文件整个反序列化失败，`load_or_default` 静默全默认：音量/列宽/窗口尺寸一次性丢失，无日志无提示（写测试时反证过：删掉 `WindowInformation` 的结构级 default，第二条立即报 `missing field \`size\``） |
| 剥 `\\?\` 前缀的字符串前端与 `Path` 前端对同一输入结果一致（含空串、恰好前缀、无尾反斜杠的 `UNC`） | `crates/meliora-core/src/paths.rs`（`strip_verbatim_prefix_variants_agree`） | 只改其中一个的 UNC 判定 ⇒ 折叠索引认为相同的两条路径，在资源管理器定位时走样；无错误无日志 |
| 资源管理器定位不毁掉非 UTF-8 文件名 | `crates/meliora-core/src/paths.rs`（`strip_verbatim_prefix_path_preserves_non_utf8_units`） | 退回 `to_string_lossy` 再转 `PathBuf` ⇒ 解不出的单元变 U+FFFD，资源管理器去开一个不存在的文件（测试里对旧路做了反证断言） |
| 专辑展示名同步不撞唯一索引：撞键即跳过、不冲突照旧生效 | `crates/meliora-library/src/scan/database/tests.rs`（`update_album_display_skips_override_owned_by_split_row`） | 去掉 `NOT EXISTS` 守卫 ⇒ `UNIQUE constraint failed` 经 `insert_album` 的 `?` 冒出 ⇒ 那首曲目每次扫描都写入失败（旧 SQL 的报错用 Python `sqlite3` 种库反证过） |
| 拖动推送合并闸的三条规则：到点且值变才推、这次拖动推过且尾值不同才补、reset 清账——4000 步随机操作流下与按书面规则推演的模型逐条一致 | `crates/meliora-ui-core/src/components/drag_push_gate.rs`（`randomized_operations_match_the_written_rules`） | 改坏其一（flush 忘了要求「推过」、admit 忘了去重）⇒ 旋钮/频段图/滑条同时多推或少推一拍：多推 = 白跑 DSP 链与多余的播放命令，少推 = 松手后的最终值永远到不了配置 |
| 专辑展示歌手只认明确的 album-artist tag：曲目歌手回退值不改写已有展示名、只填空；带 tag 的曲目照旧同步 | `crates/meliora-library/src/scan/database/tests.rs`（`fallback_display_only_fills_an_empty_album_artist`、`update_metadata_untagged_track_keeps_explicit_album_artist`） | 去掉 SQL 里「非明确则保留」的分支 ⇒ 混编专辑的展示歌手取决于扫描顺序：后写的不带 tag 那首把整张专辑改成自己的曲目歌手（旧 SQL 用 Python `sqlite3` 复现过：`X` 被改成 `Y`） |
| 封面收尾按专辑全有或全无：某专辑收尾失败 ⇒ 它的专辑行与全部曲目行同收尾前逐行相同；同一趟里其它专辑同无故障参照逐行相同（4 轮 × 8 张随机形状专辑，失败点在专辑行 / 曲目行轮换） | `crates/meliora-library/src/scan/artwork/tests.rs`（`failed_album_finalization_leaves_that_album_untouched`、`finalization_is_album_independent_under_failures`） | 去掉逐专辑 `SAVEPOINT`（`37eaff6` 之前的形态）⇒ 专辑行已改指多数派、曲目行的修补没做，外层事务照常提交：UI 读到「专辑一个封面、第 4 首空」的中间态直到下一轮扫描，无 panic 无 error 之外的日志。属性测试另盯住共享的封面行缓存不跨保存点失步 |
| 封面暂存失败不在本次扫描内记忆化：同一趟扫描里同哈希的后续曲目必须重试并建出封面行 | `crates/meliora-library/src/scan/database/tests.rs`（`update_metadata_retries_art_staging_after_transient_db_failure`） | 回到把 `None` 写进 `caches.art_ids`（`d990ee9` 之前的形态）⇒ 一次瞬时 DB 错误固化成「该哈希本趟扫描永久无封面」，不进 `ScanFailures`，只有一行 warn |
| 原子替换文件：目标要么是旧内容、要么是完整的新内容；写入出错、提前返回、panic、rename 失败都保持目标原样且不留临时文件（64 轮随机载荷 + 6 个失败形态） | `crates/meliora-core/src/atomic_file.rs`（`mod tests`） | 清理只写在某一条错误分支里 ⇒ 其它路径在盘上积累 `*.tmp`，没人报错；两代写盘共用固定临时名 ⇒ 后到者截断前者正在写的文件 |
| 退出尾笔交接：没安排尾笔立即返回；已安排则在落地时返回、不等满上限；尾笔不落则在 500ms 上限放弃 | `src/ui/app.rs`（`exit_flush_wait_follows_the_handshake`） | 退化成单原子量 ⇒ 非干净退出分支白等 500ms；等待无上限 ⇒ 后台任务卡住时进程退不出去；完全不等待（`a229f93` 之前的形态）⇒ 最后一笔 app_data / 统计丢失 |
| `meliora_test_support::Lcg` 的序列与被收编的 6 份手抄逐位相同 | `crates/meliora-test-support/src/lib.rs`（`sequence_is_pinned_to_the_replaced_copies`） | 改常数或输出映射 ⇒ 依赖金标准哈希的既有测试与基准字节流全体漂移，先在这里翻，不用去猜是采样路径还是随机源动了 |
| 表格行预取的分块查询与同表的单行查询取回同一组列（专辑 / 曲目 / 歌手三对） | `src/ui/library_table.rs`（`chunk_queries_match_their_single_row_queries`） | 给单行查询加一列而漏给分块查询（或反过来）⇒ 滚动预取取回的行缺列，只留一条 debug 日志，那一行永远显示占位；逐行读取路径却正常——同一行两条路径形状不同，无 panic |
| 歌单整体替换：空列表不改动歌单；非空列表按序替换并去重；任一条插入失败时旧内容整体保留 | `crates/meliora-library/src/playlist.rs`（`replacing_with_no_tracks_leaves_the_playlist_untouched`、`replacing_swaps_the_whole_content_in_order_and_dedupes`、`a_failing_replacement_keeps_the_old_content`） | 回到「查询跑完后无条件清空再插入」（`533ef6b` 之前的形态）⇒ 导入取消或 M3U 一条都对不上时歌单被抹掉，无错误无提示；清空与插入不在同一事务 ⇒ 失败后留下空歌单或半份新内容 |
| 位移语句只动本歌单的行 | `crates/meliora-library/src/db/tests.rs`（`moving_an_item_leaves_other_playlists_untouched`） | 位移 SQL 丢了 `playlist_id` 过滤（`61f5278` 之前的形态）⇒ 别的歌单里落在同一位置区间的行被一起平移，重号或空洞，顺序静默错乱。单歌单的顺序测试与密度不变量都看不到这一类 |
| 分块绑定跨过 SQLite 的变量上限（33,000 个 id；缺席的那个落在最后一块） | `crates/meliora-library/src/db/tests.rs`（`chunked_playlist_queries_exceed_the_bind_variable_cap`） | 去掉分块（`297cf63` 之前的形态）⇒ 整批以 `too many SQL variables` 失败。几十上百个 id 的用例在现代构建（上限 32766）上测不出——规模必须越过上限 |
| 封面收尾不因「哈希查不到 artwork 行」清掉曲目现有封面 | `crates/meliora-library/src/scan/artwork/tests.rs`（`outlier_without_an_artwork_row_keeps_its_current_cover`） | 把空值直接绑进「按哈希改链接」语句（`f0b0924` 之前的形态）⇒ `artwork_id IS NOT NULL` 恒真，这首曲目的封面被清空 |
| 不可信图像字节超限时在分配之前被上限挡下（最长边 16384、像素总量 256MiB） | `crates/meliora-core/src/media.rs`（`oversized_image_headers_are_rejected_by_limits`、`images_within_the_limits_decode_normally`） | 退回裸 `load_from_memory`（`7fcaf1a` 之前的形态；库默认上限是 512MiB、没有维度上限）⇒ 16385×1 这类超长边与 16384 × 4097 RGBA（268.5MB，落在 256–512MiB 之间）的头都能通过上限检查进入分配（2026-12-05 探针实测。`7fcaf1a` 提交说明里的「默认 `no_limits`、65535² 申请 ~17GB 直接 abort」不成立——65535² 本就被库默认上限挡下，当时把 `no_limits()` 方法的行号当成了默认值；`media.rs` 与 `assets/db.rs` 的注释同批更正）。**反证实测（2026-12-05）**：只去掉 `max_alloc` 那一行（上限落回库默认的 512MiB），最长边三个用例照旧通过、像素总量那个用例红——268.5MB 的图通过默认上限，解码器照常分配输出缓冲再去读数据，拿到的是 `Decoding(NoMoreImageData)` 而不是 `Limits`。**夹具栽过两次**：只有文件头的残缺输入走不到像素总量那道检查（解码器构造时要读到 IDAT）；改成「容器完整、只有 IHDR 撒谎」之后仍是 RGB——16384 × 4097 × 3 字节只有 201MB，够不着 256MiB，上限在不在都红在同一处（那一次「反证变红」是无效反证）。定案的夹具是 RGBA |
| 非 UTF-8 的 `.lrc` 侧车照常入词 | `crates/meliora-library/src/scan/decode/tests.rs`（`resolve_lyrics_reads_non_utf8_sidecar`） | `read_to_string(..).ok()`（`ef49807` 之前的形态）⇒ GBK 歌词整文件拒读，静默不入库、每次重扫重复失败 |
| 酷狗字段提取认全各端点的拼写与形态；认不出时给「未知」而不是别的字段；不可解析的整数值继续试下一个键 | `src/ui/kugou.rs`（`field_extractors_accept_every_documented_shape`）、`src/ui/online_common.rs`（`i64_field_falls_through_unparseable_candidates`、`string_field_skips_empty_and_non_string_values`） | 少认一个候选（`a63a19d` 修的八处）⇒ 那个端点的曲目静默缺字段；不可解析的值落成 0 ⇒ 拿身份哨兵（架构契约 2）去匹配别的曲目 |
| 封面收尾的每张专辑终态由收尾前状态与本趟输入唯一决定，且与书面规格逐行一致；改写行数 = 两态差异行数、没人引用的封面行被清扫、同一输入再收尾一遍零改写（8 轮 × 12 张随机形状专辑，断言五条分支都走到） | `crates/meliora-library/src/scan/artwork/tests.rs`（`finalize_spec`、`finalize_matches_its_written_spec_for_random_states`） | 某条分支在某种初始状态下多改/漏改一行（如保留文件夹封面那条连链接为空的专辑也去改曲目、多数派并列时不取最小哈希）；值守卫与规格的行计数不一致 ⇒ 「零改写」判定失真；孤儿清扫删掉仍被引用的行（外键直接报错）或漏行 ⇒ `artwork` 表只增不减。规格与实现是两份独立写法，测试只比对两边对同一输入的答案，不读实现的中间量 |
| 分享链接的主机匹配只认精确主机名或点分隔的真子域 | `crates/meliora-core/src/kugou/import.rs`（`hosted_requires_the_exact_host_or_a_true_subdomain`） | 退回 `url.contains(针)` ⇒ `music.163.com.evil.com`、`evilmusic.163.com`、`music.163.com@evil.com`、路径或查询串里带针的地址都被当成网易链接去跟随和解析（`hosted` 同时是短链重定向后的落点校验），无错误无日志。**反证实测（2026-12-06）**：把 `hosted` 退回大小写不敏感的 `host.contains(针)`，全量 `--no-fail-fast` 同跑后红在第一条反向用例（`music.163.com.evil.com` 被识别为落在网易主机上），其余测试二进制全绿 |
| 命令行解析与旧 clap 语义一致：特殊参数先遇到谁就是谁、短旗标可连写且第一个字母决定打印什么、`-` 是路径值、非 UTF-8 参数原样进 `PathBuf`、`--` 之后的参数一律按路径收、空串以未知参数报错 | `src/ui/app.rs`（`cli_parsing_keeps_the_clap_semantics`） | 手写解析把 `--` 与 `-hV` 都当成未知参数（`299a07b` 取代 clap 时引入，2026-12-05 修掉）⇒ 文件名以 `-` 开头时唯一的传法（`meliora -- -x.flac`）以退出码 2 被拒，而注释写着「语义对齐旧 clap」；判定原先内联在读环境变量并直接退出进程的函数里，没有可测的纯函数。对齐口径的依据：用 `299a07b` 之前的那份 clap 定义（clap 4.6.6，`Option<Vec<PathBuf>>` 位置参数）实测 25 组输入，退出码与输出类别逐组相同 |
| 酷狗同曲判定只认非 0 且相等的 `mix_song_id`；流注册表的三条身份规则（登记时逐出、刷新时沿用、按 URL 回溯）都不让 0 哨兵互相匹配 | `crates/meliora-core/src/online_sources/kugou.rs`（`same_track_never_matches_the_zero_sentinel`、`registry_identity_rules_ignore_the_zero_sentinel`）、`src/ui/kugou.rs`（`zero_mix_song_id_never_matches`） | 同曲判定丢掉 `!= 0` 守卫 ⇒ 任意两条无 id 的曲目被当成同一首：后取回的 URL 写到别的歌的队列行上（播错音频）、登记一首逐掉所有别的无 id 条目、刷新沿用到别的歌的专辑、回溯解析到别的曲目，无错误无日志 |
| 批量移动的撤销只还原顺序，不盖回移动之后落在队列侧的路径刷新 | `crates/meliora-playback/src/thread/queue_manager/undo.rs`（`undo_move_items_keeps_paths_refreshed_after_the_move`） | 撤销载荷留存条目原件时，「移动 → URL 刷新 → 撤销」把过期链接写回队列；当前曲在场时线程拿它重开在播曲目 |
| 队列编辑的批量路径退化到一个下标时，与单条路径逐位一致（返回值、队列、镜像、光标、undo 栈、撤销往返） | `crates/meliora-playback/src/thread/queue_manager.rs`（`batch_queue_edits_agree_with_their_single_item_forms`：穷举队列长 0~4 × 光标 × 随机开关 × 可播性共 60 个状态，批量入参含重复、混越界、乱序三种形态，另加「操作之后刷新某条的路径再撤销」一维） | 两条路径各自演化：批量侧的光标口径或撤销载荷与单条侧不同，无错误无日志（历史上出过一次——`move_item` 用 `saturating_sub`，没在播放时凭空造出当前曲目） |

**扩展方式**：不变量写成属性测试的断言，反例形态写进 `///` 注释（注释只放契约与为什么）。
随机操作用固定种子 LCG：`meliora_test_support::Lcg` 是唯一一份（不引新依赖、不碰 `rand`），
失败可复现；不要在测试模块里再抄一份。

## 7. 业务概念的权威实现索引（Locality of Change）

新需求来了先查这张表：**每个概念只有一个权威落点**，别在别处建第二份同类逻辑
（第二份一出现就开始漂移，且没有任何门禁能拦语义漂移）。路径均已在 2026-12-04
逐条校验存在。

**音频管线**

| 业务概念 | 权威实现 | 改什么落到这里 |
|---|---|---|
| 播放主循环、五站点起播次序、无进展兑底 | `crates/meliora-playback/src/thread.rs` | 新增导航路径 / 引擎周期结果消费点 |
| 引擎状态机（open/play/pause/seek/EOF） | `crates/meliora-playback/src/thread/audio_engine.rs` | 任何「引擎何时该做什么」的判断 |
| 队列、洗牌镜像、undo、拖放重排 | `crates/meliora-playback/src/thread/queue_manager.rs`、`crates/meliora-playback/src/thread/queue_manager/undo.rs` | 队列变更语义（不变量测试在本文件的 `mod tests`） |
| 会话持久化（500ms 防抖） | `crates/meliora-playback/src/thread/queue_manager/session.rs` | 会话文件的写时机与字段 |
| 播放事件与 UI 镜像 | `crates/meliora-playback/src/events.rs`、`crates/meliora-playback/src/interface.rs` | 新事件变体 / 合并豁免规则 |
| DSP 与均衡器 | `crates/meliora-playback/src/dsp.rs`、`crates/meliora-playback/src/dsp/equalizer.rs` | 滤波器、ReplayGain、频谱分析 |
| 设备层（cpal/dummy/混音/MMCSS） | `crates/meliora-core/src/devices/cpal.rs`、`crates/meliora-core/src/devices/dummy.rs`、`crates/meliora-core/src/devices/mix.rs`、`crates/meliora-core/src/devices/mmcss.rs` | 设备枚举、格式漂移、声道矩阵、实时线程登记 |

**库与扫描**

| 业务概念 | 权威实现 | 改什么落到这里 |
|---|---|---|
| 库 schema、歌单与统计写入 | `crates/meliora-library/src/db.rs` + `migrations/` | 表结构或写入语义（EXPLAIN 审计结论在 §3） |
| 歌单整体替换（M3U 导入的落库步骤） | `crates/meliora-library/src/playlist.rs` 的 `replace_playlist_tracks` | 任何「用一批曲目替换歌单全部内容」的调用方一律走它：空列表不改动歌单、全成或全废是它的契约，不要在 UI 闭包里再拼一遍清空 + 插入 |
| 命令行参数语义（旗标、选项终止符、路径收集） | `src/ui/app.rs` 的 `parse_cli` | 改旗标或终止符语义只改这里；打印与退出留在 `parse_args_and_prepare`，语义由 `cli_parsing_keeps_the_clap_semantics` 钉住。要改语义先拿旧 clap 的同款定义实测——凭印象写「对齐 clap」已经错过一次（`--` 与连写短旗标） |
| 扫描执行/发现/控制/监视 | `crates/meliora-library/src/scan/execution.rs`、`crates/meliora-library/src/scan/discover.rs`、`crates/meliora-library/src/scan/control.rs`、`crates/meliora-library/src/scan/watch.rs` | 扫描阶段、增量发现、取消与重试 |
| 可用性探针（盘上还在吗） | `crates/meliora-ui-core/src/availability.rs` | 灰行判定；目录枚举缓存与基准在这里 |
| 听统计记录 | `src/stats/recorder.rs`（生产者在 `src/ui/playback_bridge.rs`） | 统计口径；事件累计器不得去重 |
| `IN (?…)` 列表的绑定上限 | `crates/meliora-library/src/db.rs` 的 `SQL_BIND_CHUNK` / `in_placeholders()` | 新增批量查询直接复用（900 = 旧版 SQLite 上限 999 之下）；改上限只改这一处 |
| SQL 语句与库 schema 的一致性 | `migrations/` 回放后的 schema × `queries/`（门禁 `sql-schema`，`tools/check_architecture.py`） | 改列名/删表后不必人工核对查询：生产代码里的 SQL 一律住进 `queries/`（2026-12-05 起内联生产 SQL 为零），放进去就自动受检。参数在调用点手拼的语句（`{}` 模板）也受检，但模板文件的注释里不能再写 `{}`（`format!` 会多数一个占位符）；语句内联在 Rust 字符串里由规则 `no-inline-sql` 拦 |

**媒体与缓存**

| 业务概念 | 权威实现 | 改什么落到这里 |
|---|---|---|
| 媒体 provider 注册表 | `crates/meliora-core/src/media/lookup_table.rs` | 新格式/新源接入（`register_providers` 只能调一次） |
| 封面尺寸阶梯与负缓存 | `crates/meliora-core/src/online_sources/cover_art.rs` | 档位表 `KUGOU_SIZE_LADDER`（不得把 4096 档加回来） |
| 图片缓存、回收漏斗、年龄门 | `crates/meliora-ui-core/src/components/managed_image.rs` | 缓存容量/年龄门/压力 shed（清扫契约测试也在本文件） |
| 背景重管线（解码→裁剪→去噪→重采样→锐化） | `crates/meliora-ui-core/src/components/backdrop_pipeline.rs` | 背景清晰度与管线闸 |
| 媒体/下载/缓存共用的 HTTP client | `crates/meliora-core/src/media.rs` 的 `shared_http_client()` | 联接力池、超时与 UA（网关短请求族另用 `session_io::gateway_http_builder`，两者超时语义不同，**不得合并**） |
| 媒体路径的展示与诊断口径 | `crates/meliora-core/src/paths.rs` 的 `strip_verbatim_prefix()` | 日志/托盘/诊断里丢掉 Windows `\\?\` 前缀；**DB 存储仍用 verbatim raw**（`\\?\` 下的未知区不能剥） |
| 交给操作系统的路径剥前缀（资源管理器定位） | 同文件的 `strip_verbatim_prefix_path()`（`Path` 前端） | 必须走它而不是 `to_string_lossy` + 字符串版：非 UTF-8 文件名不能经 UTF-8 转换；两个前端的一致性由 §6 的等价测试钉住 |

**设置与持久化**

| 业务概念 | 权威实现 | 改什么落到这里 |
|---|---|---|
| 设置模型、字段域、落盘防抖 | `crates/meliora-settings/src/lib.rs` | 新设置项（自带 watcher 与副作用钩子） |
| UI 布局态持久化（app_data.json） | `src/ui/storage.rs` | 窗口尺寸、列可见性等非设置态 |
| 表格设置稳定键与旧键迁移 | `src/ui/library_table.rs` + `crates/meliora-ui-core/src/components/table/table_data.rs` | 新列三步：加变体、加 `all_columns()`、写 `ident()` |

**UI 基座**

| 业务概念 | 权威实现 | 改什么落到这里 |
|---|---|---|
| 表格虚拟化/选择/预取窗口 | `crates/meliora-ui-core/src/components/table.rs` |
| 表格与歌单视图的行预取缓存（FIFO + 代纪失效） | `src/ui/library_table.rs` 的 `RowCache<Id, Row>`（表格三类行为静态实例；`src/ui/library/playlist_view.rs` 按视图持有实例） | 行高、滚动、多选、预取填充 |
| 设置页勾选行版式 | `src/ui/settings.rs` 的 `toggling_row()` | 标题 + 副标题 + 指针 + 复选框；新页直接传自己的 update 方法 |
| 滑条类高频编辑的尾沿保存 | `src/ui/settings/debounced_save.rs` 的 `DebouncedSave` | 任何拖动滑条的 `save_settings` 防抖（300ms 后沿，页面 drop 时 flush 仍送达） |
| 队列行元数据旁表 | `crates/meliora-ui-core/src/queue_metadata.rs` | 行展示名/时长等派生数据的唯一缓存（按 uid 取句柄） |
| 导航与全局镜像 | `crates/meliora-ui-core/src/navigation.rs`、`crates/meliora-ui-core/src/models.rs` | 视图枚举与 `Models` 六域字段（新字段入所属域末尾） |
| 碟号/碟面字母显示（黑胶编曲） | `crates/meliora-ui-core/src/util.rs` 的 `vinyl_side_label()` | 表单元格（`{side}{track}`）与曲目列表头（`Side {side}`）共用；1..=26 之外回退数字分支 |
| 设计令牌 | `crates/meliora-ui-core/src/design.rs` | 颜色/间距/字号刻度（UI 里不要再写裸字面量） |
| 拖动类控件向下游推值的合并（旋钮 / EQ 频段图 / 滑条） | `crates/meliora-ui-core/src/components/drag_push_gate.rs` 的 `DragPushGate<T>` + `DRAG_PUSH_INTERVAL` | 新增任何「鼠标拖动着推值」的控件一律走它；不要在控件里手写节流与补尾。闸只持状态，间隔每次决策时传入（逐帧属性不会被键控状态冻住）。调用约定：出了状态借用再调下游回调 |

**公共基础设施**（跨域共用，住在 `meliora-core`）

| 业务概念 | 权威实现 | 改什么落到这里 |
|---|---|---|
| 时间轴文本（mm:ss / h:mm:ss） | `crates/meliora-core/src/duration.rs` 的 `format` / `format_compact`（`crates/meliora-ui-core/src/util.rs` 只转发） | 任何界面上的时长显示；不要再内联 `{}:{:02}`（stats 页的 `1.5 h / 12 min` 是另一种产品口径，不合并） |
| 取锁与毒化恢复 | `crates/meliora-core/src/sync.rs` 的 `*_recovered` 助手 | 新增任何 `Mutex` / `RwLock` / `Condvar` 用点一律走它（门禁 `no-lock-unwrap`） |
| 环境开关解析 | `crates/meliora-core/src/env.rs` 的 `flag` / `num` / `num_opt` | 新增 `MELIORA_*` 开关（清单在 §4，门禁 `env-doc`）；不要在调用点本地写解析 |
| 原子替换文件（同目录临时文件 → 落盘 → 关句柄 → rename） | `crates/meliora-core/src/atomic_file.rs` | 新增任何「写文件不能留下半截」的落盘点一律走它（整块字节 `write` / 流式 `StagedFile` / 外部 writer 收尾 `commit`），不要手写 `tmp + rename`。不建父目录、不串行化并发写（调用方带唯一后缀）。唯一例外：更新器的 `swap_install` |

**在线源**

| 业务概念 | 权威实现 | 改什么落到这里 |
|---|---|---|
| 酷狗客户端与登录态 | `crates/meliora-core/src/kugou/client.rs`、`crates/meliora-core/src/online_sources/kugou.rs` | 端点、签名、账号身份（新缓存必领世代双防线） |
| 酷狗同曲判定（`mix_song_id` 的 0 哨兵口径） | `crates/meliora-core/src/online_sources/kugou.rs` 的 `same_kugou_track` | 任何「这两条是不是同一首酷狗曲目」的判定一律调它，不在调用点手写 `!= 0 && ==`；流注册表的逐出 / 沿用 / 回溯经同文件的 `superseded_by` / `registered_entry` / `entry_for_path` 间接调它 |
| 流 URL 缓存、Liked 缓存 | `crates/meliora-core/src/online_sources/kugou.rs`（`STREAM_URL_GENERATION` / `LIKED_GENERATION`） | 任何以登录账号为键的缓存 |

**观测与门禁**

| 业务概念 | 权威实现 | 改什么落到这里 |
|---|---|---|
| `[mem]` / `[frame]` 探针与硬上限阀门 | `src/main.rs` + `crates/meliora-core/src/mimalloc_stats.rs` | 新增探针字段；阀门纪律见 AGENTS.md |
| 架构门禁 | `tools/check_architecture.py`（规则清单见本文件 §1） | 新规则：先做注入反证再登记 |
| i18n 生成与合并 | `build.rs`（+ 各含 `tr!` 键的 member 的 `build.rs`） | 新增 member 的三步机制 |
| 系统托盘 | `src/tray.rs`（平台壳 `src/tray/{windows,macos}.rs`） | 菜单项与关闭拦截（壳只拥有图标/菜单/tooltip） |
| 测试基座（临时目录 `TestDir` / 固定种子随机流 `Lcg` / 分配计数守卫 / 内存合成音频夹具） | `crates/meliora-test-support/src/lib.rs` | 测试里需要这几样一律从这里取；它是分层底部的 dev-only 依赖，不能依赖任何 `meliora-*` member |

**维护口径**：插入新行前先 `git grep` 确认那个概念真的只有一个实现位置；
发现第二份就先合再登记——本表的价值全在「唯一」二字。

### 状态所有权地图（2026-12 实测，新增进程级状态前先看这里）

全仓共 **18 个 `impl Global`** 与 **~90 个 `static`**（一次性脚本按 `impl Global for`
与 `static [A-Z_]+:` 统计，剥 `#[cfg(test)]`）：

| 归属 | Global | 典型 static | 所有权理由 |
|---|---|---|---|
| `meliora-core` | 0 | `RUNTIME`、`PROVIDERS`、`shared_http_client`、liked/直链缓存族、`PROJECT_DIRS` | 与 UI 无关的进程级资源；`RUNTIME` 是全仓 spawn 锚点 |
| `meliora-settings` | `SettingsGlobal` | 保存管线六件（代纪/锁/基线/待存/副作用钩子） | 一份设置、一条保存链 |
| `meliora-library` | `Pool`、`ScanInterface` | `CASE_CACHE`（路径大小写探测） | 库连接池与扫描控制面 |
| `meliora-playback` | 0 | `NEXT_UID`（队列槽位实例号）、`PLAYBACK_GONE` | 队列与播放线程契约 |
| `meliora-ui-core` | 7（`Models`/`PlaybackInfo`/`QueueMetadataStore`/`Theme`/`ThemeOptionsGlobal`/`ThemeWatcher`/`ModalActive`） | 图片缓存六件、`MEMORY_PRESSURE`、`DECODE_PERMITS`、`BACKDROP_PIPELINE_GATE` | 视图层共享的图像/主题/模型；与回收漏斗契约强绑定 |
| 根 bin | 8（`PbcHandle`/`PowerManager`/`StatsHandle`/`CommandPaletteHolder`/`DesktopLyricsState`/`SpectrumState`/`AddToPlaylistHost`/`UpdaterGlobal`） | 日志句柄、退出期统计刷写守卫、托盘壳句柄、沉浸窗最大化残影、设置页当前分区 | 装配期句柄与平台胶水，**不进 member** |

四条判据（今后新增进程级状态先套一遍）：

1. **谁拥有语义谁持有**：Global/static 放“它消失就要重写逻辑”的那个 crate。
   bin 只持装配期句柄与平台胶水；出现“视图直接用”的跨层可变状态时，先问
   能不能放进 `Models`/所属 member。
2. **同名计数器不自动算重复**：见 §3“两对 prune 计数器”条——节流算法共享
   （`media.rs` 的 `record_write_and_prune`），计数器按缓存分。
3. **以登录态为键的缓存必须 observe `KugouAccountEpoch`**：已有三个（歌单总览 /
   每日推荐 / 喜欢与直链）。**榜单目录 `CACHED_RANKS` 是刻意的例外**——
   `kugou::api::rank_list` 是匿名端点（`plat`/`withsong`/`parentid`，无 userid），
   `src/ui/library/kugou_ranks.rs` 的注释已写明。
4. **会话级 UI 状态可用裸 static**（`SETTINGS_ACTIVE_SECTION_INDEX`、
   `IMMERSIVE_WAS_MAXIMIZED`、`LAST_KNOWN_POS`）：不跨进程、不参与持久化，
   推进 `Models` 只会增加不变量。

## 8. 决策记录（本轮治理的取舍、被否方案与重议条件）

只记**做过选择**的事；每条包含理由与被否方案，防止下个 agent 重新立项。

| # | 决策 | 理由 / 被否方案 | 何时重议 |
|---|---|---|---|
| 1 | 版本号/edition/license 只在 `[workspace.package]` 声明，member 用 `workspace = true` | 四处 bump 必然漂移；被否「member 各自 pin」（改版要改七处） | 某个 member 需要独立版本号发布时 |
| 2 | 架构约束用 Python stdlib 脚本（`tools/check_architecture.py`）而非 Rust 测试/proc-macro | 零编译、秒级、CI 5 分钟预算内跑得动；被否「编进 `#[test]`」（要付编译代价且 CI 不跑测试） | 需要**类型级**约束（如「只允许某个 trait 实现」）时，那类只能进编译期 |
| 3 | 每条门禁规则必须先注入违规→红→复原→绿才允许登记 | 只验证「绿」的规则等于没规则（正则写歪、路径拼错都会静默通过） | 永不——这是反证纪律本身 |
| 4 | 不新开 `ARCHITECTURE.md`；概念→文件索引放本文件 §7 | 第二个真相源必然漂移；AGENTS.md 已拥有历史契约叙事 | 需要对外发布架构文档时 |
| 5 | 列清单唯一来源是 `all_columns()`，`from_ident` 从它反查 | 三份平行清单（`ident()`/`all_columns()`/`from_ident` 手写 match）必然漏改；被否「由 ident 宏同时生成三份」（宏内错误定位差，收益 = 几十行） | `Column` 变体数量级再翻倍时 |
| 6 | `WindowInformation` 用结构级 `#[serde(default)]` + 共享默认尺寸常量 | 静默全默认丢全部 UI 状态；被否「`size` 改 `Option<Size>`」（改文件语义且给 `main_window_bounds` 添分支） | 永不必要：结构级 default 对新增字段自动生效 |
| 7 | 重试/背退族不合并（预取背退、连接池 6s 窗、监视 10s、引擎无进展背退、设备背退） | Deletion Test：触发源、状态机与退出条件各不同，合并后接口自由度大于三处重复体 | 出现第三处**完全相同**的退避实现时 |
| 8 | `meliora-ui-core → meliora-playback` 的 6 文件只读耦合不拆 | 唯一的写向是 `queue_metadata` 旁表（按 uid 取句柄），下沉要重做旁表架构 | 旁表架构本身被重做时（同步进行） |
| 9 | `HB_DUMMY_*`/`DEVICE_PROVIDER` 直接改名，不留旧名别名 | 零文档引用、无外部用户（前身遗留前缀）；别名会永久增加一份「哪个名字有效」的歧义 | 若发现外部脚本依赖（目前无） |
| 10 | CI 不跑全量测试（只跑四目标 `cargo check` + 架构/字体门禁） | 全量测试在本机 ~2 分钟但 CI 上需 Windows runner + 图标嵌入，预算未获批 | 用户批准 CI 预算时（加 `windows-latest` job 跑 `--workspace --tests`） |
| 11 | 三层在线 feature（`online` / `online_sources` / `kugou`）不合并 | 三个轴不同：UI 能力门控、共享流式管线、具体 provider。`online` 目前只由 `kugou` 开启，看似冗余，但合并后换 provider 就得改十几处 cfg；每层都单独可编译（§1 矩阵门禁） | 出现第二个 provider 后重新审视 `online` 层 |
| 12 | 「线上发布二进制」以 `--release`（thin LTO）为准，`release-fat` 仅是本机交付实验 | 两个 profile 差 ~2% 体积（−1.98MB/−5.99%）但要 6 个目标各多花 ~10-12 分钟；一个发布形态才是 SSOT，本地手测对比不靠发布包。被否「CI 改 `--profile release-fat`」（预算未获批）、被否「删 `release-fat` profile」（体积/启动实测基线已记在 AGENTS.md） | 用户批准 CI 预算。「文档两头都叫交付」那一条已消除：2026-12-05 起 AGENTS.md 称 fat 构建为「本机交付件」，CI 产物沿用「线上发布二进制」 |
| 13 | `RefreshContext` 加 `#[non_exhaustive]` + `new()`/`with_*` 构造；判据由门禁 `cfg-field-guard` 固化（只管「未门控字段全是 `pub`」的 `pub struct`） | 字段按 feature 门控的结构体被跨 member struct literal 构造时，只在单个 feature 组合下打穿（已发生）；类型级守卫比注释可靠。被否「所有带门控字段的 `pub struct` 一律加」——全部字段私有的（`QueueItemData`、`PlaybackThread`）外部写不出 literal，加了只是噪声 | enum 的结构体变体也出现 feature 门控字段时（评估是否把规则扩到 enum） |
| 14 | `no-future-dates` 判「晚于今天 + 1 天」而不是「晚于今天」 | CI 按 UTC 计日，UTC+8 的作者在 0–8 点提交的「当天」比 CI 的日期大一天，零容差会让这个时段的提交在 CI 上假红。代价：只超前一天的误标（2026-12-05 那次有 20 处）机器分不出来，靠 §3「先看系统时钟」的纪律 | 需要更严的日期纪律时（改成拿 `git log` 的提交日期比对，就不依赖墙上时钟） |
| 15 | `no-lock-unwrap` 只拦裸 `unwrap`，不拦带参的 `_or_else` 毒化恢复 | 带参恢复是非致命的；要拦它就得按文件豁免 `crates/meliora-core/src/sync.rs` 的助手本体——违反「规则不得需要 allowlist」。代价：别处若冒出第二份手工恢复实现，规则不报（那是 SSOT 漂移，不是崩溃） | 出现第二个手工恢复点时（那时改成「`lock().unwrap_or_else(` 只许出现在 sync.rs」并接受单文件豁免） |
| 16 | 专辑展示歌手的写入规则与 sort tag 对齐：明确的 album-artist tag 可改写，曲目歌手回退值只填空；因 tag 不同分裂出的专辑行不合并 | 旧规则「谁的展示值最后写谁」让混编专辑（部分曲目缺 album-artist tag）的展示歌手随扫描顺序翻，而 `artist_sort_tag` 早已只认明确 tag。合并分裂行要改专辑归组语义（身份键含展示名是有意设计）、动用户库里的行，收益只是少数专辑的观感；tag 改一致后一次强制重扫就会并回一行（upsert 按展示值落行，空出的旧行由 `update_track_album_cleanup` 触发器清掉） | 有用户反馈混编专辑在强制重扫后被劈成两张且无法接受时，再议「回退值并入同 (title, mbid) 的已有行」 |
| 17 | 原子替换文件收敛成一个模块（`meliora_core::atomic_file`），靠构造保证次序，而不是补一份「写法约定」 | 10 份手写里 6 份有 rename 前落盘、4 份没有，同一个缺陷修了三遍——约定只能靠人记。被否「只给缺的 4 处补 `sync_all`」：下一个落盘点还会再抄一份、再漏一次。被否「`finish` 顺带 fsync 父目录」：Windows 上没有等价的廉价原语，被替换的 10 份也都没做，口径不扩。保持的边界：不建父目录（`NotFound` 报给调用方）、不串行化并发写同一个目标（调用方给临时名带唯一后缀，设置文件防抖带代纪） | 出现需要「写一半可续传」的大文件落盘点时——那时 `StagedFile` 需要显式的「保留临时文件」出口 |


## 9. 运行时拓扑（执行上下文所有权）

并行开发的第一个坑不是依赖边，而是「这段代码跑在哪个线程上」。下表是全部执行上下文；
新增长驻循环/后台任务前先在这里登记，否则下个 agent 读不到它的存在。

| 上下文 | 入口 | 可以碰 | 不许碰 |
|---|---|---|---|
| UI 主线程（gpui 事件循环） | `src/main.rs` 装配，`build_main_window` | 全部 `Entity`、`Window`、`Models` 写、图片回收漏斗 drain（帧间） | 阻塞 IO、>ms 级同步 CPU（用 `spawn_blocking`） |
| tokio `RUNTIME`（多线程） | `crates/meliora-core/src/lib.rs` 的 `RUNTIME` | 网络、sqlx、磁盘 async、channel 收发 | 直接写 `Models`、碰 `Window`（必须回主线程） |
| `playback` 线程 | `crates/meliora-playback/src/thread.rs` `PlaybackThread::start` | 引擎、队列与 undo、会话持久化、播放事件发送 | 任何 gpui 类型（架构契约 1）；等待 UI |
| 解码泵线程 | `crates/meliora-core/src/media/pipeline.rs`（MMCSS "Playback"） | 环形缓冲生产、解码 | 分配无关状态、日志刷屏 |
| 音频回调线程 | `crates/meliora-core/src/devices/cpal.rs` `build_output_stream` | 环形缓冲消费 | **分配、锁、IO**（alloc-guard 守卫两条零分配不变量） |
| 扫描 worker | `crates/meliora-library/src/scan/execution.rs`（spawn_blocking + 超时分离） | 读盘、解析、写库（经 `Pool`） | UI 状态；超时不 join 而是分离（既定契约） |
| 设置 watcher | `crates/meliora-settings/src/lib.rs`（1s 轮询） | 文件系统观察、产出 outcome | 直接派发 UI 侧效应（走 `register_side_effects`） |
| stats 刷写线程 | `src/stats/mod.rs`（`std::thread::spawn`） | 批量落库 | 读播放器的活状态 |
| 探针循环 | `src/main.rs`（30s tick，`[mem]`/`[frame]`） | 只读统计与原子量 | 改写业务状态（硬上限重启除外） |

**跨上下文通信只有两条路**：`Global`/static（谁是权威见 §7 的状态所有权地图）与
channel（有界性/背压见 §3）。**共享可变状态的例外必须在这里加一行**——这是「低耦合」
在运行时的可检查形式。**数据流主干**：动作 → 命令（进 playback channel 或
`library_access` 查询）→ 事件/结果 → 主线程更新 `Models` → 视图渲染；
任何「UI 线程直接读播放线程内部结构」的写法都是回归。
