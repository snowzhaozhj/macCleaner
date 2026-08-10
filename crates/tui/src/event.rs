use crossbeam_channel::{bounded, unbounded, Receiver, Sender};
use crossterm::event::{self, Event, KeyEvent, MouseEvent};
use mc_core::progress::ProgressEvent;
use std::thread;
use std::time::Duration;

pub struct EventHandler {
    pub key_rx: Receiver<KeyEvent>,
    pub mouse_rx: Receiver<MouseEvent>,
    pub progress_rx: Receiver<ProgressEvent>,
    /// History 页三类后台任务（加载/探测/撤销）的共用回报通道。
    ///
    /// **恒存在，不随进出页面创建销毁**（对比 `analyze_rx` 那种 `Option<Receiver>`）：
    /// 陈旧回写由代次校验挡住，而不是靠 drop receiver 让 send 失败（KTD4/KTD7）。这样
    /// 离开页面后回来的旧响应会被真正**收到并按代次丢弃**——可测；若靠 drop，同一场景
    /// 变成 send 静默失败，测试就压不到"旧结果不得污染新状态"这个窗口上。
    /// 也因此静态态的 `select!` 可以无条件包含它，不必为 `Option` 分支写两套。
    pub history_rx: Receiver<crate::history::HistoryEvent>,
    progress_tx: Sender<ProgressEvent>,
    history_tx: Sender<crate::history::HistoryEvent>,
}

impl EventHandler {
    pub fn new() -> Self {
        let (key_tx, key_rx) = unbounded();
        let (mouse_tx, mouse_rx) = unbounded();
        let (progress_tx, progress_rx) = bounded::<ProgressEvent>(100);
        // 无界：History 事件量极小（每次刷新 1 条、每行探测 1 条），但**绝不能背压**——
        // 撤销线程若在 send 上阻塞，退出路径的 join 就会死等，把"不在 rename 中途终止"
        // 的保护变成挂死。
        let (history_tx, history_rx) = unbounded::<crate::history::HistoryEvent>();

        thread::spawn(move || {
            loop {
                if event::poll(Duration::from_millis(50)).unwrap_or(false) {
                    match event::read() {
                        // key_tx 失败 = 主循环已退出（Receiver drop），结束读线程。
                        // 鼠标事件尽力转发；捕获未开启时终端不会产生 Mouse 事件。
                        Ok(Event::Key(key)) => {
                            if key_tx.send(key).is_err() {
                                break;
                            }
                        }
                        Ok(Event::Mouse(m)) => {
                            let _ = mouse_tx.send(m);
                        }
                        _ => {}
                    }
                }
            }
        });

        Self {
            key_rx,
            mouse_rx,
            progress_rx,
            history_rx,
            progress_tx,
            history_tx,
        }
    }

    pub fn progress_sender(&self) -> Sender<ProgressEvent> {
        self.progress_tx.clone()
    }

    /// History 后台任务的事件发送端（加载/探测/撤销共用）。
    pub fn history_sender(&self) -> &Sender<crate::history::HistoryEvent> {
        &self.history_tx
    }
}
