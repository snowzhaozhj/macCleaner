# macCleaner

快速、安全、零遥测的 Mac 清理工具。CLI、TUI、GUI 三层界面共享同一引擎。

磁盘被 Xcode DerivedData、node_modules、Docker 镜像、brew 缓存持续占满，但你不想为此付年费，也不想装一个比问题本身更大的工具。macCleaner 想做的就是这件事：**看清谁在占空间，安全地释放它，全程可审查。**

- **删除默认进废纸篓**——可恢复。没有静默删除：每次删除前先列出完整路径清单。
- **规则全部公开**——[全部清理规则逐条列在 RULES.md](RULES.md)，由规则源机械生成，CI 有漂移门禁保证与二进制行为一致。你不必读代码就能审计它会动哪些文件。
- **危险项永不默认勾选**——可能丢不可再生数据的项需手动输入 `delete` 二次确认。
- **零遥测**——不采集、不上报，运行时不发起任何网络请求。安全边界成文见 [SECURITY.md](SECURITY.md)。
- **轻**——CLI 二进制约 3.4 MB，GUI 约 7 MB。

![macCleaner 图形界面的清理视图：顶部显示可安全释放 20.5 GiB 与各分类占比条，下方按系统缓存 15.5 GiB、浏览器缓存 5.00 GiB 分组，底部主按钮为「移入废纸篓 · 释放 20.5 GiB」](docs/images/gui-clean.png)

## 安装

```bash
brew tap snowzhaozhj/maccleaner
brew trust --tap snowzhaozhj/maccleaner   # Homebrew 6.x 起非官方 tap 需先信任
brew install maccleaner
```

或从源码构建（需 Rust stable）：

```bash
git clone https://github.com/snowzhaozhj/macCleaner
cd macCleaner
cargo install --locked --path crates/cli
```

也可以直接下载 [Releases](https://github.com/snowzhaozhj/macCleaner/releases) 里的 tarball，附带 SHA256 校验和与 SLSA build provenance attestation。

**需要「完全磁盘访问权限」**：扫描 `~/Library` 下的缓存与日志需要它。到「系统设置 › 隐私与安全性 › 完全磁盘访问权限」为你的终端 App 打开开关。跑 `maccleaner doctor` 可随时诊断当前权限状态。

## 上手

不带子命令直接进 TUI 交互界面：

```bash
maccleaner
```

菜单里除 Clean / Uninstall / Analyze / Purge 之外还有 **History**：回看历次清理，展开某一条会实时探测它此刻还能不能放回，确认后可把那次清理的项从废纸篓移回原址（按该次运行的 ID 精确命中，不是「撤销最近一次」）。

先看不删，是任何清理命令都支持的：

```bash
maccleaner clean --dry-run
```

## 命令

| 命令 | 作用 |
| --- | --- |
| `clean` | 清理系统缓存、日志、临时文件 |
| `purge [路径]` | 清理开发产物（`node_modules`、`target`、`DerivedData` 等），默认 `~/` |
| `analyze [路径]` | 交互式浏览磁盘占用，逐层下钻找出大文件与大目录 |
| `uninstall` | 卸载应用并清理其关联残留 |
| `orphans` | 反向卸载：找出父应用已不存在的孤儿残留 |
| `history` | 查看清理历史与回收趋势 |
| `undo [run-id]` | 从废纸篓放回上次清理的项 |
| `doctor` | 诊断磁盘访问权限（只读） |

全局参数：`--dry-run`（预览不删，别名 `--preview`）、`-y/--yes`（跳过确认，只删已预选项——Risky 永不含在内）、`--permanent`（永久删除而非移废纸篓，**不可恢复**）、`--json`（结构化输出）。

## 图形界面

GUI 已经可用——Tauri 2 + Svelte 5，约 7 MB，同一套引擎与安全语义（三通道安全等级编码、Risky 需 type-to-confirm、默认移废纸篓）。

折叠态答「值不值删」，展开后换一副面孔答「它到底是什么」——完整路径、影响与恢复方式全文，以及等价的命令行出口：

![清理视图展开系统缓存分类后的审查态：三项逐条列出完整路径 /Users/tester/Library/Caches、/Users/tester/Library/Logs、/tmp，各带「安全」档标记、影响说明与恢复方式，右侧有复制路径和在 Finder 中显示按钮](docs/images/gui-clean-expanded.png)

分析视图逐层下钻磁盘占用，大文件清单跨层列出超过 100 MiB 的项，并标出它命中了哪条规则：

![分析视图：主目录占用 186 GiB，按 Library、code、Downloads、Movies 分层列出，下方大文件清单列出 Xcode_16.4.xip 7.90 GiB、screen-recording 4.30 GiB、Docker.raw 3.80 GiB，其中 Docker.raw 标记为 Docker 类别的危险项](docs/images/gui-analyze-large-files.png)

开发清理按项目根守卫扫描开发产物，只认旁边确有 `Cargo.toml`/`package.json` 的 `target`/`node_modules`：

![开发清理视图：目标目录 /Users/tester/code，可安全释放 17.7 GiB，按 Rust 12.8 GiB、Node.js 4.10 GiB、CocoaPods 780 MiB 分组，顶部显示等价命令 maccleaner purge '/Users/tester/code'](docs/images/gui-purge.png)

**但本版暂不提供预构建的 .app / .dmg**，原因值得说清楚：

macOS 的 TCC 把「完全磁盘访问」授权绑定在应用的签名要求上。经 Apple Developer ID 签名的应用，授权记录的是证书身份，更新后依然有效；而未经签名（ad-hoc）的应用，授权记录的是**单个构建的哈希值**——每次更新都会失效，用户得重新去系统设置里授权一遍。对一个核心功能依赖该权限的清理工具，这不是「首次打开麻烦一点」，而是每个版本都要重复缴纳的代价。发一个这样的 dmg，比不发更糟。

签名与公证需要 Apple Developer Program 年费（99 USD/年），而这个项目不打算为此收费或引入订阅。所以定了一个明确的条件而非含糊的「以后再说」：**收到第一个非我本人提交的 issue，就去解决签名分发。** 在那之前，想用 GUI 可以自行构建：

```bash
just gui-build   # 需 cargo-tauri、Node、pnpm
```

产物在 `target/release/bundle/`。

## 孤儿残留清理（反向卸载）

`maccleaner orphans` 扫描 `~/Library` 里**父应用已不存在**的残留——你装过又删掉的应用，
往往在 Caches / Preferences / Application Support 等目录留下没有主人的文件。

这与 `maccleaner uninstall` 互补：`uninstall` 是**正向**（选一个仍装着的应用，删它的残留）；
`orphans` 是**反向**（枚举残留，反查父应用是否还在）。

```bash
maccleaner orphans              # 列出孤儿残留 + 证据，交互勾选后移废纸篓
maccleaner orphans --dry-run    # 只预览，不删除
maccleaner orphans --json       # 结构化输出（脚本友好）
maccleaner orphans --permanent  # 永久删除而非移废纸篓（不可恢复）
```

### 安全约束

反向卸载天生比正向保守——你没有主动选择要删任何东西，是工具替你发现的：

- **一律不预选**：孤儿残留（即便安全档是 Safe）永远不默认勾选。应用虽已卸载，
  你可能有意保留其数据（例如日后重装恢复配置）。`maccleaner orphans --yes` **不会**自动删除
  任何孤儿——它会提示你去掉 `--yes` 交互指定要删的编号。
- **三道误杀防线**：① 从残留条目名析不出 bundle-id（普通目录名如 `Google`）→ 跳过；
  ② 系统预留 / 共享前缀（`com.apple.*` 等）→ 绝不当孤儿；③ 残留目录距今不足 30 天
  → 给缓冲期跳过（可能是刚删、马上要重装）。宁可漏报，不可误杀。
- **默认移废纸篓**：可恢复；`--permanent` 例外（永久、不可恢复）。

## 用户叠加规则

macCleaner 的清理规则内置于二进制、随发布审计与测试。你可以在
`~/.config/maccleaner/rules.toml` 追加**本地叠加规则**，让 `maccleaner clean` / `maccleaner purge`
扫描到内置规则未覆盖的目录——无需等待发版。

> **v0.1.0 前的本地状态不会被读取。** 首发前二进制名为 `mc`，两条状态路径相应是
> `~/.config/mc/rules.toml` 与 `~/.local/state/mc/history.jsonl`。v0.1.0 起改为
> `maccleaner/`，且**不读旧路径、不自动搬迁**——首发前没有外部用户，兼容层是为
> 不存在的用户付的永久成本。若你此前从源码跑过 `mc` 并留下这两个文件，手动移动即可：
>
> ```bash
> mv ~/.config/mc ~/.config/maccleaner
> mv ~/.local/state/mc ~/.local/state/maccleaner
> ```
>
> 不移动没有副作用：叠加规则不生效（回退到纯内置规则），旧的撤销账本读不到
> （`maccleaner undo` 只能撤销新版本产生的清理）。旧目录不会被自动删除。

### 格式

```toml
# Exact 规则：精确路径（clean 扫描采用）。
# exact 相对 $HOME；也可用 absolute 给绝对路径。
# 注：safety 字段需填写以通过解析，但用户规则运行时一律被降为 Risky（见下方安全约束），
# 故此处写什么值都不影响实际安全档。
[[rules]]
name = "mytool-cache"
description = "MyTool 缓存目录"
category = "自定义缓存"
safety = "Safe"
impact = "缓存文件，工具下次运行会重建"
recovery = "重新运行 MyTool 即自动重建"
preselect = false
patterns = [{ exact = "Library/Caches/mytool" }]

# DirName 规则：按目录名匹配（purge 扫描采用），必须配 root_markers 守卫，
# 否则整棵树按目录名误报。sibling = 同级需存在该文件；inside = 目录内需存在该文件。
[[rules]]
name = "mytool-build"
description = "MyTool 构建产物"
category = "自定义开发产物"
safety = "Moderate"
impact = "构建输出，重新构建即可再生"
recovery = "重新运行构建命令"
preselect = false
root_markers = [{ sibling = "mytool.config" }]
patterns = [{ dir_name = ".mytool-build" }]
```

### 安全约束

用户规则只扩大**扫描发现范围**，不改变本产品的删除安全模型：

- **永不预选**：无论 TOML 里写 `preselect = true` 与否，加载层一律强制
  `preselect = false`。用户规则命中项永远不会被 `--yes` 或默认勾选自动删除，
  必须在交互界面手动逐项勾选。
- **自声明 safety 一律降为 Risky**：用户规则里写的 `safety` 是**未经审计**的，加载层
  一律强制为 `Risky`。这样未审计的用户项落入最保守档——不被"全选安全项"扫入、删除
  必经 type-to-confirm，不能靠自声明 `safety = "Safe"` 绕过安全确认。（TOML 里的
  `safety` 字段仍需填写以通过解析，但运行时不被信任。）
- **不能降级删除授权**：用户规则**不能**把任意路径的删除风险降为 Safe/Moderate。
  Analyze 等任意路径删除入口只信任内置规则；未匹配内置规则的路径按 Risky 处理。
- **fail-closed**：TOML 解析失败，或任一条 `DirName` 规则缺 `root_markers` 守卫，
  整个用户规则文件被跳过（扫描退化为纯内置规则），并在日志打出原因——默认安全
  优先于"尽量加载"。
- **DirName 必配守卫**：按目录名匹配的规则必须声明 `root_markers`（`sibling` 或
  `inside`），否则整棵树按目录名匹配、误报炸裂——这条由加载门禁强制拒绝。

成功加载 ≥1 条用户规则时，`maccleaner clean` / `maccleaner purge` 会在扫描前提示"已加载 N 条
用户叠加规则"。文件不存在则静默。TUI 同样会看到用户规则命中项（带永不预选语义）。

## 开发

```bash
just              # 列出全部任务
just ci           # 本地复现 CI：构建 + 测试 + clippy + RULES.md 漂移门禁
just gui-dev      # GUI 开发模式
```

改规则后须重跑 `just gen-rules` 提交 `RULES.md`，否则 CI 漂移门禁会失败。

## 许可

[MIT](LICENSE)
