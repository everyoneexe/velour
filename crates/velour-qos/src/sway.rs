use crate::backend::{FocusBackend, FocusTarget};
use anyhow::{Context, Result};
use serde::Deserialize;
use std::future::Future;
use std::pin::Pin;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, watch};
use tracing::{error, info, warn};

#[derive(Debug, Deserialize)]
struct SwayWindowProps {
    class: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SwayContainer {
    id: u64,
    pid: Option<i64>,
    app_id: Option<String>,
    name: Option<String>,
    window_properties: Option<SwayWindowProps>,
}

#[derive(Debug, Deserialize)]
struct SwayWindowEvent {
    change: String,
    container: Option<SwayContainer>,
}

pub fn parse_sway_event(line: &str) -> Option<Option<FocusTarget>> {
    let ev: SwayWindowEvent = serde_json::from_str(line).ok()?;
    match ev.change.as_str() {
        "focus" => {
            let c = ev.container?;
            let pid = u32::try_from(c.pid?).ok().filter(|&p| p > 0)?;
            let app_id = c
                .app_id
                .filter(|s| !s.is_empty())
                .or_else(|| c.window_properties.and_then(|wp| wp.class))
                .unwrap_or_default();
            Some(Some(FocusTarget {
                window_id: c.id,
                pid,
                app_id,
                title: c.name.unwrap_or_default(),
            }))
        }
        "close" => Some(None),
        _ => None,
    }
}

pub struct SwayBackend;

impl FocusBackend for SwayBackend {
    fn name(&self) -> &'static str {
        "sway"
    }

    fn run<'a>(
        &'a self,
        tx: mpsc::Sender<Option<FocusTarget>>,
        mut shutdown: watch::Receiver<bool>,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(async move {
            let mut last_focus: Option<FocusTarget> = None;

            loop {
                if *shutdown.borrow() {
                    return Ok(());
                }

                let mut child = Command::new("swaymsg")
                    .args(["-t", "subscribe", "-m", r#"["window"]"#])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .context("failed to spawn `swaymsg -t subscribe`")?;

                let stdout = child.stdout.take().context("swaymsg stdout missing")?;
                let mut lines = BufReader::new(stdout).lines();

                info!("connected to sway window event stream");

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
                                    if let Some(next) = parse_sway_event(&line) {
                                        if matches!(next, None) && last_focus.is_none() {
                                            continue;
                                        }
                                        if next != last_focus {
                                            last_focus = next.clone();
                                            if tx.send(next).await.is_err() {
                                                let _ = child.kill().await;
                                                return Ok(());
                                            }
                                        }
                                    }
                                }
                                Ok(None) => {
                                    warn!("swaymsg stream ended; reconnecting in 1s");
                                    break;
                                }
                                Err(err) => {
                                    error!(%err, "swaymsg read error; reconnecting in 1s");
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
    fn parses_sway_focus_and_close_events() {
        let focus_line = r#"{"change":"focus","container":{"id":42,"pid":9999,"app_id":"foot","name":"term"}}"#;
        let parsed = parse_sway_event(focus_line).unwrap().unwrap();
        assert_eq!(parsed.window_id, 42);
        assert_eq!(parsed.pid, 9999);
        assert_eq!(parsed.app_id, "foot");

        let close_line = r#"{"change":"close","container":{"id":42,"pid":9999}}"#;
        assert!(parse_sway_event(close_line).unwrap().is_none());

        let title_line = r#"{"change":"title","container":{"id":42,"pid":9999}}"#;
        assert!(parse_sway_event(title_line).is_none());
    }
}
