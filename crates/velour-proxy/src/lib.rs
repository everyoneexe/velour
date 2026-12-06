mod control;
mod pacing;
mod scroll;
mod session;
mod wire;

use anyhow::{Context, Result};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use tokio::net::UnixListener;
use tokio::sync::watch;
use tracing::{error, info, warn};
use velour_common::{paths, VelourConfig};

fn resolve_upstream_socket(proxy_sock: &std::path::Path) -> Result<(String, std::path::PathBuf)> {
    let runtime_dir = paths::runtime_dir();
    let proxy_name = paths::proxy_socket_name();

    if let Ok(env_display) = std::env::var("WAYLAND_DISPLAY") {
        let trimmed = env_display.trim();
        if !trimmed.is_empty() && trimmed != proxy_name {
            let candidate = if std::path::Path::new(trimmed).is_absolute() {
                std::path::PathBuf::from(trimmed)
            } else {
                runtime_dir.join(trimmed)
            };
            if candidate != proxy_sock {
                return Ok((trimmed.to_string(), candidate));
            }
        }
    }

    let mut first_existing: Option<(String, std::path::PathBuf)> = None;
    for candidate_name in ["wayland-0", "wayland-1", "wayland-2", "wayland-3"] {
        let candidate = runtime_dir.join(candidate_name);
        if candidate != proxy_sock && candidate.exists() {
            if std::os::unix::net::UnixStream::connect(&candidate).is_ok() {
                return Ok((candidate_name.to_string(), candidate));
            }
            if first_existing.is_none() {
                first_existing = Some((candidate_name.to_string(), candidate));
            }
        }
    }
    if let Some(found) = first_existing {
        return Ok(found);
    }

    anyhow::bail!(
        "could not find an upstream Wayland socket in {} (checked WAYLAND_DISPLAY and wayland-0..wayland-3)",
        runtime_dir.display()
    )
}

pub async fn run_proxy(dry_run: bool) -> Result<()> {
    let cfg = VelourConfig::load_or_create_default()?;
    let proxy_sock = paths::proxy_socket_path();
    let ctrl_sock = paths::control_socket_path();
    let (_upstream_name, upstream_path) = resolve_upstream_socket(&proxy_sock)?;
    let effective_hz = cfg.scroll.effective_hz();

    if dry_run {
        info!(
            proxy_socket = %proxy_sock.display(),
            upstream_socket = %upstream_path.display(),
            control_socket = %ctrl_sock.display(),
            target_hz = effective_hz,
            "velour-proxy dry-run initialized"
        );
        return Ok(());
    }

    if !upstream_path.exists() {
        anyhow::bail!(
            "upstream Wayland socket {} does not exist",
            upstream_path.display()
        );
    }

    if proxy_sock.exists() {
        if std::os::unix::net::UnixStream::connect(&proxy_sock).is_ok() {
            anyhow::bail!(
                "velour proxy is already running on {}",
                proxy_sock.display()
            );
        }
        let _ = std::fs::remove_file(&proxy_sock);
    }
    let listener = UnixListener::bind(&proxy_sock)
        .with_context(|| format!("failed to bind Wayland proxy socket {}", proxy_sock.display()))?;

    // Best-effort nice boost for the proxy process itself to avoid preemption under load.
    let _ = rustix::process::setpriority_process(None, -5);

    info!(
        proxy_display = %paths::proxy_socket_name(),
        proxy_socket = %proxy_sock.display(),
        upstream_socket = %upstream_path.display(),
        target_hz = effective_hz,
        "velour proxy listening"
    );

    let shared_cfg = Arc::new(RwLock::new(cfg));
    let config_version = Arc::new(AtomicU64::new(1));
    let detected_hz = Arc::new(AtomicU64::new(effective_hz.to_bits()));
    let active_clients = Arc::new(AtomicUsize::new(0));
    let client_pids: Arc<RwLock<HashMap<u64, control::ClientPidEntry>>> =
        Arc::new(RwLock::new(HashMap::new()));
    let next_client_id = AtomicU64::new(1);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let ctrl_cfg = Arc::clone(&shared_cfg);
    let ctrl_cfg_ver = Arc::clone(&config_version);
    let ctrl_clients = Arc::clone(&active_clients);
    let ctrl_pids = Arc::clone(&client_pids);
    let ctrl_hz = Arc::clone(&detected_hz);
    let ctrl_shutdown = shutdown_rx.clone();
    let ctrl_task = tokio::spawn(async move {
        if let Err(err) = control::run_control_server(
            ctrl_sock,
            ctrl_cfg,
            ctrl_cfg_ver,
            ctrl_clients,
            ctrl_pids,
            ctrl_hz,
            ctrl_shutdown,
        )
        .await
        {
            error!(%err, "control IPC server exited with error");
        }
    });

    // Periodically re-check active display refresh rate (e.g. external monitor plug/unplug).
    let hz_monitor_val = Arc::clone(&detected_hz);
    let hz_monitor_ver = Arc::clone(&config_version);
    let mut hz_shutdown = shutdown_rx.clone();
    let hz_task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(3));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        interval.tick().await; // skip immediate first tick
        loop {
            tokio::select! {
                res = hz_shutdown.changed() => {
                    match res {
                        Ok(()) if *hz_shutdown.borrow() => break,
                        Err(_) => break,
                        Ok(()) => {}
                    }
                }
                _ = interval.tick() => {
                    if let Ok(new_hz) = tokio::task::spawn_blocking(velour_common::detect_active_refresh_hz).await {
                        let prev_hz = f64::from_bits(hz_monitor_val.load(Ordering::Relaxed));
                        if (new_hz - prev_hz).abs() > 0.1 {
                            info!(prev_hz, new_hz, "active display refresh rate changed");
                            hz_monitor_val.store(new_hz.to_bits(), Ordering::Relaxed);
                            hz_monitor_ver.fetch_add(1, Ordering::Release);
                        }
                    }
                }
            }
        }
    });

    let mut sigterm =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                info!("received SIGINT, closing velour proxy");
                let _ = shutdown_tx.send(true);
                break;
            }
            _ = sigterm.recv() => {
                info!("received SIGTERM, closing velour proxy");
                let _ = shutdown_tx.send(true);
                break;
            }
            accept_res = listener.accept() => {
                match accept_res {
                    Ok((stream, _)) => {
                        let std_stream = match stream.into_std() {
                            Ok(s) => s,
                            Err(err) => {
                                warn!(%err, "failed to convert client stream");
                                continue;
                            }
                        };
                        let client_id = next_client_id.fetch_add(1, Ordering::Relaxed);
                        let cfg_clone = Arc::clone(&shared_cfg);
                        let cfg_ver_clone = Arc::clone(&config_version);
                        let hz_clone = Arc::clone(&detected_hz);
                        let clients_clone = Arc::clone(&active_clients);
                        let pids_clone = Arc::clone(&client_pids);
                        let up_path = upstream_path.clone();
                        let client_shutdown = shutdown_rx.clone();

                        clients_clone.fetch_add(1, Ordering::Relaxed);
                        tokio::spawn(async move {
                            if let Err(err) = session::run_client_session(
                                std_stream,
                                &up_path,
                                cfg_clone,
                                cfg_ver_clone,
                                pids_clone,
                                hz_clone,
                                client_shutdown,
                                client_id,
                            )
                            .await
                            {
                                warn!(client_id, %err, "client session terminated with error");
                            }
                            clients_clone.fetch_sub(1, Ordering::Relaxed);
                        });
                    }
                    Err(err) => {
                        warn!(%err, "proxy accept error");
                    }
                }
            }
        }
    }

    let _ = std::fs::remove_file(&proxy_sock);
    let _ = ctrl_task.await;
    let _ = hz_task.await;
    Ok(())
}
