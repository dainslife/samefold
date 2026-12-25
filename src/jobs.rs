//! UI를 멈추지 않도록 다른 스레드에서 하는 일

use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::{Arc, Mutex};

use anyhow::{Result, anyhow};
use eframe::egui::Context;

use crate::db::Progress;

/// 일하는 쪽과 화면이 함께 보는 상태
pub struct JobState {
    pub progress: Progress,
    stage: Mutex<(String, Unit)>,
    ctx: Context,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Unit {
    #[default]
    Items,
    Bytes,
}

impl JobState {
    pub fn set_stage(&self, name: &str, unit: Unit) {
        self.progress.done.store(0, Ordering::Relaxed);
        self.progress.total.store(0, Ordering::Relaxed);
        *self.stage.lock().unwrap() = (name.to_owned(), unit);
        self.ctx.request_repaint();
    }

    pub fn stage(&self) -> (String, Unit) {
        self.stage.lock().unwrap().clone()
    }
}

pub struct Job<T> {
    pub title: String,
    pub state: Arc<JobState>,
    receiver: Receiver<Result<T>>,
}

impl<T: Send + 'static> Job<T> {
    pub fn spawn(
        ctx: &Context,
        title: &str,
        work: impl FnOnce(&Arc<JobState>) -> Result<T> + Send + 'static,
    ) -> Self {
        let state = Arc::new(JobState {
            progress: Progress::default(),
            stage: Mutex::default(),
            ctx: ctx.clone(),
        });
        let (tx, receiver) = channel();
        let (shared, ctx) = (state.clone(), ctx.clone());
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&shared)))
                .unwrap_or_else(|_| Err(anyhow!("내부 오류로 작업이 중단됨")));
            let _ = tx.send(result);
            ctx.request_repaint();
        });
        Self {
            title: title.to_owned(),
            state,
            receiver,
        }
    }

    /// 끝났으면 결과를 돌려준다.
    pub fn poll(&self) -> Option<Result<T>> {
        match self.receiver.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(anyhow!("작업 스레드가 사라짐"))),
        }
    }

    pub fn cancel(&self) {
        self.state.progress.cancel.store(true, Ordering::Relaxed);
    }

    pub fn cancelling(&self) -> bool {
        self.state.progress.cancel.load(Ordering::Relaxed)
    }
}
