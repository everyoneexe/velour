mod backend;
mod hyprland;
mod niri;
mod proc_qos;
mod sway;

use anyhow::Result;
use backend::{select_backend, FocusTarget};
use proc_qos::QosController;
use std::time::{Duration, SystemTime};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::{mpsc, watch};
use tracing::{debug, error, info, warn};
use velour_common::{paths, ControlRequest, ControlResponse, VelourConfig};

async fn resolve_proxied_pid(reported_pid: u32, app_id: &str) -> u32 {
    let comm_path = format!("/proc/{reported_pid}/comm");
    let is_velour = reported_pid == std::process::id()
        || std::fs::read_to_string(comm_path)
            .map(|c| c.trim() == "velour")
            .unwrap_or(false);
    if !is_velour || app_id.is_empty() {
        return reported_pid;
    }

    let sock_path = paths::control_socket_path();
    let app = app_id.to_string();
    let res = tokio::time::timeout(Duration::from_millis(100), async move {
        let stream = UnixStream::connect(&sock_path).await.ok()?;
        let (reader, mut writer) = stream.into_split();
        let req = ControlRequest::ResolveAppPid { app_id: app };
        let payload = serde_json::to_string(&req).ok()?;
        writer.write_all(payload.as_bytes()).await.ok()?;
        writer.write_all(b"\n").await.ok()?;
        let mut lines = BufReader::new(reader).lines();
        let line = lines.next_line().await.ok()??;
        if let Ok(ControlResponse::ResolvedPid { pid: Some(real_pid) }) =
            serde_json::from_str(&line)
        {
            Some(real_pid)
        } else {
            None
        }
    })
    .await;

    res.ok().flatten().unwrap_or(reported_pid)
}

pub async fn run_qos(dry_run: bool) -> Result<()> {
    run_qos_with_shutdown(dry_run, None).await
}

pub async fn run_qos_with_shutdown(
    dry_run: bool,
    mut external_shutdown: Option<watch::Receiver<bool>>,
) -> Result<()> {
    let mut cfg = VelourConfig::load_or_create_default()?;
    let Some(backend) = select_backend(None)? else {
        warn!(
            "focus-aware QoS backend is not yet supported on this Wayland compositor (supported: niri, Hyprland, Sway); velour-qos will idle"
        );
        if dry_run {
            return Ok(());
        }
        if let Some(ref mut ext) = external_shutdown {
            let _ = ext.changed().await;
        } else {
            let _ = tokio::signal::ctrl_c().await;
        }
        return Ok(());
    };

    if dry_run {
        info!(backend = backend.name(), ?cfg.qos, "velour-qos dry-run initialized");
        return Ok(());
    }

    info!(backend = backend.name(), "selected focus backend");

    let (tx, mut rx) = mpsc::channel::<Option<FocusTarget>>(64);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let backend_task = tokio::spawn(async move {
        if let Err(err) = backend.run(tx, shutdown_rx).await {
            error!(%err, "focus backend exited with error");
            return Err(err);
        }
        Ok(())
    });

    let mut controller = QosController::new();
    let cfg_path = paths::config_file_path();
    let mut last_mtime: Option<SystemTime> = std::fs::metadata(&cfg_path)
        .and_then(|m| m.modified())
        .ok();
    let mut sigterm =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut backend_failed = false;

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                info!("received SIGINT, restoring thread priorities");
                let _ = shutdown_tx.send(true);
                controller.restore_current();
                break;
            }
            _ = sigterm.recv() => {
                info!("received SIGTERM, restoring thread priorities");
                let _ = shutdown_tx.send(true);
                controller.restore_current();
                break;
            }
            ext = async {
                match external_shutdown.as_mut() {
                    Some(rx) => rx.changed().await,
                    None => std::future::pending().await,
                }
            } => {
                match ext {
                    Ok(()) if external_shutdown.as_ref().is_some_and(|r| *r.borrow()) => {
                        info!("received daemon shutdown, restoring thread priorities");
                        let _ = shutdown_tx.send(true);
                        controller.restore_current();
                        break;
                    }
                    Err(_) => {
                        let _ = shutdown_tx.send(true);
                        controller.restore_current();
                        break;
                    }
                    Ok(()) => {}
                }
            }
            maybe_focus = rx.recv() => {
                if let Ok(meta) = std::fs::metadata(&cfg_path)
                    && let Ok(mtime) = meta.modified()
                    && last_mtime != Some(mtime)
                    && let Ok(reloaded) = VelourConfig::load_or_create_at(&cfg_path)
                {
                    cfg = reloaded;
                    last_mtime = Some(mtime);
                    debug!("reloaded updated velour config");
                }

                match maybe_focus {
                    Some(Some(target)) => {
                        if cfg.bypass.matches(&target.app_id) {
                            info!(
                                app_id = %target.app_id,
                                pid = target.pid,
                                "bypassed window focused; restoring previous QoS"
                            );
                            controller.restore_current();
                        } else {
                            let real_pid = resolve_proxied_pid(target.pid, &target.app_id).await;
                            let boosted = controller.focus_process(
                                real_pid,
                                &target.app_id,
                                &cfg.qos,
                            );
                            info!(
                                app_id = %target.app_id,
                                pid = real_pid,
                                boosted_threads = boosted,
                                "focused window prioritized"
                            );
                        }
                    }
                    Some(None) => {
                        controller.restore_current();
                    }
                    None => {
                        controller.restore_current();
                        backend_failed = true;
                        break;
                    }
                }
            }
        }
    }

    match backend_task.await {
        Ok(Err(err)) => return Err(err),
        Err(join_err) => return Err(join_err.into()),
        Ok(Ok(())) if backend_failed => {
            anyhow::bail!("focus backend exited unexpectedly");
        }
        Ok(Ok(())) => {}
    }

    Ok(())
}
