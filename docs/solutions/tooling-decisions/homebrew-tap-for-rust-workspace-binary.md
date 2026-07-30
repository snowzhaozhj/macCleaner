---
title: "个人 Homebrew tap 分发 Rust workspace 二进制——四个卡点都不是文档首页会讲的"
date: 2026-07-30
category: tooling-decisions
module: distribution
problem_type: tooling_setup
component: rails_view
severity: medium
applies_when:
  - "把 Rust workspace 里的某个成员 crate 通过 Homebrew tap 分发"
  - "根 Cargo.toml 是 virtual manifest（只有 [workspace]、无 [package]）"
  - "写 formula 的 test do 块，而被测工具会删文件"
  - "Homebrew 6.x 下让用户从非官方 tap 安装"
tags:
  - homebrew
  - tap
  - formula
  - rust
  - cargo-workspace
  - virtual-manifest
  - std-cargo-args
  - brew-trust
---

# 个人 tap 分发 Rust workspace 二进制的四个卡点

macCleaner v0.1.0 首发走个人 tap（`snowzhaozhj/homebrew-maccleaner`）。四个卡点都是实测/读 Homebrew 源码才确认的，且都会让人先按直觉写错。本机 Homebrew 版本 `6.0.13`，源码路径以该版本为准。

## 一、`std_cargo_args` 的 `path:` 不是消歧，是必需

直觉写法：

```ruby
system "cargo", "install", *std_cargo_args      # 对 workspace 会失败
```

`std_cargo_args(root: prefix, path: ".", features: nil)`（`/opt/homebrew/Library/Homebrew/formula.rb:2094`）展开为 `--jobs N --locked --root=<prefix> --path=<path>`，默认 `path: "."`。

而**根 `Cargo.toml` 是 virtual manifest**（只有 `[workspace]`、无 `[package]`），`cargo install --path=.` 直接报 `found a virtual manifest ... instead of a package manifest`。关键在于 `cargo install --path` **不会去搜索 workspace 成员**——它要求那个路径本身就是个 package。

正确写法指向成员 crate 目录：

```ruby
system "cargo", "install", *std_cargo_args(path: "crates/cli")
```

先例：`steipete/homebrew-tap` 的 `nameplate.rb` 用 `std_cargo_args(path: "linux/nameplate")`。

## 二、formula 类名按 `capitalize`，不按驼峰

产品名是 macCleaner，直觉会写 `class MacCleaner`。**加载会失败。**

`Formulary.class_s`（`/opt/homebrew/Library/Homebrew/formulary.rb:449`）：

```ruby
def self.class_s(name)
  class_name = name.capitalize
  class_name.gsub!(/[-_.\s]([a-zA-Z0-9])/) { Regexp.last_match(1).upcase }
  # ...
end
```

`capitalize` 只大写首字母、**其余小写**；后面那次 `gsub` 只处理 `-`/`_`/`.`/空格后的字母。`maccleaner` 里没有分隔符，所以类名是 `Maccleaner`。formula 类名跟的是**命令名**的机械变换，与产品名的排版无关。

## 三、Homebrew 6.x 起非官方 tap 需要 `brew trust`

`HOMEBREW_REQUIRE_TAP_TRUST` 默认为真，非官方 tap 的 formula **不被信任就不会加载**。README 的安装步骤必须是三步：

```bash
brew tap snowzhaozhj/maccleaner
brew trust --tap snowzhaozhj/maccleaner
brew install maccleaner
```

漏掉中间那步，用户会在第一条命令后就卡住。`HOMEBREW_NO_REQUIRE_TAP_TRUST=1` 是逃生口，但官方文案明写「不推荐且将在后续版本移除」——不要把安装说明建立在它上面。

## 四、`test do` 块对删文件的工具必须全只读

被分发的是清理工具，`brew test` 若真执行清理，就是在用户机器上无提示地删东西。三条调用都收窄为只读：

```ruby
test do
  assert_match version.to_s, shell_output("#{bin}/maccleaner --version")

  # --dry-run 只扫描展示、不删除；且指向空的临时目录，连扫描面都收窄
  (testpath/"empty").mkpath
  system bin/"maccleaner", "purge", testpath/"empty", "--dry-run"

  # doctor 是纯只读权限诊断（实测退出码 0，即便读不到受保护路径）
  assert_match "Full Disk Access", shell_output("#{bin}/maccleaner doctor")
end
```

「退出码 0」这一条是实测的，不是假设的——若 `doctor` 在权限受限时非零退出，`shell_output` 会抛异常让 `brew test` 失败。凡在 formula 里断言退出码，先在本地跑一遍 `cmd >/dev/null 2>&1; echo $?`。

## 顺带：两个操作层面的坑

**`brew audit --strict` 在 sha256 是占位符时只报那一项。** 打 tag 前把 formula 先提交（sha256 留占位），audit 会给出 3 条全部指向占位符的问题——其余零问题即说明类名、依赖、test、caveats 都过了。填入真 sha256 后再跑一次得到退出码 0。这个顺序让 formula 的正确性验证不必等 tag。

**中断 `brew install` 会留下 stale flock 哨兵。** `/opt/homebrew/var/homebrew/locks/*.formula.lock` 是 0 字节文件，持有者进程死了锁也不自动释放，后续安装会报 `A ... process has already locked ...`。清理前**先确认无 brew 进程在跑**（`pgrep -f brew.rb`），再 `rm -f` 对应锁文件——不加这道确认就删锁，可能踩到真在跑的安装。

## 验证记录

- `brew install --build-from-source snowzhaozhj/maccleaner/maccleaner` 退出码 0，caveats 正常显示
- `brew audit --strict` 退出码 0，零问题
- `brew test maccleaner` 退出码 0，三条调用全只读
- `brew fetch --build-from-source` 退出码 0——与本地 `shasum -a 256` 双向核验一致
- 与 `midnight-commander` 共存实测：`mc` → GNU Midnight Commander 4.8.33，`maccleaner` → 0.1.0，无冲突（这正是改名的动机）
- 装出的二进制端到端冒烟：正确按 `package.json` 守卫剪枝识别 `node_modules`，恢复文案完整

## 未走的路

**未进 homebrew-core。** 门槛在 [Package Acceptance Policy](https://docs.brew.sh/Package-Acceptance-Policy)（**不在** Acceptable Formulae 那页——我一开始查错了页面）：

- 一般提交：「at least 30 forks, 30 watchers **or** 75 stars」——三个指标**满足其一**即可，不是全部。
- **自荐**（repository owner 提交自己的项目）：三个数字**一并三倍**——「at least 90 forks, 90 watchers or 225 stars」。
- 仓库年龄：「A code repository less than 30 days old is normally not eligible.」
- 指标必须来自 canonical upstream repo，非镜像/fork；满足了也不保证接收（维护者仍有裁量权）。

首发时全不满足，故走个人 tap。这不是过渡形态而是当前唯一可行形态——先有用户，再谈 core。
