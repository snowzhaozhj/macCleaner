use mc_core::large_files::LargeFileReport;
use mc_core::models::{CleanReport, DirNode, SafetyLevel, ScanResult};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::thread;

/// TUI 应用状态机
#[derive(Debug)]
pub enum AppState {
    /// 主菜单
    Menu,
    /// 正在扫描。已发现项数/总大小不在此冗余存储，直接由 `scan_result` 派生
    /// （见 `ui::scan::render_scan_header`），避免两处计数需手动保持一致。
    Scanning {
        progress_text: String,
        rule_current: usize,
        rule_total: usize,
        rule_name: String,
    },
    /// 扫描结果展示
    Results,
    /// 正在清理
    Cleaning {
        progress_text: String,
    },
    /// 清理完成
    Done {
        message: String,
    },
    /// 磁盘分析浏览器
    Analyzing {
        /// 完整缓存树根节点
        tree_root: Arc<DirNode>,
        /// 导航路径：每个元素是 children 中的索引
        nav_path: Vec<usize>,
        /// 当前选中行
        cursor: usize,
        /// 每层的 cursor 位置缓存（用于 Backspace 恢复）
        cursor_stack: Vec<usize>,
    },
    /// 磁盘分析进行中（增量构建 + 可导航）
    AnalyzingLive {
        tree_root: DirNode,           // owned，非 Arc，正在增量构建
        nav_path: Vec<usize>,
        cursor: usize,
        cursor_stack: Vec<usize>,
        file_count: u64,              // 已发现的文件总数
        total_size: u64,              // 已累计的字节总量
        user_navigated: bool,         // 用户是否已手动导航（true 后 cursor 不再自动跟随）
        /// 从大文件清单跳转后**钉住**的目标路径（KTD2）。
        ///
        /// 增量建树期间列表按体积实时重排，只定位一次会让光标被后来长大的兄弟挤开，
        /// 用户接着按 `Space` 标记的就不是目标——正是当年一刀切封锁"按位置标记"的那个缺陷形态。
        /// 故钉住不在流式事件里改写 cursor（那条路径每个目录项都跑一次，会为高频路径加一次
        /// 排序开销），而是渲染与按键各按路径求一次**有效光标**
        /// （`ui::analyzer::effective_cursor`）。陈旧路径（已切层/已剪除）自然退化为 no-op。
        /// 解除时机：手动移动光标、进出层、进入 `Sorting`（该状态整体被替换，钉住随之消失）。
        /// "移动"以**真的发生了位移**为准：首行再按 `k`、末行再按 `j`、单子项层按 `PageDown`
        /// 被守卫或 clamp 拦住、光标一格未动时保留钉住——没有位移就没有"用户已经移开"的语义。
        /// 这条判据由 `analyzer_ops::move_cursor_to` 统一表达，十个位置入口共用
        /// （见 `boundary_noop_move_keeps_pin` 与 `every_paging_key_releases_pin_when_cursor_actually_moves`）。
        pinned_path: Option<PathBuf>,
    },
    /// 正在排序（finalize 在后台线程执行）。
    /// 排序后进入 Analyzing 恒从根开始（`nav_path`/`cursor` 归零），无需携带任何导航状态。
    Sorting,
    /// 清理历史加载中（首次进入 History 或手动刷新时的过渡态，KTD2）。
    ///
    /// 快照本身存在 `App.history`，故本变体不携带数据：`HistoryLoading → History → Undoing
    /// → HistoryLoading` 这条环路要反复经过刷新，把快照放在变体里会让每次转换都做一次
    /// `mem::replace` 搬运，而 `Undoing` 期间列表还得继续渲染在下面。与 `Results` 把结果
    /// 放在 `App.scan_result` 是同一取舍。
    HistoryLoading,
    /// 清理历史浏览（快照在 `App.history`）。
    ///
    /// 静态态：不进 `needs_animation`。行级探测的返回靠 history channel 唤醒主循环，
    /// 不需要按帧轮询——探测中的行显示静态文案而非 spinner。
    History,
    /// 正在按 `run_id` 真实放回（`fs::rename` 已在动文件）。
    ///
    /// 携带 `run_id` 而非位置：这是**授权身份**，不能在列表刷新/收缩后靠显示坐标复算
    /// （R6/R10）。q/Esc 在此态只提示进行中、不退出（R16）；程序退出走 join 而非放弃
    /// （`App::history_undo_thread`）。
    Undoing {
        run_id: String,
    },
}

/// 当前激活的命令
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveCommand {
    Clean,
    Uninstall,
    Analyze,
    Purge,
}

/// 应用主结构体
pub struct App {
    pub state: AppState,
    pub active_command: Option<ActiveCommand>,
    pub scan_result: Option<ScanResult>,
    pub clean_report: Option<CleanReport>,
    pub should_quit: bool,

    // 菜单状态
    pub menu_index: usize,

    // 结果页状态
    pub result_cursor: usize,
    /// 每个 category 的展开状态
    pub expanded: Vec<bool>,
    // Purge 路径
    pub purge_path: PathBuf,
    // 扫描取消标志
    pub cancel_flag: Arc<AtomicBool>,
    /// 后台删除线程句柄，退出前 join 用。
    ///
    /// 存在的理由是一条真实的丢账本窗口（跨模型对抗性评审发现）：`CleaningDone` 由
    /// `Cleaner::execute` 在 `Engine::clean` **内部**发出，故界面转到 Done 时删除线程尚未执行
    /// 写账本那一句。此时用户按 Ctrl+C，主循环直接 break、进程随之终止，那次清理就永远
    /// 没有账本行——文件已在废纸篓里，却撤销不了，正是本轮要消灭的那种不可反悔。
    /// 故退出路径 join 它一次，给写账本留出完成的机会。
    pub delete_thread: Option<thread::JoinHandle<()>>,
    // 全局 spinner tick（随 throttle 节奏递增，替代各页 SystemTime 计算）
    pub tick: u64,
    /// 是否显示帮助覆盖层
    pub show_help: bool,
    /// 过滤输入模式（true 时按键编辑 `filter_query`）
    pub filter_active: bool,
    /// 当前过滤词（大小写不敏感子串匹配；空串表示不过滤）
    pub filter_query: String,
    /// TUI 统一标记集：Results 与 Analyzer 共用的"待删路径"单一来源
    pub marked: HashSet<PathBuf>,
    /// 删除确认覆盖层：Some 时弹出确认框，内含待删的 (路径, 大小) 清单
    pub confirm_delete: Option<Vec<ConfirmItem>>,
    /// 含 Risky 项时的 type-to-confirm 输入缓冲（D4）。
    pub confirm_input: String,
    /// 确认框清单区的滚动偏移（可见行起点）；打开/关闭确认框时归零（KTD3）。
    pub confirm_scroll: usize,
    /// Results 发起删除时暂存的完整待删清单（含 category/size），供 Done 屏计算成功/失败
    /// 明细与分类小结（KTD6）。分析器路径走 `analyzer_return`，不用此字段。
    pub clean_request: Vec<ConfirmItem>,
    /// Done 屏的结构化清理报告；None 时 Done 退回单行 message（空扫描/错误）。
    pub done_report: Option<DoneReport>,
    /// 从磁盘分析器发起删除时暂存的树与导航状态；删除在后台线程完成后据此
    /// **剪除已删节点并原地返回分析器**，而非拆树回菜单（修复"删除后莫名退出"）。
    pub analyzer_return: Option<AnalyzerReturn>,
    /// 瞬时状态提示（如"扫描中不可标记"），渲染在底部一行，下一次按键即清除。
    pub status_message: Option<String>,
    /// 沉没成本二次确认：存在已标记项时，第一次按 q 返回菜单只置位并提示，
    /// 第二次按才真正放弃标记返回（对齐 dua 的 `pending_exit`，避免手滑丢标记）。
    pub pending_leave: bool,
    /// `AnalyzingLive` 态提交删除的暂存请求（KTD1）：live 删除须先 finalize 部分树，
    /// 故在 `confirm_accept` 暂存清单及本轮逐路径 Risky 授权，待 `SortDone` 进入稳定
    /// `Analyzing` 后再经 `start_cleaning_from_analyzer` 执行。`Some` 即表示本次 finalize
    /// 是为删除而来。
    pub pending_analyzer_delete: Option<PendingAnalyzerDelete>,
    /// 大文件清单面板（只读模态覆盖层）；`Some` 即面板打开。见 [`LargeFilePanel`]。
    pub large_files: Option<LargeFilePanel>,
    /// 账本文件路径（History 页三类后台任务共用）。
    ///
    /// 提到 `App` 上而不是在任务里各自调 `history::default_path()`，与 `purge_path` 是同一
    /// 先例与同一理由：① 它是**可配置的输入**，不是常量；② 让测试能指向 tempdir——否则任何
    /// 验证"撤销真的移动了文件"的测试都会去动开发者自己的 `~/.local/state/maccleaner/
    /// history.jsonl` 和真实废纸篓。③ 顺带让一次页面生命周期内的路径固定，不必反复解析 home。
    pub history_ledger: PathBuf,
    /// History 页的快照与逐行状态；`None` 表示尚无快照（首次进入的 `HistoryLoading` 期间）。
    ///
    /// 与 `large_files` 一样挂在 `App` 而非 `AppState` 变体里，理由见 `AppState::HistoryLoading`。
    /// **与 `marked` 完全隔离**：History 不读写它，也不进删除确认链（R14）。
    pub history: Option<HistoryView>,
    /// 列表加载/刷新的页面代次（KTD4/KTD7 的 last-issued-wins 判据）。
    ///
    /// **只增不重置**，跨"返回菜单再进来"也单调。若在 `back_to_menu` 里归零，一次在途的
    /// 旧加载（代次 1）就会与下次进入 History 后的新代次 1 撞号，旧快照于是获胜——正是
    /// 代次机制要消灭的那种陈旧回写。
    pub history_page_gen: u64,
    /// 行级探测代次（同上，只增不重置）。
    ///
    /// 与 `history_page_gen` 分开是因为二者失效域不同：刷新列表要作废所有探测，而重探
    /// 单行不该作废列表。故探测事件**两个代次都要校验**（撤销后 KTD6 递增页面代次，
    /// 由此一次性作废全部在途探测）。
    pub history_probe_gen: u64,
    /// 刚完成的撤销结果，等待主循环发起 KTD6 的整份重载时带进新视图。
    ///
    /// 存在的理由是**职责分离**：`handle_history_event` 是纯 `App` 变换（可脱离终端测试），
    /// 而重载要 spawn 线程、需要账本路径与 sender，那是主循环的活。故事件处理只把"该重载了
    /// + 这是刚才的结果"表达在状态上，由主循环消费。
    ///
    /// `HistoryView::new` 会清空 probes，所以落差左值必须在此之前就取好
    /// （见 `UndoOutcome::probed_restorable`）。
    pub pending_history_undo: Option<UndoOutcome>,
    /// 撤销线程句柄，退出前 join（R16/KTD4）。
    ///
    /// 与 `delete_thread` 同款理由但更硬：撤销正在 `fs::rename` 真移动文件，进程在中途终止
    /// 会留下"一半放回"的目录状态。只读的加载/探测线程不需要句柄——它们的结果被代次丢弃
    /// 即可，没有半完成的文件系统副作用。
    pub history_undo_thread: Option<thread::JoinHandle<()>>,
    /// 上次从清单跳转的**回程锚点**：(目标路径, 当时的清单光标)（KTD4）。
    ///
    /// 清单是可反复取用的待办队列而非一次性传送门（KD1），故 `F` 重开面板要停回上次那一项。
    /// 重开一律重算快照（KD3：已删项消失、体积与排序更新），锚点因此先按**路径**定位；
    /// 路径已不在新快照中（刚被删掉）时 clamp 到记录的**索引**，落在其原位置的相邻项（R8）。
    /// 两者缺一不可：纯路径无法表达"原位置的相邻项"，纯索引在快照变化后会指向别的文件。
    pub large_files_anchor: Option<(PathBuf, usize)>,
}

impl App {
    pub fn new() -> Self {
        Self {
            state: AppState::Menu,
            active_command: None,
            scan_result: None,
            clean_report: None,
            should_quit: false,
            menu_index: 0,
            result_cursor: 0,
            expanded: Vec::new(),
            purge_path: dirs::home_dir().unwrap_or_else(|| PathBuf::from("/")),
            cancel_flag: Arc::new(AtomicBool::new(false)),
            delete_thread: None,
            tick: 0,
            show_help: false,
            filter_active: false,
            filter_query: String::new(),
            marked: HashSet::new(),
            confirm_delete: None,
            confirm_input: String::new(),
            confirm_scroll: 0,
            clean_request: Vec::new(),
            done_report: None,
            analyzer_return: None,
            status_message: None,
            pending_leave: false,
            pending_analyzer_delete: None,
            large_files: None,
            large_files_anchor: None,
            history_ledger: mc_core::history::default_path(),
            history: None,
            history_page_gen: 0,
            history_probe_gen: 0,
            pending_history_undo: None,
            history_undo_thread: None,
        }
    }

    /// 构建扁平化的行列表，用于结果页渲染和交互
    ///
    /// 按 `SafetyLevel` 分区（Safe → Moderate → Risky），组内按分类发现(插入)顺序稳定排列
    /// （扫描前后一致，避免完成瞬间重排跳变）。每个非空分区前插入一个 Separator 标题行。
    /// 当 `filter_query` 非空时：大小写不敏感子串匹配项名，强制展开分类只显示匹配项，
    /// 跳过无匹配的分类与分区。
    pub fn build_flat_rows(&self) -> Vec<FlatRow> {
        let result = match &self.scan_result {
            Some(r) => r,
            None => return Vec::new(),
        };

        let query = self.filter_query.to_lowercase();
        let filtering = !query.is_empty();
        // 分类顺序始终按发现(插入)顺序稳定排列：扫描中不因各分类 size 增长而逐帧重排
        // (跳变)，扫描完成切到 Results 时顺序、展开态、光标全都不变——消除完成瞬间的跳变。
        let safety_order = [SafetyLevel::Safe, SafetyLevel::Moderate, SafetyLevel::Risky];
        // 每个分类的主导安全等级只算一次（此前在 3 个 safety 分区里各算一遍）。
        let dominant: Vec<SafetyLevel> =
            result.categories.iter().map(Self::dominant_safety).collect();

        let mut rows = Vec::new();
        for &level in &safety_order {
            // (0..len).filter 天然升序，即发现(插入)顺序，无需再 sort。
            let indices: Vec<usize> = (0..result.categories.len())
                .filter(|&idx| dominant[idx] == level)
                .collect();

            if indices.is_empty() {
                continue;
            }

            // 先构建该分区的行；过滤时跳过无匹配分类，最终无行则连 Separator 一起跳过
            let mut level_rows = Vec::new();
            for cat_idx in indices {
                let cat = &result.categories[cat_idx];
                let matching: Vec<usize> = if filtering {
                    (0..cat.items.len())
                        .filter(|&i| Self::item_name(&cat.items[i]).contains(&query))
                        .collect()
                } else {
                    Vec::new()
                };
                if filtering && matching.is_empty() {
                    continue;
                }
                // 过滤时强制展开以显示匹配项
                let expanded = if filtering {
                    true
                } else {
                    self.expanded.get(cat_idx).copied().unwrap_or(false)
                };
                level_rows.push(FlatRow::Category { cat_idx, expanded });
                if expanded {
                    if filtering {
                        for item_idx in matching {
                            level_rows.push(FlatRow::Item { cat_idx, item_idx });
                        }
                    } else {
                        for item_idx in 0..cat.items.len() {
                            level_rows.push(FlatRow::Item { cat_idx, item_idx });
                        }
                    }
                }
            }
            if level_rows.is_empty() {
                continue;
            }
            rows.push(FlatRow::Separator { level });
            rows.extend(level_rows);
        }
        rows
    }

    /// 当前光标所在行的详情面板内容（U5）。光标可能落在 Separator/Category/Item 任一行，
    /// 各自给出对应说明，保证任何位置都有可读内容、不 panic。
    pub fn current_detail(&self) -> DetailView {
        let rows = self.build_flat_rows();
        let (Some(row), Some(result)) = (rows.get(self.result_cursor), self.scan_result.as_ref())
        else {
            return DetailView::Empty;
        };
        match row {
            FlatRow::Separator { level } => DetailView::Level(*level),
            FlatRow::Category { cat_idx, .. } => {
                let cat = &result.categories[*cat_idx];
                DetailView::Level(Self::dominant_safety(cat))
            }
            FlatRow::Item { cat_idx, item_idx } => {
                let item = &result.categories[*cat_idx].items[*item_idx];
                DetailView::Item {
                    path: item.path.clone(),
                    safety: item.safety,
                    impact: item.impact.clone(),
                    recovery: item.recovery.clone(),
                }
            }
        }
    }

    /// 项的显示名（文件名，小写），用于过滤匹配
    fn item_name(item: &mc_core::models::ScanItem) -> String {
        item.path
            .file_name()
            .map_or_else(
                || item.path.to_string_lossy().to_string(),
                |n| n.to_string_lossy().to_string(),
            )
            .to_lowercase()
    }

    /// 过滤词变化后把光标夹回合法范围，并避开 Separator 行
    pub fn clamp_result_cursor(&mut self) {
        let rows = self.build_flat_rows();
        if rows.is_empty() {
            self.result_cursor = 0;
            return;
        }
        if self.result_cursor >= rows.len() {
            self.result_cursor = rows.len() - 1;
        }
        self.skip_separator_backward(&rows);
        self.skip_separator_forward(&rows);
    }

    /// 计算一个 category 的主导安全等级
    fn dominant_safety(cat: &mc_core::models::CategoryGroup) -> SafetyLevel {
        if cat.items.iter().any(|i| i.safety == SafetyLevel::Risky) {
            SafetyLevel::Risky
        } else if cat.items.iter().all(|i| i.safety == SafetyLevel::Safe) {
            SafetyLevel::Safe
        } else {
            SafetyLevel::Moderate
        }
    }

    /// 初始化结果页状态
    pub fn init_results(&mut self) {
        let Some(result) = self.scan_result.as_ref() else {
            return;
        };
        let cat_count = result.categories.len();
        // KTD3：预选（= safety != Risky && rule.preselect）已在扫描期随 Found 首次插入时
        // 增量播种到 marked，此处**不再重播种**——否则会冲掉用户扫描期的手动勾选/取消
        // （假反馈）。仅整理展开态与光标。
        // 保留扫描期间的展开态/光标，避免扫描完成瞬间"展开态跳变、列表回弹"。
        // resize 仅防御（Found 处理已维持 expanded.len()==categories.len() 不变式）。
        self.expanded.resize(cat_count, false);
        let rows = self.build_flat_rows();
        if !rows.is_empty() && self.result_cursor >= rows.len() {
            self.result_cursor = rows.len() - 1;
        }
        self.skip_separator_forward(&rows);
    }

    /// 光标向下移动，跳过 Separator 行
    pub fn move_cursor_down(&mut self) {
        let rows = self.build_flat_rows();
        let row_count = rows.len();
        if row_count > 0 && self.result_cursor < row_count - 1 {
            self.result_cursor += 1;
            self.skip_separator_forward(&rows);
        }
    }

    /// 光标向上移动，跳过 Separator 行
    pub fn move_cursor_up(&mut self) {
        if self.result_cursor > 0 {
            self.result_cursor -= 1;
            let rows = self.build_flat_rows();
            self.skip_separator_backward(&rows);
        }
    }

    fn skip_separator_forward(&mut self, rows: &[FlatRow]) {
        while self.result_cursor < rows.len()
            && matches!(rows[self.result_cursor], FlatRow::Separator { .. })
        {
            if self.result_cursor < rows.len() - 1 {
                self.result_cursor += 1;
            } else {
                break;
            }
        }
    }

    fn skip_separator_backward(&mut self, rows: &[FlatRow]) {
        while self.result_cursor > 0
            && matches!(rows[self.result_cursor], FlatRow::Separator { .. })
        {
            self.result_cursor -= 1;
        }
    }

    /// 向下翻页 `page` 行，落点跳过 Separator
    pub fn move_cursor_page_down(&mut self, page: usize) {
        let rows = self.build_flat_rows();
        let row_count = rows.len();
        if row_count == 0 {
            return;
        }
        self.result_cursor = (self.result_cursor + page).min(row_count - 1);
        self.skip_separator_forward(&rows);
    }

    /// 向上翻页 `page` 行，落点跳过 Separator
    pub fn move_cursor_page_up(&mut self, page: usize) {
        let rows = self.build_flat_rows();
        if rows.is_empty() {
            return;
        }
        self.result_cursor = self.result_cursor.saturating_sub(page);
        // 先向上跳过中间 Separator；若回退到起始 Separator(索引 0)则再向前跳
        self.skip_separator_backward(&rows);
        self.skip_separator_forward(&rows);
    }

    /// 跳到首行（跳过起始 Separator）
    pub fn move_cursor_top(&mut self) {
        let rows = self.build_flat_rows();
        self.result_cursor = 0;
        self.skip_separator_forward(&rows);
    }

    /// 跳到末行（末行必为 Category/Item，无需向前跳）
    pub fn move_cursor_bottom(&mut self) {
        let rows = self.build_flat_rows();
        if rows.is_empty() {
            return;
        }
        self.result_cursor = rows.len() - 1;
        self.skip_separator_backward(&rows);
    }

    /// 全选所有非 Risky 项（`a` 键）。手动全选会覆盖 preselect=false（如 dist/build 也被选中），
    /// 但 Risky 项不纳入——需用户逐项确认。
    pub fn select_all_safe(&mut self) {
        if let Some(result) = &self.scan_result {
            let paths: Vec<PathBuf> = result
                .categories
                .iter()
                .flat_map(|c| c.items.iter())
                .filter(|i| i.safety != SafetyLevel::Risky)
                .map(|i| i.path.clone())
                .collect();
            self.marked.extend(paths);
        }
    }

    /// 切换某行的选中状态（操作统一标记集 `marked`）
    pub fn toggle_selection(&mut self, row: &FlatRow) {
        match row {
            FlatRow::Separator { .. } => {}
            FlatRow::Category { cat_idx, .. } => {
                // 过滤激活时，切换分类头只作用于当前可见（匹配过滤词）的项，
                // 不波及被过滤隐藏的项——与用户在屏上所见一致。
                let query = self.filter_query.to_lowercase();
                let filtering = !query.is_empty();
                let paths: Vec<PathBuf> = self
                    .scan_result
                    .as_ref()
                    .and_then(|r| r.categories.get(*cat_idx))
                    .map(|c| {
                        c.items
                            .iter()
                            .filter(|i| !filtering || Self::item_name(i).contains(&query))
                            .map(|i| i.path.clone())
                            .collect()
                    })
                    .unwrap_or_default();
                if paths.is_empty() {
                    return;
                }
                let all_marked = paths.iter().all(|p| self.marked.contains(p));
                for p in paths {
                    if all_marked {
                        self.marked.remove(&p);
                    } else {
                        self.marked.insert(p);
                    }
                }
            }
            FlatRow::Item { cat_idx, item_idx } => {
                let path = self
                    .scan_result
                    .as_ref()
                    .and_then(|r| r.categories.get(*cat_idx))
                    .and_then(|c| c.items.get(*item_idx))
                    .map(|i| i.path.clone());
                if let Some(p) = path {
                    if !self.marked.remove(&p) {
                        self.marked.insert(p);
                    }
                }
            }
        }
    }

    /// 切换展开/折叠
    pub fn toggle_expand(&mut self, cat_idx: usize) {
        if let Some(exp) = self.expanded.get_mut(cat_idx) {
            *exp = !*exp;
        }
    }

    /// `h`/`←` 折叠：折叠光标所在分类，或把光标从子项移回其分类头（KTD4，与 Analyze 的
    /// "返回上级"最接近的二级语义）。返回 `true` 表示发生了折叠/聚焦；`false` 表示光标处
    /// 无可折叠项（已折叠的分类头 / 分隔行 / 空列表），由调用方决定根层回退（如返回菜单）。
    pub fn collapse_or_focus_category(&mut self, rows: &[FlatRow]) -> bool {
        let cat_idx = match rows.get(self.result_cursor) {
            Some(FlatRow::Item { cat_idx, .. }) => *cat_idx,
            Some(FlatRow::Category { cat_idx, expanded: true }) => *cat_idx,
            _ => return false, // 已折叠的分类头 / 分隔行 / 越界：无可折叠
        };
        if let Some(exp) = self.expanded.get_mut(cat_idx) {
            *exp = false;
        }
        // 光标移到该分类头行（折叠后子项行消失，避免光标悬空）。
        let new_rows = self.build_flat_rows();
        if let Some(pos) = new_rows
            .iter()
            .position(|r| matches!(r, FlatRow::Category { cat_idx: ci, .. } if *ci == cat_idx))
        {
            self.result_cursor = pos;
        }
        self.clamp_result_cursor();
        true
    }

    /// 获取选中项的总数量和总大小（基于统一标记集）
    pub fn selected_summary(&self) -> (usize, u64) {
        let mut count = 0;
        let mut size = 0u64;
        if let Some(result) = &self.scan_result {
            for cat in &result.categories {
                for item in &cat.items {
                    if self.marked.contains(&item.path) {
                        count += 1;
                        size += item.size;
                    }
                }
            }
        }
        (count, size)
    }

    /// 从 Results 收集已标记项的 (路径, 大小) 清单，用于删除确认
    pub fn results_delete_list(&self) -> Vec<ConfirmItem> {
        let mut list = Vec::new();
        if let Some(result) = &self.scan_result {
            for cat in &result.categories {
                for item in &cat.items {
                    if self.marked.contains(&item.path) {
                        list.push(ConfirmItem {
                            path: item.path.clone(),
                            size: item.size,
                            safety: item.safety,
                            category: item.category.clone(),
                            impact: item.impact.clone(),
                            recovery: item.recovery.clone(),
                        });
                    }
                }
            }
        }
        list
    }

    /// 待删集合是否含 Risky 项（决定确认框是否升级为 type-to-confirm，D4）。
    pub fn confirm_has_risky(&self) -> bool {
        self.confirm_delete.as_ref().is_some_and(|list| {
            list.iter().any(|i| i.safety == SafetyLevel::Risky)
        })
    }

    /// 统计"已标记但不匹配当前过滤词"的项数（过滤词为空时恒为 0）。
    ///
    /// 标记是全局的（与 dua 一致），删除作用于全部已标记项而非仅可见行。
    /// 过滤缩窄视图时，删除确认框据此显式提示：过滤视图外仍有 N 项将被一并删除，
    /// 避免"我只看到 3 行却删了 87 项"的意外（审查 F1）。
    pub fn marked_hidden_by_filter(&self) -> usize {
        if self.filter_query.is_empty() {
            return 0;
        }
        let query = self.filter_query.to_lowercase();
        let Some(result) = &self.scan_result else {
            return 0;
        };
        result
            .categories
            .iter()
            .flat_map(|c| c.items.iter())
            .filter(|i| self.marked.contains(&i.path) && !Self::item_name(i).contains(&query))
            .count()
    }

    /// 回到菜单，重置状态
    pub fn back_to_menu(&mut self) {
        self.state = AppState::Menu;
        self.active_command = None;
        self.scan_result = None;
        self.clean_report = None;
        self.expanded.clear();
        self.result_cursor = 0;
        self.filter_active = false;
        self.filter_query.clear();
        self.marked.clear();
        self.confirm_delete = None;
        self.confirm_input.clear();
        self.confirm_scroll = 0;
        self.clean_request = Vec::new();
        self.done_report = None;
        self.analyzer_return = None;
        self.status_message = None;
        self.pending_leave = false;
        self.pending_analyzer_delete = None;
        // 回程锚点属于上一轮分析会话，跨会话残留会让下次打开清单停在一个无关路径上。
        self.large_files_anchor = None;
        self.leave_history();
    }

    /// 离开 History 页：丢弃快照并**递增页面代次**作废所有在途的只读任务（KTD4）。
    ///
    /// 代次递增是这条路径的要害，不是清理的附赠：加载与探测线程仍在飞，它们回来时若代次
    /// 未变就会把历史数据写进已经切走的界面（AE8）。撤销线程**不**在此取消——它正在移动
    /// 文件，只能由 `history_undo_thread` 在退出时 join；但它的结果同样被代次挡在门外。
    ///
    /// 从 `back_to_menu` 调用，也供"在 History 页按 q"直接复用。
    pub fn leave_history(&mut self) {
        self.history = None;
        // 待重载的撤销结果属于刚离开的那一页；留着会在下次进入 History 时被当成"刚刚撤销过"
        // 而弹出一份上一轮的报告。
        self.pending_history_undo = None;
        self.history_page_gen = self.history_page_gen.wrapping_add(1);
    }

    /// KTD2 诚实披露：勾选父目录会连带其中**未勾选**的子项一并删除（size 归属已扣除、
    /// 物理包含无法扣除）。为确认框每个"含未勾选子项"的待删父项生成一条 ⚠ 警示文案。
    /// 仅 Results 模式（有 `scan_result`）适用；分析器 `collect_marked` 已剪除标记目录的子项。
    pub fn unmarked_child_disclosures(&self) -> Vec<String> {
        let (Some(list), Some(result)) = (&self.confirm_delete, &self.scan_result) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for p in list {
            let mut count = 0usize;
            let mut example: Option<&str> = None;
            for cat in &result.categories {
                for item in &cat.items {
                    if item.path != p.path
                        && item.path.starts_with(&p.path)
                        && !self.marked.contains(&item.path)
                    {
                        count += 1;
                        if example.is_none() {
                            example = Some(cat.name.as_str());
                        }
                    }
                }
            }
            if count > 0 {
                // 空分类的降级文案：分析器项自覆盖补齐轮起带核心层的来源标签
                // （`delete::analyzer_confirm_items`），故这个分支不再由它触发，保留为防御——
                // 一个空分类项渲染成空白比渲染成「该项」更差。账本侧不共用这条降级，它有
                // 自己的中立兜底（`mc_core::models::CATEGORY_UNCATEGORIZED`），因为那里既不能
                // 产出空名统计项、也不能丢掉它的体积。
                let parent = if p.category.is_empty() { "该项" } else { p.category.as_str() };
                let ex = example.unwrap_or("其他分类");
                out.push(format!(
                    "⚠ {parent} 包含 {count} 个未勾选的子项（如 {ex}），将一并删除"
                ));
            }
        }
        out
    }
}

/// History 页的一份快照及其逐行 UI 状态。
///
/// **快照而非轮询视图**（R4）：`loaded_at` 记下取样时点，界面据此标注"快照于 X"，用户按 `r`
/// 手动刷新。列表不自动跟随账本变化——账本是三面共享的 append-only 文件，自动刷新会让用户
/// 正在展开/撤销的那一行在脚下移动。
///
/// **逐行状态一律按 `run_id` 索引，绝不按位置**（R10）：刷新与收缩会改变位置，而 `run_id`
/// 是稳定身份。位置只活在 `cursor` 这一个字段里，且它是**显示坐标**。
pub struct HistoryView {
    /// 账本摘要快照（`entries` 按账本顺序 = 时间正序存储，见 `HistoryListing::entries`）。
    pub listing: crate::history::HistoryListing,
    /// 显示序 → 存储序的索引置换（KTD3）。
    ///
    /// 首版只做倒序（最新在前），但**仍显式存在**而不是让存储直接倒序：刷新、收缩与将来的
    /// 过滤都不会静默改变动作目标。所有位置动作必经 `run_id_at_display` 翻译，一律走 `.get()`，
    /// 把陈旧坐标收敛为 no-op 而非 panic 或误命中（见
    /// `docs/solutions/design-patterns/render-layer-sort-permutation-indices.md`）。
    pub display_order: Vec<usize>,
    /// 列表光标，**显示坐标**（不是 `listing.entries` 的下标）。
    pub cursor: usize,
    /// 当前展开的行，按稳定 `run_id`（单行展开：详情区只有一块，展开第二行等于收起第一行）。
    pub expanded: Option<String>,
    /// 逐 run 的探测状态。键是 `run_id`——列表刷新后仍能对号入座，且撤销后按 KTD6 整份清空。
    pub probes: HashMap<String, ProbeSlot>,
    /// 最近一次撤销的结果（含算落差所需的探测侧数字，R9）。
    pub last_undo: Option<UndoOutcome>,
    /// 快照取样时点（Unix 秒）。
    pub loaded_at: u64,
    /// 加载本身的失败信息。`load_summaries_at` 不返回 `Err`，故这里只承接后台线程 panic
    /// 被 `catch_unwind` 收敛后的报告——否则 panic 会让界面永远停在 loading。
    pub load_error: Option<String>,
}

impl HistoryView {
    /// 用一份新快照构建视图：置换取倒序（最新在前），光标归零，逐行状态全清。
    ///
    /// 撤销后的重载也走这里，故"清空全部 probe 缓存"（KTD6）是构造的自然结果而非额外一步——
    /// 相同原址可出现在多个 run，放回一个 run 会改变其他行的占用事实，逐行缓存整份失效。
    pub fn new(listing: crate::history::HistoryListing, loaded_at: u64) -> Self {
        let display_order = newest_first_order(listing.entries.len());
        Self {
            listing,
            display_order,
            cursor: 0,
            expanded: None,
            probes: HashMap::new(),
            last_undo: None,
            loaded_at,
            load_error: None,
        }
    }

    /// 显示行数（== 存储条数；置换是排列，不做过滤）。
    pub fn len(&self) -> usize {
        self.display_order.len()
    }

    /// 把显示坐标翻译成稳定 `run_id`。越界/置换陈旧一律 `None`（no-op），绝不 panic。
    ///
    /// 这是 History 页**唯一**的"位置 → 身份"入口：展开、探测、撤销全经此处。绕过它直接用
    /// `cursor` 索引 `listing.entries` 会在倒序置换下命中错误的 run——U3 的置换测试专门打这个。
    pub fn run_id_at_display(&self, display_idx: usize) -> Option<&str> {
        let stored = *self.display_order.get(display_idx)?;
        self.listing.entries.get(stored).map(|e| e.run_id.as_str())
    }

    /// 当前光标行的 `run_id`（同上，经置换翻译）。
    pub fn current_run_id(&self) -> Option<&str> {
        self.run_id_at_display(self.cursor)
    }

    /// 按显示坐标取摘要（渲染用）。
    pub fn summary_at_display(&self, display_idx: usize) -> Option<&crate::history::HistorySummary> {
        let stored = *self.display_order.get(display_idx)?;
        self.listing.entries.get(stored)
    }

    /// 光标所在行是否已展开。
    pub fn cursor_expanded(&self) -> bool {
        match (self.expanded.as_deref(), self.current_run_id()) {
            (Some(open), Some(cur)) => open == cur,
            _ => false,
        }
    }

    /// 某 run 此刻的探测状态（未探测过 → `None`）。
    pub fn probe_of(&self, run_id: &str) -> Option<&ProbeState> {
        self.probes.get(run_id).map(|slot| &slot.state)
    }

    /// 收起当前展开的行（若有），并**丢弃它的探测结论**。
    ///
    /// 维持的不变量是：**只有正在展开的那一行才可能持有探测槽位**。由此三件事同时成立：
    /// ① 折叠行不会显示任何探测结论——那是展开那一刻的时点快照，留在折叠行上会被读成当前
    ///    承诺，而用户可能已经在 Finder 里清空了废纸篓；
    /// ② 再展开必然重探（没有槽位可合并），详情区「此刻的恢复状态」这句话名副其实（R5）；
    /// ③ 收起前那次在途探测回来时 `probe_response_is_current` 判否，不会冒充新一次展开的结论。
    ///
    /// **两条收起路径都必须走这里**：显式再按一次 Enter，以及展开另一行造成的**隐式**收起。
    /// 首版只处理了显式那条，于是"展开 A 看到可放回 N 项 → 展开 B"会把 A 的旧结论一直挂在
    /// 折叠的 A 行上（第二轮跨模型评审发现）。把它收进一个方法，两条路径就无法各自漂移。
    pub fn collapse_open_row(&mut self) {
        if let Some(open) = self.expanded.take() {
            self.probes.remove(&open);
        }
    }

    /// 记下"已为 `run_id` 发出代次为 `gen` 的探测"，并把该行置为探测中。
    ///
    /// 同一次转换里既写代次又写状态，故不存在"代次更新了但状态没跟上"的中间态。
    pub fn mark_probing(&mut self, run_id: &str, gen: u64) {
        self.probes
            .insert(run_id.to_string(), ProbeSlot { gen, state: ProbeState::Probing });
    }

    /// 一条探测响应是否有资格写回：它携带的代次必须**正是该 run 最后一次发出的**那个。
    ///
    /// per-run 而非全局判据：全局代次会让"展开第二行"作废第一行仍在途的合法探测，而那次
    /// 探测的结论对第一行照样有效。撤销后的整份失效不靠这个判据达成——那走 KTD6 的
    /// 重建视图 + 页面代次递增，双重挡住旧响应。
    pub fn probe_response_is_current(&self, run_id: &str, gen: u64) -> bool {
        self.probes.get(run_id).is_some_and(|slot| slot.gen == gen)
    }

    /// 写回一条**已验代次**的探测结果。调用方须先过 `probe_response_is_current`。
    pub fn set_probe_state(&mut self, run_id: &str, gen: u64, state: ProbeState) {
        self.probes.insert(run_id.to_string(), ProbeSlot { gen, state });
    }

    /// 把光标夹回合法范围（刷新/收缩后调用）。空列表时归零。
    pub fn clamp_cursor(&mut self) {
        let last = self.len().saturating_sub(1);
        self.cursor = self.cursor.min(last);
    }
}

/// 倒序置换：显示序 0 是最新一条（存储序末项）。
///
/// 独立纯函数便于直接单测"它确实是 0..n 的一个排列且首项指向末存储位"，不必搭出整个视图。
pub fn newest_first_order(len: usize) -> Vec<usize> {
    (0..len).rev().collect()
}

/// 一行的探测槽位：状态 + 该行**最后一次发出**的探测代次。
///
/// 代次与状态同住一个槽位，是为了让"这条响应还算不算数"只有一个判据来源。分成两个并行
/// 的 `HashMap` 会多出一种失败模式：代次表更新了而状态表没有（或反之），于是一条陈旧响应
/// 恰好对上残留代次就获胜了。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeSlot {
    pub gen: u64,
    pub state: ProbeState,
}

/// 单行探测状态（R7 的五类物理事实由 `RestoreCounts` 承载，本枚举只表达"探测这件事"的进展）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeState {
    /// 探测在途。界面显示静态"探测中"，不显示任何可放回结论——时点探测不是承诺。
    Probing,
    /// 探测完成，五类计数就绪。
    Ready(crate::history::RestoreCounts),
    /// 探测失败（后台 panic 等）。文案只能说"无法判断"，绝不落入"已无法放回"这类具体断言。
    Failed(String),
}

/// 一次撤销的结果 + 算探测—执行落差所需的左值（R9）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoOutcome {
    pub run_id: String,
    pub report: crate::history::UndoReport,
    /// 撤销**之前**那次探测说的可放回项数。`None` 表示当时没有探测结论（不编造左值）。
    ///
    /// 存下来而不是撤销后再读 `probes`：KTD6 要求撤销成功即清空全部探测缓存并重载，
    /// 那之后旧探测已经不在了，落差就再也算不出来。
    pub probed_restorable: Option<usize>,
}

impl UndoOutcome {
    /// 探测—执行落差：探测说可放回 N 项、实际只恢复了 M 项时返回 `Some((N, M))`。
    ///
    /// 只在**真的有落差**时返回 `Some`，避免界面对着一致的结果也喋喋不休地"披露"。
    /// 无探测左值时返回 `None`——没有左值就没有落差可言，不拿 0 冒充。
    pub fn probe_execution_gap(&self) -> Option<(usize, usize)> {
        let probed = self.probed_restorable?;
        let restored = self.report.counts.restored;
        (probed != restored).then_some((probed, restored))
    }
}

/// 大文件清单面板：Analyze 浏览态的**只读**模态覆盖层，跨层回答「哪个单文件最大」。
///
/// 持有 [`LargeFileReport`] 的**值快照**而非树引用：进入面板时对当前树收集一次，面板内不随
/// 增量流刷新。理由是渲染层已专门做过「只为可见行构建 `ListItem`」的 O(visible) 优化，在它
/// 旁边放一个每帧对整树 O(n) 递归会直接掉帧；按值快照同时让面板与流式重排彻底解耦。
/// 代价是内容不实时——`AnalyzingLive` 下用 `at_file_count` 在标题标注快照时点，关闭再打开即刷新。
///
/// **纯只读**：面板不写 `marked`、不参与预选、不提供删除入口。`Enter` 跳到目标所在层
/// （U3）也只改导航坐标——跳转是只读导航动作，标记与删除仍只在树里发生（KD4）。
pub struct LargeFilePanel {
    pub report: LargeFileReport,
    /// 清单内的光标（显示序 = 存储序，报告本身已降序，无置换层）。
    pub cursor: usize,
    /// 快照时已发现的文件数；`None` 表示快照自已 finalize 的完整树（无需标注时点）。
    pub at_file_count: Option<u64>,
}

impl LargeFilePanel {
    pub fn new(report: LargeFileReport, at_file_count: Option<u64>) -> Self {
        Self { report, cursor: 0, at_file_count }
    }

    fn len(&self) -> usize {
        self.report.files.len()
    }

    pub fn cursor_up(&mut self, step: usize) {
        self.cursor = self.cursor.saturating_sub(step);
    }

    pub fn cursor_down(&mut self, step: usize) {
        // 空清单时 len()-1 会下溢，故先经 saturating_sub 取上界再 min。
        let last = self.len().saturating_sub(1);
        self.cursor = (self.cursor + step).min(last);
    }

    pub fn cursor_top(&mut self) {
        self.cursor = 0;
    }

    pub fn cursor_bottom(&mut self) {
        self.cursor = self.len().saturating_sub(1);
    }
}

/// 分析器删除的返回上下文：删除在后台线程执行期间暂存整棵树与光标位置，
/// 完成后剪除 `deleted` 中的路径、修正各层大小，再恢复到暂存的导航位置。
pub struct AnalyzerReturn {
    pub tree: Arc<DirNode>,
    pub nav_path: Vec<usize>,
    pub cursor: usize,
    pub cursor_stack: Vec<usize>,
    pub deleted: Vec<PathBuf>,
    /// 本轮删除是否来自 `AnalyzingLive`（扫描期）。
    ///
    /// live 删除必经 finalize，而 `finish_sorting` 把导航重置为根（`children` 已重排，
    /// discovery-order 索引失效）——用户在深层标记完提交，回来却在根层。KD8 把"按路径恢复
    /// 层级"留作 Deferred，本字段只承担 R17 的**披露**：完成文案明说已回到根层，
    /// 不让导航静默跳走。稳定态删除原地恢复导航，故不追加该说明。
    ///
    /// 在**消费** `pending_analyzer_delete` 的调用点判定（`finish_sorting` 只由 Sorting 进入，
    /// 而 Sorting 只由 `AnalyzingLive` 进入），不在 `PendingAnalyzerDelete` 里冗余存一份。
    pub from_live: bool,
}

/// live Analyze 跨后台 finalize 保存的原子删除请求。授权绑定到确认框中当时确为 Risky
/// 的路径；若另一条路径在 finalize 期间升级为 Risky，最终复核必须重新展示证据。
pub struct PendingAnalyzerDelete {
    pub items: Vec<(PathBuf, u64)>,
    pub confirmed_risky_paths: HashSet<PathBuf>,
}

/// 扁平化的行类型，用于结果列表渲染
#[derive(Debug, Clone)]
pub enum FlatRow {
    /// 风险分区标题行（不可选中）
    Separator { level: SafetyLevel },
    /// 分类头部行
    Category { cat_idx: usize, expanded: bool },
    /// 文件项行
    Item { cat_idx: usize, item_idx: usize },
}

/// 删除确认框的单项：携带 safety/impact/recovery 以支持 Risky 强调与证据展示（U7/R9），
/// 并携带 category 以支持非 Risky 项按分类汇总（KTD3）。分析器发起的删除无规则分类，category 为空。
#[derive(Debug, Clone)]
pub struct ConfirmItem {
    pub path: PathBuf,
    pub size: u64,
    pub safety: SafetyLevel,
    pub category: String,
    pub impact: String,
    pub recovery: String,
}

/// Done 屏的结构化清理报告（KTD6）：成功/失败明细 + 分类小结，取代旧的单行文案。
/// 从"暂存的待删清单"与"CleaningDone 回报的成功路径"派生，不新增冗余存储。
#[derive(Debug, Clone)]
pub struct DoneReport {
    /// 实际释放字节（移入废纸篓的成功项之和）
    pub freed: u64,
    /// 成功项数
    pub succeeded: usize,
    /// 失败项路径（请求删除但未出现在成功清单中的项，权限/占用/SIP 等）
    pub failed_paths: Vec<PathBuf>,
    /// 成功项按分类小结：(分类名, 项数, 大小)，按发现顺序稳定
    pub categories: Vec<(String, usize, u64)>,
}

impl DoneReport {
    /// 由暂存待删清单 `request` 与成功路径 `deleted` 派生报告。
    pub fn from_request(request: &[ConfirmItem], freed: u64, deleted: &[PathBuf]) -> Self {
        let deleted_set: HashSet<&PathBuf> = deleted.iter().collect();
        let failed_paths: Vec<PathBuf> = request
            .iter()
            .filter(|i| !deleted_set.contains(&i.path))
            .map(|i| i.path.clone())
            .collect();
        // 分类小结：仅统计成功项，保持首次出现顺序。
        let mut categories: Vec<(String, usize, u64)> = Vec::new();
        for item in request.iter().filter(|i| deleted_set.contains(&i.path)) {
            // 与 `pending_child_warnings` 同款降级，同一个理由：分析器项现在带来源标签，
            // 这里保留为防御。Done 屏的分类小结与账本的 `categories` 是两套独立投影，
            // 后者的空分类兜底在 `mc_core::history::HistoryEntry::from_report`。
            let label = if item.category.is_empty() { "待删项" } else { item.category.as_str() };
            if let Some(entry) = categories.iter_mut().find(|(name, _, _)| name == label) {
                entry.1 += 1;
                entry.2 += item.size;
            } else {
                categories.push((label.to_string(), 1, item.size));
            }
        }
        Self {
            freed,
            succeeded: deleted.len(),
            failed_paths,
            categories,
        }
    }
}

/// 结果页详情面板内容（U5）：随光标位置给出可读说明。
#[derive(Debug, Clone)]
pub enum DetailView {
    /// 无扫描结果或空列表
    Empty,
    /// 光标在分区/分类行：展示该等级的 rubric 一句话
    Level(SafetyLevel),
    /// 光标在文件项：展示该项完整路径 + 影响与恢复方式（evidence 为空则显示占位）
    Item {
        path: PathBuf,
        safety: SafetyLevel,
        impact: String,
        recovery: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_core::models::{CategoryGroup, ScanItem, ScanResult};

    /// 构造一个含单个分类（Logs/Caches/tmp 三项，均 Safe）的 App，供过滤相关测试复用。
    fn app_with_logs_caches_tmp() -> App {
        let items = vec![
            ScanItem::new(PathBuf::from("/a/Logs"), 100, SafetyLevel::Safe, "cache".into()),
            ScanItem::new(PathBuf::from("/a/Caches"), 200, SafetyLevel::Safe, "cache".into()),
            ScanItem::new(PathBuf::from("/a/tmp"), 300, SafetyLevel::Safe, "cache".into()),
        ];
        let cat = CategoryGroup::new("cache".into(), items);
        let mut app = App::new();
        app.scan_result = Some(ScanResult::from_categories(vec![cat]));
        app.expanded = vec![true];
        app
    }

    /// 构造混合安全级别的 App（Safe / Moderate / Risky / preselect=false 各一）。
    fn app_mixed_safety() -> App {
        let items = vec![
            ScanItem::new(PathBuf::from("/x/cache"), 10, SafetyLevel::Safe, "c".into()),
            ScanItem::new(PathBuf::from("/x/node_modules"), 20, SafetyLevel::Moderate, "c".into()),
            ScanItem::new(PathBuf::from("/x/docker"), 30, SafetyLevel::Risky, "c".into()),
            ScanItem::new(PathBuf::from("/x/build"), 40, SafetyLevel::Moderate, "c".into())
                .with_preselect(false),
        ];
        let cat = CategoryGroup::new("c".into(), items);
        let mut app = App::new();
        app.scan_result = Some(ScanResult::from_categories(vec![cat]));
        app.expanded = vec![true];
        app
    }

    #[test]
    fn results_delete_list_carries_safety_and_evidence() {
        let items = vec![
            ScanItem::new(PathBuf::from("/x/docker"), 30, SafetyLevel::Risky, "Docker".into())
                .with_evidence("卷内数据丢失".into(), "不可恢复".into()),
            ScanItem::new(PathBuf::from("/x/nm"), 20, SafetyLevel::Moderate, "Node.js".into()),
        ];
        let cat = CategoryGroup::new("c".into(), items);
        let mut app = App::new();
        app.scan_result = Some(ScanResult::from_categories(vec![cat]));
        app.marked.insert(PathBuf::from("/x/docker"));
        app.marked.insert(PathBuf::from("/x/nm"));

        let list = app.results_delete_list();
        let docker = list.iter().find(|i| i.path.ends_with("docker")).unwrap();
        assert_eq!(docker.safety, SafetyLevel::Risky);
        assert_eq!(docker.impact, "卷内数据丢失");
        assert_eq!(docker.recovery, "不可恢复");

        app.confirm_delete = Some(list);
        assert!(app.confirm_has_risky(), "含 Docker(Risky) 应触发 type-to-confirm");
    }

    #[test]
    fn confirm_has_risky_false_without_risky() {
        let mut app = App::new();
        app.confirm_delete = Some(vec![ConfirmItem {
            path: PathBuf::from("/x/nm"),
            size: 1,
            safety: SafetyLevel::Moderate,
            category: "c".into(),
            impact: String::new(),
            recovery: String::new(),
        }]);
        assert!(!app.confirm_has_risky());
    }

    #[test]
    fn current_detail_resolves_item_and_level_rows() {
        let items = vec![ScanItem::new(PathBuf::from("/x/nm"), 20, SafetyLevel::Moderate, "c".into())
            .with_evidence("依赖被清空".into(), "npm install".into())];
        let cat = CategoryGroup::new("c".into(), items);
        let mut app = App::new();
        app.scan_result = Some(ScanResult::from_categories(vec![cat]));
        app.expanded = vec![true];

        let rows = app.build_flat_rows();
        // 光标落在 Item 行 → DetailView::Item 带 impact/recovery
        let item_idx = rows
            .iter()
            .position(|r| matches!(r, FlatRow::Item { .. }))
            .expect("应有 Item 行");
        app.result_cursor = item_idx;
        match app.current_detail() {
            DetailView::Item { impact, recovery, safety, .. } => {
                assert_eq!(safety, SafetyLevel::Moderate);
                assert_eq!(impact, "依赖被清空");
                assert_eq!(recovery, "npm install");
            }
            other => panic!("Item 行应返回 DetailView::Item，实际 {other:?}"),
        }

        // 光标落在分区/分类行 → DetailView::Level，不 panic
        let sep_idx = rows
            .iter()
            .position(|r| matches!(r, FlatRow::Separator { .. }))
            .expect("应有 Separator 行");
        app.result_cursor = sep_idx;
        assert!(matches!(app.current_detail(), DetailView::Level(_)));

        // 无扫描结果 → Empty
        let empty = App::new();
        assert!(matches!(empty.current_detail(), DetailView::Empty));
    }

    #[test]
    fn init_results_does_not_clobber_scan_time_marks() {
        // KTD3：预选改在扫描期随 Found 播种；init_results 不再重播种，
        // 保留用户扫描期的手动勾选/取消，完成瞬间不冲掉（消除假反馈）。
        let mut app = app_mixed_safety();
        // 模拟扫描期标记状态：保留一个预选项、手动加入一个 preselect=false 项、
        // 手动取消一个本会预选的 Moderate 项（未加入 marked）。
        app.marked.insert(PathBuf::from("/x/cache"));
        app.marked.insert(PathBuf::from("/x/build"));
        app.init_results();
        assert!(app.marked.contains(&PathBuf::from("/x/cache")), "手动保留项应在");
        assert!(app.marked.contains(&PathBuf::from("/x/build")), "手动加入项应保留（preselect=false 也不被剔除）");
        assert!(
            !app.marked.contains(&PathBuf::from("/x/node_modules")),
            "被取消的预选不应被重播回"
        );
        assert!(!app.marked.contains(&PathBuf::from("/x/docker")), "Risky 不应出现");
    }

    #[test]
    fn select_all_safe_includes_moderate_and_preselect_false_but_not_risky() {
        // `a` 键手动全选：覆盖 preselect=false（build 也选中），但仍排除 Risky。
        let mut app = app_mixed_safety();
        app.select_all_safe();
        assert!(app.marked.contains(&PathBuf::from("/x/cache")));
        assert!(app.marked.contains(&PathBuf::from("/x/node_modules")));
        assert!(app.marked.contains(&PathBuf::from("/x/build")), "手动全选应含 build");
        assert!(!app.marked.contains(&PathBuf::from("/x/docker")), "Risky 仍不选");
    }

    #[test]
    fn marked_hidden_by_filter_counts_only_marked_and_nonmatching() {
        let mut app = app_with_logs_caches_tmp();
        // 三项全标记
        app.marked.insert(PathBuf::from("/a/Logs"));
        app.marked.insert(PathBuf::from("/a/Caches"));
        app.marked.insert(PathBuf::from("/a/tmp"));

        // 无过滤：恒为 0
        assert_eq!(app.marked_hidden_by_filter(), 0);

        // 过滤 "log"：仅 Logs 可见，Caches/tmp 已标记但被隐藏 → 2
        app.filter_query = "log".into();
        assert_eq!(app.marked_hidden_by_filter(), 2);

        // 大小写不敏感
        app.filter_query = "LOG".into();
        assert_eq!(app.marked_hidden_by_filter(), 2);

        // 过滤词命中全部已标记项 → 0（"a" 不在名字里，但都在路径 file_name 中？不含）
        app.filter_query = "s".into(); // Logs/Caches 含 s，tmp 不含 → tmp 隐藏且已标记 → 1
        assert_eq!(app.marked_hidden_by_filter(), 1);
    }

    #[test]
    fn marked_hidden_by_filter_ignores_unmarked_and_empty_scan() {
        let mut app = app_with_logs_caches_tmp();
        // 仅标记 Logs（可见），Caches/tmp 未标记 → 隐藏项里没有已标记的 → 0
        app.marked.insert(PathBuf::from("/a/Logs"));
        app.filter_query = "log".into();
        assert_eq!(app.marked_hidden_by_filter(), 0);

        // scan_result 为 None → 0
        let mut empty = App::new();
        empty.filter_query = "log".into();
        empty.marked.insert(PathBuf::from("/a/Logs"));
        assert_eq!(empty.marked_hidden_by_filter(), 0);
    }

    #[test]
    fn toggle_category_filtered_affects_only_visible_items() {
        let mut app = app_with_logs_caches_tmp();
        app.filter_query = "log".into(); // 仅 Logs 匹配可见
        let row = FlatRow::Category { cat_idx: 0, expanded: true };

        // 切换分类头：仅标记可见的 Logs，不波及隐藏的 Caches/tmp
        app.toggle_selection(&row);
        assert!(app.marked.contains(&PathBuf::from("/a/Logs")));
        assert!(!app.marked.contains(&PathBuf::from("/a/Caches")));
        assert!(!app.marked.contains(&PathBuf::from("/a/tmp")));

        // 再次切换：Logs 取消
        app.toggle_selection(&row);
        assert!(!app.marked.contains(&PathBuf::from("/a/Logs")));
    }

    #[test]
    fn collapse_or_focus_from_item_collapses_and_focuses_head() {
        // U6/KTD4：光标在子项按 h → 折叠父分类并把光标移回分类头。
        let mut app = app_with_logs_caches_tmp(); // expanded=[true]
        let rows = app.build_flat_rows();
        let item_pos = rows.iter().position(|r| matches!(r, FlatRow::Item { .. })).unwrap();
        app.result_cursor = item_pos;
        assert!(app.collapse_or_focus_category(&rows), "应发生折叠");
        assert!(!app.expanded[0], "父分类应折叠");
        let new_rows = app.build_flat_rows();
        assert!(
            matches!(new_rows[app.result_cursor], FlatRow::Category { .. }),
            "光标应落在分类头"
        );
    }

    #[test]
    fn collapse_or_focus_on_collapsed_head_is_noop() {
        // 已折叠的分类头无可折叠 → 返回 false，交调用方决定根层回退。
        let mut app = app_with_logs_caches_tmp();
        app.expanded = vec![false];
        let rows = app.build_flat_rows();
        let head_pos = rows.iter().position(|r| matches!(r, FlatRow::Category { .. })).unwrap();
        app.result_cursor = head_pos;
        assert!(!app.collapse_or_focus_category(&rows), "已折叠头应返回 false");
    }

    #[test]
    fn collapse_or_focus_on_expanded_head_collapses() {
        let mut app = app_with_logs_caches_tmp(); // expanded=[true]
        let rows = app.build_flat_rows();
        let head_pos = rows.iter().position(|r| matches!(r, FlatRow::Category { .. })).unwrap();
        app.result_cursor = head_pos;
        assert!(app.collapse_or_focus_category(&rows));
        assert!(!app.expanded[0], "展开的分类头按 h 应折叠");
    }

    #[test]
    fn toggle_category_unfiltered_affects_all_items() {
        let mut app = app_with_logs_caches_tmp();
        let row = FlatRow::Category { cat_idx: 0, expanded: false };
        app.toggle_selection(&row);
        assert_eq!(app.marked.len(), 3);
        app.toggle_selection(&row);
        assert_eq!(app.marked.len(), 0);
    }
}
