---
title: macCleaner v0.1.0 首发与分发 - Plan
type: feat
date: 2026-07-30
topic: v010-release-distribution
artifact_contract: ce-unified-plan/v1
artifact_readiness: implementation-ready
product_contract_source: ce-brainstorm
execution: code
---

# macCleaner v0.1.0 首发与分发 - Plan

## Goal Capsule

- **目标**：把 macCleaner 从「功能完备但从未发布」推到可被外部用户安装的 v0.1.0。CLI/TUI 经 GitHub Release + 自建 Homebrew tap 分发；二进制改名 `maccleaner`；README 重写为项目门面；GUI 二进制本轮不分发，改为截图呈现 + 明确的恢复条件。
- **产品权威**：`STRATEGY.md`（方向与指标）、`PRODUCT.md`（定位与反例）、`SECURITY.md`（已公开的信任声明）。本计划不改动安全模型。
- **停止条件**：任何改动若需要放宽 `SafetyLevel` 判据、预选语义或 type-to-confirm 约束，立即停下——那不属于发版工作。
- **Product Contract preservation**：Product Contract unchanged。R1–R13 与 AE1–AE5 沿用 brainstorm 原文，仅新增实现侧章节。
- **执行画像**：单人本地执行，串行推进。改名类单元横跨 crate 与前端，不适合并行。
- **尾部归属**：标准 `ce-work` 尾部（simplify → code review → commit → PR）。

---

## Product Contract

### Summary

首发 CLI/TUI 二进制并把二进制名从 `mc` 改为 `maccleaner`，同时将 README 重写为承载定位、安装、功能总览与 GUI 截图的项目门面。GUI 因签名约束本轮只以截图出场，并公开说明恢复分发的条件。

### Problem Frame

八个子命令、三层界面、规则透明度页、安全审计文档都已就位，`cargo test --workspace` 全绿，但 `git tag` 为空、`gh release list` 为空——从未有过一次发布。`STRATEGY.md:22-27` 把 GitHub Stars 增长率与 Issue 解决率列为核心指标，而零 release 状态下这两个指标不可能产生任何读数。仓库虽公开，GitHub 侧 `description` 为空、`licenseInfo` 为 null；即使有人偶然点进来也不具备留下的条件。

分发路径上有两个此前未被识别的硬约束。

其一，`mc` 这个二进制名已被 homebrew-core 占用：`midnight-commander` 的别名即 `mc`，`minio-mc` 亦安装 `mc` 并与前者互相声明冲突。主要用户群（Mac 开发者）中安装过 midnight-commander 的比例不低，撞名会直接冲突。

其二，未签名 GUI 的问题比「首次打开有摩擦」严重得多。macOS 的 TCC 在 `access` 表中为每条授权存储一个 `csreq` 签名要求 blob：Developer ID 应用记录的是 `certificate leaf[subject.OU]` 加 bundle identifier，与二进制内容无关；ad-hoc 签名应用记录的是 `cdhash`，钉死在单个构建哈希上。对本项目 `target/release/mc-gui` 的实测确认了后者。这意味着 ad-hoc 签名的 GUI 每次更新都会丢失 Full Disk Access 授权，用户须重走 4 步系统设置流程——macOS 15 起右键打开的绕过方式已被 Apple 移除。对一个核心功能依赖 FDA 的清理工具，这是每个版本都要重复缴纳的税，与 `PRODUCT.md:19` 的「放心」情绪目标直接冲突。

### Key Decisions

- **首发只发 CLI/TUI 二进制，GUI 以截图出场并公开恢复条件。**（session-settled: user-directed — chosen over 发未签名 dmg / 只发 CLI 完全不提 GUI：未签名 dmg 会让 FDA 授权在每次更新后失效，损害产品的核心信任主张；而完全不提 GUI 会让投入最大的一块工程在首发中隐形。）截图不需要签名即可传达 GUI 的完成度。

- **二进制名从 `mc` 改为 `maccleaner`。**（session-settled: user-directed — chosen over 保留 `mc` 接受撞名 / 改用 `mclean`、`macclean` 等短名：`mc` 与 homebrew-core 既有 formula 冲突，而 `maccleaner` 已核实未被占用且与产品名一致、利于被搜索。）当前零外部用户，改名成本仅为文案与构建配置；发版后再改即为破坏性变更。

- **$99 年费绑定明确闸门，而非模糊意愿。**（session-settled: user-directed — chosen over 立即购买 Developer ID / 无条件推迟：用户选择先不花钱，但无触发条件的推迟等于永不执行。）研究确认 Apple 的费用豁免结构性排除个人开发者，且 Notarization 与 Developer ID 仅付费档提供；Pearcleaner 提供了「赞助者付账号费、应用保持免费」的现成先例。闸门条件取**首个非维护者本人提交的 issue**——它比 stars 数更能证明有人在真实使用而非仅表示认可。

- **不追求 Homebrew Cask 与 homebrew-core 收录。** Cask 要求签名并公证，且已移除 `quarantine` stanza 与 `--no-quarantine` 开关，2026-09-01 起禁用 Gatekeeper 失败的 cask；homebrew-core 对仓库所有者自荐要求 225 stars 且仓库需存在 30 天以上。自建 tap 不受 audit 拦阻，是本轮唯一可行路径。

### Requirements

**发布基础设施**

- R1. 打 `v0.1.0` tag 触发 `.github/workflows/release.yml`，产出 tarball、SHA256 校验和与 SLSA build provenance attestation。
- R2. `release.yml` 在打包前校验 `RULES.md` 未漂移，与 `ci.yml:42-47` 的门禁保持同源——发布产物中的规则透明度页必须与二进制内实际规则一致。
- R3. 建立 `snowzhaozhj/homebrew-maccleaner` tap，formula 自源码构建并使用 `--locked`（`Cargo.lock` 已入库）。不要求提供 bottle。
- R4. 仓库补齐 GitHub 侧元数据：description 与 topics，使其具备被搜索到的条件。

**改名**

- R5. 二进制与 package 名改为 `maccleaner`（`crates/cli/Cargo.toml:2,8`），`justfile` 中 `-p mc` 的调用同步更新。crate 内部标识（`mc-core` / `mc-tui` / `mc-gui`）不改，它们不对用户可见。
- R6. 用户叠加规则的配置路径改为 `~/.config/maccleaner/rules.toml`（`crates/core/src/rules.rs:216`，含 213 与 221 的文案）。
- R7. `xtask/src/main.rs:83,97,101` 中面向读者的 `mc` 字样同步更新，并重跑 `cargo run -p xtask -- gen-rules` 使 `RULES.md` 与之一致，否则 CI 漂移门禁会失败。
- R8. 文档中的命令示例统一为新名：`README.md`、`SECURITY.md:3,33,38`、`CLAUDE.md`、`CONCEPTS.md:43`。

**门面**

- R9. README 重写为项目门面，顶部承载一句话定位、安装方式、八个子命令的功能总览、许可与安全边界入口。现有的孤儿残留与用户叠加规则两段内容保留并下移。
- R10. README 收录 GUI 真实截图，并说明 GUI 当前不提供预构建二进制、可经 `just gui-build` 自行构建。
- R11. README 公开说明恢复 GUI 二进制分发的条件——首个非维护者本人提交的 issue。措辞需符合 `PRODUCT.md:23` 的反例约束：陈述事实，不制造焦虑也不施加付费压力。

**文档准确性**

- R12. 修正 `crates/cli/src/main.rs:13` 的 `--yes` 帮助文案：实际语义是「删除已预选项，即非 Risky」，而非「仅 safe 级别」。
- R13. 修正 `CLAUDE.md:5,32-36` 与 `PRODUCT.md:15` 的 GUI 漂移——两处仍将 GUI 描述为「未来」或将 workspace 描述为三个 crate，实际为四个 crate 加 `xtask`。

### Acceptance Examples

- AE1. **Covers R5, R7.** Given 二进制已改名为 `maccleaner`，When CI 运行，Then `RULES.md` 漂移门禁通过——即 `xtask` 的文案改动已重新生成过。
- AE2. **Covers R1, R2.** Given 推送 `v0.1.0` tag，When release workflow 执行，Then 产出 tarball、`.sha256`、attestation，且规则漂移校验为绿。
- AE3. **Covers R3.** Given 用户执行 `brew tap snowzhaozhj/maccleaner && brew install maccleaner`，When 安装完成，Then `maccleaner --version` 输出 `0.1.0`，且不与已安装的 `midnight-commander` 冲突。
- AE4. **Covers R6.** Given 用户在 `~/.config/maccleaner/rules.toml` 写入叠加规则，When 运行 `maccleaner clean`，Then 扫描前提示已加载的规则条数（旧路径 `~/.config/mc/` 不再被读取）。
- AE5. **Covers R12.** Given 用户运行 `maccleaner --help`，When 阅读 `--yes` 说明，Then 文案表述与 `selected_items()` 的实际语义一致，不含「仅 safe」措辞。

### Success Criteria

- 一名此前不了解本项目的 Mac 开发者，能仅凭 README 完成安装并运行一次 `clean --dry-run`，无需读源码或提问。
- `STRATEGY.md` 的 Stars 增长率与 Issue 解决率指标从「无读数」变为可采集。
- 首发不引入任何会在后续版本中破坏用户配置或安装方式的决定。

### Scope Boundaries

**本轮推迟**

- GUI 预构建二进制分发——待闸门条件达成、取得 Developer ID 后进行。
- Homebrew bottle 供给；首发接受源码构建。
- 路线图 #7（`.mc.toml` 本机策略）与 #8（重复文件视图），与首发无关。

**不属于本产品身份**

- Homebrew Cask 与 homebrew-core 收录：前者要求签名公证，后者门槛远超当前规模；两者都不因本轮努力而变得可达。
- 为覆盖 Apple 年费而对功能收费或引入订阅——与 `PRODUCT.md:15` 的「零订阅」定位冲突。若需资金，赞助模式（Pearcleaner 先例）是唯一与定位相容的路径。

### Dependencies / Assumptions

- Apple Developer Program 为 99 USD/会员年，Notarization 与 Developer ID 仅付费档提供；费用豁免要求非营利、教育或政府实体，明确排除个人与独资开发者。
- Ad-hoc 签名在 Apple Silicon 上是强制地板而非可选中间路线——完全未签名的 arm64 二进制无法执行（SIGKILL）。故「不签名」在技术上不存在，只存在「ad-hoc」与「Developer ID」之别。
- macOS 15 起 Apple 已移除右键打开覆盖 Gatekeeper 的方式；当前流程为系统设置内 4 步操作加管理员认证。
- `crates/gui/frontend/pnpm-lock.yaml` 已入库，GUI 可本地复现构建；`cargo tauri build` 已实测可产出 2.9MB dmg（沙箱内失败是 `bundle_dmg.sh` 需挂载磁盘映像所致，非真机约束）。
- 假设首发后短期内不会达到 homebrew-core 的收录门槛，故 tap 是长期而非临时方案。

---

## Planning Contract

### Key Technical Decisions

- KTD-1. **配置路径与撤销账本路径静默切换，不做迁移兼容。** 两条路径（`~/.config/mc/` 与 `~/.local/state/mc/`）都改到 `maccleaner/`，不读旧路径、不做搬迁。当前唯一用户是维护者本人，且尚未发版——兼容层是为不存在的用户付的永久成本。README 与首个 release note 明说旧路径不再被读取。

- KTD-2. **`--yes` 语义用契约测试钉住，不只改文案。** 该语义（`selected = safety != Risky && rule.preselect`）目前在 clap help、`CLAUDE.md`、`CONCEPTS.md` 三处各自复述，任一处手写都会漂。仿 `crates/core/src/rules.rs:1057` 的 `readme_example_rules_pass_gate` 手法，为 help 文案加一条与预选语义对齐的测试。`docs/solutions/security-issues/analyze-unknown-path-deletion-fail-closed.md` 记录过同一病根：同一事实在两处各自推断必然漂移。

- KTD-3. **Formula 走源码构建，必须用 `std_cargo_args(path: "crates/cli")`。** 本机 Homebrew 6.0.13 源码（`/opt/homebrew/Library/Homebrew/formula.rb:2094-2098`）显示该方法签名为 `std_cargo_args(root: prefix, path: ".", features: nil)`，生成 `--jobs N --locked --root=<prefix> --path=<path>`。`path:` 参数不是消歧而是**必需**：根 `Cargo.toml` 是 virtual manifest（无 `[package]`），实测 `--path=.` 直接报 `found a virtual manifest ... instead of a package manifest`；`cargo install --path` 不会搜索 workspace 成员。实测 `--path=crates/cli` 正确装出单一二进制（3.4MB，36 秒）。先例：`steipete/homebrew-tap` 的 `nameplate.rb` 用 `std_cargo_args(path: "linux/nameplate")`。

- KTD-6. **Formula 类名必须是 `Maccleaner`，不是 `MacCleaner`。** `Formulary.class_s`（`/opt/homebrew/Library/Homebrew/formulary.rb:449`）对单词名做 `capitalize`，故 `maccleaner` → `Maccleaner`；写成驼峰会加载失败。

- KTD-7. **README 安装说明必须包含 `brew trust`。** Homebrew 6.x 起 `HOMEBREW_REQUIRE_TAP_TRUST` 默认为真，非官方 tap 的 formula 须先信任才会被加载（`brew trust --tap snowzhaozhj/maccleaner`，已核实 `/opt/homebrew/Library/Homebrew/cmd/trust.rb` 存在）。不写这一步用户会在第一条命令就卡住。`HOMEBREW_NO_REQUIRE_TAP_TRUST` 虽是逃生口，但官方标注「不推荐且将被移除」，不建立在它上面。

- KTD-4. **release.yml 增设 `gen-rules` 漂移校验，无需引入 Node/pnpm。** `xtask/Cargo.toml` 只依赖 `mc-core`；`crates/gui/build.rs` 仅调 `tauri_build::build()`，不执行 `tauri.conf.json` 的 `beforeBuildCommand`。故该校验纯 Rust。它与 `ci.yml` 的同名门禁是同一检查跑两次，但 release 侧的价值不同：tag 可能指向未过 PR 的提交，这道校验防止 tag 打在漂移状态上。

- KTD-5. **release.yml 增设 tag 与 manifest 版本一致性校验。** 当前只用 `GITHUB_REF_NAME` 拼文件名，不校验版本。推 `v0.2.0` 而忘改 `Cargo.toml:12` 会产出名为 v0.2.0、`--version` 报 0.1.0 的二进制。首发是加这道锁的最佳时机。

### High-Level Technical Design

改名的连带失败面是本计划的主要技术风险——一处硬编码漏改会让 CI 或测试变红，且失败点与改动点相隔较远。

```mermaid
flowchart TB
  R[改名 mc → maccleaner]
  R --> B[构建标识<br/>Cargo.toml name/bin<br/>main.rs clap name]
  R --> P[两条状态路径<br/>rules.rs:216 配置<br/>history.rs:154 账本]
  R --> X[xtask 生成文案<br/>:83 :97 :101]
  R --> G[GUI 前端文案<br/>logo + cliCommand ×4]
  R --> W[workflow / justfile<br/>release.yml ×4 · justfile ×2]

  X -->|必须同提交重跑| GR[cargo run -p xtask -- gen-rules]
  GR --> RM[RULES.md]
  RM -->|git diff --exit-code| CI1[CI 漂移门禁]

  P --> T1[history.rs:387 测试<br/>断言 .local/state/mc/]
  G --> T2[format.test.ts:52,60<br/>断言 mc purge 拼接]
  RD[README 重写] --> T3[rules.rs:1057 契约测试<br/>逐字钉死示例 TOML]

  T1 --> CT[cargo test --workspace]
  T3 --> CT
  T2 --> FT[pnpm selftest]
```

三个测试是护栏而非障碍——它们正是防止文档与代码漂移的机制。实施时必须一并更新，且本地先复现 CI 门禁再提交。

### Assumptions

- 前端 `selftest` 需本地跑（`crates/gui/frontend` 下 `pnpm selftest`），CI 不覆盖 GUI。`node v24.15.0`、`pnpm`、`cargo-tauri` 均已在本机就绪。
- `gh` 已认证为 `snowzhaozhj`，具备创建 tap 仓库的权限。
- tap 仓库为新建空仓库，无历史包袱。

### Sequencing

改名类单元（U1–U4）必须串行且理想情况下落在同一提交内——`xtask` 文案与 `RULES.md` 分离提交会让中间态 CI 红。U5 起可独立推进。

---

## Implementation Units

### U1. 改名构建标识与工作流

- **Goal**：二进制与 package 名变为 `maccleaner`，所有构建/运行入口同步。
- **Requirements**：R5
- **Dependencies**：无
- **Files**：
  - `crates/cli/Cargo.toml`（`:2` package name、`:8` `[[bin]]` name）
  - `crates/cli/src/main.rs`（`:4` clap `#[command(name = ...)]`）
  - `justfile`（`:17`、`:22` 的 `-p mc`）
  - `.github/workflows/release.yml`（`:30` `-p mc`、`:37` `BIN=`、`:38` tarball 名、`:39` `tar` 参数）
  - `.github/workflows/ci.yml`（`:2` 注释）
- **Approach**：`crates/cli` 是唯一带 `[[bin]]` 的 crate，改名不影响 `mc-core`/`mc-tui`/`mc-gui` 内部标识。`xtask/src/main.rs:56-61` 的 `repo_root()` 用 `CARGO_MANIFEST_DIR` 父目录，与包名无关，无需改。
- **Test scenarios**：
  - `cargo build --workspace` 通过，产物为 `target/debug/maccleaner`。
  - `cargo run -p maccleaner -- --help` 首行用法显示 `maccleaner`，非 `mc`。
  - `just run` 与 `just cli clean --dry-run` 可用。
- **Verification**：`cargo build --workspace --all-targets` 绿；`ls target/debug/maccleaner` 存在。

### U2. 迁移两条状态路径

- **Goal**：配置路径与撤销账本路径迁到 `maccleaner/`，含面向用户的提示文案与被钉住的测试。
- **Requirements**：R6
- **Dependencies**：U1
- **Files**：
  - `crates/core/src/rules.rs`（`:216` 定义、`:213`/`:221`/`:343`/`:866` 文案与注释）
  - `crates/cli/src/commands/mod.rs`（`:16` 运行时提示）
  - `crates/core/src/history.rs`（`:154` 定义、`:3`/`:147`/`:149` 注释、`:300`/`:349` 测试路径、`:387-393` 断言默认路径的测试）
  - `crates/cli/src/commands/history.rs`（`:3` 注释）
  - `crates/gui/src/commands/undo.rs`（`:6-7` 注释）
- **Approach**：两条路径各只有一处定义（`rules.rs:216`、`history.rs:154`），其余是文案与测试。按 KTD-1 静默切换，不读旧路径。`history.rs:387` 的 `default_path_points_to_local_state` 断言 `.local/state/mc/`，必须同步改为新路径——它是路径契约的守卫，不是障碍。
- **Test scenarios**：
  - `default_path_points_to_local_state` 断言新路径后通过。
  - 在 `~/.config/maccleaner/rules.toml` 放一条合法叠加规则，`maccleaner clean --dry-run` 打印「已加载 1 条用户叠加规则」且路径显示为新路径。
  - 旧路径 `~/.config/mc/rules.toml` 存在时不被读取（无提示）。
  - Covers AE4。
- **Verification**：`cargo test -p mc-core history::` 与 `cargo test -p mc-core rules::` 全绿。

### U3. 同步 xtask 文案并重新生成 RULES.md

- **Goal**：规则透明度页的命令名与新二进制名一致，CI 漂移门禁保持绿。
- **Requirements**：R7
- **Dependencies**：U1
- **Files**：
  - `xtask/src/main.rs`（`:8` 注释、`:83`/`:97`/`:101` 生成文案）
  - `RULES.md`（`:5`/`:17`/`:30`，由上一项生成，不手改）
- **Approach**：改 `xtask` 字符串后**必须在同一提交内**跑 `cargo run -p xtask -- gen-rules` 并提交 `RULES.md`。只改一侧会让 `ci.yml:42-47` 的 `git diff --exit-code RULES.md` 失败。生成需确定性（规则顺序取自 TOML 源，home 相对路径统一还原为 `~`），这一性质本身不受改名影响。
- **Execution note**：改完先在本地跑 `cargo run -p xtask -- gen-rules && git diff --exit-code RULES.md` 复现 CI 门禁，别把失败留给 CI 发现。
- **Test scenarios**：
  - 本地 `gen-rules` 后 `git diff --exit-code RULES.md` 无差异。
  - `RULES.md` 中不再出现 `mc clean` / `mc purge` 旧名。
  - Covers AE1。
- **Verification**：`just ci` 全段通过（含漂移门禁）。

### U4. 同步 GUI 前端用户可见文案

- **Goal**：GUI 展示的 logo 与「命令行等价」出口使用新二进制名。
- **Requirements**：R5
- **Dependencies**：U1
- **Files**：
  - `crates/gui/frontend/src/App.svelte`（`:99` logo）
  - `crates/gui/frontend/src/lib/StreamingList.svelte`（`:31` 默认 `cliCommand`、`:39`/`:60` 注释）
  - `crates/gui/frontend/src/lib/format.ts`（`analyzeCommand` 拼 `mc analyze`）
  - `crates/gui/frontend/src/lib/format.test.ts`（`:52`/`:60` 断言拼接形态）
  - `crates/gui/frontend/src/routes/Uninstall.svelte`（`:334`）
  - `crates/gui/frontend/src/routes/Purge.svelte`（`:360`）
  - `crates/gui/frontend/src/routes/Orphans.svelte`（`:254`）
- **Approach**：这些是用户会复制去终端执行的命令文本，改名不同步就会给出错误命令。`format.ts` 里 `itemKey` 用字面 NUL 作分隔符（路径中不可能出现的字节，杜绝键碰撞）——与改名无关，勿动。
- **Test scenarios**：
  - `format.test.ts` 中 `mc purge` 相关断言改为新名后通过。
  - GUI 内 Purge/Uninstall/Orphans 三处「命令行等价」显示 `maccleaner <cmd>`。
  - Covers AE1（前端侧）。
- **Verification**：`crates/gui/frontend` 下 `pnpm selftest` 全绿（`crates/gui/frontend/README.md:14` 要求声明 GUI 工作完成前必须跑通）。

### U5. 加固 release 工作流

- **Goal**：发布前校验规则未漂移、tag 与 manifest 版本一致。
- **Requirements**：R1, R2
- **Dependencies**：U1, U3
- **Files**：`.github/workflows/release.yml`
- **Approach**：在打包步骤前插入两道校验。① 跑 `cargo run -p xtask -- gen-rules` 后 `git diff --exit-code RULES.md`（按 KTD-4，纯 Rust，无需 Node）。② 比对 `GITHUB_REF_NAME` 去掉 `v` 前缀后与 `Cargo.toml` 的 `workspace.package.version` 是否相等，不等则失败（KTD-5）。顺带把 `cargo test --workspace` 纳入发布前置。
- **Test scenarios**：
  - 规则源与 `RULES.md` 不一致时 workflow 失败。
  - tag `v0.2.0` 而 manifest 为 `0.1.0` 时 workflow 失败并给出可读原因。
  - 一致时正常产出 tarball、`.sha256`、attestation。
  - Covers AE2。
- **Verification**：以 `act` 或一次 dry tag 验证；至少人工核读 workflow 语法并用 `gh workflow view` 确认无解析错误。

### U6. 修正 `--yes` 语义文案并用测试钉住

- **Goal**：帮助文案与实际预选语义一致，且不再靠人工记忆维持。
- **Requirements**：R12
- **Dependencies**：U1
- **Files**：
  - `crates/cli/src/main.rs`（`:13` help 文案）
  - `crates/cli/src/main.rs` 或 `crates/cli/src/commands/mod.rs`（新增契约测试）
- **Approach**：按 KTD-2，文案改为准确表述（删除已预选项，即非 Risky），并加一条测试把 help 字符串与 `ScanItem` 的预选语义关联起来，仿 `crates/core/src/rules.rs:1057` 的做法。目的是让下次语义变化时测试先红，而非等用户发现。
- **Execution note**：先写失败的测试锁定期望文案，再改 help 字符串。
- **Test scenarios**：
  - help 文案不含「仅 safe」字样。
  - 文案与 `selected = safety != Risky && rule.preselect` 的语义一致（测试对齐两者）。
  - Covers AE5。
- **Verification**：`cargo test -p maccleaner` 绿；`maccleaner --help` 人工核读。

### U7. 重写 README 为项目门面

- **Goal**：一个陌生 Mac 开发者能仅凭 README 安装并跑通一次预览。
- **Requirements**：R8, R9, R10, R11
- **Dependencies**：U1, U2, U3, U6
- **Files**：`README.md`、`SECURITY.md`、`CLAUDE.md`、`CONCEPTS.md`、`docs/` 下新增截图资源
- **Approach**：顶部补一句话定位、安装方式（tap + 源码）、八个子命令总览（`clean`/`purge`/`analyze`/`uninstall`/`orphans`/`history`/`undo`/`doctor`）、许可与 `SECURITY.md`/`RULES.md` 入口。现有孤儿残留与用户叠加规则两段下移保留。GUI 段放真实截图 + `just gui-build` 说明 + 闸门条件（首个非维护者本人的 issue），措辞按 `PRODUCT.md:23` 反例约束——不制造焦虑、不施加付费压力，正面陈述执行质量轴（免费、开源、零遥测、快、轻、可审查），不写对立话术。
- **Execution note**：README 的用户叠加规则示例 TOML 被 `crates/core/src/rules.rs:1057` 的 `readme_example_rules_pass_gate` **逐字钉死**。重写时若改动那段示例，`cargo test` 会红——两侧必须同步。
- **Test scenarios**：
  - `readme_example_rules_pass_gate` 仍通过（示例与测试逐字一致）。
  - README 中所有命令示例为 `maccleaner`，配置路径为 `~/.config/maccleaner/`。
  - 按 README 的安装段在干净环境走一遍可成功安装。
- **Verification**：`cargo test -p mc-core rules::readme` 绿；人工按 README 走一次安装与 `clean --dry-run`。

### U8. 建立 Homebrew tap

- **Goal**：`brew tap snowzhaozhj/maccleaner && brew install maccleaner` 可用。
- **Requirements**：R3
- **Dependencies**：U1, U5
- **Files**：新仓库 `snowzhaozhj/homebrew-maccleaner`，含 `Formula/maccleaner.rb`
- **Approach**：源码构建型 formula。`url` 指向 tag 的 GitHub 源码 tarball，`sha256` 取该 tarball 的哈希，`depends_on "rust" => :build`，`system "cargo", "install", *std_cargo_args(path: "crates/cli")`（按 KTD-3，已实测）。`test do` 块对删文件工具须安全——用 `--version` 与 `--dry-run` 一类只读调用，绝不实际执行清理。`caveats` 说明需 Full Disk Access 及授权路径。
- **Test scenarios**：
  - `brew install --build-from-source snowzhaozhj/maccleaner/maccleaner` 成功。
  - `brew audit --strict --new snowzhaozhj/maccleaner/maccleaner` 无阻塞问题。
  - `brew test maccleaner` 通过，且测试过程不删除任何文件。
  - 与已安装 `midnight-commander` 共存无冲突。
  - Covers AE3。
- **Verification**：本地 `brew install --build-from-source` + `brew audit --strict` + `brew test` 三者皆过。

### U9. 修正事实漂移并补齐仓库元数据

- **Goal**：项目文档与实际结构一致；仓库具备被搜索到的条件。
- **Requirements**：R4, R13
- **Dependencies**：无
- **Files**：`CLAUDE.md`、`PRODUCT.md`
- **Approach**：`CLAUDE.md:32` 的「三个 crate 的 workspace」改为四个 crate（core/cli/tui/gui）加 `xtask`，「UI 层（CLI/TUI）共享 `mc-core`」补上 GUI。`PRODUCT.md:15` 的「（未来）GUI」改为已交付。仓库侧用 `gh repo edit` 补 description 与 topics。
- **Test scenarios**：
  - `CLAUDE.md` 与 `PRODUCT.md` 中无「三个 crate」「（未来）GUI」表述。
  - `gh repo view --json description,repositoryTopics` 返回非空。
- **Verification**：人工核读两份文档；`gh repo view` 确认元数据已设。

### U10. 打 tag 发版

- **Goal**：v0.1.0 release 上线，产物可下载校验。
- **Requirements**：R1
- **Dependencies**：U1–U9 全部完成
- **Files**：无（打 tag 操作）
- **Approach**：确认 `main` 绿、三处版本号（`Cargo.toml:12`、`crates/gui/tauri.conf.json:4`、`crates/gui/frontend/package.json:4`）均为 `0.1.0` 后打 `v0.1.0`。Release note 需明说旧配置路径不再被读取（KTD-1 的诚实交代）。
- **Test scenarios**：
  - Release 页面含 tarball、`.sha256`、attestation 三类产物。
  - 下载 tarball 后 `shasum -a 256 -c` 校验通过。
  - 解包出的二进制 `--version` 输出 `0.1.0`。
- **Verification**：`gh release view v0.1.0` 列出全部产物；本地下载校验一次。

---

## Verification Contract

| 命令 | 适用范围 | 期望 |
|---|---|---|
| `cargo build --workspace --all-targets` | U1–U6 | 绿；产物名为 `maccleaner` |
| `cargo test --workspace` | U1–U7 | 绿（含 `history.rs:387`、`rules.rs:1057` 两处契约测试） |
| `cargo clippy --workspace --all-targets -- -D warnings` | 全部 | 无警告（pedantic 全开） |
| `cargo run -p xtask -- gen-rules && git diff --exit-code RULES.md` | U3, U5 | 无差异 |
| `just ci` | U1–U6 | 全段通过（本地复现 CI） |
| `pnpm selftest`（`crates/gui/frontend`） | U4 | 全绿 |
| `brew install --build-from-source` + `brew audit --strict --new` + `brew test` | U8 | 三者皆过 |
| `gh release view v0.1.0` | U10 | tarball + sha256 + attestation 齐备 |

`just ci` 是本地复现 CI 的单一入口，它已包含构建、测试、clippy 与漂移门禁四段。GUI 前端不在 CI 覆盖内，须本地单独跑 `pnpm selftest`。

---

## Definition of Done

**全局**

- `just ci` 与 `pnpm selftest` 皆绿。
- 二进制名、两条状态路径、GUI 文案、生成物、文档六处的 `mc` 引用全部处理，无残留（按 `rg -n '\bmc\b'` 复核，排除 `mc-core`/`mc-tui`/`mc-gui` 内部标识）。
- `RULES.md` 与规则源同步，非手工编辑。
- README 可被陌生用户独立走通安装与一次预览。
- tap 可安装，且与 `midnight-commander` 共存无冲突。
- v0.1.0 release 上线，产物可校验。
- 实施中产生的探索性代码与临时脚本已清除，不留在 diff 里。

**每单元**：见各单元 Verification 字段。

---

## Sources / Research

- `.github/workflows/release.yml`、`.github/workflows/ci.yml:42-47` — 现有发布与漂移门禁的实际状态。
- `crates/core/src/rules.rs:1057` `readme_example_rules_pass_gate` — README 示例 TOML 的契约测试，重写 README 时的硬约束。
- `crates/core/src/history.rs:387-393` `default_path_points_to_local_state` — 账本路径的契约守卫。
- `/opt/homebrew/Library/Homebrew/formula.rb:2094-2098` — `std_cargo_args` 的确切签名与生成参数（本机 Homebrew 6.0.13 一手来源）。
- `docs/solutions/security-issues/user-overlay-rules-wiring.md` — 用户叠加规则的接线与防漂移手法；其中的旧配置路径在本轮后会过期，需同步更新。
- `docs/solutions/security-issues/analyze-unknown-path-deletion-fail-closed.md:51` — 「同一事实两处各自推断必然漂移」的元模式，KTD-2 的依据。
- `docs/solutions/tooling-decisions/rust-workspace-pedantic-clippy-and-release-profile.md` — 工具链假设的出处；其 allow 清单已过期（文档 13 条，实际 21 条）。
- `docs/solutions/product-decisions/differentiation-on-execution-not-opposition.md` — README 定位段的写作判据：正面陈述执行质量轴，不写对立话术。
- `docs/plans/2026-07-07-014-feat-gui-mvp-scope-plan.md:147,176` — 签名与公证在 GUI MVP 阶段即被明确挂账为后续工作。
- `docs/brainstorms/2026-06-03-macCleaner-v1-requirements.md:173` — Homebrew 作为主要分发渠道的原始需求。
- Apple 会员对比与费用豁免政策：https://developer.apple.com/support/compare-memberships/ 、https://developer.apple.com/support/membership-fee-waiver/
- Gatekeeper 覆盖方式移除公告与当前流程：https://developer.apple.com/news/?id=saqachfa 、https://support.apple.com/en-us/102445
- Homebrew 收录政策与 Cask 约束：https://docs.brew.sh/Package-Acceptance-Policy 、https://docs.brew.sh/Acceptable-Casks 、https://github.com/Homebrew/brew/issues/20755
- Tauri 对 ad-hoc 签名局限的说明：https://v2.tauri.app/distribute/sign/macos/
- Pearcleaner 的赞助模式（README 致谢赞助者承担 Apple Developer 账号费）：https://github.com/alienator88/Pearcleaner

---

## Open Questions

**Deferred to Planning**（实施时决定，不阻塞）

- OQ1. GUI 截图的取材方式与放置位置（README 内联、`docs/` 目录、或仓库 assets 分支）。倾向 `docs/` 目录以便版本管理。
- OQ2. tap 的 formula 更新是否自动化（`brew bump-formula-pr` 或 action）。首发可手工，后续按发版频率决定。
