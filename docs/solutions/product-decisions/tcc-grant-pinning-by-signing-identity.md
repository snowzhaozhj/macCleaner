---
title: "TCC 按签名方式决定授权能否跨更新存活——ad-hoc 记 cdhash，每次更新都失效"
date: 2026-07-30
category: product-decisions
module: mc-gui
problem_type: platform_constraint
component: rails_view
severity: high
applies_when:
  - "Mac 应用的核心功能依赖某项 TCC 权限（完全磁盘访问、屏幕录制、辅助功能等）"
  - "在权衡「先不花钱签名，出个未签名版本 + 绕行文档」"
  - "评估未签名应用的分发渠道（Homebrew Cask、直接下载 dmg）"
  - "在 Apple Silicon 上判断「不签名」是否可行"
tags:
  - macos
  - tcc
  - code-signing
  - csreq
  - cdhash
  - developer-id
  - gatekeeper
  - homebrew-cask
  - distribution
---

# TCC 授权是按签名要求绑定的，不是按应用路径

## Context

macCleaner 的 GUI（Tauri 2 + Svelte 5）功能已完成，首发时要决定是否随发布分发。约束是**明确不花钱**（Apple Developer 年费 $99，且当时零外部用户）。

我最初提出的方案是「未签名 dmg + Gatekeeper 绕行文档」——写清怎么右键打开、怎么 `xattr -d com.apple.quarantine`，把一次性摩擦交给愿意折腾的早期用户。看起来是合理的零成本路径。

这个方案是错的，但**不是错在 UX 摩擦上**。

## 机制

macOS 的 TCC（Transparency, Consent, and Control）为每一条权限授权存一份**签名要求**（`csreq`，code signing requirement 的序列化 blob）。下次同一应用请求同一权限时，系统拿当前二进制去匹配这份 requirement——匹配则沿用已有授权，不匹配则视为一个**新的**主体，需要重新授权。

关键在于两种签名产出的 requirement 形状完全不同：

| 签名方式 | csreq 记录的内容 | 跨更新是否存活 |
| --- | --- | --- |
| Developer ID | `certificate leaf[subject.OU] = <TeamID>` + bundle id | **存活**——与构建内容无关，重新构建、改版本号都匹配 |
| ad-hoc（`codesign -s -`） | `cdhash H"<具体哈希>"` | **失效**——钉死在某一次构建上 |

`cdhash` 是代码目录哈希，改一行代码就变。所以 ad-hoc 签名的应用**每发一次更新，用户就要重新授权一次**。

对普通应用这是恼人；对一个**核心功能依赖完全磁盘访问**的清理工具，这是机制性阻断——用户每次 `brew upgrade` 之后打开，工具都会失去读 `~/Library` 的能力，回到「什么都扫不到」的状态。这不是文档能解释掉的摩擦，是功能不可用。

已在本项目自己的二进制上一手验证（`codesign -d -r- <binary>` 看 requirement 形状）。

## Apple Silicon 上「不签名」这个选项不存在

顺带纠正一个常见误解：arm64 上纯未签名的二进制会被内核直接 SIGKILL。所有分发的 Mac 二进制都至少是 ad-hoc 签名的（Xcode/cargo 构建时自动加），**ad-hoc 是强制地板，不是一个可选项**。

所以「签名 vs 不签名」的真实选项是「Developer ID vs ad-hoc」，而上面那张表说明这两者在 TCC 眼里差别是结构性的，不是程度性的。

## 分发渠道也已对未签名应用关门

Homebrew Cask 曾用 `quarantine false` stanza 和 `--no-quarantine` 让未签名应用可装。两者**都已移除**，并在 2026-09-01 停用了 632 个 Gatekeeper 校验失败的 cask。所以「未签名 GUI 走 Cask 分发」这条路在渠道层面也不通。

CLI 二进制不受影响：命令行工具走终端的权限继承（权限授给 Terminal/iTerm，而非工具本身），不涉及应用级 TCC 授权，也不过 Gatekeeper 的应用校验路径。

## 决定与理由

首发形态定为 **CLI 发布 + GUI 截图与闸门**：

- CLI 走个人 Homebrew tap 源码构建，无签名问题。
- GUI 不分发，但在 README 与 release note 里**讲清取舍**（而不是含糊说「GUI 暂未发布」），并给出自行构建的一行命令。
- 闸门条件写明：**第一位非维护者提出 GUI 需求**时再决定是否付年费。在此之前它是为零个用户付的年费。

## 可复用的判断

1. **评估「先不签名」时，先查该功能依赖的权限是怎么绑定的，而不是先算用户绕行的成本。** 绕行成本是一次性的、可用文档摊平的；授权失效是每次更新复发的、文档无法摊平的。两者不同量级。
2. **「未签名」在 Apple Silicon 上不是一个状态。** 讨论时把它替换成「ad-hoc」，很多推理会立刻改变结论。
3. **零成本路径的成本要算到「每次更新」这个频率上。** 我最初的估算隐含假设摩擦发生一次。
4. **闸门要有可观测的触发条件。** 「等有需求了再说」不可执行；「第一个非维护者 issue」可以。前者会让决定无限期悬置，后者把它变成一个会被现实推动的开关。

## 相关

- 反向的教训值得对照：另有一次是把**工具环境**的沙箱限制误当成了用户真机的约束（`cargo tauri build` 在沙箱里挂在 `bundle_dmg.sh`，实际是沙箱噪声，禁用沙箱后正常出包 2.9MB dmg）。本次方向相反——用户真机的约束（TCC 机制）必须拿真机证据核实，不能凭「应该能绕过」推断。两条合起来是同一条纪律：**先分清这个限制属于谁的环境**。
- `docs/plans/2026-07-30-029-feat-v010-release-distribution-plan.md` —— 首发计划，含本决定的完整取舍记录（KTD-1、KTD-3、KTD-6、KTD-7 均为本轮实测所得）。
