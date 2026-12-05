use crate::backend::{FocusBackend, FocusTarget};
use anyhow::{Context, Result};
use serde::Deserialize;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, watch};
use tracing::{error, info, warn};

#[derive(Debug, Clone, Deserialize)]
pub struct NiriWindow {
    pub id: u64,
    pub title: Option<String>,
    pub app_id: Option<String>,
    pub pid: Option<i32>,
    #[serde(default)]
    pub is_focused: bool,
}

#[derive(Debug, Deserialize)]
pub enum NiriEvent {
    WindowsChanged {
        windows: Vec<NiriWindow>,
    },
    WindowOpenedOrChanged {
        window: NiriWindow,
    },
    WindowClosed {
        id: u64,
    },
    WindowFocusChanged {
        id: Option<u64>,
    },
    #[serde(other)]
    Other,
}

#[derive(Debug, Default)]
pub struct FocusTracker {
    windows: HashMap<u64, NiriWindow>,
    focused_id: Option<u64>,
}

impl FocusTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Applies a parsed `NiriEvent` and returns `Some(Option<FocusTarget>)` if the focused window changed.
    pub fn apply_event(&mut self, event: NiriEvent) -> Option<Option<FocusTarget>> {
        let prev = self.current_focus();

        match event {
            NiriEvent::WindowsChanged { windows } => {
                self.windows.clear();
                self.focused_id = None;
                for w in windows {
                    if w.is_focused {
                        self.focused_id = Some(w.id);
                    }
                    self.windows.insert(w.id, w);
                }
            }
            NiriEvent::WindowOpenedOrChanged { window } => {
                let id = window.id;
                let is_focused = window.is_focused;
                self.windows.insert(id, window);
                if is_focused {
                    self.focused_id = Some(id);
                }
            }
            NiriEvent::WindowClosed { id } => {
                self.windows.remove(&id);
                if self.focused_id == Some(id) {
                    self.focused_id = None;
                }
            }
            NiriEvent::WindowFocusChanged { id } => {
                self.focused_id = id;
            }
            NiriEvent::Other => return None,
        }

        let next = self.current_focus();
        if next != prev {
            Some(next)
        } else {
            None
        }
    }

    pub fn current_focus(&self) -> Option<FocusTarget> {
        let id = self.focused_id?;
        let win = self.windows.get(&id)?;
        let pid = win.pid.and_then(|p| u32::try_from(p).ok())?;
        Some(FocusTarget {
            window_id: id,
            pid,
            app_id: win.app_id.clone().unwrap_or_default(),
            title: win.title.clone().unwrap_or_default(),
        })
    }
}

pub fn parse_event_line(line: &str) -> Result<NiriEvent, serde_json::Error> {
    let val: serde_json::Value = serde_json::from_str(line)?;
    let Some(obj) = val.as_object() else {
        return Ok(NiriEvent::Other);
    };
    if obj.contains_key("WindowsChanged")
        || obj.contains_key("WindowOpenedOrChanged")
        || obj.contains_key("WindowClosed")
        || obj.contains_key("WindowFocusChanged")
    {
        serde_json::from_value::<NiriEvent>(val)
    } else {
        Ok(NiriEvent::Other)
    }
}

pub struct NiriBackend;

impl FocusBackend for NiriBackend {
    fn name(&self) -> &'static str {
        "niri"
    }

    fn run<'a>(
        &'a self,
        tx: mpsc::Sender<Option<FocusTarget>>,
        mut shutdown: watch::Receiver<bool>,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(async move {
            let mut tracker = FocusTracker::new();

            loop {
                if *shutdown.borrow() {
                    return Ok(());
                }

                let mut child = Command::new("niri")
                    .args(["msg", "-j", "event-stream"])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .context("failed to spawn `niri msg -j event-stream`")?;

                let stdout = child
                    .stdout
                    .take()
                    .context("niri event-stream stdout missing")?;
                let mut lines = BufReader::new(stdout).lines();

                info!("connected to niri event-stream");

                loop {
                    tokio::select! {
                        changed = shutdown.changed() => {
                            if changed.is_ok() && *shutdown.borrow() {
                                let _ = child.kill().await;
                                return Ok(());
                            }
                        }
                        line_res = lines.next_line() => {
                            match line_res {
                                Ok(Some(line)) => {
                                    match parse_event_line(&line) {
                                        Ok(ev) => {
                                            if let Some(focus_opt) = tracker.apply_event(ev) {
                                                if tx.send(focus_opt).await.is_err() {
                                                    let _ = child.kill().await;
                                                    return Ok(());
                                                }
                                            }
                                        }
                                        Err(err) => {
                                            warn!(%err, "failed to parse niri event JSON");
                                        }
                                    }
                                }
                                Ok(None) => {
                                    warn!("niri event-stream ended; reconnecting in 1s");
                                    break;
                                }
                                Err(err) => {
                                    error!(%err, "error reading niri event-stream; reconnecting in 1s");
                                    break;
                                }
                            }
                        }
                    }
                }

                let _ = child.wait().await;
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_windows_changed_and_focus_changed() {
        let mut tracker = FocusTracker::new();

        let line1 = r#"{"WindowsChanged":{"windows":[{"id":12,"title":"Discord","app_id":"discord","pid":28695,"is_focused":false},{"id":11,"title":"Editor","app_id":"antigravity","pid":28937,"is_focused":true}]}}"#;
        let ev1 = parse_event_line(line1).unwrap();
        let change1 = tracker.apply_event(ev1).unwrap();
        assert_eq!(change1.as_ref().unwrap().app_id, "antigravity");
        assert_eq!(change1.as_ref().unwrap().pid, 28937);

        let line2 = r#"{"WindowFocusChanged":{"id":12}}"#;
        let ev2 = parse_event_line(line2).unwrap();
        let change2 = tracker.apply_event(ev2).unwrap();
        assert_eq!(change2.as_ref().unwrap().app_id, "discord");
        assert_eq!(change2.as_ref().unwrap().pid, 28695);

        let line3 = r#"{"WindowClosed":{"id":12}}"#;
        let ev3 = parse_event_line(line3).unwrap();
        let change3 = tracker.apply_event(ev3).unwrap();
        assert!(change3.is_none());
    }

    #[test]
    fn ignores_unknown_events() {
        let line = r#"{"OverviewOpenedOrClosed":{"is_open":false}}"#;
        let ev = parse_event_line(line).unwrap();
        assert!(matches!(ev, NiriEvent::Other));
    }
}
