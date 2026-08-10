mod analyzer_ops;
mod app;
mod command;
mod delete;
mod event;
mod history;
mod keymap;
mod mouse;
mod progress;
mod reporter;
mod theme;
mod throttle;
mod ui;

pub use delete::CONFIRM_TOKEN;

use std::collections::HashSet;

use app::{App, AppState, FlatRow};
use event::EventHandler;

use anyhow::Result;
use crossbeam_channel::Receiver;
use crossterm::event::{
    DisableMouseCapture, EnableMouseCapture, KeyCode, KeyModifiers, MouseEvent,
};
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use crossterm::ExecutableCommand;
use ratatui::layout::Rect;
use mc_core::models::DirNode;
use mc_core::IncrementalTreeBuilder;
use mc_core::progress::{AnalyzeEvent, ProgressEvent};
use std::io::{self, stdout, BufWriter};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// 翻页/Ctrl+d/Ctrl+u 一次移动的行数
pub(crate) const PAGE_STEP: usize = 10;

/// 确认清单每项估算渲染行数——滚动上界 = 项数 × 此值（粗 clamp，防按住/滚过头后空滚）。
/// 键盘与鼠标 confirm 滚动共用此常量，避免两处魔法值漂移（每 Risky 项 ≤4 视觉行、每分类 ≤5 行）。
pub(crate) const CONFIRM_ROWS_PER_ITEM: usize = 5;

// ===== 导航辅助函数 =====

// ===== 核心运行逻辑 =====

pub fn run() -> Result<()> {
    // 读取 NO_COLOR 等主题环境变量（一次性）
    theme::init();

    // 设置 panic hook：确保终端在 panic 时恢复
    let original_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        // 先关鼠标捕获再离开备用屏，与初始化逆序；不还原会残留捕获污染外层 shell。
        let _ = stdout().execute(DisableMouseCapture);
        let _ = stdout().execute(LeaveAlternateScreen);
        original_hook(info);
    }));

    // 初始化终端
    enable_raw_mode()?;
    stdout().execute(EnterAlternateScreen)?;
    // 开启鼠标捕获：由应用自处理滚轮/点击，跨终端行为一致（否则终端把滚动翻译成方向键爆发）。
    stdout().execute(EnableMouseCapture)?;

    let backend =
        ratatui::backend::CrosstermBackend::new(BufWriter::with_capacity(8192, stdout()));
    let mut terminal = ratatui::Terminal::new(backend)?;

    let result = run_app(&mut terminal);

    // 恢复终端（与初始化逆序：先关捕获，再离开备用屏）
    disable_raw_mode()?;
    stdout().execute(DisableMouseCapture)?;
    stdout().execute(LeaveAlternateScreen)?;

    result
}

fn needs_animation(app: &App) -> bool {
    matches!(
        app.state,
        AppState::Scanning { .. } | AppState::Cleaning { .. }
        | AppState::AnalyzingLive { .. } | AppState::Sorting
        // History 的两个过渡态要转 spinner；浏览态 `History` 刻意**不在**此列——
        // 它是静态视图，行级探测的返回靠 history channel 唤醒阻塞 select，
        // 不需要按帧轮询（探测中的行显示静态文案，见 ui/history.rs）。
        | AppState::HistoryLoading | AppState::Undoing { .. }
    )
}

enum SelectResult {
    Key(crossterm::event::KeyEvent),
    Mouse(MouseEvent),
    Progress(ProgressEvent),
    Analyze(AnalyzeEvent),
    SortDone(std::result::Result<DirNode, crossbeam_channel::RecvError>),
    History(history::HistoryEvent),
    Timeout,
}

/// 消费后台 finalize 的稳定树，并在需要时继续执行 live Analyze 暂存的删除请求。
/// 抽成单一转换点后，状态恢复与执行前风险复核可在不启动终端事件循环的情况下回归测试。
fn finish_sorting(app: &mut App, sorted_tree: DirNode, events: &EventHandler) {
    if let AppState::Sorting = std::mem::replace(&mut app.state, AppState::Menu) {
        // finalize() 重排了 children，实时态的 discovery-order 索引已失效，故导航重置为根。
        app.state = AppState::Analyzing {
            tree_root: Arc::new(sorted_tree),
            nav_path: Vec::new(),
            cursor: 0,
            cursor_stack: Vec::new(),
        };
        if let Some(pending) = app.pending_analyzer_delete.take() {
            // from_live = true：能走到这里的 pending 必来自 `AnalyzingLive`（Sorting 只由 live
            // 进入），而上面刚把导航重置为根——完成文案要据此披露已回到根层（R17/U4）。
            delete::start_cleaning_from_analyzer(
                app,
                &pending.items,
                &pending.confirmed_risky_paths,
                events,
                true,
            );
        }
    }
}

/// 消费一条 History 事件，并在撤销刚完成时接上 KTD6 的**整份重载**。
///
/// 拆成这个薄壳的理由是职责分离：`history::handle_history_event` 是纯 `App` 变换（可脱离
/// 终端与线程测试），它只把"该重载了"表达为 `pending_history_undo` + `HistoryLoading`；
/// 真正 spawn 加载线程需要 sender，是主循环的活。两段拼在这里，顺序不可换——必须先让
/// 事件处理取走落差左值（撤销前那次探测的结论），再重载把 probes 清空。
fn handle_history_event_and_reload(app: &mut App, evt: history::HistoryEvent, events: &EventHandler) {
    history::handle_history_event(app, evt);
    // `pending_history_undo` 有值 + 已进入 HistoryLoading，即"撤销刚完成、等着重载"。
    //
    // 重载域是**整份快照而不是当前行**（KTD6）：同一原址可被反复清理，放回一个 run 会占住
    // 原址，使引用同一路径的其他行从"可放回"变成"原址占用"。走 `refresh_history` 即达成
    // ——它递增页面代次（作废所有在途探测）并重建视图，而 `HistoryView::new` 天然清空
    // `probes`，故"清缓存"是重建的结果而非额外一步。
    if app.pending_history_undo.is_some() && matches!(app.state, AppState::HistoryLoading) {
        history::refresh_history(app, events.history_sender());
    }
}

fn run_app(
    terminal: &mut ratatui::Terminal<ratatui::backend::CrosstermBackend<BufWriter<io::Stdout>>>,
) -> Result<()> {
    let mut app = App::new();
    let events = EventHandler::new();

    // 事件循环单独一层 + `catch_unwind`，为的是让"等写文件系统的线程收尾"覆盖**所有**出口：
    // 正常 break、`?` 提前返回、以及主线程 panic。三者都能在恢复线程逐项 `fs::rename` 的中途
    // 结束进程，留下"一部分放回、一部分还在废纸篓"的状态。
    //
    // 演进过程（两轮跨模型评审各抓一半）：
    // ① 最初 join 内联在循环之后，只有正常 break 会等——循环体里十几处
    //    `terminal.draw(..)?` / `terminal.size()?` 返回 `Err`（关掉 PTY、终端断开、写 stdout
    //    失败）就直接返回、`App` 被 drop、`JoinHandle` 随之**分离**。拆出 `run_event_loop`
    //    把 join 提到外面，覆盖了错误出口。
    // ② 但 panic 仍会 unwind 越过它。`run()` 的 panic hook 只负责恢复终端，不管 join。
    //    故这里 `catch_unwind` 接住、先 join、再 `resume_unwind` 把 panic 原样抛回去——
    //    panic 该照常终止程序并被看见，只是不许在文件移动中途终止。
    //
    with_writer_join(&mut app, |app| run_event_loop(terminal, app, &events))
}

/// 跑 `body`，并保证结束前等写文件系统的后台线程收尾——**正常返回、`?` 错误、panic 三条都算**。
///
/// panic 那条路径单独说：`run()` 的 panic hook 只恢复终端，不管 join，而 unwind 会直接越过
/// 调用点之后的语句。故这里 `catch_unwind` 接住、先 join、再 `resume_unwind` 把 panic 原样
/// 抛回去——panic 该照常终止程序并被看见，只是不许在 `fs::rename` 中途终止。
///
/// `AssertUnwindSafe` 是必需的：`&mut App` / `&mut Terminal` 不满足 `UnwindSafe`。这里安全，
/// 因为 panic 后只 join 线程随即 resume，不再读被 panic 打断的那些状态。
///
/// **抽成命名函数同样是为了可测**：内联在 `run_app` 里时，"去掉 `catch_unwind`" 这个变异
/// 不会让任何测试变红（实测 208 条全绿）——护栏又一次落在需要真终端才能触达的地方。
/// 现在由 `panicking_loop_still_joins_filesystem_writers` 直接施压。
fn with_writer_join<F>(app: &mut App, body: F) -> Result<()>
where
    F: FnOnce(&mut App) -> Result<()>,
{
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| body(app)));
    join_filesystem_writers(app);
    match result {
        Ok(inner) => inner,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

fn run_event_loop(
    terminal: &mut ratatui::Terminal<ratatui::backend::CrosstermBackend<BufWriter<io::Stdout>>>,
    app: &mut App,
    events: &EventHandler,
) -> Result<()> {
    // Throttle 在动画状态时激活
    let mut throttle: Option<throttle::Throttle> = None;
    // Analyze 专用 channel 和树构建器
    let mut analyze_rx: Option<Receiver<AnalyzeEvent>> = None;
    let mut tree_builder: Option<IncrementalTreeBuilder> = None;
    // Sort 完成 channel（finalize 在后台线程执行）
    let mut sort_rx: Option<Receiver<DirNode>> = None;

    loop {
        // Throttle 生命周期管理：进入动画状态时创建，离开时 drop
        if needs_animation(app) {
            if throttle.is_none() {
                // 80ms(~12fps)：显著快于原 200ms(5fps)的顿挫，又不至于让实时列表狂闪
                throttle = Some(throttle::Throttle::new(Duration::from_millis(80)));
                // 进入动画态立即画首帧，消除"按 Enter 后旧界面停留 ~100ms"的卡顿感
                terminal.draw(|f| ui::draw(f, app))?;
            }
        } else {
            throttle = None;
        }

        if needs_animation(app) {
            // ---- 动画状态分支 ----
            // 每次 select 处理一个事件（与 dua-cli 相同），channel 背压自然限速

            let select_result = {
                let mut sel = crossbeam_channel::Select::new();
                let key_idx = sel.recv(&events.key_rx);
                let mouse_idx = sel.recv(&events.mouse_rx);
                let progress_idx = sel.recv(&events.progress_rx);
                let history_idx = sel.recv(&events.history_rx);
                let analyze_idx = analyze_rx.as_ref().map(|rx| sel.recv(rx));
                let sort_idx = sort_rx.as_ref().map(|rx| sel.recv(rx));

                match sel.select_timeout(Duration::from_millis(100)) {
                    Ok(oper) if oper.index() == key_idx => oper
                        .recv(&events.key_rx)
                        .map_or(SelectResult::Timeout, SelectResult::Key),
                    Ok(oper) if oper.index() == mouse_idx => oper
                        .recv(&events.mouse_rx)
                        .map_or(SelectResult::Timeout, SelectResult::Mouse),
                    Ok(oper) if oper.index() == progress_idx => oper
                        .recv(&events.progress_rx)
                        .map_or(SelectResult::Timeout, SelectResult::Progress),
                    Ok(oper) if oper.index() == history_idx => oper
                        .recv(&events.history_rx)
                        .map_or(SelectResult::Timeout, SelectResult::History),
                    Ok(oper) if Some(oper.index()) == analyze_idx => {
                        if let Some(ref rx) = analyze_rx {
                            oper.recv(rx)
                                .map_or(SelectResult::Analyze(AnalyzeEvent::Finished), SelectResult::Analyze)
                        } else {
                            SelectResult::Timeout
                        }
                    }
                    Ok(oper) if Some(oper.index()) == sort_idx => {
                        if let Some(ref rx) = sort_rx {
                            SelectResult::SortDone(oper.recv(rx))
                        } else {
                            SelectResult::Timeout
                        }
                    }
                    _ => SelectResult::Timeout,
                }
            };

            match select_result {
                SelectResult::Key(key) => {
                    if key.modifiers.contains(KeyModifiers::CONTROL)
                        && key.code == KeyCode::Char('c')
                    {
                        break;
                    }
                    handle_key(
                        app,
                        key.code,
                        key.modifiers,
                        events,
                        &mut analyze_rx,
                        &mut tree_builder,
                        &mut sort_rx,
                    );
                    terminal.draw(|f| ui::draw(f, app))?;
                }
                SelectResult::Mouse(m) => {
                    let size = terminal.size()?;
                    mouse::handle_mouse(app, m, Rect::new(0, 0, size.width, size.height));
                    terminal.draw(|f| ui::draw(f, app))?;
                }
                SelectResult::Progress(evt) => {
                    progress::handle_progress(app, evt);
                    if throttle.as_ref().is_none_or(throttle::Throttle::can_update) {
                        app.tick = app.tick.wrapping_add(1);
                        terminal.draw(|f| ui::draw(f, app))?;
                    }
                }
                SelectResult::Analyze(evt) => match evt {
                    AnalyzeEvent::Finished => {
                        progress::handle_analyze_finished(
                            app,
                            &mut tree_builder,
                            &mut analyze_rx,
                            &mut sort_rx,
                        );
                        terminal.draw(|f| ui::draw(f, app))?;
                    }
                    other => {
                        if let Some(ref mut builder) = tree_builder {
                            progress::handle_analyze_entry(app, other, builder);
                        }
                        if throttle.as_ref().is_none_or(throttle::Throttle::can_update) {
                            app.tick = app.tick.wrapping_add(1);
                            terminal.draw(|f| ui::draw(f, app))?;
                        }
                    }
                },
                SelectResult::SortDone(result) => {
                    if let Ok(sorted_tree) = result {
                        finish_sorting(app, sorted_tree, events);
                    } else {
                        // 排序线程 panic — 彻底清态回菜单（back_to_menu 一并清 marked/pending，
                        // 避免 live 标记漏到下个命令；树已丢失，无从安全剪枝）。
                        app.back_to_menu();
                    }
                    sort_rx = None;
                    terminal.draw(|f| ui::draw(f, app))?;
                }
                SelectResult::History(evt) => {
                    handle_history_event_and_reload(app, evt, events);
                    terminal.draw(|f| ui::draw(f, app))?;
                }
                SelectResult::Timeout => {
                    if throttle.as_ref().is_none_or(throttle::Throttle::can_update) {
                        app.tick = app.tick.wrapping_add(1);
                        terminal.draw(|f| ui::draw(f, app))?;
                    }
                }
            }
        } else {
            // 静态状态：先渲染，再纯阻塞等待事件，零 CPU 开销
            terminal.draw(|f| ui::draw(f, app))?;

            crossbeam_channel::select! {
                recv(events.key_rx) -> key => {
                    if let Ok(key) = key {
                        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
                            break;
                        }
                        handle_key(app, key.code, key.modifiers, events, &mut analyze_rx, &mut tree_builder, &mut sort_rx);
                    }
                }
                recv(events.mouse_rx) -> m => {
                    if let Ok(m) = m {
                        let size = terminal.size()?;
                        mouse::handle_mouse(app, m, Rect::new(0, 0, size.width, size.height));
                    }
                }
                recv(events.progress_rx) -> evt => {
                    if let Ok(evt) = evt {
                        progress::handle_progress(app, evt);
                    }
                }
                // 静态态也必须收 history 事件：浏览态 `History` 不在 needs_animation 里，
                // 行级探测的返回全靠这一路唤醒阻塞的 select。漏掉它，展开一行后详情区会
                // 永远停在"探测中"直到用户随便按一个键。
                recv(events.history_rx) -> evt => {
                    if let Ok(evt) = evt {
                        handle_history_event_and_reload(app, evt, events);
                    }
                }
            }
        }

        if app.should_quit {
            break;
        }
    }

    // 这里**不** join：收尾由 `run_app` 统一负责，它同时覆盖正常返回、`?` 错误出口与 panic
    // 三条路径。在此再 join 一次是无害的（外层随后拿到 None 空转），但会造成两个真源——
    // 读代码的人无法判断哪一处才是保证，改动时也容易只改一处。
    Ok(())
}

/// 退出前等待所有**正在修改文件系统**的后台线程收尾。
///
/// 两条都必须等，理由不同但同一性质——进程终止在半路会留下用户无从得知的中间状态：
/// - `delete_thread`：`CleaningDone` 由 `Cleaner::execute` 在 `Engine::clean` **内部**发出，
///   故界面转到 Done 时线程可能还没走到写账本那一句。此刻 Ctrl+C，那次清理就永远没有账本行
///   ——文件已在废纸篓里却撤销不了，正是本轮要消灭的不可反悔。
/// - `history_undo_thread`：`restore` 正在 `fs::rename` **逐项**把文件移回原址，中途终止会
///   留下"一部分放回、一部分还在废纸篓"。用户按 q/Esc 时已被明确告知"退出会等待完成"
///   （见 `handle_key` 的 `Undoing` 守卫），这里就是那句承诺的兑现处。
///
/// 只读的历史加载/探测线程刻意**不**等：它们没有半完成的副作用，结果被代次丢弃即可，
/// 而账本很大时一次加载可能耗时可观，为它挂住退出是纯粹的体验损失。
///
/// 不设超时：两者都是有限项的文件操作，且 join 的 `Err` 只在线程 panic 时出现，
/// 而 panic 已被线程内的 `catch_unwind` 兜住并回发事件，故忽略返回值即可。
///
/// **抽成命名函数是为了可测**：内联在 `run_app` 尾部时，这条护栏需要真终端才能触达，
/// 于是"去掉 join"这个变异不会让任何测试变红（首版变异验证实测如此）。现在它有
/// `exit_path_waits_for_the_undo_thread_to_finish` 直接施压。
fn join_filesystem_writers(app: &mut App) {
    if let Some(handle) = app.delete_thread.take() {
        let _ = handle.join();
    }
    if let Some(handle) = app.history_undo_thread.take() {
        let _ = handle.join();
    }
}

// ===== 键盘处理 =====

/// 处理键盘输入
fn handle_key(
    app: &mut App,
    key: KeyCode,
    modifiers: KeyModifiers,
    events: &EventHandler,
    analyze_rx: &mut Option<Receiver<AnalyzeEvent>>,
    tree_builder: &mut Option<IncrementalTreeBuilder>,
    sort_rx: &mut Option<Receiver<DirNode>>,
) {
    // 过滤输入模式优先：捕获所有字符编辑 filter_query（在 ?/q 拦截之前，避免误触发）
    if app.filter_active {
        match key {
            KeyCode::Esc => {
                app.filter_active = false;
                app.filter_query.clear();
                app.clamp_result_cursor();
            }
            KeyCode::Enter => {
                app.filter_active = false; // 保留过滤词，退出输入模式
            }
            KeyCode::Backspace => {
                app.filter_query.pop();
                app.clamp_result_cursor();
            }
            KeyCode::Char(c) => {
                app.filter_query.push(c);
                app.clamp_result_cursor();
            }
            _ => {}
        }
        return;
    }
    // 删除确认覆盖层优先：Some 时只处理确认/取消/滚动并吞键
    if app.confirm_delete.is_some() {
        // 清单滚动上界（粗 clamp，防按住翻页时 confirm_scroll 无限膨胀致后续上滚"空按"；
        // 渲染侧再按可见高度精确 clamp）。每 Risky 项 ≤4 视觉行、每分类 ≤5 行，×5 足够宽松。
        let scroll_cap = app
            .confirm_delete
            .as_ref()
            .map_or(0, Vec::len)
            .saturating_mul(CONFIRM_ROWS_PER_ITEM);
        let scroll_up = |app: &mut App, n: usize| app.confirm_scroll = app.confirm_scroll.saturating_sub(n);
        let scroll_down =
            |app: &mut App, n: usize| app.confirm_scroll = (app.confirm_scroll + n).min(scroll_cap);
        // D4：待删含 Risky（不可逆内容，如 Docker 卷/dSYM）时升级为 type-to-confirm——
        // 需输入 token 才执行，且 Enter 不绑定确认（GNOME HIG：不可逆动作不绑 Enter）。
        // 有 Risky 时 j/k 归 token 输入缓冲，仅方向键/翻页滚动（避免吞字符）。
        if app.confirm_has_risky() {
            match key {
                KeyCode::Up => scroll_up(app, 1),
                KeyCode::Down => scroll_down(app, 1),
                KeyCode::PageUp => scroll_up(app, PAGE_STEP),
                KeyCode::PageDown => scroll_down(app, PAGE_STEP),
                KeyCode::Esc => {
                    app.confirm_delete = None;
                    app.confirm_input.clear();
                    app.confirm_scroll = 0;
                }
                KeyCode::Backspace => {
                    app.confirm_input.pop();
                }
                KeyCode::Char(c) => {
                    app.confirm_input.push(c);
                    if app.confirm_input.eq_ignore_ascii_case(CONFIRM_TOKEN) {
                        delete::confirm_accept(app, events, analyze_rx, tree_builder, sort_rx);
                    }
                }
                _ => {}
            }
        } else {
            match key {
                KeyCode::Enter | KeyCode::Char('y') => {
                    delete::confirm_accept(app, events, analyze_rx, tree_builder, sort_rx);
                }
                KeyCode::Esc | KeyCode::Char('n') => {
                    app.confirm_delete = None;
                    app.confirm_input.clear();
                    app.confirm_scroll = 0;
                }
                KeyCode::Up | KeyCode::Char('k') => scroll_up(app, 1),
                KeyCode::Down | KeyCode::Char('j') => scroll_down(app, 1),
                KeyCode::PageUp => scroll_up(app, PAGE_STEP),
                KeyCode::PageDown => scroll_down(app, PAGE_STEP),
                _ => {}
            }
        }
        return;
    }
    // 帮助覆盖层优先：打开时任意键关闭并吞掉该键，不透传下层
    if app.show_help {
        app.show_help = false;
        return;
    }
    // 大文件清单面板：模态且**只读**。打开时只响应滚动/关闭键与只读跳转（Enter），其余键
    // （尤其 x 删除、Space/d 标记）一律吞掉不透传——这是 R6 只读边界的按键层守卫。
    // 鼠标侧的同一守卫在 mouse.rs（覆盖层白名单），两侧缺一不可。
    if app.large_files.is_some() {
        handle_large_files_key(app, key, modifiers);
        return;
    }
    // ? 打开帮助覆盖层
    if key == KeyCode::Char('?') {
        app.show_help = true;
        return;
    }
    // 每次按键先清除上一次的瞬时提示；pending_leave 仅在连续按 q 时保留
    app.status_message = None;
    if key != KeyCode::Char('q') {
        app.pending_leave = false;
    }
    // 恢复进行中按 q/Esc：**不静默丢弃正在移动文件的任务**（R16）。
    //
    // 这条守卫必须写在这里、且必须在下面那条 q 分层退出之前：`request_leave_to_menu` 的
    // `match app.state` 带 `_ => app.back_to_menu()` 兜底，`Undoing` 会落进去，于是界面回到
    // 菜单而 rename 还在跑——用户以为已经退出，实际文件仍在移动，再按 Ctrl+C 就真的把进程
    // 终止在半路。加新状态时编译器不会提醒这类兜底漏接，这就是 KTD2 要求逐一人工审计的原因。
    if matches!(app.state, AppState::Undoing { .. })
        && matches!(key, KeyCode::Char('q') | KeyCode::Esc | KeyCode::Backspace)
    {
        app.status_message =
            Some("正在把文件放回原址，请等待完成（此时退出会等待其结束，不会中途终止）".into());
        return;
    }
    // 分层退出：菜单 q 退出程序；子界面 q = 返回菜单（有已标记项时二次确认）；
    // 清理进行中不响应（避免中断删除）。
    if key == KeyCode::Char('q') && !matches!(app.state, AppState::Cleaning { .. }) {
        if matches!(app.state, AppState::Menu) {
            app.should_quit = true;
        } else if matches!(app.state, AppState::HistoryLoading | AppState::History) {
            // History 直接返回菜单，**不走** `request_leave_to_menu`（R14 的隔离）。
            //
            // 那条通用路径会读 `App.marked` 并可能置 `pending_leave`，弹出"已标记 N 项未删除，
            // 再按一次 q 放弃"——那是 Results/Analyzer 的删除语义。History 一个标记都不产生，
            // 借道它就把这一页接进了删除确认链：今天 marked 恰好总是空的（进菜单时被清过），
            // 所以看不出毛病，但只要将来任何路径留下残留标记，History 按 q 就会拒绝第一次返回
            // 并显示一句与本页无关的删除警告（跨模型评审发现）。
            app.back_to_menu();
        } else {
            progress::request_leave_to_menu(app, analyze_rx, tree_builder, sort_rx);
        }
        return;
    }
    match &app.state {
        AppState::Menu => command::handle_menu_key(app, key, events, analyze_rx, tree_builder),
        AppState::Scanning { .. } => {
            // 扫描态现在是可操作工作区：标记按路径（Scanning 列表为稳定插入序，安全），
            // preselect 已随 Found 增量播种；删除提交时先收尾扫描再清理（KTD1）。
            let flat_rows = app.build_flat_rows();
            match key {
                KeyCode::Esc | KeyCode::Backspace => {
                    // 与 q 走同一条返回菜单路径（取消扫描 + back_to_menu 彻底清态），
                    // 不再内联重复实现，避免两处清理逻辑漂移。
                    progress::request_leave_to_menu(app, analyze_rx, tree_builder, sort_rx);
                }
                KeyCode::Up | KeyCode::Char('k') => app.move_cursor_up(),
                KeyCode::Down | KeyCode::Char('j') => app.move_cursor_down(),
                // 展开：Tab / Enter / l（l 仅展开，不折叠，与 Results 一致，U6/KTD4）
                KeyCode::Tab | KeyCode::Enter => {
                    if let Some(FlatRow::Category { cat_idx, .. }) = flat_rows.get(app.result_cursor)
                    {
                        app.toggle_expand(*cat_idx);
                    }
                }
                KeyCode::Right | KeyCode::Char('l') => {
                    if let Some(FlatRow::Category { cat_idx, expanded: false }) =
                        flat_rows.get(app.result_cursor)
                    {
                        app.toggle_expand(*cat_idx);
                    }
                }
                // 折叠/回分类头（h/←）：扫描态不借此返回菜单（返回仅 Esc/Backspace/q），
                // 故无可折叠时静默 no-op。
                KeyCode::Left | KeyCode::Char('h') => {
                    app.collapse_or_focus_category(&flat_rows);
                }
                // 标记（Space/d）——不移光标；a 全选安全项
                KeyCode::Char(' ' | 'd') => {
                    if let Some(row) = flat_rows.get(app.result_cursor) {
                        let row = row.clone();
                        app.toggle_selection(&row);
                    }
                }
                KeyCode::Char('a') => app.select_all_safe(),
                // 删除已标记（x）：弹确认；确认后收尾扫描再清理（见 confirm_accept 的 Scanning 分支）
                KeyCode::Char('x') => {
                    let list = app.results_delete_list();
                    if !list.is_empty() {
                        app.confirm_delete = Some(list);
                        app.confirm_scroll = 0;
                    }
                }
                _ => {}
            }
        }
        AppState::Results => handle_results_key(app, key, modifiers, events),
        AppState::Cleaning { .. } => {
            // 清理中不响应按键
        }
        AppState::Done { .. } => handle_done_key(app, key),
        AppState::Analyzing { .. } => analyzer_ops::handle_analyzer_key(app, key, modifiers),
        AppState::AnalyzingLive { .. } => {
            analyzer_ops::handle_analyzer_live_key(app, key, modifiers, analyze_rx, tree_builder, sort_rx);
        }
        AppState::Sorting => {
            match key {
                KeyCode::Esc | KeyCode::Backspace => {
                    progress::request_leave_to_menu(app, analyze_rx, tree_builder, sort_rx);
                }
                _ => {}
            }
        }
        // 加载中：只允许退出。旧加载的结果由页面代次丢弃，无需在此取消线程。
        AppState::HistoryLoading => {
            if matches!(key, KeyCode::Esc | KeyCode::Backspace) {
                app.back_to_menu();
            }
        }
        AppState::History => handle_history_key(app, key, modifiers, events),
        // 恢复进行中：不响应任何导航/动作键。q/Esc 已在上游被 R16 守卫拦下并给出提示，
        // 走不到这里；其余键一律吞掉，避免在文件移动期间改变界面状态。
        AppState::Undoing { .. } => {}
    }
}

/// History 页键盘处理。
///
/// **Enter 只展开/收起（并触发探测），永不撤销**——与 Results 的"Enter 永不删除"同一条纪律。
/// 撤销走独立键位 `u`，且 `start_undo_at_cursor` 还要求该行已展开且探测确认确有可放回项。
///
/// 所有位置动作都经 `HistoryView::current_run_id()` 的置换翻译解析稳定 `run_id`；此函数自身
/// 不碰 `listing.entries` 的下标（R10）。也**完全不触碰 `app.marked`**（R14）。
fn handle_history_key(app: &mut App, key: KeyCode, modifiers: KeyModifiers, events: &EventHandler) {
    let tx = events.history_sender();
    match key {
        KeyCode::Esc | KeyCode::Backspace => app.back_to_menu(),
        KeyCode::Up | KeyCode::Char('k') => history::cursor_up(app, 1),
        KeyCode::Down | KeyCode::Char('j') => history::cursor_down(app, 1),
        KeyCode::PageUp => history::cursor_up(app, PAGE_STEP),
        KeyCode::PageDown => history::cursor_down(app, PAGE_STEP),
        KeyCode::Char('u') if modifiers.contains(KeyModifiers::CONTROL) => {
            history::cursor_up(app, PAGE_STEP);
        }
        KeyCode::Char('d') if modifiers.contains(KeyModifiers::CONTROL) => {
            history::cursor_down(app, PAGE_STEP);
        }
        KeyCode::Home | KeyCode::Char('g') => history::cursor_to_edge(app, true),
        KeyCode::End | KeyCode::Char('G') => history::cursor_to_edge(app, false),
        KeyCode::Tab | KeyCode::Enter => history::toggle_expand_at_cursor(app, tx),
        KeyCode::Char('r') => history::refresh_history(app, tx),
        // 撤销：Ctrl+u 已被翻页占用，故这里的裸 `u` 必须排在其后（上面的守卫先匹配 CONTROL）。
        KeyCode::Char('u') => undo_or_explain(app, tx),
        _ => {}
    }
}

/// 触发撤销；被前置条件拦住时给出一句可操作的解释。
///
/// 抽成函数而非在 match 臂里写 `if`：把有副作用的 `start_undo_at_cursor` 放进 match guard
/// （clippy 的 `collapsible_match` 建议）会让"启动一次真实的文件移动"发生在模式匹配求值中，
/// 那是个远比多一层缩进更糟的读法。
fn undo_or_explain(app: &mut App, tx: &crossbeam_channel::Sender<history::HistoryEvent>) {
    if history::start_undo_at_cursor(app, tx) {
        return;
    }
    // 被拦的几种原因（未展开 / 未探测 / 探测显示无可放回项 / 已有撤销在途）共用一句提示：
    // 用户此刻需要知道的是"为什么没反应、下一步按什么"，而具体物理状态详情区已逐档列出。
    app.status_message = Some(
        "只有展开后探测确认「此刻可放回」的记录才能撤销；按 Enter 展开查看状态".into(),
    );
}

// ===== 标记辅助（鼠标与键盘共用） =====

/// 切换某路径在统一标记集中的标记态（remove-else-insert 的单一真源）。
/// 取 `&mut HashSet` 而非 `&mut App`：便于在 `&mut app.state` 借用块内（键盘 analyzer 处理）
/// 对 disjoint 字段 `app.marked` 调用而不触发整体借用冲突。
pub(crate) fn toggle_marked(marked: &mut HashSet<PathBuf>, path: PathBuf) {
    if !marked.remove(&path) {
        marked.insert(path);
    }
}

// ===== 各状态键盘处理 =====

/// 大文件清单面板键盘处理：滚动、关闭，与**只读**的跳转（Enter）。
///
/// 面板是只读认知层，故这里刻意不提供标记/删除/全选任何入口；未列出的键被上游吞掉，
/// 不会透传到下层 analyzer（否则 `x` 会在面板之上弹出删除确认，把只读面板变成删除入口）。
/// `Enter` 跳转只改导航坐标（U3），不写 `marked`、不碰删除授权——只读边界不因它松动。
fn handle_large_files_key(app: &mut App, key: KeyCode, modifiers: KeyModifiers) {
    // 跳转要整树解析 + 改 AppState，不能借在 panel 上，故先于下面的可变借用处理。
    if key == KeyCode::Enter {
        analyzer_ops::jump_from_large_files(app);
        return;
    }
    let Some(panel) = &mut app.large_files else {
        return;
    };
    match key {
        KeyCode::Esc | KeyCode::Char('F' | 'q') => app.large_files = None,
        KeyCode::Up | KeyCode::Char('k') => panel.cursor_up(1),
        KeyCode::Down | KeyCode::Char('j') => panel.cursor_down(1),
        KeyCode::PageUp => panel.cursor_up(PAGE_STEP),
        KeyCode::PageDown => panel.cursor_down(PAGE_STEP),
        KeyCode::Char('u') if modifiers.contains(KeyModifiers::CONTROL) => {
            panel.cursor_up(PAGE_STEP);
        }
        KeyCode::Char('d') if modifiers.contains(KeyModifiers::CONTROL) => {
            panel.cursor_down(PAGE_STEP);
        }
        KeyCode::Home | KeyCode::Char('g') => panel.cursor_top(),
        KeyCode::End | KeyCode::Char('G') => panel.cursor_bottom(),
        _ => {}
    }
}

/// 结果页键盘处理
fn handle_results_key(app: &mut App, key: KeyCode, modifiers: KeyModifiers, _events: &EventHandler) {
    let flat_rows = app.build_flat_rows();

    match key {
        KeyCode::Esc | KeyCode::Backspace => {
            // 有激活的过滤词时，先清过滤；否则返回菜单（Esc/Backspace 专责清过滤/退出）。
            if app.filter_query.is_empty() {
                app.back_to_menu();
            } else {
                app.filter_query.clear();
                app.clamp_result_cursor();
            }
        }
        // 折叠/回分类头（h/←，KTD4）：无可折叠且无过滤时——根层——返回菜单（对齐 Analyze 根层 h）。
        // 有过滤词时不清过滤（Esc 专责），保持折叠优先。
        KeyCode::Left | KeyCode::Char('h') => {
            if !app.collapse_or_focus_category(&flat_rows) && app.filter_query.is_empty() {
                app.back_to_menu();
            }
        }
        // 展开/进入（l/→，KTD4）：l 仅展开折叠的分类（方向语义，不折叠）；文件项/已展开为 no-op。
        KeyCode::Right | KeyCode::Char('l') => {
            if let Some(FlatRow::Category { cat_idx, expanded: false }) =
                flat_rows.get(app.result_cursor)
            {
                app.toggle_expand(*cat_idx);
            }
        }
        KeyCode::Char('/') => {
            app.filter_active = true;
        }
        KeyCode::Up | KeyCode::Char('k') => {
            app.move_cursor_up();
        }
        KeyCode::Down | KeyCode::Char('j') => {
            app.move_cursor_down();
        }
        // 翻页：PageDown / Ctrl+d 下移、PageUp / Ctrl+u 上移
        KeyCode::PageDown => app.move_cursor_page_down(PAGE_STEP),
        KeyCode::PageUp => app.move_cursor_page_up(PAGE_STEP),
        KeyCode::Char('d') if modifiers.contains(KeyModifiers::CONTROL) => {
            app.move_cursor_page_down(PAGE_STEP);
        }
        KeyCode::Char('u') if modifiers.contains(KeyModifiers::CONTROL) => {
            app.move_cursor_page_up(PAGE_STEP);
        }
        // 跳转：Home / g 首行、End / G 末行
        KeyCode::Home | KeyCode::Char('g') => app.move_cursor_top(),
        KeyCode::End | KeyCode::Char('G') => app.move_cursor_bottom(),
        // 标记（统一键位：Space，d 为别名）——不移动光标
        KeyCode::Char(' ' | 'd') => {
            if let Some(row) = flat_rows.get(app.result_cursor) {
                let row = row.clone();
                app.toggle_selection(&row);
            }
        }
        // 展开/折叠（Enter 与 Tab 统一，**永不触发删除**）
        KeyCode::Tab | KeyCode::Enter => {
            if let Some(FlatRow::Category { cat_idx, .. }) = flat_rows.get(app.result_cursor) {
                app.toggle_expand(*cat_idx);
            }
        }
        KeyCode::Char('a') => {
            app.select_all_safe();
        }
        // 删除已标记（统一键位：x）
        KeyCode::Char('x') => {
            let list = app.results_delete_list();
            if !list.is_empty() {
                app.confirm_delete = Some(list);
                app.confirm_scroll = 0;
            }
        }
        _ => {}
    }
}

/// 完成页键盘处理
fn handle_done_key(app: &mut App, key: KeyCode) {
    match key {
        KeyCode::Enter | KeyCode::Esc | KeyCode::Backspace => {
            app.back_to_menu();
        }
        _ => {}
    }
}

/// 获取 `nav_path` 指向的当前节点
pub(crate) fn resolve_nav_node<'a>(root: &'a DirNode, nav_path: &[usize]) -> &'a DirNode {
    ui::analyzer::resolve_node(root, nav_path)
}

#[cfg(test)]
mod tests {
    use super::{
        finish_sorting, handle_key, join_filesystem_writers, with_writer_join, CONFIRM_TOKEN,
    };
    use crate::analyzer_ops::collect_marked;
    use crate::app::{App, AppState, ConfirmItem};
    use crate::event::EventHandler;
    use crossterm::event::{KeyCode, KeyModifiers};
    use mc_core::models::{DirNode, SafetyLevel};
    use std::collections::HashSet;
    use std::path::PathBuf;

    fn risky_confirm_app() -> App {
        let mut app = App::new();
        app.confirm_delete = Some(vec![ConfirmItem {
            path: PathBuf::from("/x/docker_vms"),
            size: 1,
            safety: SafetyLevel::Risky,
            category: "Docker".into(),
            impact: "卷内数据丢失".into(),
            recovery: "不可恢复".into(),
        }]);
        app
    }

    fn press(app: &mut App, key: KeyCode) {
        let events = EventHandler::new();
        handle_key(
            app,
            key,
            KeyModifiers::empty(),
            &events,
            &mut None,
            &mut None,
            &mut None,
        );
    }

    #[test]
    fn risky_confirm_enter_does_not_delete() {
        // D4 安全关键：含 Risky 时 Enter/'y' 不得确认删除，只有输入 token 才行。
        let mut app = risky_confirm_app();
        press(&mut app, KeyCode::Enter);
        assert!(app.confirm_delete.is_some(), "Risky 下 Enter 不应确认删除");
        press(&mut app, KeyCode::Char('y'));
        assert!(app.confirm_delete.is_some(), "Risky 下 'y' 不应确认删除（应作为输入字符）");
    }

    #[test]
    fn risky_confirm_wrong_token_does_not_delete_and_esc_cancels() {
        let mut app = risky_confirm_app();
        for c in "del".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        assert!(app.confirm_delete.is_some(), "未输满 token 不应确认");
        assert_eq!(app.confirm_input, "del");
        press(&mut app, KeyCode::Backspace);
        assert_eq!(app.confirm_input, "de", "Backspace 应回删输入");
        press(&mut app, KeyCode::Esc);
        assert!(app.confirm_delete.is_none(), "Esc 应取消");
        assert_eq!(app.confirm_input, "", "取消应清空输入缓冲");
    }

    #[test]
    fn confirm_token_is_ascii_lowercase() {
        // 提示文案复用 CONFIRM_TOKEN；确保它是可直接输入的小写 ASCII。
        assert_eq!(CONFIRM_TOKEN, CONFIRM_TOKEN.to_lowercase());
        assert!(CONFIRM_TOKEN.chars().all(|c| c.is_ascii_lowercase()));
    }

    #[test]
    fn collect_marked_prunes_marked_dir_and_recurses_unmarked() {
        // root
        //   A (marked, dir) -> A1 (file)         期望：只收 A，不下钻 A1
        //   B (unmarked, dir) -> B1 (marked), B2 期望：下钻收 B1，不收 B2
        let mut a = DirNode::new_dir(PathBuf::from("/root/A"), "A".into());
        a.size = 500;
        a.children.push(DirNode::new_file(PathBuf::from("/root/A/A1"), "A1".into(), 500));

        let mut b = DirNode::new_dir(PathBuf::from("/root/B"), "B".into());
        b.size = 300;
        b.children.push(DirNode::new_file(PathBuf::from("/root/B/B1"), "B1".into(), 200));
        b.children.push(DirNode::new_file(PathBuf::from("/root/B/B2"), "B2".into(), 100));

        let mut root = DirNode::new_dir(PathBuf::from("/root"), "root".into());
        root.children.push(a);
        root.children.push(b);

        let mut marked = HashSet::new();
        marked.insert(PathBuf::from("/root/A"));
        marked.insert(PathBuf::from("/root/B/B1"));

        let mut out = Vec::new();
        collect_marked(&root, &marked, &mut out);

        // 只应包含 A（父目录，size 500，不重复计入 A1）与 B1（200）
        assert_eq!(out.len(), 2);
        assert!(out.contains(&(PathBuf::from("/root/A"), 500)));
        assert!(out.contains(&(PathBuf::from("/root/B/B1"), 200)));
        // A1 不应出现（A 已被剪枝，不下钻）
        assert!(!out.iter().any(|(p, _)| p == &PathBuf::from("/root/A/A1")));
    }

    #[test]
    fn found_merges_repeated_category_path_and_counts_distinct_items() {
        use super::{App, AppState};
        use crate::progress::handle_progress;
        use mc_core::models::SafetyLevel;
        use mc_core::progress::ProgressEvent;

        let mut app = App::new();
        app.state = AppState::Scanning {
            progress_text: String::new(),
            rule_current: 0,
            rule_total: 0,
            rule_name: String::new(),
        };

        let found = |path: &str, size: u64| ProgressEvent::Found {
            category: "缓存".to_string(),
            path: PathBuf::from(path),
            size,
            safety: SafetyLevel::Safe,
            impact: String::new(),
            recovery: String::new(),
            preselect: true,
        };

        // 两次同 (category, path) 的流式增量应合并到同一项、size 累加，且不新增计数
        handle_progress(&mut app, found("/root", 10));
        handle_progress(&mut app, found("/root", 5));
        let cat = &app.scan_result.as_ref().unwrap().categories[0];
        assert_eq!(cat.items.len(), 1, "同路径增量应合并为一项");
        assert_eq!(cat.items[0].size, 15);
        assert_eq!(cat.total_size, 15);
        assert_eq!(cat.file_count, 1, "合并不新增计数");

        // 不同路径 -> 新项，计数 +1
        handle_progress(&mut app, found("/root2", 7));
        let cat = &app.scan_result.as_ref().unwrap().categories[0];
        assert_eq!(cat.items.len(), 2);
        assert_eq!(cat.file_count, 2);
        assert_eq!(cat.total_size, 22);

        // header 展示的"已发现项数/大小"直接由 scan_result 派生
        assert!(matches!(app.state, AppState::Scanning { .. }), "应仍在 Scanning 态");
        let result = app.scan_result.as_ref().unwrap();
        assert_eq!(result.file_count, 2);
        assert_eq!(result.total_size, 22);
    }

    #[test]
    fn restore_analyzer_prunes_only_succeeded_and_keeps_failed() {
        // 部分移废纸篓失败时：只剪除成功项，失败项保留在树中、size 据实重算，
        // 并提示失败数 —— 避免界面与磁盘发散（评审 P2）。
        use super::{App, AppState};
        use crate::analyzer_ops::restore_analyzer_after_delete;
        use mc_core::models::DirNode;
        use std::sync::Arc;

        let mut root = DirNode::new_dir(PathBuf::from("/root"), "root".into());
        root.size = 150;
        root.children
            .push(DirNode::new_file(PathBuf::from("/root/keep"), "keep".into(), 100));
        root.children
            .push(DirNode::new_file(PathBuf::from("/root/fail"), "fail".into(), 50));

        let ret = crate::app::AnalyzerReturn {
            tree: Arc::new(root),
            nav_path: vec![],
            cursor: 0,
            cursor_stack: vec![],
            // 两项都被请求删除
            deleted: vec![PathBuf::from("/root/keep"), PathBuf::from("/root/fail")],
            from_live: false,
        };

        let mut app = App::new();
        // 仅 keep 成功、fail 失败
        restore_analyzer_after_delete(&mut app, ret, 100, 1, &[PathBuf::from("/root/keep")]);

        let AppState::Analyzing { tree_root, .. } = &app.state else {
            panic!("应回到 Analyzing 态");
        };
        let names: Vec<&str> = tree_root.children.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["fail"], "成功项剪除、失败项保留");
        assert_eq!(tree_root.size, 50, "size 按剩余项重算");
        assert!(
            app.status_message.as_ref().unwrap().contains("1 项失败"),
            "应提示失败数量"
        );
    }

    // ===== U4：live 删除后回到根层的显式提示（R17 / AE6）=====

    /// 构造一个删除返回上下文：单文件树，`from_live` 决定本轮是否来自扫描期。
    fn analyzer_return_for(from_live: bool) -> crate::app::AnalyzerReturn {
        use std::sync::Arc;
        let mut root = DirNode::new_dir(PathBuf::from("/root"), "root".into());
        root.size = 100;
        root.children
            .push(DirNode::new_file(PathBuf::from("/root/gone"), "gone".into(), 100));
        crate::app::AnalyzerReturn {
            tree: Arc::new(root),
            nav_path: vec![],
            cursor: 0,
            cursor_stack: vec![],
            deleted: vec![PathBuf::from("/root/gone")],
            from_live,
        }
    }

    #[test]
    fn live_delete_completion_discloses_return_to_root() {
        // AE6/R17：live 路径删除完成后导航被 finalize 归零，文案必须明说已回到根层，
        // 并告知 F 可取回清单继续下一项——而不是静默跳走。
        use crate::analyzer_ops::restore_analyzer_after_delete;
        let mut app = App::new();
        restore_analyzer_after_delete(
            &mut app,
            analyzer_return_for(true),
            100,
            1,
            &[PathBuf::from("/root/gone")],
        );
        let msg = app.status_message.as_deref().unwrap_or_default();
        assert!(msg.contains("已回到根层"), "live 删除完成应说明已回到根层：{msg}");
        assert!(msg.contains('F'), "应告知 F 可取回清单：{msg}");
    }

    #[test]
    fn settled_delete_completion_omits_return_to_root() {
        // 稳定态删除原地恢复导航，不该出现"已回到根层"这句（否则是假信息）。
        use crate::analyzer_ops::restore_analyzer_after_delete;
        let mut app = App::new();
        restore_analyzer_after_delete(
            &mut app,
            analyzer_return_for(false),
            100,
            1,
            &[PathBuf::from("/root/gone")],
        );
        let msg = app.status_message.as_deref().unwrap_or_default();
        assert!(msg.contains("已删除 1 项"), "仍应有基础完成文案：{msg}");
        assert!(!msg.contains("已回到根层"), "稳定态不得追加回根层说明：{msg}");
    }

    #[test]
    fn live_delete_with_failures_keeps_failure_wording_and_adds_root_notice() {
        // 有失败项时既有的「N 项失败，仍保留」文案形状不被破坏，回根层说明追加其后。
        use crate::analyzer_ops::restore_analyzer_after_delete;
        let mut app = App::new();
        let mut ret = analyzer_return_for(true);
        ret.deleted.push(PathBuf::from("/root/fail"));
        // 仅一项成功 → 另一项计为失败
        restore_analyzer_after_delete(&mut app, ret, 100, 1, &[PathBuf::from("/root/gone")]);
        let msg = app.status_message.as_deref().unwrap_or_default();
        assert!(msg.contains("1 项失败，仍保留"), "失败文案形状应保持：{msg}");
        assert!(msg.contains("已回到根层"), "live 路径仍应披露回根层：{msg}");
    }

    #[test]
    fn found_seeds_preselect_by_safety_and_flag() {
        // KTD3：Found 首次插入时按 selected(= safety != Risky && preselect) 播种 marked，
        // 合并累加不重复播种；Risky 与 preselect=false 不播种。
        use super::{App, AppState};
        use crate::progress::handle_progress;
        use mc_core::models::SafetyLevel;
        use mc_core::progress::ProgressEvent;

        let mut app = App::new();
        app.state = AppState::Scanning {
            progress_text: String::new(),
            rule_current: 0,
            rule_total: 0,
            rule_name: String::new(),
        };
        let found = |cat: &str, path: &str, size: u64, safety, preselect| ProgressEvent::Found {
            category: cat.to_string(),
            path: PathBuf::from(path),
            size,
            safety,
            impact: String::new(),
            recovery: String::new(),
            preselect,
        };

        // Safe + preselect=true → 播种
        handle_progress(&mut app, found("缓存", "/safe", 10, SafetyLevel::Safe, true));
        // 同 (category, path) 再来一条累加 → 不重复播种（仍是 1 项）
        handle_progress(&mut app, found("缓存", "/safe", 5, SafetyLevel::Safe, true));
        // Risky → 不播种
        handle_progress(&mut app, found("Docker", "/risky", 20, SafetyLevel::Risky, true));
        // preselect=false → 不播种
        handle_progress(&mut app, found("构建", "/build", 30, SafetyLevel::Moderate, false));

        assert!(app.marked.contains(&PathBuf::from("/safe")), "Safe+preselect 应播种");
        assert!(!app.marked.contains(&PathBuf::from("/risky")), "Risky 不应播种");
        assert!(!app.marked.contains(&PathBuf::from("/build")), "preselect=false 不应播种");
        assert_eq!(app.marked.len(), 1, "只应有一项，合并累加不重复播种");
    }

    fn scanning_app_with_items() -> App {
        use super::AppState;
        use mc_core::models::{CategoryGroup, SafetyLevel, ScanItem, ScanResult};
        let items = vec![
            ScanItem::new(PathBuf::from("/mc_test_ne/a"), 100, SafetyLevel::Safe, "缓存".into()),
            ScanItem::new(PathBuf::from("/mc_test_ne/b"), 200, SafetyLevel::Safe, "缓存".into()),
        ];
        let cat = CategoryGroup::new("缓存".into(), items);
        let mut app = App::new();
        app.scan_result = Some(ScanResult::from_categories(vec![cat]));
        app.expanded = vec![true];
        app.state = AppState::Scanning {
            progress_text: String::new(),
            rule_current: 0,
            rule_total: 0,
            rule_name: String::new(),
        };
        // rows: [Separator, Category{0}, Item{0,0}, Item{0,1}]；光标落在首个 Item。
        app.result_cursor = 2;
        app
    }

    #[test]
    fn scanning_space_marks_without_toast() {
        // U3：扫描态 Space 直接标记（路径绑定），不再弹"扫描中不可标记"提示。
        let mut app = scanning_app_with_items();
        press(&mut app, KeyCode::Char(' '));
        assert!(app.marked.contains(&PathBuf::from("/mc_test_ne/a")), "应标记光标项");
        assert!(app.status_message.is_none(), "不应有封锁提示");
        press(&mut app, KeyCode::Char(' '));
        assert!(!app.marked.contains(&PathBuf::from("/mc_test_ne/a")), "再按取消");
    }

    #[test]
    fn scanning_x_opens_confirm_when_marked() {
        let mut app = scanning_app_with_items();
        app.marked.insert(PathBuf::from("/mc_test_ne/a"));
        press(&mut app, KeyCode::Char('x'));
        assert!(app.confirm_delete.is_some(), "有标记按 x 应弹确认");
    }

    #[test]
    fn scanning_x_noop_when_empty() {
        let mut app = scanning_app_with_items();
        press(&mut app, KeyCode::Char('x'));
        assert!(app.confirm_delete.is_none(), "无标记按 x 不弹确认");
    }

    #[test]
    fn scanning_delete_confirm_cancels_scan_and_enters_cleaning() {
        use super::AppState;
        use std::sync::atomic::Ordering;
        let mut app = scanning_app_with_items();
        app.marked.insert(PathBuf::from("/mc_test_ne/a"));
        press(&mut app, KeyCode::Char('x')); // 弹确认（Safe，非 Risky）
        press(&mut app, KeyCode::Enter); // 确认 → confirm_accept
        assert!(app.cancel_flag.load(Ordering::Relaxed), "Scanning 删除应先置 cancel_flag 收尾扫描");
        assert!(matches!(app.state, AppState::Cleaning { .. }), "应转入 Cleaning");
    }

    fn live_app(children: Vec<DirNode>) -> App {
        use super::AppState;
        let mut root = DirNode::new_dir(PathBuf::from("/r"), "r".into());
        root.children = children;
        let mut app = App::new();
        app.state = AppState::AnalyzingLive {
            tree_root: root,
            nav_path: Vec::new(),
            cursor: 0,
            cursor_stack: Vec::new(),
            file_count: 0,
            total_size: 0,
            user_navigated: false,
            pinned_path: None,
        };
        app
    }

    #[test]
    fn live_space_marks_by_display_order_not_storage() {
        // U4/KTD2：cursor 是显示序（体积降序），Space 应标记显示序最大项，而非 children[0]。
        let mut app = live_app(vec![
            DirNode::new_file(PathBuf::from("/r/small"), "small".into(), 10),
            DirNode::new_file(PathBuf::from("/r/big"), "big".into(), 100),
            DirNode::new_file(PathBuf::from("/r/mid"), "mid".into(), 50),
        ]);
        // cursor=0 → 显示序最大 = big（存储序 idx 1）
        press(&mut app, KeyCode::Char(' '));
        assert!(app.marked.contains(&PathBuf::from("/r/big")), "应标记显示序最大项 big");
        assert!(!app.marked.contains(&PathBuf::from("/r/small")), "不应误标 children[0]");
        // 再按取消
        press(&mut app, KeyCode::Char(' '));
        assert!(!app.marked.contains(&PathBuf::from("/r/big")));
    }

    #[test]
    fn live_space_out_of_range_is_noop() {
        use super::AppState;
        let mut app = live_app(vec![DirNode::new_file(PathBuf::from("/r/a"), "a".into(), 1)]);
        if let AppState::AnalyzingLive { cursor, .. } = &mut app.state {
            *cursor = 99; // 越界
        }
        press(&mut app, KeyCode::Char(' '));
        assert!(app.marked.is_empty(), "越界 cursor 标记应为 no-op，不 panic");
    }

    #[test]
    fn live_space_marks_inside_subdirectory() {
        // U4/R3：钻入子目录后仍可标记（回归修复的核心场景）。
        let mut sub = DirNode::new_dir(PathBuf::from("/r/sub"), "sub".into());
        sub.size = 100;
        sub.children.push(DirNode::new_file(PathBuf::from("/r/sub/f"), "f".into(), 100));
        let mut app = live_app(vec![sub]);
        press(&mut app, KeyCode::Char('l')); // 进入 sub
        press(&mut app, KeyCode::Char(' ')); // 标记 sub/f
        assert!(app.marked.contains(&PathBuf::from("/r/sub/f")), "子目录内应可标记");
    }

    #[test]
    fn live_x_opens_confirm_from_marked() {
        // U5：live 态 x 从 marked 收集待删并弹确认。
        let mut app = live_app(vec![DirNode::new_file(PathBuf::from("/r/big"), "big".into(), 100)]);
        app.marked.insert(PathBuf::from("/r/big"));
        press(&mut app, KeyCode::Char('x'));
        assert!(app.confirm_delete.is_some(), "有标记按 x 应弹确认");
        assert!(app.confirm_has_risky(), "未命中规则的任意路径必须按 Risky 强确认");
    }

    #[test]
    fn live_x_noop_when_no_marks() {
        let mut app = live_app(vec![DirNode::new_file(PathBuf::from("/r/big"), "big".into(), 100)]);
        press(&mut app, KeyCode::Char('x'));
        assert!(app.confirm_delete.is_none(), "无标记按 x 不弹确认");
    }

    #[test]
    fn live_risky_token_authorization_survives_finalize() {
        use super::AppState;
        let path = PathBuf::from("/r/unknown-user-data");
        let mut app = live_app(vec![DirNode::new_file(path.clone(), "unknown".into(), 100)]);
        app.marked.insert(path.clone());
        press(&mut app, KeyCode::Char('x'));
        for c in CONFIRM_TOKEN.chars() {
            press(&mut app, KeyCode::Char(c));
        }

        assert!(matches!(app.state, AppState::Sorting), "Risky 授权后应先进入 Sorting");
        assert!(
            app.pending_analyzer_delete
                .as_ref()
                .is_some_and(|pending| pending.confirmed_risky_paths.contains(&path)),
            "type-to-confirm 授权必须按路径跨 finalize 保留"
        );
    }

    #[test]
    fn live_delete_confirm_finalizes_before_deleting() {
        // U5/KTD1：live 删除确认 → 暂存待删清单 + 转 Sorting（先 finalize），
        // 不直接进 Cleaning；实际删除待 SortDone 在稳定树上执行。
        use super::AppState;
        // 本测试聚焦非 Risky 的 Enter→finalize 流程，故使用内置规则明确覆盖的 Safe 缓存路径。
        let safe_path = mc_core::platform::get_home_dir().join("Library/Caches/mc-test");
        let mut app = live_app(vec![DirNode::new_file(safe_path.clone(), "mc-test".into(), 100)]);
        app.marked.insert(safe_path);
        press(&mut app, KeyCode::Char('x')); // 弹确认（Safe，非 Risky）
        press(&mut app, KeyCode::Enter); // 确认 → confirm_accept(AnalyzingLive)
        assert!(matches!(app.state, AppState::Sorting), "应先 finalize 转 Sorting");
        let pending = app.pending_analyzer_delete.as_ref().expect("待删清单应被暂存");
        assert!(!pending.items.is_empty(), "待删清单应非空");
        assert!(
            pending.confirmed_risky_paths.is_empty(),
            "Safe 流程不应伪造 Risky 授权"
        );
    }

    #[test]
    fn sort_done_rechecks_marker_change_before_deleting() {
        use crate::app::{AppState, PendingAnalyzerDelete};

        let temp = tempfile::tempdir().expect("应创建临时目录");
        let node_modules = temp.path().join("node_modules");
        let marker = temp.path().join("package.json");
        std::fs::create_dir(&node_modules).expect("应创建 node_modules");
        std::fs::write(&marker, "{}").expect("应创建项目 marker");
        let initial = crate::delete::analyzer_confirm_items(&[(node_modules.clone(), 100)]);
        assert_eq!(
            initial[0].safety,
            SafetyLevel::Moderate,
            "marker 存在时应为 Moderate"
        );

        let mut app = App::new();
        app.state = AppState::Sorting;
        app.pending_analyzer_delete = Some(PendingAnalyzerDelete {
            items: vec![(node_modules.clone(), 100)],
            confirmed_risky_paths: HashSet::new(),
        });
        std::fs::remove_file(marker).expect("应模拟 finalize 期间 marker 消失");

        let mut root = DirNode::new_dir(temp.path().to_path_buf(), "root".into());
        root.children
            .push(DirNode::new_dir(node_modules, "node_modules".into()));
        finish_sorting(&mut app, root, &EventHandler::new());

        assert!(
            matches!(app.state, AppState::Analyzing { .. }),
            "未授权升级不得进入 Cleaning"
        );
        assert!(app.confirm_has_risky(), "最终复核必须展示升级后的 Risky 证据");
        assert!(app.analyzer_return.is_none(), "未授权时不得暂存删除返回上下文");
        assert!(app.pending_analyzer_delete.is_none(), "SortDone 应原子消费暂存请求");
    }

    #[test]
    fn live_delete_confirm_during_sorting_uses_analyzer_path() {
        // 审查条目 #1 竞态：确认框展示期间扫描自然完成进入 Sorting，此时确认删除
        // 仍应走 analyzer 暂存路径（由 SortDone 消费），不落入 Results 删除（→ Cleaning）。
        use super::AppState;
        use crate::delete::confirm_accept;
        let safe_path = mc_core::platform::get_home_dir().join("Library/Caches/mc-test");
        let mut app = live_app(vec![DirNode::new_file(safe_path.clone(), "mc-test".into(), 100)]);
        app.marked.insert(safe_path);
        press(&mut app, KeyCode::Char('x')); // 打开确认框（live x）
        assert!(app.confirm_delete.is_some());
        // 模拟扫描自然完成、finalize 进行中：状态已切到 Sorting，confirm_delete 仍 Some。
        app.state = AppState::Sorting;
        let events = EventHandler::new();
        confirm_accept(&mut app, &events, &mut None, &mut None, &mut None);
        assert!(matches!(app.state, AppState::Sorting), "应仍在 Sorting 等 finalize，不转 Cleaning");
        assert!(app.pending_analyzer_delete.is_some(), "应暂存待删走 analyzer 路径");
        assert!(app.confirm_delete.is_none(), "确认框应关闭");
    }

    #[test]
    fn found_ignored_outside_scanning_state() {
        // 防污染守卫：非扫描态（如已返回 Menu）收到残留 Found 应被忽略，
        // 不得重建 scan_result 让下一个命令看到上一个命令的检测结果。
        use super::App;
        use crate::progress::handle_progress;
        use mc_core::models::SafetyLevel;
        use mc_core::progress::ProgressEvent;

        let mut app = App::new(); // 默认 Menu 态
        handle_progress(
            &mut app,
            ProgressEvent::Found {
                category: "缓存".to_string(),
                path: PathBuf::from("/root"),
                size: 10,
                safety: SafetyLevel::Safe,
                impact: String::new(),
                recovery: String::new(),
                preselect: true,
            },
        );
        assert!(app.scan_result.is_none(), "非扫描态应忽略残留 Found");
    }

    #[test]
    fn prune_paths_removes_marked_child_and_recomputes_size() {
        // root: big(5M) + keep(2M)，删 big 后应只剩 keep 且 root.size 重算为 2M
        let mut big = DirNode::new_dir(PathBuf::from("/r/big"), "big".into());
        big.children.push(DirNode::new_file(PathBuf::from("/r/big/f1"), "f1".into(), 5_000_000));
        big.size = 5_000_000;
        let mut keep = DirNode::new_dir(PathBuf::from("/r/keep"), "keep".into());
        keep.children.push(DirNode::new_file(PathBuf::from("/r/keep/f2"), "f2".into(), 2_000_000));
        keep.size = 2_000_000;
        let mut root = DirNode::new_dir(PathBuf::from("/r"), "r".into());
        root.children.push(big);
        root.children.push(keep);
        root.size = 7_000_000;

        let mut deleted = HashSet::new();
        deleted.insert(PathBuf::from("/r/big"));
        crate::analyzer_ops::prune_paths(&mut root, &deleted);

        assert_eq!(root.children.len(), 1);
        assert_eq!(root.children[0].name, "keep");
        assert_eq!(root.size, 2_000_000);
    }

    #[test]
    fn prune_paths_removes_nested_file_and_rolls_up_size() {
        // root -> a(dir) -> {b:100, c:300}，删 b 后 a 与 root 的 size 都应重算为 300
        let mut a = DirNode::new_dir(PathBuf::from("/r/a"), "a".into());
        a.children.push(DirNode::new_file(PathBuf::from("/r/a/b"), "b".into(), 100));
        a.children.push(DirNode::new_file(PathBuf::from("/r/a/c"), "c".into(), 300));
        a.size = 400;
        let mut root = DirNode::new_dir(PathBuf::from("/r"), "r".into());
        root.children.push(a);
        root.size = 400;

        let mut deleted = HashSet::new();
        deleted.insert(PathBuf::from("/r/a/b"));
        crate::analyzer_ops::prune_paths(&mut root, &deleted);

        assert_eq!(root.children[0].children.len(), 1);
        assert_eq!(root.children[0].size, 300);
        assert_eq!(root.size, 300);
    }

    #[test]
    fn clamp_nav_truncates_when_target_dir_deleted_and_clamps_cursor() {
        // root -> a(dir)；nav 指向 a。删除 a 后目标路径不再存在 → nav 应清空、cursor 夹回 0。
        let mut root = DirNode::new_dir(PathBuf::from("/r"), "r".into());
        root.children.push(DirNode::new_dir(PathBuf::from("/r/a"), "a".into()));
        let nav_before = vec![0];
        let targets = crate::analyzer_ops::nav_path_target_paths(&root, &nav_before);

        let mut deleted = HashSet::new();
        deleted.insert(PathBuf::from("/r/a"));
        crate::analyzer_ops::prune_paths(&mut root, &deleted);

        let mut nav = nav_before.clone();
        let mut cursor = 9;
        let mut stack = vec![0];
        crate::analyzer_ops::clamp_nav_after_prune(&root, &targets, &mut nav, &mut cursor, &mut stack);
        assert!(nav.is_empty());
        assert!(stack.is_empty());
        assert_eq!(cursor, 0);
    }

    #[test]
    fn clamp_nav_follows_target_by_path_after_earlier_sibling_removed() {
        // root -> [a(dir), b(dir), c(dir)]；nav 指向 b(index 1)。
        // 删除靠前兄弟 a 后 b 左移到 index 0；按裸索引会静默指向 c，按路径应仍锁定 b。
        let mut root = DirNode::new_dir(PathBuf::from("/r"), "r".into());
        for name in ["a", "b", "c"] {
            root.children
                .push(DirNode::new_dir(PathBuf::from(format!("/r/{name}")), name.into()));
        }
        let nav_before = vec![1]; // 指向 b
        let targets = crate::analyzer_ops::nav_path_target_paths(&root, &nav_before);

        let mut deleted = HashSet::new();
        deleted.insert(PathBuf::from("/r/a"));
        crate::analyzer_ops::prune_paths(&mut root, &deleted);

        let mut nav = nav_before.clone();
        let mut cursor = 0;
        let mut stack = vec![1];
        crate::analyzer_ops::clamp_nav_after_prune(&root, &targets, &mut nav, &mut cursor, &mut stack);
        // 索引已从 1 重映射到 0，且解析出的目标仍是 b（而非 c）。
        assert_eq!(nav, vec![0]);
        assert_eq!(super::resolve_nav_node(&root, &nav).path, PathBuf::from("/r/b"));
    }

    #[test]
    fn request_leave_to_menu_two_step_confirm_when_marked() {
        use super::{App, AppState};
        use crate::progress::request_leave_to_menu;
        let mut app = App::new();
        app.state = AppState::Results;
        app.marked.insert(PathBuf::from("/r/x"));
        // 第一次按 q：有标记项 → 仅置 pending_leave + 提示，不离开。
        request_leave_to_menu(&mut app, &mut None, &mut None, &mut None);
        assert!(app.pending_leave);
        assert!(matches!(app.state, AppState::Results));
        assert!(app.status_message.is_some());
        assert_eq!(app.marked.len(), 1);
        // 第二次按 q：真正返回菜单并清空标记/提示。
        request_leave_to_menu(&mut app, &mut None, &mut None, &mut None);
        assert!(matches!(app.state, AppState::Menu));
        assert!(app.marked.is_empty());
        assert!(!app.pending_leave);
    }

    fn results_app(expanded: bool) -> App {
        use super::AppState;
        use mc_core::models::{CategoryGroup, SafetyLevel, ScanItem, ScanResult};
        let items = vec![
            ScanItem::new(PathBuf::from("/r/a"), 10, SafetyLevel::Safe, "缓存".into()),
            ScanItem::new(PathBuf::from("/r/b"), 20, SafetyLevel::Safe, "缓存".into()),
        ];
        let cat = CategoryGroup::new("缓存".into(), items);
        let mut app = App::new();
        app.scan_result = Some(ScanResult::from_categories(vec![cat]));
        app.expanded = vec![expanded];
        app.state = AppState::Results;
        app
    }

    #[test]
    fn results_l_expands_collapsed_category() {
        // U6：l 展开折叠的分类（方向语义）。
        let mut app = results_app(false);
        app.result_cursor = 1; // rows: [Separator, Category]
        press(&mut app, KeyCode::Char('l'));
        assert!(app.expanded[0], "l 应展开折叠分类");
    }

    #[test]
    fn results_h_on_item_collapses_parent_not_menu() {
        use super::AppState;
        let mut app = results_app(true);
        app.result_cursor = 2; // rows: [Separator, Category, Item, Item] → 首个 Item
        press(&mut app, KeyCode::Char('h'));
        assert!(!app.expanded[0], "h 于子项应折叠父分类");
        assert!(matches!(app.state, AppState::Results), "不应返回菜单");
    }

    #[test]
    fn results_h_on_root_head_returns_to_menu() {
        use super::AppState;
        let mut app = results_app(false);
        app.result_cursor = 1; // 折叠的分类头
        press(&mut app, KeyCode::Char('h'));
        assert!(matches!(app.state, AppState::Menu), "根层无可折叠+无过滤，h 返回菜单");
    }

    #[test]
    fn results_esc_still_clears_filter() {
        // Esc 仍专责清过滤（不被 h/l 语义改动影响）。
        let mut app = results_app(true);
        app.filter_query = "a".into();
        app.result_cursor = 1;
        press(&mut app, KeyCode::Esc);
        assert!(app.filter_query.is_empty(), "Esc 应清过滤");
        assert!(matches!(app.state, super::AppState::Results), "清过滤不返回菜单");
    }

    #[test]
    fn request_leave_to_menu_immediate_when_no_marks() {
        use super::{App, AppState};
        use crate::progress::request_leave_to_menu;
        let mut app = App::new();
        app.state = AppState::Results;
        // 无标记：一次按 q 即返回菜单，不进入二次确认。
        request_leave_to_menu(&mut app, &mut None, &mut None, &mut None);
        assert!(matches!(app.state, AppState::Menu));
        assert!(!app.pending_leave);
    }

    // ===== 大文件清单面板（只读边界 + 快照语义）=====

    /// 建一棵含超阈值大文件的 live 树（`file_count` 可控，用于快照时点断言）。
    fn live_app_with_big_file() -> App {
        use mc_core::large_files::DEFAULT_LARGE_FILE_THRESHOLD as T;
        let mut app = live_app(vec![
            DirNode::new_file(PathBuf::from("/r/big.bin"), "big.bin".into(), T + 1),
            DirNode::new_file(PathBuf::from("/r/small.bin"), "small.bin".into(), 10),
        ]);
        if let crate::app::AppState::AnalyzingLive { file_count, .. } = &mut app.state {
            *file_count = 42;
        }
        app
    }

    #[test]
    fn f_opens_read_only_large_file_panel() {
        let mut app = live_app_with_big_file();
        press(&mut app, KeyCode::Char('F'));
        let panel = app.large_files.as_ref().expect("F 应打开大文件面板");
        assert_eq!(panel.report.files.len(), 1, "只有超阈值的 big.bin 入清单");
        assert_eq!(panel.report.files[0].path, PathBuf::from("/r/big.bin"));
        assert_eq!(panel.at_file_count, Some(42), "扫描期应记录快照时点");
        assert!(app.marked.is_empty(), "打开面板不得产生任何标记");
    }

    #[test]
    fn panel_swallows_delete_and_mark_keys() {
        // R6 按键入口：面板是只读的，x 不得弹删除确认、Space/d 不得改 marked，
        // 且这些键不能透传到下层 analyzer。
        let mut app = live_app_with_big_file();
        press(&mut app, KeyCode::Char('F'));
        press(&mut app, KeyCode::Char('x'));
        assert!(app.confirm_delete.is_none(), "面板打开时 x 不得弹出删除确认");
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Char('d'));
        assert!(app.marked.is_empty(), "面板打开时标记键不得写 marked");
        assert!(app.large_files.is_some(), "这些键应被吞掉，不该顺带关闭面板");
    }

    #[test]
    fn panel_swallows_mouse_clicks_on_list_below() {
        // R6 鼠标入口：mouse.rs 的覆盖层守卫是显式标志白名单，若漏加本面板，左键点击会穿透
        // 覆盖层去 toggle 下层 analyzer 行的标记——只读边界从鼠标侧漏空。这条是那个洞的回归锚。
        use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
        use ratatui::layout::Rect;

        let mut app = live_app_with_big_file();
        let term = Rect::new(0, 0, 80, 24);
        // three_row_layout: header 占 y=0..2，body 从 y=3 起，其上边框 1 行 → 首个内容行是 y=4。
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 5,
            row: 4,
            modifiers: KeyModifiers::empty(),
        };

        // 先证明这个坐标在没有面板时确实会标记（否则测试可能因坐标打空而假绿）。
        crate::mouse::handle_mouse(&mut app, click, term);
        assert!(!app.marked.is_empty(), "基线：无面板时该坐标应能标记，否则本测试无意义");

        app.marked.clear();
        press(&mut app, KeyCode::Char('F'));
        crate::mouse::handle_mouse(&mut app, click, term);
        assert!(app.marked.is_empty(), "面板打开时鼠标点击不得产生标记");
    }

    #[test]
    fn panel_snapshot_does_not_follow_incremental_stream() {
        // KTD5：面板持有值快照，打开后新到达的大文件不进入面板；关闭再打开才刷新。
        use crate::progress::handle_analyze_entry;
        use mc_core::large_files::DEFAULT_LARGE_FILE_THRESHOLD as T;
        use mc_core::progress::AnalyzeEvent;
        use mc_core::IncrementalTreeBuilder;

        let mut app = live_app_with_big_file();
        press(&mut app, KeyCode::Char('F'));
        assert_eq!(app.large_files.as_ref().unwrap().report.files.len(), 1);

        let mut builder = IncrementalTreeBuilder::new();
        handle_analyze_entry(
            &mut app,
            AnalyzeEvent::Entry {
                name: "newer.bin".into(),
                path: PathBuf::from("/r/newer.bin"),
                size: T * 9,
                is_file: true,
            },
            &mut builder,
        );
        assert_eq!(
            app.large_files.as_ref().unwrap().report.files.len(),
            1,
            "面板内容是快照，不随增量流变化"
        );

        press(&mut app, KeyCode::Char('F')); // 关闭
        assert!(app.large_files.is_none());
        press(&mut app, KeyCode::Char('F')); // 重开 → 刷新
        assert_eq!(
            app.large_files.as_ref().unwrap().report.files.len(),
            2,
            "重开应看到新到达的大文件"
        );
    }

    #[test]
    fn panel_closes_on_transition_to_sorting() {
        // 面板若跨过 finalize 存活：① 快照来自旧树语义过期；② 它会吞掉 Sorting 屏的 Esc
        // 取消键，用户会以为卡死。故转移时必须关闭。
        use crate::progress::transition_to_sorting;
        use crate::AppState;

        let mut app = live_app_with_big_file();
        press(&mut app, KeyCode::Char('F'));
        assert!(app.large_files.is_some());
        transition_to_sorting(&mut app, &mut None, &mut None, &mut None);
        assert!(matches!(app.state, AppState::Sorting));
        assert!(app.large_files.is_none(), "进入 Sorting 必须关闭大文件面板");
    }

    #[test]
    fn analyze_states_advertise_the_panel_key() {
        use crate::keymap::hints_for;
        use crate::AppState;
        use std::sync::Arc;

        let live = live_app_with_big_file();
        assert!(
            hints_for(&live.state).iter().any(|h| h.keys == "F"),
            "AnalyzingLive 的键位表应包含 F"
        );

        let mut settled = App::new();
        settled.state = AppState::Analyzing {
            tree_root: Arc::new(DirNode::new_dir(PathBuf::from("/r"), "r".into())),
            nav_path: Vec::new(),
            cursor: 0,
            cursor_stack: Vec::new(),
        };
        assert!(
            hints_for(&settled.state).iter().any(|h| h.keys == "F"),
            "Analyzing 的键位表应包含 F"
        );
        // 稳定态打开面板不标注快照时点（树已 finalize，内容就是全部）。
        press(&mut settled, KeyCode::Char('F'));
        assert_eq!(settled.large_files.as_ref().unwrap().at_file_count, None);
    }

    // ===== 从大文件清单跳转到树中所在层（U2/U3）=====

    use mc_core::large_files::DEFAULT_LARGE_FILE_THRESHOLD as BIG;

    /// 构造一棵含深层大文件的 live 树：根下 `small_dir`(10) 与 `deep`(BIG*2)，
    /// `deep` 下 `tiny.bin`(1) 与 `huge.bin`(BIG*2)。存储序 ≠ 显示序，覆盖置换翻译。
    fn live_app_with_deep_big_file() -> App {
        let mut deep = DirNode::new_dir(PathBuf::from("/r/deep"), "deep".into());
        deep.children = vec![
            DirNode::new_file(PathBuf::from("/r/deep/tiny.bin"), "tiny.bin".into(), 1),
            DirNode::new_file(PathBuf::from("/r/deep/huge.bin"), "huge.bin".into(), BIG * 2),
        ];
        deep.size = BIG * 2 + 1;

        let mut small_dir = DirNode::new_dir(PathBuf::from("/r/small_dir"), "small_dir".into());
        small_dir.children = vec![DirNode::new_file(
            PathBuf::from("/r/small_dir/s.bin"),
            "s.bin".into(),
            10,
        )];
        small_dir.size = 10;

        live_app(vec![small_dir, deep])
    }

    fn nav_of(app: &App) -> (Vec<usize>, usize) {
        match &app.state {
            AppState::AnalyzingLive { nav_path, cursor, .. }
            | AppState::Analyzing { nav_path, cursor, .. } => (nav_path.clone(), *cursor),
            other => panic!("应处于分析态，实际 {other:?}"),
        }
    }

    fn pinned_of(app: &App) -> Option<PathBuf> {
        match &app.state {
            AppState::AnalyzingLive { pinned_path, .. } => pinned_path.clone(),
            _ => None,
        }
    }

    #[test]
    fn live_enter_jumps_to_target_level_and_pins_it() {
        // R1/R2/R10/R11：live 态从清单 Enter 跳转 → 导航切到 deep 层、光标落在 huge.bin、
        // 面板关闭、目标被钉住。
        let mut app = live_app_with_deep_big_file();
        press(&mut app, KeyCode::Char('F'));
        assert_eq!(
            app.large_files.as_ref().unwrap().report.files[0].path,
            PathBuf::from("/r/deep/huge.bin"),
            "清单首项应是最大的 huge.bin"
        );

        press(&mut app, KeyCode::Enter);
        assert!(app.large_files.is_none(), "跳转后应关闭面板");
        let (nav, cursor) = nav_of(&app);
        // deep 的存储索引是 1（small_dir 先入），显示序是 0（体积更大）
        assert_eq!(nav, vec![1], "nav_path 应指向目标所在层 deep");
        assert_eq!(cursor, 0, "huge.bin 在 deep 层显示序为 0");
        assert_eq!(
            pinned_of(&app),
            Some(PathBuf::from("/r/deep/huge.bin")),
            "扫描期跳转必须钉住目标"
        );
        assert!(app.marked.is_empty(), "跳转是只读动作，不得写 marked");
    }

    #[test]
    fn settled_enter_jumps_without_pinning() {
        // 稳定态（Analyzing）：同样跳转到位，但无钉住概念（树已不再重排）。
        use std::sync::Arc;
        let mut deep = DirNode::new_dir(PathBuf::from("/r/deep"), "deep".into());
        deep.children = vec![DirNode::new_file(
            PathBuf::from("/r/deep/huge.bin"),
            "huge.bin".into(),
            BIG * 2,
        )];
        deep.size = BIG * 2;
        let mut root = DirNode::new_dir(PathBuf::from("/r"), "r".into());
        root.children = vec![deep];
        root.size = BIG * 2;

        let mut app = App::new();
        app.state = AppState::Analyzing {
            tree_root: Arc::new(root),
            nav_path: Vec::new(),
            cursor: 0,
            cursor_stack: Vec::new(),
        };
        press(&mut app, KeyCode::Char('F'));
        press(&mut app, KeyCode::Enter);
        let (nav, cursor) = nav_of(&app);
        assert_eq!(nav, vec![0]);
        assert_eq!(cursor, 0);
        assert!(app.large_files.is_none());
    }

    #[test]
    fn settled_jump_lands_on_storage_index_after_delete_broke_desc_order() {
        // 回归（评审 P1）：稳定态的 cursor 是**存储**索引（`draw` 用 sorted=false 走恒等序，
        // `Space`/`Enter` 也按 `children.get(cursor)` 取值）。而"finalize 后 children 恒降序"
        // 这个前提会被删除打破——`prune_paths` 剪枝后重算各层 size 但**不重排**。此后若跳转
        // 仍按显示序给 cursor，就会落在错行、高亮错行、`Space` 标记到错误路径（正是当年
        // 一刀切封锁「按位置标记」的那个误删形态）。
        use crate::analyzer_ops::restore_analyzer_after_delete;
        use std::sync::Arc;

        // 初始降序：first(BIG*3) 在存储 0，second(BIG*2) 在存储 1。
        let mut first = DirNode::new_dir(PathBuf::from("/r/first"), "first".into());
        first.children = vec![DirNode::new_file(
            PathBuf::from("/r/first/inner.bin"),
            "inner.bin".into(),
            BIG * 3,
        )];
        first.size = BIG * 3;
        let second = DirNode::new_file(PathBuf::from("/r/second.bin"), "second.bin".into(), BIG * 2);
        let mut root = DirNode::new_dir(PathBuf::from("/r"), "r".into());
        root.size = BIG * 5;
        root.children = vec![first, second];

        // 删掉 first 里的内容 → first.size 归零，存储序 [first(0), second(BIG*2)] 已非降序。
        let mut app = App::new();
        restore_analyzer_after_delete(
            &mut app,
            crate::app::AnalyzerReturn {
                tree: Arc::new(root),
                nav_path: Vec::new(),
                cursor: 0,
                cursor_stack: Vec::new(),
                deleted: vec![PathBuf::from("/r/first/inner.bin")],
                from_live: false,
            },
            BIG * 3,
            1,
            &[PathBuf::from("/r/first/inner.bin")],
        );

        press(&mut app, KeyCode::Char('F'));
        press(&mut app, KeyCode::Enter); // 清单只剩 second.bin（唯一超阈值项）
        let (nav, cursor) = nav_of(&app);
        assert!(nav.is_empty(), "second.bin 是根的直接子项，层级不变");

        // 关键断言：稳定态按存储索引取值，故 cursor 必须是 second.bin 的**存储**索引 1，
        // 而不是它此刻的显示序 0（size 重算后它才是最大的那一项）。
        let target = PathBuf::from("/r/second.bin");
        let AppState::Analyzing { tree_root, .. } = &app.state else {
            panic!("应为 Analyzing 态");
        };
        assert_eq!(
            tree_root.children.get(cursor).map(|c| c.path.clone()),
            Some(target.clone()),
            "稳定态 cursor 必须能按存储索引取回目标本身"
        );

        // 端到端证明：这个位置上按 Space 标记到的就是目标，而不是隔壁那一项。
        press(&mut app, KeyCode::Char(' '));
        assert!(app.marked.contains(&target), "标记应落在跳转目标上");
        assert!(
            !app.marked.contains(&PathBuf::from("/r/first")),
            "不得误标显示序同位置的其他项"
        );
    }

    #[test]
    fn enter_on_target_in_current_level_only_moves_cursor() {
        // AE5/R3：目标已在当前层 → 只移光标，nav_path 与层级不变。
        let mut app = live_app(vec![
            DirNode::new_file(PathBuf::from("/r/a.bin"), "a.bin".into(), BIG * 3),
            DirNode::new_file(PathBuf::from("/r/b.bin"), "b.bin".into(), BIG * 2),
        ]);
        press(&mut app, KeyCode::Char('F'));
        // 清单里选第二项 b.bin（显示序 1）
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Enter);
        let (nav, cursor) = nav_of(&app);
        assert!(nav.is_empty(), "同层跳转不得改变层级");
        assert_eq!(cursor, 1, "只把光标移到 b.bin 所在显示行");
        assert_eq!(pinned_of(&app), Some(PathBuf::from("/r/b.bin")));
    }

    #[test]
    fn enter_on_stale_path_keeps_panel_and_navigation_intact() {
        // AE4/R13/R14：清单项的路径已不在树中 → 不跳转、面板保留、导航一字不改、有提示。
        let mut app = live_app_with_deep_big_file();
        press(&mut app, KeyCode::Char('F'));
        let before = nav_of(&app);
        // 把树里的目标剪掉，模拟"清单持有的路径已消失"（面板持值快照，仍列着它）。
        if let AppState::AnalyzingLive { tree_root, .. } = &mut app.state {
            tree_root.children.retain(|c| c.name != "deep");
        }
        press(&mut app, KeyCode::Enter);
        assert!(app.large_files.is_some(), "失败必须保留面板，用户还要处理下一项");
        assert_eq!(nav_of(&app), before, "导航状态必须一字不改");
        assert!(pinned_of(&app).is_none(), "失败不得钉住");
        let msg = app.status_message.as_deref().unwrap_or_default();
        assert!(
            msg.contains("已不在当前分析树中"),
            "应说明路径已不在分析树中，实际：{msg}"
        );
    }

    #[test]
    fn f_returns_to_panel_with_cursor_on_last_jumped_item() {
        // R6/R7/R8：跳转后按 F 取回清单 → 快照重算，光标停在上次跳转那一项。
        let mut app = live_app(vec![
            DirNode::new_file(PathBuf::from("/r/a.bin"), "a.bin".into(), BIG * 3),
            DirNode::new_file(PathBuf::from("/r/b.bin"), "b.bin".into(), BIG * 2),
            DirNode::new_file(PathBuf::from("/r/c.bin"), "c.bin".into(), BIG),
        ]);
        press(&mut app, KeyCode::Char('F'));
        press(&mut app, KeyCode::Char('j')); // 选 b.bin（索引 1）
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            app.large_files_anchor,
            Some((PathBuf::from("/r/b.bin"), 1)),
            "跳转应写下回程锚点（路径 + 当时索引）"
        );

        press(&mut app, KeyCode::Char('F')); // 取回清单
        let panel = app.large_files.as_ref().expect("F 应重开面板");
        assert_eq!(panel.report.files.len(), 3, "快照重算");
        assert_eq!(
            panel.report.files[panel.cursor].path,
            PathBuf::from("/r/b.bin"),
            "光标应停回上次跳转的那一项"
        );
    }

    #[test]
    fn f_clamps_anchor_to_neighbour_when_item_gone_from_snapshot() {
        // AE1/R8：跳转后原项已从新快照消失（被删）→ 光标 clamp 到锚点索引对应的相邻项。
        let mut app = live_app(vec![
            DirNode::new_file(PathBuf::from("/r/a.bin"), "a.bin".into(), BIG * 3),
            DirNode::new_file(PathBuf::from("/r/b.bin"), "b.bin".into(), BIG * 2),
            DirNode::new_file(PathBuf::from("/r/c.bin"), "c.bin".into(), BIG),
        ]);
        press(&mut app, KeyCode::Char('F'));
        press(&mut app, KeyCode::Char('j')); // b.bin，索引 1
        press(&mut app, KeyCode::Enter);

        // 模拟 b.bin 已被删除并从树中剪除
        if let AppState::AnalyzingLive { tree_root, .. } = &mut app.state {
            tree_root.children.retain(|c| c.name != "b.bin");
        }
        press(&mut app, KeyCode::Char('F'));
        let panel = app.large_files.as_ref().unwrap();
        assert_eq!(panel.report.files.len(), 2, "新快照不含已删项");
        assert_eq!(panel.cursor, 1, "clamp 到锚点索引 → 原位置的相邻项 c.bin");
        assert_eq!(panel.report.files[panel.cursor].path, PathBuf::from("/r/c.bin"));
    }

    #[test]
    fn anchor_clamp_does_not_exceed_shrunken_snapshot() {
        // 锚点索引大于新快照长度（末尾多项被删）时不得越界。
        let mut app = live_app(vec![
            DirNode::new_file(PathBuf::from("/r/a.bin"), "a.bin".into(), BIG * 3),
            DirNode::new_file(PathBuf::from("/r/b.bin"), "b.bin".into(), BIG * 2),
        ]);
        press(&mut app, KeyCode::Char('F'));
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Enter);
        if let AppState::AnalyzingLive { tree_root, .. } = &mut app.state {
            tree_root.children.retain(|c| c.name == "a.bin");
        }
        press(&mut app, KeyCode::Char('F'));
        let panel = app.large_files.as_ref().unwrap();
        assert_eq!(panel.report.files.len(), 1);
        assert_eq!(panel.cursor, 0, "只剩一项时光标应夹到 0");
    }

    #[test]
    fn successful_jump_clears_stale_failure_message() {
        // 评审发现：先对陈旧项 Enter（失败并写提示）、再对有效项 Enter（成功切层），
        // 若不清提示，屏上会挂着"未跳转"与已经切层的界面自相矛盾。
        let mut app = live_app(vec![
            DirNode::new_file(PathBuf::from("/r/a.bin"), "a.bin".into(), BIG * 3),
            DirNode::new_file(PathBuf::from("/r/b.bin"), "b.bin".into(), BIG * 2),
        ]);
        press(&mut app, KeyCode::Char('F'));
        // 先把 a.bin 从树里摘掉，令清单首项跳转失败。
        if let AppState::AnalyzingLive { tree_root, .. } = &mut app.state {
            tree_root.children.retain(|c| c.name != "a.bin");
        }
        press(&mut app, KeyCode::Enter);
        assert!(
            app.status_message.is_some(),
            "前置条件：对陈旧项跳转应留下说明"
        );

        // 面板仍开着，移到仍存在的 b.bin 再跳一次 —— 这次应成功且清掉旧提示。
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Enter);
        assert!(app.large_files.is_none(), "本次应跳转成功并关闭面板");
        assert!(
            app.status_message.is_none(),
            "跳转成功必须清掉上一次的失败提示，实际：{:?}",
            app.status_message
        );
    }

    /// 三个超阈值文件同层的 live 树：`deep` 下 a(BIG*5) / b(BIG*4) / c(BIG*3)，
    /// 故清单列 3 项、`deep` 层显示序为 [a, b, c]。用于把跳转落点放到**中间行**，
    /// 让翻页/首末行六个键都真的产生位移（落在 0 行或末行时它们会被 clamp 成 no-op）。
    fn live_app_with_three_big_files() -> App {
        let mut deep = DirNode::new_dir(PathBuf::from("/r/deep"), "deep".into());
        deep.children = vec![
            DirNode::new_file(PathBuf::from("/r/deep/a.bin"), "a.bin".into(), BIG * 5),
            DirNode::new_file(PathBuf::from("/r/deep/b.bin"), "b.bin".into(), BIG * 4),
            DirNode::new_file(PathBuf::from("/r/deep/c.bin"), "c.bin".into(), BIG * 3),
        ];
        deep.size = BIG * 12;
        live_app(vec![deep])
    }

    /// 带修饰键按一次（`press` 不带修饰键，Ctrl+d/u 走 modifiers 分支故需单独构造）。
    fn press_ctrl(app: &mut App, key: KeyCode) {
        let events = EventHandler::new();
        handle_key(
            app,
            key,
            KeyModifiers::CONTROL,
            &events,
            &mut None,
            &mut None,
            &mut None,
        );
    }

    /// 打开清单、下移 `steps` 项后跳转，落点即清单第 `steps` 项。
    fn jump_to_list_item(app: &mut App, steps: usize) {
        press(app, KeyCode::Char('F'));
        for _ in 0..steps {
            press(app, KeyCode::Char('j'));
        }
        press(app, KeyCode::Enter);
    }

    #[test]
    fn every_paging_key_releases_pin_when_cursor_actually_moves() {
        // 计划要求"逐入口列测试"：翻页/首末行这几个键也是位置动作，任一个漏了解除钉住，
        // 用户就会在自以为已经移开之后，被下一次流式重排把光标拉回目标（随后 Space 标错）。
        // 表驱动逐键覆盖，避免只测 j/k 就以为覆盖完了。
        //
        // 落点取**中间行**（清单第 2 项 b.bin → deep 层显示序 1）：这样上行键与下行键都真的
        // 产生位移。若落在 0 行，`PageUp`/`Home` 会被 clamp 成 no-op，测的就不是"解除"而是
        // 边界语义了（那条由 `boundary_noop_move_keeps_pin` 负责）。
        for key in [
            KeyCode::PageDown,
            KeyCode::PageUp,
            KeyCode::Char('g'),
            KeyCode::Char('G'),
            KeyCode::Home,
            KeyCode::End,
        ] {
            let mut app = live_app_with_three_big_files();
            jump_to_list_item(&mut app, 1);
            assert_eq!(
                nav_of(&app).1,
                1,
                "前置条件：落点应在中间行，否则该键会被 clamp 成 no-op（{key:?}）"
            );
            assert!(pinned_of(&app).is_some(), "前置条件：跳转后应处于钉住态（{key:?}）");
            press(&mut app, key);
            assert!(
                pinned_of(&app).is_none(),
                "{key:?} 产生了位移，必须解除钉住"
            );
        }
    }

    #[test]
    fn boundary_noop_move_keeps_pin() {
        // 边界语义（刻意如此，非遗漏）：光标被守卫或 clamp 拦住、一格未动时**保留**钉住——
        // "解除"要的是用户真的移开了，而不是按了一下键。没有位移就没有"用户已在别处"的语义。
        // 漏掉这条判定的后果不是误删（`Space` 与渲染高亮同源），而是钉住悄悄失效：
        // 用户按了个没让光标动的键，随后的流式重排就把目标行挤走了。
        //
        // 逐键覆盖两侧边界。上行键在首行、下行键在末行，各自都该是 no-op。
        let first_row_keys = [
            KeyCode::Char('k'),
            KeyCode::Up,
            KeyCode::PageUp,
            KeyCode::Home,
            KeyCode::Char('g'),
        ];
        let last_row_keys = [
            KeyCode::Char('j'),
            KeyCode::Down,
            KeyCode::PageDown,
            KeyCode::End,
            KeyCode::Char('G'),
        ];

        // 落点在首行（清单首项 a.bin → deep 层显示序 0）
        for key in first_row_keys {
            let mut app = live_app_with_three_big_files();
            jump_to_list_item(&mut app, 0);
            let before = pinned_of(&app);
            assert!(before.is_some(), "前置条件：跳转后应钉住（{key:?}）");
            assert_eq!(nav_of(&app).1, 0, "前置条件：落点应在首行（{key:?}）");
            press(&mut app, key);
            assert_eq!(
                pinned_of(&app),
                before,
                "{key:?} 在首行无位移，不得解除钉住"
            );
        }

        // 落点在末行（清单第 3 项 c.bin → deep 层显示序 2）
        for key in last_row_keys {
            let mut app = live_app_with_three_big_files();
            jump_to_list_item(&mut app, 2);
            let before = pinned_of(&app);
            assert!(before.is_some(), "前置条件：跳转后应钉住（{key:?}）");
            assert_eq!(nav_of(&app).1, 2, "前置条件：落点应在末行（{key:?}）");
            press(&mut app, key);
            assert_eq!(
                pinned_of(&app),
                before,
                "{key:?} 在末行无位移，不得解除钉住"
            );
        }
    }

    #[test]
    fn ctrl_paging_keys_respect_displacement_for_pin_release() {
        // Ctrl+d / Ctrl+u 与其余翻页键同一判据：真位移才解除，被 clamp 则保留。
        // 中间行出发 → 两者都位移；边界出发 → 各自那一侧是 no-op。
        for key in [KeyCode::Char('d'), KeyCode::Char('u')] {
            let mut app = live_app_with_three_big_files();
            jump_to_list_item(&mut app, 1);
            assert!(pinned_of(&app).is_some());
            press_ctrl(&mut app, key);
            assert!(
                pinned_of(&app).is_none(),
                "Ctrl+{key:?} 从中间行出发有位移，必须解除钉住"
            );
        }

        // Ctrl+u 在首行、Ctrl+d 在末行：被 clamp 成 no-op，保留钉住。
        for (key, steps) in [(KeyCode::Char('u'), 0), (KeyCode::Char('d'), 2)] {
            let mut app = live_app_with_three_big_files();
            jump_to_list_item(&mut app, steps);
            let before = pinned_of(&app);
            assert!(before.is_some());
            press_ctrl(&mut app, key);
            assert_eq!(
                pinned_of(&app),
                before,
                "Ctrl+{key:?} 无位移，不得解除钉住"
            );
        }
    }

    #[test]
    fn mouse_click_after_jump_releases_pin_and_marks_clicked_row() {
        // R11 的第三个入口（键盘、滚轮之外）：左键点击既移光标又标记。它必须先按有效光标
        // 复算命中窗口（否则"点第几行"与"画第几行"错位、标到别的项），并解除钉住。
        use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
        use ratatui::layout::Rect;

        let mut app = live_app_with_deep_big_file();
        press(&mut app, KeyCode::Char('F'));
        press(&mut app, KeyCode::Enter); // 跳到 deep 层并钉住 huge.bin
        assert!(pinned_of(&app).is_some());

        let term = Rect::new(0, 0, 80, 24);
        // body 从 y=3 起、其上边框 1 行 → 首个内容行是 y=4（与既有鼠标测试同一坐标推导）。
        crate::mouse::handle_mouse(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 5,
                row: 4,
                modifiers: KeyModifiers::empty(),
            },
            term,
        );
        assert!(pinned_of(&app).is_none(), "左键点击必须解除钉住");
        // deep 层显示序第 0 行就是 huge.bin（BIG*2 > 1），故点它应标到 huge.bin 本身。
        assert!(
            app.marked.contains(&PathBuf::from("/r/deep/huge.bin")),
            "点击应标记该行对应的路径，实际 marked={:?}",
            app.marked
        );
    }

    #[test]
    fn manual_move_after_jump_releases_pin() {
        // AE3/R11：跳转后按 j 手动移光标 → 钉住解除，后续重排不再把光标拉回目标。
        let mut app = live_app_with_deep_big_file();
        press(&mut app, KeyCode::Char('F'));
        press(&mut app, KeyCode::Enter);
        assert!(pinned_of(&app).is_some());
        press(&mut app, KeyCode::Char('j'));
        assert!(pinned_of(&app).is_none(), "手动移动光标必须解除钉住");
    }

    #[test]
    fn scroll_wheel_after_jump_releases_pin() {
        // R11 的鼠标入口：滚轮同样是手动移动光标，必须解除钉住（漏掉就会出现按键跳两格）。
        use crossterm::event::{MouseEvent, MouseEventKind};
        use ratatui::layout::Rect;

        let mut app = live_app_with_deep_big_file();
        press(&mut app, KeyCode::Char('F'));
        press(&mut app, KeyCode::Enter);
        assert!(pinned_of(&app).is_some());
        crate::mouse::handle_mouse(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::ScrollDown,
                column: 5,
                row: 5,
                modifiers: KeyModifiers::empty(),
            },
            Rect::new(0, 0, 80, 24),
        );
        assert!(pinned_of(&app).is_none(), "滚轮滚动必须解除钉住");
    }

    #[test]
    fn leaving_level_releases_pin() {
        // 进出层解除钉住：钉住路径属于离开的那一层，带进新层语义已错。
        // 名字说的是"离开"而非"进入"：清单只含**文件**，故跳转后光标必落在文件上，
        // 下钻入口被 `!c.is_file` 守卫拦住、在钉住态不可达；那条 note_manual_nav 是
        // 防御性的（将来若允许跳到目录才会走到）。这里覆盖真正可达的回退方向。
        let mut app = live_app_with_deep_big_file();
        press(&mut app, KeyCode::Char('F'));
        press(&mut app, KeyCode::Enter); // 跳到 deep 层，钉住 huge.bin
        assert!(pinned_of(&app).is_some());
        press(&mut app, KeyCode::Backspace); // 回退一层
        assert!(pinned_of(&app).is_none(), "回退层应解除钉住");
    }

    #[test]
    fn follow_largest_does_not_steal_cursor_from_pinned_target() {
        // KTD3 + R11：跳转置 user_navigated 故 follow-largest 不再把光标钉回 0；
        // 且即便同层灌入更大的兄弟项，有效光标仍指向钉住的目标。
        use crate::progress::handle_analyze_entry;
        use mc_core::progress::AnalyzeEvent;
        use mc_core::IncrementalTreeBuilder;

        let mut app = live_app_with_deep_big_file();
        press(&mut app, KeyCode::Char('F'));
        press(&mut app, KeyCode::Enter); // 光标在 deep 层的 huge.bin（显示序 0）

        // 往 deep 层灌入一个更大的兄弟，把 huge.bin 挤到第 1 行
        let mut builder = IncrementalTreeBuilder::new();
        handle_analyze_entry(
            &mut app,
            AnalyzeEvent::Entry {
                name: "giant.bin".into(),
                path: PathBuf::from("/r/deep/giant.bin"),
                size: BIG * 9,
                is_file: true,
            },
            &mut builder,
        );

        // 有效光标随目标下移；裸 cursor 未被 follow-largest 抢回 0 之外的语义由钉住兜住。
        let (children, cursor, pinned, user_navigated) = match &app.state {
            AppState::AnalyzingLive {
                tree_root, nav_path, cursor, pinned_path, user_navigated, ..
            } => {
                let node = crate::resolve_nav_node(tree_root, nav_path);
                (node.children.clone(), *cursor, pinned_path.clone(), *user_navigated)
            }
            other => panic!("应仍在 live 态，实际 {other:?}"),
        };
        // KTD3 的唯一判别断言：钉住命中时 effective_cursor 完全忽略裸 cursor，故只看
        // 有效光标无法区分"跳转置了 user_navigated"与"没置"——必须直接断言该标志，
        // 否则删掉 jump_from_large_files 里那行赋值，本测试照样会绿（评审发现）。
        assert!(user_navigated, "跳转必须置 user_navigated，否则 follow-largest 会抢光标");
        assert_eq!(pinned, Some(PathBuf::from("/r/deep/huge.bin")), "钉住不应被流式事件清掉");
        let effective = crate::ui::analyzer::effective_cursor(&children, pinned.as_ref(), cursor);
        assert_eq!(
            crate::ui::analyzer::path_at_display_index(&children, effective),
            Some(PathBuf::from("/r/deep/huge.bin")),
            "有效光标必须仍指向钉住的目标，而非当下最大的 giant.bin"
        );
    }

    #[test]
    fn space_under_pin_marks_the_pinned_target_not_the_row_position() {
        // R11 的收益点：钉住状态下按 Space 标记的是目标本身，而非"当下显示序同位置"的别的项。
        // 这正是当年"按位置标记误标最大项"的缺陷形态，钉住必须挡住它。
        use crate::progress::handle_analyze_entry;
        use mc_core::progress::AnalyzeEvent;
        use mc_core::IncrementalTreeBuilder;

        let mut app = live_app_with_deep_big_file();
        press(&mut app, KeyCode::Char('F'));
        press(&mut app, KeyCode::Enter);

        let mut builder = IncrementalTreeBuilder::new();
        handle_analyze_entry(
            &mut app,
            AnalyzeEvent::Entry {
                name: "giant.bin".into(),
                path: PathBuf::from("/r/deep/giant.bin"),
                size: BIG * 9,
                is_file: true,
            },
            &mut builder,
        );

        press(&mut app, KeyCode::Char(' '));
        assert!(
            app.marked.contains(&PathBuf::from("/r/deep/huge.bin")),
            "应标记钉住的目标 huge.bin"
        );
        assert!(
            !app.marked.contains(&PathBuf::from("/r/deep/giant.bin")),
            "不得误标挤到该行位置的 giant.bin"
        );
    }

    #[test]
    fn panel_enter_does_not_write_marked_or_confirm() {
        // 只读边界回归（R5）：Enter 是本轮唯一新增的面板按键，它只改导航坐标——
        // 不写 marked、不弹删除确认。评审可据此逐条核对"零新增删除授权面"。
        let mut app = live_app_with_deep_big_file();
        press(&mut app, KeyCode::Char('F'));
        press(&mut app, KeyCode::Enter);
        assert!(app.marked.is_empty(), "跳转不得写 marked");
        assert!(app.confirm_delete.is_none(), "跳转不得进入任何删除确认路径");
    }

    // ===== 鼠标：命中测试 / 滚动 / 视口起始行 =====

    #[test]
    fn window_start_matches_liststate_offset_zero() {
        use crate::ui::chrome::window_start;
        // 光标在第一屏：窗口从 0 开始
        assert_eq!(window_start(0, 10), 0);
        assert_eq!(window_start(9, 10), 0);
        // 光标超出一屏：钉在窗口末行 → start = cursor+1-vh
        assert_eq!(window_start(10, 10), 1);
        assert_eq!(window_start(50, 10), 41);
        // 可见高度 0：退化为 0，不 panic
        assert_eq!(window_start(5, 0), 0);
    }

    #[test]
    fn hit_row_maps_visible_rows_and_rejects_borders() {
        use crate::mouse::hit_row;
        use ratatui::layout::Rect;
        // y=3, height=12 → 上下边框各 1 行，可见内容行 = 10（全局行 4..=13）
        let area = Rect::new(0, 3, 40, 12);
        // 首个可见行 → idx 0
        assert_eq!(hit_row(area, 5, 4, 0, 100), Some(0));
        // 末个可见行 → idx 9
        assert_eq!(hit_row(area, 5, 13, 0, 100), Some(9));
        // 上边框 / 下边框 → None
        assert_eq!(hit_row(area, 5, 3, 0, 100), None);
        assert_eq!(hit_row(area, 5, 14, 0, 100), None);
        // 水平越界（col == x+width）→ None
        assert_eq!(hit_row(area, 40, 4, 0, 100), None);
        // 空列表 → None
        assert_eq!(hit_row(area, 5, 4, 0, 0), None);
    }

    #[test]
    fn hit_row_accounts_for_scroll_offset() {
        use crate::mouse::hit_row;
        use ratatui::layout::Rect;
        let area = Rect::new(0, 3, 40, 12); // 可见 10 行
        // cursor=50 → window_start = 41；点首个可见行 → idx 41
        assert_eq!(hit_row(area, 5, 4, 50, 100), Some(41));
        // cursor=50 点末个可见行 → idx 50
        assert_eq!(hit_row(area, 5, 13, 50, 100), Some(50));
    }

    #[test]
    fn hit_row_click_below_last_item_is_none() {
        use crate::mouse::hit_row;
        use ratatui::layout::Rect;
        let area = Rect::new(0, 3, 40, 12); // 可见 10 行
        // 仅 5 项，点第 8 个可见行（visible_row=7 → idx 7 ≥ total）→ None
        assert_eq!(hit_row(area, 5, 11, 0, 5), None);
        // 点第 5 个可见行（idx 4，最后一项）→ Some(4)
        assert_eq!(hit_row(area, 5, 8, 0, 5), Some(4));
    }

    #[test]
    fn scroll_cursor_steps_and_clamps() {
        use crate::mouse::scroll_cursor;
        // 向下步进 3，不越界
        let mut c = 0;
        assert!(scroll_cursor(&mut c, 100, true));
        assert_eq!(c, 3);
        // 接近末尾时 clamp 到 len-1
        let mut c = 98;
        assert!(scroll_cursor(&mut c, 100, true));
        assert_eq!(c, 99);
        // 向上 saturating 到 0
        let mut c = 1;
        assert!(scroll_cursor(&mut c, 100, false));
        assert_eq!(c, 0);
        // 已在 0 上滚：无变化
        let mut c = 0;
        assert!(!scroll_cursor(&mut c, 100, false));
        assert_eq!(c, 0);
        // 空列表：无变化、不 panic
        let mut c = 0;
        assert!(!scroll_cursor(&mut c, 0, true));
        assert_eq!(c, 0);
    }

    // ===== 退出生命周期：写文件系统的后台线程必须被等到（R16/KTD4）=====

    #[test]
    fn exit_path_waits_for_the_undo_thread_to_finish() {
        // 这条是 U5 六类手工变异里的第六类专用施压点。
        //
        // 首版把 join 内联在 `run_app` 尾部，于是"去掉退出 join"这个变异**一个测试都不红**
        // ——护栏压在了需要真终端才能触达的地方（实测：删掉后 200 条全绿）。现在
        // `join_filesystem_writers` 是命名函数，可以直接对它施压。
        //
        // gate 用 200ms 睡眠而非 channel 握手：没有 join 时断言会在线程置位**之前**执行，
        // 稳定地红；有 join 时必然在其后，稳定地绿。用握手反而会留下"send 之后线程可能刚好
        // 已跑完"的偶发绿窗口，那就又变成一个测不准的护栏。
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        let finished = Arc::new(AtomicBool::new(false));
        let flag = finished.clone();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            flag.store(true, Ordering::SeqCst);
        });

        let mut app = App::new();
        app.history_undo_thread = Some(handle);
        assert!(
            !finished.load(Ordering::SeqCst),
            "前置：线程此刻还没跑完，否则这条测试压不到任何窗口"
        );

        join_filesystem_writers(&mut app);

        assert!(
            finished.load(Ordering::SeqCst),
            "退出路径必须等到恢复线程跑完——否则进程会终止在 fs::rename 中途，\
             留下「一部分放回、一部分还在废纸篓」的状态"
        );
        assert!(app.history_undo_thread.is_none(), "join 后句柄应已取走");
    }

    #[test]
    fn exit_path_also_waits_for_the_delete_thread() {
        // 同一函数的另一半：写账本的删除线程（既有的丢账本窗口）同样不得被放弃。
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        let finished = Arc::new(AtomicBool::new(false));
        let flag = finished.clone();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            flag.store(true, Ordering::SeqCst);
        });

        let mut app = App::new();
        app.delete_thread = Some(handle);
        join_filesystem_writers(&mut app);
        assert!(finished.load(Ordering::SeqCst), "退出路径必须等到删除线程写完账本");
        assert!(app.delete_thread.is_none());
    }

    #[test]
    fn panicking_loop_still_joins_filesystem_writers() {
        // 变异靶：去掉 `with_writer_join` 里的 `catch_unwind`，本条转红。
        //
        // panic 会 unwind 越过调用点之后的一切，而 run() 的 panic hook 只恢复终端、不管 join。
        // 若不接住，主线程 panic 时进程可能终止在恢复线程逐项 rename 的中途——与 R16 要防的是
        // 同一个窗口，只是走 panic 出口（第二轮跨模型评审发现）。
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        let finished = Arc::new(AtomicBool::new(false));
        let flag = finished.clone();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            flag.store(true, Ordering::SeqCst);
        });

        let mut app = App::new();
        app.history_undo_thread = Some(handle);

        // 静音 panic 输出：这条测试**故意**制造 panic，让它照常打印会污染测试日志。
        let prior_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            with_writer_join(&mut app, |_| panic!("模拟主循环 panic"))
        }));
        std::panic::set_hook(prior_hook);

        assert!(caught.is_err(), "panic 必须原样抛回，不得被吞掉");
        assert!(
            finished.load(Ordering::SeqCst),
            "panic 路径也必须先等恢复线程收尾——否则进程会在 fs::rename 中途终止"
        );
    }

    #[test]
    fn with_writer_join_waits_on_the_error_exit_too() {
        // `?` 错误出口（关掉 PTY、写 stdout 失败）同样不得绕过收尾。
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        let finished = Arc::new(AtomicBool::new(false));
        let flag = finished.clone();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            flag.store(true, Ordering::SeqCst);
        });

        let mut app = App::new();
        app.history_undo_thread = Some(handle);

        let result = with_writer_join(&mut app, |_| Err(anyhow::anyhow!("终端写失败")));

        assert!(result.is_err(), "错误必须原样返回");
        assert!(finished.load(Ordering::SeqCst), "错误出口也必须先等恢复线程收尾");
    }

    #[test]
    fn exit_path_is_a_noop_without_filesystem_writers() {
        // 没有写任务时不得挂住退出（也不得 panic）。
        let mut app = App::new();
        join_filesystem_writers(&mut app);
        assert!(app.delete_thread.is_none());
        assert!(app.history_undo_thread.is_none());
    }
}
