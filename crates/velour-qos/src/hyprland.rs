use crate::backend::{FocusBackend, FocusTarget};
use anyhow::{Context, Result};
use serde::Deserialize;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::UnixStream;
use tokio::process::Command;
use tokio::sync::{mpsc, watch};
use tracing::{info, warn};

#[derive(Debug, Deserialize)]
struct HyprActiveWindow {
    address: Option<String>,
    class: Option<String>,
    title: Option<String>,
    pid: Option<i64>,
}

pub fn parse_activewindow_json(raw: &[u8]) -> Option<FocusTarget> {
    let win: HyprActiveWindow = serde_json::from_slice(raw).ok()?;
    let pid_i64 = win.pid?;
    let pid = u32::try_from(pid_i64).ok().filter(|&p| p > 0)?;
    let addr_str = win.address.as_deref().unwrap_or("0");
    let window_id = u64::from_str_radix(addr_str.trim_start_matches("0x"), 16).unwrap_or(pid as u64);
    Some(FocusTarget {
        window_id,
        pid,
        app_id: win.class.unwrap_or_default(),
        title: win.title.unwrap_or_default(),
    })
}

fn hypr_socket2_path() -> Result<PathBuf> {
    let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE")
        .context("HYPRLAND_INSTANCE_SIGNATURE is not set")?;
    if let Ok(xdg) = std::env::var("XDG_RUNTIME_DIR")
        && !xdg.is_empty()
    {
        let candidate = PathBuf::from(xdg).join("hypr").join(&sig).join(".socket2.sock");
        if candidate.exists() {
            return Ok(candidate);
        }
    }
    Ok(PathBuf::from("/tmp/hypr").join(sig).join(".socket2.sock"))
}

async fn query_active_window() -> Option<FocusTarget> {
    let out = Command::new("hyprctl")
        .args(["activewindow", "-j"])
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_activewindow_json(&out.stdout)
}

pub struct HyprlandBackend;

impl FocusBackend for HyprlandBackend {
    fn name(&self) -> &'static str {
        "hyprland"
    }

    fn run<'a>(
        &'a self,
        tx: mpsc::Sender<Option<FocusTarget>>,
        mut shutdown: watch::Receiver<bool>,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(async move {
            let mut last_focus: Option<FocusTarget> = None;

            if let Some(initial) = query_active_window().await {
                last_focus = Some(initial.clone());
                if tx.send(Some(initial)).await.is_err() {
                    return Ok(());
                }
            }

            loop {
                if *shutdown.borrow() {
                    return Ok(());
                }

                let sock_path = hypr_socket2_path()?;
                let stream = match UnixStream::connect(&sock_path).await {
                    Ok(s) => s,
                    Err(err) => {
                        warn!(%err, path = %sock_path.display(), "failed to connect to Hyprland socket2; retrying in 1s");
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        continue;
                    }
                };

                info!(path = %sock_path.display(), "connected to Hyprland event socket2");
                let mut lines = BufReader::new(stream).lines();

                loop {
                    tokio::select! {
                        changed = shutdown.changed() => {
                            if changed.is_ok() && *shutdown.borrow() {
                                return Ok(());
                            }
                        }
                        line_res = lines.next_line() => {
                            match line_res {
                                Ok(Some(line)) => {
                                    if line.starts_with("activewindow>>") || line.starts_with("activewindowv2>>") {
                                        let next = query_active_window().await;
                                        if next != last_focus {
                                            last_focus = next.clone();
                                            if tx.send(next).await.is_err() {
                                                return Ok(());
                                            }
                                        }
                                    }
                                }
                                Ok(None) => {
                                    warn!("Hyprland socket2 closed; reconnecting in 1s");
                                    break;
                                }
                                Err(err) => {
                                    warn!(%err, "Hyprland socket2 read error; reconnecting in 1s");
                                    break;
                                }
                            }
                        }
                    }
                }

                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hyprctl_activewindow_json() {
        let json = br#"{"address":"0x55a1b2c3","class":"kitty","title":"shell","pid":12345}"#;
        let target = parse_activewindow_json(json).unwrap();
        assert_eq!(target.window_id, 0x55a1b2c3);
        assert_eq!(target.pid, 12345);
        assert_eq!(target.app_id, "kitty");

        let empty = br#"{}"#;
        assert!(parse_activewindow_json(empty).is_none());
    }
}
