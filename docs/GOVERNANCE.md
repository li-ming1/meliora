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

**新增规则的门槛**：当前全绿、违反必然是真缺陷、不需要 allowlist 维护。
宁缺勿滥——一条需要 allowlist 或会把合法写法判红的规则会被绕过，然后整道
门禁一起失效。

**反证纪律**：每条规则都做过「注入真违规 → 必须红 → 复原 → 必须绿」的
反证（2026-12-04，6/6 通过）。新增规则同样要做，只验证"绿"的规则等于没规则。

## 2. 优化任务池

| 优先级 | 事项 | 证据 | 状态 |
|---|---|---|---|
| — | 版本/edition/license 收敛到 `[workspace.package]` | 改前同一版本号在 7 个清单里各写一份，RELEASING.md 要求逐处手改 | **done** `manifest-ssot` 门禁锁死 |
| — | 架构契约从人工 grep 升格为 CI 门禁 | 34 轮审计的边界结论此前只被手验过一次，无任何防回归 | **done** 6 条规则 |
| P3 | `Missing definition for ACTION_IMPORT_PLAYLIST` 构建告警 | 该键定义在 `src/ui/library.rs:505`（正常代码，非宏体内），裸引用在 `src/ui/settings/library.rs:238/244`；生成器只报后者 | **todo**：低成本实验＝把默认串补到裸引用处（AGENTS.md 的既定补救形态），需一次构建槽位观察告警是否消失 |
| P3 | 七语言词条缺口 56-60% | en/zh-CN 450/450，cs/de/es/fi/ja/sk/vi 仅 181-238 键（AGENTS.md 已量化） | **blocked：产品裁决**（人工翻译 250 键×7 / 裁掉不完整语言 / 维持现状）。运行时回退链已验证安全，不做机器翻译 |
| P4 | B6+ UI 视图下沉（bin 43k 行） | AGENTS.md §B6+ 已定顺序与红线（immersive/queue 最后碰） | **todo，等真实痛点**——不属于本轮 |

## 3. 扫过、判定「无需改动」的（避免下个 agent 重做同类调查）

- **`Box::leak` 4 处**：`src/ui/command_palette.rs:300-301` 是内建命令表的一次性
  `&'static str`（源码有注释说明，集合有界）；另两处
  `crates/meliora-core/src/online_sources/stream_registry.rs:197,234` 是测试
  fixture。均非泄漏债。
- **`unsafe` 90 处 / `// SAFETY` 9 条**：不做批量补注释——那是 81 处纯噪声
  churn（多数是 Win32 FFI 的一行包装，契约在 `tray/*` 与 `desktop_lyrics` 的
  模块文档里）。**不设门禁**，理由记录在此，避免下一轮重复提议。
- **行级冗余**：34 轮审计已吃干净（AGENTS.md 明示"本仓无行级冗余"），不再做
  全库克隆检测。
- **`println!`/`eprintln!` 129/14 处**：绝大多数在 `#[cfg(test)]` 与 `build.rs`
  的一次性输出里；不做门禁（分类成本 > 收益）。
