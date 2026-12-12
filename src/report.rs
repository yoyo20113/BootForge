//! Communication between the worker thread and the UI: log, progress, cancellation.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const CANCELLED: &str = "Operation cancelled.";

pub enum Msg {
    Log(String),
    Progress { stage: String, fraction: f32, detail: String },
}

#[derive(Clone)]
pub struct Reporter {
    tx: Sender<Msg>,
    cancel: Arc<AtomicBool>,
    repaint: Arc<dyn Fn() + Send + Sync>,
    last: Arc<Mutex<Instant>>,
}

impl Reporter {
    pub fn new(tx: Sender<Msg>, cancel: Arc<AtomicBool>, repaint: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self { tx, cancel, repaint, last: Arc::new(Mutex::new(Instant::now() - Duration::from_secs(1))) }
    }

    pub fn log(&self, s: impl Into<String>) {
        let _ = self.tx.send(Msg::Log(s.into()));
        (self.repaint)();
    }

    /// Sends progress at most 10 times per second (always at 100%).
    pub fn progress(&self, stage: &str, fraction: f64, detail: impl FnOnce() -> String) {
        let mut last = self.last.lock().unwrap();
        if fraction < 1.0 && last.elapsed() < Duration::from_millis(100) {
            return;
        }
        *last = Instant::now();
        let _ = self.tx.send(Msg::Progress {
            stage: stage.to_string(),
            fraction: fraction.clamp(0.0, 1.0) as f32,
            detail: detail(),
        });
        (self.repaint)();
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    pub fn check(&self) -> Result<(), String> {
        if self.cancelled() { Err(CANCELLED.into()) } else { Ok(()) }
    }
}

pub fn fmt_size(b: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{b} B") } else { format!("{v:.1} {}", U[i]) }
}

pub fn fmt_duration(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}
