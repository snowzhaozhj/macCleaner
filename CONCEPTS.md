# Concepts

本项目的共享领域词汇——具有项目特定含义的实体、命名流程与状态概念，供 `docs/solutions/` 与 AGENTS.md 直接引用而无需重新定义。首次以核心领域词汇播种，之后随 ce-compound / ce-compound-refresh 处理学习而累积；也欢迎直接编辑。仅作术语表，不是规格说明或杂物间。

> 本次为播种范围：磁盘分析器与清理命令域（`mc-tui` 交互层）。其余领域词汇留待后续 learning 累积或 `ce-compound-refresh` 全量播种。

## 命令 (Commands)

macCleaner 对外暴露四个顶层命令，互为对照——前三个按规则匹配"可删项"，第四个只做浏览分析、不隐含删除规则。

### Analyze（磁盘分析）
交互式磁盘空间浏览器：把某个目录树按体积可视化、可逐层下钻，用来回答"谁在占空间"。区别于其余三个清理命令——它不套用可删规则，是一个纯探索/导航视图。扫描是流式的，边扫边可导航。

### Clean
按内置规则扫描并清理系统缓存、日志、临时文件的清理命令。

### Purge
扫描并清理开发产物（依赖目录、构建输出等）的清理命令。

### Uninstall
卸载应用并清理其残留文件的清理命令。

### Orphans（反向卸载）
扫描 `~/Library` 标准子目录，找出**父应用已不存在**的 bundle-id 残留（用户装了又删的应用留下的无主残留）的清理命令。与 [Uninstall] 语义互补：Uninstall 是**正向**（给定仍安装的应用 → 找它的残留），Orphans 是**反向**（枚举残留 → 反查父应用是否还在，即正向匹配规则的补集）。三道误杀防线：① fail-closed 析取——从条目名析不出 bundle-id（不含足够 `.` 的普通目录名如 `Google`）即跳过，宁漏报不误杀；② 系统预留黑名单——`com.apple.*` 等系统/共享前缀绝不当孤儿（`RESERVED_BUNDLE_PREFIXES`，首版只硬保 Apple，其余按真机误报迭代）；③ 龄阈值——残留目录 mtime 距今不足默认 30 天则跳过（刚删可能马上重装，给缓冲期）。分级沿用应用残留 rubric（USER_DATA 子目录 → Moderate + 证据文案，其余 → Safe），但**孤儿一律 `preselect = false`（含 Safe 项）**：用户没主动选择要删、且应用已卸载但数据可能是有意保留的，故永不默认删、`--yes` 也不自动删。实现见 `crates/core/src/app_resolver.rs` 的 `scan_orphans` 与 `docs/solutions/security-issues/orphan-leftover-scan-false-positive-defenses.md`。

## GUI 信息层级 (GUI Information Layers)

### 决策面孔（Decision Face）
渐进披露的第一层：只呈现足以回答“值不值得做”的类别、规模、数量等决策信号，让用户无需阅读实现细节即可完成去留判断；会改变安全判断的风险信息仍必须在行动前显式出现。

### 审查面孔（Audit Face）
渐进披露的第二层：围绕“对象到底是什么”呈现完整身份、证据、影响、恢复方式与权威系统核对入口；它增强核对能力，但不改变风险分级、删除授权或最终动作语义。

## 安全 (Safety)

### SafetyLevel（安全等级）
对每个可删项按**两条判据串联**分级（非单轴）：先问"会不会丢不可再生数据/有价值状态"（会 → Risky，如 Docker 命名卷、Xcode Archives 的 dSYM、装好环境的 AVD）；不丢的再问"重建是否需用户主动发起且有明显耗时/打断"——需要 → Moderate（如 node_modules、target、DerivedData 冷编译），自动透明补回 → Safe（如共享/下载缓存、IDE 索引）。Safe 与 Moderate 都是零数据丢失，把它俩分开的正是这条**重建摩擦**轴；每项的具体代价再由证据文案（impact/recovery）细化。该等级驱动界面配色与形状标记（●/▲/✕）。**默认预选与等级解耦**：预选 = `safety != Risky && rule.preselect`——Safe/Moderate 默认勾选，Risky 默认不勾且删除时需 type-to-confirm；个别规则（如 `dist/build`）虽为 Moderate 但设 `preselect = false` 而不默认勾选。评级依据成文 rubric，见 `crates/core/src/models.rs` 的 `SafetyLevel` 文档注释与 `docs/brainstorms/2026-07-05-cleanup-safety-model-requirements.md`。

### Analyze 未知路径（fail-closed）
Analyze 不按清理规则筛选，用户可标记任意文件或目录；因此 `evidence_for_path(path) == None` 只表示“没有规则证据”，**不表示 Safe**。Analyze 发起删除时统一走 `deletion_evidence_for_path(s)`：仅信任随二进制审计、测试过的内置规则，用户叠加规则不能把任意路径降为 Safe/Moderate；未知路径保守归为 Risky、展示通用数据丢失与废纸篓恢复边界，并强制 type-to-confirm。多条规则同时命中时以最高风险优先、同级取最具体规则；`DirName` 还必须命中真实目录并满足 `root_markers`，不能仅凭文件名降低风险。GUI 与 TUI 必须消费这同一个核心分类入口，禁止各自设置本地 Safe fallback；真正启动删除前还要再次分类，且口令只授权确认框当时已展示为 Risky 的具体路径——任何后来升级的路径都必须先展示新证据并重新确认。

### 用户叠加规则（User Overlay Rules）
用户在 `~/.config/maccleaner/rules.toml` 追加的本地清理规则，扩展 `maccleaner clean` / `maccleaner purge` 的**扫描发现范围**，无需等待发版补规则。与内置规则的关键区别在于**信任边界**：用户规则只能让扫描"看见"更多目录，其自声明的属性（safety/preselect）**不被信任**。`scan_clean`/`scan_purge` 采用它（`clean_rules()`/`purge_rules()` + `user_rules()`），但 `deletion_evidence_for_path` 仍只信 `builtin_rules()`（见 [Analyze 未知路径]）。加载层四重护栏：① 无条件强制 `preselect = false`（永不被 `--yes`/默认勾选自动删除）；② 无条件强制 `safety = Risky`——自声明 safety 未经审计，若沿用会被 TUI `select_all_safe`（按 `safety != Risky` 全选）扫入待删集并以普通确认放行，绕过 type-to-confirm，故一律降为最保守档；③ **fail-closed**——坏 TOML 或任一条 `DirName` 规则缺 `root_markers` 守卫即整文件跳过（退化纯内置）；④ `DirName` 必配守卫（`sibling`/`inside`）。按 pattern 类型天然分流：`Exact` 归 clean 策略、`DirName` 归 purge 策略（purge 亦处理 base 目录下的 `Exact`）。成功加载时 CLI 在扫描前提示条数。

## 选择与删除 (Selection & Deletion)

### 统一标记集（Marked）
用户跨"结果列表"与"磁盘分析器"共享的同一份"待删除路径"集合。所有删除动作只作用于该集合，它是"选择"与"删除"之间的单一事实来源；标记是全局的（一处标记，各视图可见），与过滤视图相互独立。

### 移废纸篓（Trash 删除）
本产品的删除语义：命中项一律移入系统废纸篓（可恢复），不做不可逆的永久删除。删除确认框会先列出完整待删路径清单再执行。**Done 屏复述**"已移入废纸篓可恢复 / 清空废纸篓才真正释放磁盘空间"，避免用户发现磁盘空间未变而误以为工具失效。

### 匹配基路径（Base Path）
Clean 扫描流式上报 `Found` 时的**归属键**：每个清理项挂在它匹配到的规则的基路径上（根规则 = 其 `Exact` 路径，最长前缀子规则 = 子路径），而非分类名。这是删除粒度的键——若错用展示粒度的分类名做键，同根下的子规则（如"浏览器缓存" `~/Library/Caches/Google/Chrome`）会顶着父路径 `~/Library/Caches` 上报，导致同一 `PathBuf` 跨分类重复聚合、勾选耦合、计数失真。TUI 侧按 `(category, base_path)` 合并累加流式增量。

## 撤销与账本 (Undo & Ledger)

### 清理账本（Cleaning Ledger）
`~/.local/state/maccleaner/history.jsonl`：每次成功清理后**追加**一行 JSON，记录时间/命令类型/各分类回收量/成功路径，以及可确定性放回的落点映射。它是**旁路观测**，不是清理的一部分——写失败只 `warn`，绝不让清理本身报错或中断（`history::record_run`）。`O_APPEND` 只增不改：给它加改写路径会让它从观测变成第二权威，并产生「记录被删掉但文件仍在废纸篓」这类新的不一致面。

覆盖范围是有缺口的、且必须对用户声明。缺口**按命令类型划分，不按界面划分**：三面（CLI/TUI/GUI）的 clean 与 purge 都写账本；**卸载残留清理（三面）与磁盘分析器里的删除（TUI/GUI）都不写**；孤儿清理只有 GUI 写、CLI 的 `orphans` 不写（`cli/src/commands/orphans.rs` 删除后无 `record` 调用，既有缺口）。故任何"清理后都会在此累计"的笼统承诺都会被证伪——不是对某个界面的用户，而是对任何用过卸载或分析器删除的用户。

按界面划分曾经也是真的：TUI 的删除一度一条都不写（它丢弃了 `CleanReport`，而那是落点与 inode 的唯一来源），于是"能不能撤销"取决于用户从哪个界面动手，而非删了什么。补上 TUI 的 `record_run_at` 调用把这个不对等收敛成了上面那个按命令类型的统一缺口——**同一个引擎不该因入口不同而给出不同的可反悔性**。

### 确定性放回（Deterministic Restore）
按账本的落点映射把某次清理移入废纸篓的项**逐项 rename 回原址**，与「打开废纸篓让用户手动放回」相对。四条不可动摇的语义（`mc_core::restore`）：

- **Trash-only**：`--permanent` 删除不可撤销，界面绝不承诺可放回。
- **按 `run_id` 精确命中**：不用"最近一次"——账本是 CLI/GUI 共享文件，会被并发的终端清理劫持（`history::select_entry` 传 `None` 只是 CLI 无参 `undo` 的专用默认）。
- **绝不覆盖原址**：原址存在任何条目即跳过，把选择权交回用户。
- **无落点映射时降级到 Finder 手动放回**，不静默失败。

**能否放回是此刻的物理事实，不是账本字段**：`restorable` 非空只说明清理当时捕获到了落点，对已清空的废纸篓恒为真。故界面用 `restore(dry_run=true)` 只读探测（与真实放回同一套判定，不存在第二套实现），而不是自己重写一遍存在性检查。

### inode 身份证明（Inode Identity Proof）
放回走 `fs::rename`，而 **rename 保持 inode 不变**，故「原址那个文件的 inode == 账本记录的 `trashed_ino`」**证明**它就是当初被删的那个、且已被放回（`RestoreStatus::AlreadyAtOriginal`）。

这条判据存在的理由是把两个物理上相反的情形分开：「已被放回」与「废纸篓已清空」在只看落点时同值。**只判「原址存不存在」会主动骗人**——clean 删的正是缓存文件，App 下次启动几秒内就重建同名文件，于是"清空废纸篓（数据永久没了）+ App 重建"会被报成"可能已放回"，把用户往"你的东西还在"推。重建的新文件必然是不同 inode，冒充不了。同一思路也用在落点侧防 macOS 清空废纸篓后的名字复用。

剩余诚实边界：inode 号在文件删除后可被回收，故极低概率下仍可能巧合命中同一号。文案用「已放回原处」这个可证实的表述，不加「绝对」「保证」这类强化词。

### 跳过的四种物理情形（Four Physically Distinct Skips）
一次放回「没放回某项」有四种互不相同的物理原因，界面**必须分别表述**——把它们并档就是用一句话去描述它描述不了的世界：

| 状态 | 落点还在废纸篓吗 | 数据还能拿回来吗 | 对用户说什么 |
| --- | --- | --- | --- |
| `AlreadyAtOriginal` | 不在（已被移回） | 已经在原处了 | 已放回原处 |
| `SkippedTargetOccupied` | **在** | **能，手动** | 仍在废纸篓，但原位置已被占用 |
| `SkippedTrashMissing` | 不在 | 不能 | 已无法自动放回 |
| `Failed` | 未能判断 | 未知 | 探测/放回失败（**不是**「已无法放回」） |

判定顺序即物理证据链（`restore.rs` 的 `restore_one`）：落点缺失分支内比对原址 inode 分出前两行的第一与第三；能走到 `SkippedTargetOccupied` 那一行，恰恰**证明**落点 inode 校验已通过、落点还在。这条信息存在于代码路径中而**不**存在于扁平的计数投影里，故消费计数的一侧（`ProbeSummary` → `rowState`）必须把它写进注释，否则下一个人会把 `SkippedTargetOccupied` 当成「另一种没了」。

**兜底档不是"剩下的都差不多"，它是一句具体的断言**。若兜底分支要说一句有内容的话（「已不在废纸篓」），那它就不是兜底档，任何被塞进来的新状态都会借用它的断言。真正中立的表述（「未知」「无法判断」）才能收留未知情形。曾经 `SkippedTargetOccupied` 落进 `gone` 兜底档，界面于是对着仍在废纸篓的文件说「这些项已不在废纸篓」，而一条只断言「不得被当成已放回」的测试把这个错误期望钉死了——判据满足、产物撒谎（见 `docs/solutions/logic-errors/fallback-branch-asserts-what-it-cannot-know.md`）。

### 副作用后重查用代次，不用互斥（Generation over Mutex）
`if (inFlight) return` 这类 in-flight 守卫隐含假设「先到的那次就是对的」。当后一次请求是因为**世界已被自己改变**才发出的（撤销后重探、删除后重查、保存后重载），这个假设恰好相反——必须让**最后发出的**那次赢。

故此类重查带**代次**：发起时自增并记下本次代次，回写前比对；不是当前代次就丢弃结果（成功与失败两条路径都要丢，且 `finally` 里也要判代次，否则旧代会把仍在飞的新请求标成已结束）。代次变量刻意**不做成响应式状态**——它只用于识别过期响应、不参与渲染，做成 `$state` 只会让读它的 `$derived`/`$effect` 无谓重算。判据是「这次请求是不是因为我刚改变了它要观测的东西才发的」：是则它不能被在途请求挡掉，且它必须能作废在途请求的结果。

测这条护栏必须让请求**真的悬停在途**（e2e 用 deferred），否则要压的那个窗口根本没被压到（同 [施压时机—被测窗口错位](#施压时机被测窗口错位pressurewindow-misalignment)）。

## 扫描与取消 (Scanning & Cancellation)

### 协作式取消（Cooperative Cancellation）
扫描/清理不被强制中断：每次操作安装一个全新的取消标志，核心在遍历与测量循环中周期性查询它，发现置位即尽快收尾退出。取消**不改变返回类型**——被取消的扫描仍以「部分结果」正常返回（未测完的目录可能以零体积占位）；事件流一侧则在取消后丢弃残余事件。

因此取消语义对消费方是**双通道不对称**的：只信事件流的消费方天然看不到被污染的部分结果；直接采信返回值的消费方必须先检查取消标志——被取消的返回值不得写入权威状态槽或授权后续删除，这是给引擎新增消费方时的固定审视点。旧操作持有自己那份标志，后续操作安装新标志不会「反取消」仍在收尾的旧操作。

## 分发与信任 (Distribution & Trust)

### 授权钉扎（Grant Pinning）
macOS 的 TCC 为每条权限授权（如 Full Disk Access）连同申请方一起存储一个 `csreq` 签名要求 blob，授权在后续启动时须重新满足该要求才继续有效。要求的形状取决于签名方式，这决定了授权能否跨版本存活：**Developer ID 签名**记录 `certificate leaf[subject.OU]` 加 bundle identifier，与二进制内容无关，故更新后仍满足；**ad-hoc 签名**记录 `cdhash`，钉死在单个构建哈希上，而更新按定义就会改变内容，故授权必然失效。

这条约束对本产品是结构性的而非体验性的：清理功能依赖 FDA，若 GUI 以 ad-hoc 签名分发，用户每次更新后都要重走系统设置授权流程（macOS 15 起右键打开的 Gatekeeper 覆盖方式已被移除）。Keychain 的「始终允许」有完全相同的失效模式。因此「未签名也能发，只是首次打开麻烦点」是错误推断——真正的代价按发布次数累计，且落在产品的核心功能上。Apple Silicon 上 ad-hoc 是强制地板（完全未签名的 arm64 二进制会被 SIGKILL），故可选项只有 ad-hoc 与 Developer ID 之别，不存在「不签名」。

### 分发闸门（Distribution Gate）
把一项需要外部成本（如 Apple Developer Program 年费）才能解锁的分发能力，绑定到一个**可判定的采用信号**上，而非绑定到意愿或时间。存在的理由是：无触发条件的「以后再说」在实践中等于永不执行，而过早支付则是在服务一个尚不存在的用户群。闸门须公开写明（README），使推迟成为一项可被外部检验的承诺而非隐性拖延；措辞受 `PRODUCT.md` 反例约束——陈述事实，不制造焦虑、不施加付费压力。

## 派生产物的正确性 (Correctness of Derived Artifacts)

### 漂移门禁（Drift Gate）
守护派生文件与其生成源同步的 CI 检查，形状是「重跑生成器，然后 `git diff --exit-code <产物>`」。本仓库为 `RULES.md` 设了两道（`ci.yml` 与 `release.yml` 各一）；release 侧那道不是冗余，因为 tag 可能指向未过 PR 的提交。

**它的能力边界是本仓库用真实缺陷换来的知识：漂移门禁验的是「产物与生成器一致」，不是「生成器正确」。** 生成器出错时这类检查是同义反复——它拿被检验对象的产出去检验被检验对象。曾有一次两道门禁同时全绿，而 `RULES.md` 在三条 Risky 规则上宣称「默认预选 = 是」，与同页图例直接矛盾：生成器原样打印了 `rule.preselect`，漏掉运行时串联的另一条判据（`safety != Risky`），而该字段 `#[serde(default = "default_true")]` 让未写该字段的规则全为真。加第三道同构门禁不会有任何帮助。

因此派生产物有两类需要分别覆盖的性质：**同步性**由漂移门禁守；**正确性**只能由对着运行时语义的断言守（见 `xtask/src/main.rs` 的 `effective_preselect` 与其两条契约测试）。任何「不得出现 X」的断言都须配一条「Y 必须出现」的反向覆盖，否则一个瘫掉的实现就是最优解。

### 判据—产物解耦（Assertion–Artifact Decoupling）
自动化机制断言的对象与它交付的产物不是同一样东西，于是前者全绿而后者是错的。漂移门禁是这一族的一个特例（验「文件与生成器一致」而非「生成器正确」）；README 截图生成器（`crates/gui/frontend/e2e/readme.shots.ts`）是另一个：它断言 DOM 状态、交付像素。首版三条用例全绿、退出码 0，而 5 张产物里 3 张拍到了扫描中的骨架屏与 View Transition 的撕裂帧——`document.startViewTransition` 过渡期把旧帧作为伪元素覆盖层压在新 DOM 上，故基于 DOM 的等待会**正确地**立即满足，而屏幕仍是叠加态。

判断一个机制是否属于这一族，问：**它能不能绿着骗我？** 若能，加强断言的**同构**副本没有帮助（那是同义反复），要么消除解耦的成因（本例是关掉过渡本身），要么换一个维度断言（时间戳、运行时语义、正向证据）。

配套的两条纪律：**以「缺席」为条件的等待分不清「已结束」与「未开始」**，作为唯一判据即缺陷、作为正向判据之后的复核则安全；**护栏写完必须亲手攻击**——本仓曾加过一道 PNG 体积下界，实测骨架屏与正常态同为 50 KB，攻击验证后作为假护栏删除。详见 `docs/solutions/design-patterns/assertion-and-artifact-decoupled-green-lies.md`。

### 施压时机—被测窗口错位（Pressure–Window Misalignment）
[判据—产物解耦] 的时间轴同胞：断言对象**是对**的，但施加压力的那一刻，被测的瞬态窗口已经关上，于是断言的是一个从未被扰动过的系统。成因是被测行为只存在于瞬态窗口（跨帧提交前、防抖窗口内、锁释放前、事务提交前），而测试驱动器的每次控制往返本身就在推进时间或让出调度——分步驱动因此静默跳过窗口。补救不在断言侧而在**驱动侧**：把构成压力的多个动作压进同一个不可被调度打断的批次。

这条改写了「护栏写完必须亲手攻击」的结论空间：**攻击后仍通过有三种诊断，处置各不相同**——护栏本身恒真（删掉）、护栏为真而压力没进窗口（改驱动）、或判据只覆盖一半失效模式而变异恰好打在它不查的方向（补判据，见 [对账定义域错位]）。先判错会把有效护栏当假护栏删除。同理，变异只破坏了纵深防御中的一层时也会仍绿，那说明测试压迫的是守卫的合集而非单独任一处。详见 `docs/solutions/design-patterns/driver-round-trips-skip-the-window-under-test.md`。

### 对账定义域错位（Reconciliation Domain Misalignment）
两侧各自独立计数再比对时，「这两个数应当相等」这个判据的**前提**是它们覆盖同一批事件；两侧按不同粒度分批/采样，前提就不成立，此时收紧比较方式（加容差、单向改双向、在消费侧补交）一概修不好。补救是在**生产侧**对齐切分点——消费侧只能补「已交付未消化」，补不了「未交付」。

识别信号：**误差不是随机的，而是单向、且量级恰好等于某个批/窗口/分片的大小。** 由此推出容差为何是最有害的补救：能盖住错位的容差，宽度天然等于你想抓的那个故障的量级，于是判据永久沉默。对齐的前提（通常是两个常量之间的算术关系）必须写成断言，否则一次无辜的性能调优就会让判据静默退化。

配套一条反向纪律：**一个从不失败的判据，会让它名义上覆盖的数据静默腐化。** 判据收紧时暴露出一批既有数据不合规，不是新判据太严，而是旧判据无效的证据——先问「这些值是怎么在过去一直合法的」，答案会指向判据缺陷而非数据缺陷。详见 `docs/solutions/design-patterns/reconciliation-needs-a-shared-domain-not-a-tighter-comparison.md`。

