use anyhow::Result;
use std::collections::HashMap;
use velour_common::{
    ClientSnapshot, ControlRequest, ControlResponse, VelourConfig, ScrollPhysics, StatusSnapshot,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::watch;
use tracing::{debug, warn};

#[derive(Debug, Clone)]
pub struct ClientPidEntry {
    pub app_id: String,
    pub pid: u32,
    pub keyboard_focused: bool,
    pub bypassed: bool,
    pub fullscreen: bool,
    pub commits_per_sec: f64,
    pub scroll_velocity: f64,
}

pub async fn run_control_server(
    sock_path: PathBuf,
    config: Arc<RwLock<VelourConfig>>,
    config_version: Arc<AtomicU64>,
    active_clients: Arc<AtomicUsize>,
    client_pids: Arc<RwLock<HashMap<u64, ClientPidEntry>>>,
    detected_hz: Arc<AtomicU64>,
    mut shutdown: watch::Receiver<bool>,
) -> Result<()> {
    let _ = std::fs::remove_file(&sock_path);
    let listener = UnixListener::bind(&sock_path)?;
    debug!(path = %sock_path.display(), "control IPC listening");

    loop {
        tokio::select! {
            res = shutdown.changed() => {
                match res {
                    Ok(()) if *shutdown.borrow() => break,
                    Err(_) => break,
                    Ok(()) => {}
                }
            }
            accept_res = listener.accept() => {
                match accept_res {
                    Ok((stream, _)) => {
                        let cfg = Arc::clone(&config);
                        let cfg_ver = Arc::clone(&config_version);
                        let clients = Arc::clone(&active_clients);
                        let pids = Arc::clone(&client_pids);
                        let hz_val = Arc::clone(&detected_hz);
                        tokio::spawn(async move {
                            if let Err(err) = handle_client(
                                stream,
                                cfg,
                                cfg_ver,
                                clients,
                                pids,
                                f64::from_bits(hz_val.load(Ordering::Relaxed)),
                            )
                            .await
                            {
                                warn!(%err, "control IPC client error");
                            }
                        });
                    }
                    Err(err) => {
                        warn!(%err, "control IPC accept error");
                    }
                }
            }
        }
    }

    let _ = std::fs::remove_file(&sock_path);
    Ok(())
}

async fn handle_client(
    stream: UnixStream,
    config: Arc<RwLock<VelourConfig>>,
    config_version: Arc<AtomicU64>,
    active_clients: Arc<AtomicUsize>,
    client_pids: Arc<RwLock<HashMap<u64, ClientPidEntry>>>,
    effective_hz: f64,
) -> Result<()> {
    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();

    while let Some(line) = lines.next_line().await? {
        let resp = match serde_json::from_str::<ControlRequest>(&line) {
            Ok(req) => process_request(req, &config, &config_version, &active_clients, &client_pids, effective_hz),
            Err(err) => ControlResponse::Error {
                message: format!("invalid request: {err}"),
            },
        };
        let encoded = serde_json::to_string(&resp)?;
        writer.write_all(encoded.as_bytes()).await?;
        writer.write_all(b"\n").await?;
    }

    Ok(())
}

fn process_request(
    req: ControlRequest,
    config: &Arc<RwLock<VelourConfig>>,
    config_version: &Arc<AtomicU64>,
    active_clients: &Arc<AtomicUsize>,
    client_pids: &Arc<RwLock<HashMap<u64, ClientPidEntry>>>,
    effective_hz: f64,
) -> ControlResponse {
    match req {
        ControlRequest::Status => {
            let guard = config.read().unwrap();
            let pids = client_pids.read().unwrap();
            let mut clients: Vec<ClientSnapshot> = pids
                .iter()
                .map(|(&cid, e)| ClientSnapshot {
                    client_id: cid,
                    app_id: if e.app_id.is_empty() {
                        None
                    } else {
                        Some(e.app_id.clone())
                    },
                    pid: Some(e.pid),
                    keyboard_focused: e.keyboard_focused,
                    bypassed: e.bypassed,
                    fullscreen: e.fullscreen,
                    commits_per_sec: e.commits_per_sec,
                    scroll_velocity: e.scroll_velocity,
                })
                .collect();
            clients.sort_by_key(|c| c.client_id);
            let focused = clients.iter().find(|c| c.keyboard_focused);
            ControlResponse::Status(StatusSnapshot {
                profile: guard.profile,
                active_proxy_clients: active_clients.load(Ordering::Relaxed),
                focused_app_id: focused.and_then(|c| c.app_id.clone()),
                focused_pid: focused.and_then(|c| c.pid),
                target_hz: guard.scroll.target_hz.unwrap_or(effective_hz),
                scroll: guard.scroll.clone(),
                bypass_list: guard.bypass.app_ids.clone(),
                clients,
            })
        }
        ControlRequest::SetProfile { profile } => {
            let mut guard = config.write().unwrap();
            let manual_hz = guard.scroll.target_hz;
            guard.profile = profile;
            guard.scroll = ScrollPhysics::for_preset(profile);
            guard.scroll.target_hz = manual_hz;
            if let Err(err) = guard.save() {
                return ControlResponse::Error {
                    message: format!("failed to persist config: {err}"),
                };
            }
            config_version.fetch_add(1, Ordering::Release);
            ControlResponse::Ok {
                message: format!("profile switched to '{profile}'"),
            }
        }
        ControlRequest::Tune {
            curve,
            friction,
            acceleration,
            step_size,
            target_hz,
            accel_decay_ms,
            accel_gain,
            accel_max,
            touchpad_enabled,
            touchpad_sensitivity,
            touchpad_momentum,
            touchpad_friction,
            fullscreen_auto_bypass,
        } => {
            let mut guard = config.write().unwrap();
            if let Some(c) = curve {
                guard.scroll.curve = c;
            }
            if let Some(f) = friction {
                guard.scroll.friction = f;
            }
            if let Some(a) = acceleration {
                guard.scroll.acceleration = a;
            }
            if let Some(s) = step_size {
                guard.scroll.step_size = s;
            }
            if let Some(hz) = target_hz {
                guard.scroll.target_hz = if hz <= 0.0 { None } else { Some(hz) };
            }
            if let Some(v) = accel_decay_ms {
                guard.scroll.accel_decay_ms = v;
            }
            if let Some(v) = accel_gain {
                guard.scroll.accel_gain = v;
            }
            if let Some(v) = accel_max {
                guard.scroll.accel_max = v;
            }
            if let Some(v) = touchpad_enabled {
                guard.touchpad.enabled = v;
            }
            if let Some(v) = touchpad_sensitivity {
                guard.touchpad.sensitivity = v;
                guard.touchpad.enabled = true;
            }
            if let Some(v) = touchpad_momentum {
                guard.touchpad.momentum = v;
                guard.touchpad.enabled = true;
            }
            if let Some(v) = touchpad_friction {
                guard.touchpad.friction = v;
            }
            if let Some(v) = fullscreen_auto_bypass {
                guard.bypass.fullscreen_auto_bypass = v;
            }
            if let Err(err) = guard.save() {
                return ControlResponse::Error {
                    message: format!("failed to persist config: {err}"),
                };
            }
            config_version.fetch_add(1, Ordering::Release);
            ControlResponse::Ok {
                message: format!(
                    "tuned: curve={}, step_size={}, friction={}, acceleration={}, touchpad=(enabled:{}, sens:{}, momentum:{})",
                    guard.scroll.curve,
                    guard.scroll.step_size,
                    guard.scroll.friction,
                    guard.scroll.acceleration,
                    guard.touchpad.enabled,
                    guard.touchpad.sensitivity,
                    guard.touchpad.momentum,
                ),
            }
        }
        ControlRequest::BypassAdd { app_id } => {
            let mut guard = config.write().unwrap();
            let added = guard.bypass.add(app_id.clone());
            if added {
                if let Err(err) = guard.save() {
                    return ControlResponse::Error {
                        message: format!("failed to persist config: {err}"),
                    };
                }
                config_version.fetch_add(1, Ordering::Release);
            }
            ControlResponse::Ok {
                message: if added {
                    format!("added '{app_id}' to bypass list")
                } else {
                    format!("'{app_id}' is already in bypass list")
                },
            }
        }
        ControlRequest::BypassRemove { app_id } => {
            let mut guard = config.write().unwrap();
            let removed = guard.bypass.remove(&app_id);
            if removed {
                if let Err(err) = guard.save() {
                    return ControlResponse::Error {
                        message: format!("failed to persist config: {err}"),
                    };
                }
                config_version.fetch_add(1, Ordering::Release);
            }
            ControlResponse::Ok {
                message: if removed {
                    format!("removed '{app_id}' from bypass list")
                } else {
                    format!("'{app_id}' was not in bypass list")
                },
            }
        }
        ControlRequest::BypassList => {
            let guard = config.read().unwrap();
            ControlResponse::BypassList {
                app_ids: guard.bypass.app_ids.clone(),
            }
        }
        ControlRequest::OverrideSet { app_id, rule } => {
            let mut guard = config.write().unwrap();
            guard.app_overrides.insert(app_id.clone(), rule);
            if let Err(err) = guard.save() {
                return ControlResponse::Error {
                    message: format!("failed to persist config: {err}"),
                };
            }
            config_version.fetch_add(1, Ordering::Release);
            ControlResponse::Ok {
                message: format!("saved override for '{app_id}'"),
            }
        }
        ControlRequest::OverrideRemove { app_id } => {
            let mut guard = config.write().unwrap();
            let removed = guard.app_overrides.remove(&app_id).is_some();
            if removed {
                if let Err(err) = guard.save() {
                    return ControlResponse::Error {
                        message: format!("failed to persist config: {err}"),
                    };
                }
                config_version.fetch_add(1, Ordering::Release);
            }
            ControlResponse::Ok {
                message: if removed {
                    format!("removed override for '{app_id}'")
                } else {
                    format!("no override found for '{app_id}'")
                },
            }
        }
        ControlRequest::OverrideList => {
            let guard = config.read().unwrap();
            ControlResponse::OverrideList {
                overrides: guard.app_overrides.clone(),
            }
        }
        ControlRequest::ResolveAppPid { app_id } => {
            let map = client_pids.read().unwrap();
            let pid = map
                .values()
                .filter(|e| e.app_id == app_id)
                .max_by_key(|e| e.keyboard_focused as u8)
                .map(|e| e.pid);
            ControlResponse::ResolvedPid { pid }
        }
    }
}
