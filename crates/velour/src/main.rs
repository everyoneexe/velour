mod hooks;

use anyhow::Result;
use clap::{Parser, Subcommand};
use hooks::{handle_hooks, HooksAction};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use velour_common::{
    detect_active_display, detect_active_refresh_hz, paths, AppOverride, CompositorKind,
    ControlRequest, ControlResponse, ProfilePreset, ScrollCurve, ScrollPhysics, VelourConfig,
};

#[derive(Debug, Parser)]
#[command(
    name = "velour",
    version,
    about = "Customizable Wayland smoothness, scroll physics, and focus-aware QoS engine"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Run the zero-copy Wayland protocol proxy daemon.
    Proxy {
        /// Print socket configuration and exit without binding.
        #[arg(long)]
        dry_run: bool,
    },
    /// Run the focus-aware UI/render thread QoS daemon.
    Qos {
        /// Print configuration and detected compositor backend, then exit.
        #[arg(long)]
        dry_run: bool,
    },
    /// Run both Wayland proxy and QoS daemons together in one process.
    Daemon,
    /// Check if velour proxy control socket is alive (exits non-zero if unreachable).
    Ping,
    /// Show active proxy connections, compositor, and display pacing status.
    Status,
    /// Switch active profile preset (smooth | snappy | gaming | off).
    Profile { preset: ProfilePreset },
    /// Live-tune scroll, dynamic acceleration, touchpad, and bypass parameters.
    Tune {
        #[arg(long)]
        curve: Option<ScrollCurve>,
        #[arg(long)]
        friction: Option<f64>,
        #[arg(long)]
        acceleration: Option<f64>,
        #[arg(long)]
        step_size: Option<f64>,
        /// Manual refresh rate override in Hz (pass 0 to restore auto-detection).
        #[arg(long)]
        target_hz: Option<f64>,
        #[arg(long)]
        accel_decay_ms: Option<f64>,
        #[arg(long)]
        accel_gain: Option<f64>,
        #[arg(long)]
        accel_max: Option<f64>,
        #[arg(long)]
        touchpad_enabled: Option<bool>,
        #[arg(long)]
        touchpad_sensitivity: Option<f64>,
        #[arg(long)]
        touchpad_momentum: Option<bool>,
        #[arg(long)]
        touchpad_friction: Option<f64>,
        #[arg(long)]
        fullscreen_bypass: Option<bool>,
    },
    /// Manage application bypass list.
    Bypass {
        #[command(subcommand)]
        action: BypassAction,
    },
    /// Manage per-application scroll and touchpad overrides.
    Override {
        #[command(subcommand)]
        action: OverrideAction,
    },
    /// Manage GTK/Qt/Electron toolkit hooks.
    Hooks {
        #[command(subcommand)]
        action: HooksAction,
    },
    /// Diagnostic probe: compositor, display refresh rate, Wayland socket, and timer jitter.
    Probe {
        /// Number of frame intervals to sample for timer jitter baseline.
        #[arg(long, default_value_t = 144)]
        samples: usize,
    },
    /// Live terminal monitor for connected clients, commit rate, scroll velocity, and focus.
    Top {
        /// Refresh interval in milliseconds.
        #[arg(long, default_value_t = 250)]
        interval_ms: u64,
    },
}

#[derive(Debug, Subcommand)]
enum BypassAction {
    Add { app_id: String },
    Remove { app_id: String },
    List,
}

#[derive(Debug, Subcommand)]
enum OverrideAction {
    Add {
        app_id: String,
        #[arg(long)]
        profile: Option<ProfilePreset>,
        #[arg(long)]
        curve: Option<ScrollCurve>,
        #[arg(long)]
        step_size: Option<f64>,
        #[arg(long)]
        friction: Option<f64>,
        #[arg(long)]
        acceleration: Option<f64>,
        #[arg(long)]
        touchpad_sensitivity: Option<f64>,
        #[arg(long)]
        touchpad_momentum: Option<bool>,
    },
    Remove {
        app_id: String,
    },
    List,
}

fn init_tracing(default_filter: &str) {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| default_filter.into()),
        )
        .init();
}

async fn try_ipc(req: &ControlRequest) -> Option<ControlResponse> {
    let sock_path = paths::control_socket_path();
    let stream = UnixStream::connect(&sock_path).await.ok()?;
    let (reader, mut writer) = stream.into_split();
    let payload = serde_json::to_string(req).ok()?;
    writer.write_all(payload.as_bytes()).await.ok()?;
    writer.write_all(b"\n").await.ok()?;

    let mut lines = BufReader::new(reader).lines();
    let line = lines.next_line().await.ok()??;
    serde_json::from_str::<ControlResponse>(&line).ok()
}

fn run_probe(samples: usize) -> Result<()> {
    println!("=== velour Probe ===");
    let compositor = CompositorKind::detect();
    let upstream = std::env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "<unset>".to_string());
    let runtime_dir = paths::runtime_dir();
    let upstream_sock = runtime_dir.join(&upstream);
    let proxy_sock = paths::proxy_socket_path();

    println!("Compositor      : {compositor}");
    println!("WAYLAND_DISPLAY : {upstream}");
    println!(
        "Upstream socket : {} (exists={})",
        upstream_sock.display(),
        upstream_sock.exists()
    );
    println!(
        "Proxy socket    : {} (exists={})",
        proxy_sock.display(),
        proxy_sock.exists()
    );

    let target_hz = if let Some(mode) = detect_active_display() {
        println!(
            "Active display  : {} -> {}x{} @ {:.3} Hz (vrr_enabled={})",
            mode.output_name, mode.width, mode.height, mode.refresh_hz, mode.vrr_enabled
        );
        mode.refresh_hz
    } else {
        let fallback = detect_active_refresh_hz();
        println!("Active display  : unavailable (fallback {fallback:.3} Hz)");
        fallback
    };

    let frame_ns = (1_000_000_000.0 / target_hz).round() as u64;
    let frame_dur = Duration::from_nanos(frame_ns);
    let mut deltas_us = Vec::with_capacity(samples);
    let mut prev = Instant::now();
    for _ in 0..samples {
        std::thread::sleep(frame_dur);
        let now = Instant::now();
        let elapsed_us = now.duration_since(prev).as_secs_f64() * 1_000_000.0;
        let target_us = frame_dur.as_secs_f64() * 1_000_000.0;
        deltas_us.push(elapsed_us - target_us);
        prev = now;
    }

    let min_us = deltas_us.iter().copied().fold(f64::INFINITY, f64::min);
    let max_us = deltas_us.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let avg_us = deltas_us.iter().sum::<f64>() / deltas_us.len().max(1) as f64;
    println!(
        "Frame interval  : {:.3} ms ({target_hz:.3} Hz), {samples} samples",
        frame_dur.as_secs_f64() * 1000.0
    );
    println!(
        "Timer jitter    : avg={avg_us:+.1} us, min={min_us:+.1} us, max={max_us:+.1} us"
    );

    Ok(())
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    if let Commands::Proxy { dry_run } = cli.command {
        init_tracing("velour_proxy=info");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        return rt.block_on(velour_proxy::run_proxy(dry_run));
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(async_main(cli))
}

async fn run_top(interval_ms: u64) -> Result<()> {
    let interval = Duration::from_millis(interval_ms.clamp(50, 5000));
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                println!("\nExiting velour top.");
                return Ok(());
            }
            _ = ticker.tick() => {
                print!("\x1b[2J\x1b[H");
                match try_ipc(&ControlRequest::Status).await {
                    Some(ControlResponse::Status(snap)) => {
                        println!(
                            "velour top  |  compositor: {}  |  profile: {} ({})  |  {:.3} Hz  |  clients: {}",
                            CompositorKind::detect(),
                            snap.profile,
                            snap.scroll.curve,
                            snap.target_hz,
                            snap.active_proxy_clients
                        );
                        println!(
                            "scroll      |  step_size={}  friction={}  accel={}  (decay={}ms, gain={}, max={}x)",
                            snap.scroll.step_size,
                            snap.scroll.friction,
                            snap.scroll.acceleration,
                            snap.scroll.accel_decay_ms,
                            snap.scroll.accel_gain,
                            snap.scroll.accel_max
                        );
                        println!(
                            "focused     |  app_id={}  pid={}",
                            snap.focused_app_id.as_deref().unwrap_or("-"),
                            snap.focused_pid.map(|p| p.to_string()).unwrap_or_else(|| "-".into())
                        );
                        println!("{}", "-".repeat(82));
                        println!(
                            "{:<5} {:<26} {:<8} {:<7} {:<12} {:>10} {:>10}",
                            "ID", "APP_ID", "PID", "FOCUS", "STATE", "COMMITS/s", "SCROLL_VEL"
                        );
                        for c in &snap.clients {
                            let state = if c.bypassed {
                                "bypass"
                            } else if c.fullscreen {
                                "fullscreen"
                            } else {
                                "smooth"
                            };
                            let app = c.app_id.as_deref().unwrap_or("<pending>");
                            let pid = c.pid.map(|p| p.to_string()).unwrap_or_else(|| "-".into());
                            let focus = if c.keyboard_focused { "*" } else { "" };
                            println!(
                                "{:<5} {:<26} {:<8} {:<7} {:<12} {:>10.1} {:>10.1}",
                                c.client_id,
                                app.chars().take(25).collect::<String>(),
                                pid,
                                focus,
                                state,
                                c.commits_per_sec,
                                c.scroll_velocity
                            );
                        }
                        if snap.clients.is_empty() {
                            println!("(no clients connected to velour proxy)");
                        }
                        println!("\nPress Ctrl+C to exit.");
                    }
                    _ => {
                        println!("velour top: proxy is not running (waiting for {})", paths::control_socket_path().display());
                        println!("Press Ctrl+C to exit.");
                    }
                }
                let _ = std::io::Write::flush(&mut std::io::stdout());
            }
        }
    }
}

async fn async_main(cli: Cli) -> Result<()> {
    match cli.command {
        Commands::Proxy { .. } => unreachable!(),
        Commands::Qos { dry_run } => {
            init_tracing("velour_qos=info");
            return velour_qos::run_qos(dry_run).await;
        }
        Commands::Daemon => {
            init_tracing("velour_proxy=info,velour_qos=info");
            let (qos_sd_tx, qos_sd_rx) = tokio::sync::watch::channel(false);
            let qos_handle = tokio::spawn(async move {
                if let Err(err) = velour_qos::run_qos_with_shutdown(false, Some(qos_sd_rx)).await {
                    tracing::warn!(%err, "velour qos stopped; proxy continues running");
                }
            });
            let proxy_res = velour_proxy::run_proxy(false).await;
            let _ = qos_sd_tx.send(true);
            let _ = tokio::time::timeout(Duration::from_secs(1), qos_handle).await;
            return proxy_res;
        }
        Commands::Ping => {
            let ok = tokio::time::timeout(Duration::from_millis(200), try_ipc(&ControlRequest::Status))
                .await
                .ok()
                .flatten()
                .is_some_and(|r| matches!(r, ControlResponse::Status(_)));
            if ok {
                println!("pong");
                return Ok(());
            } else {
                anyhow::bail!("velour proxy is not responding");
            }
        }
        _ => {}
    }

    let mut cfg = VelourConfig::load_or_create_default()?;
    let cfg_path = paths::config_file_path();

    match cli.command {
        Commands::Status => {
            if let Some(ControlResponse::Status(snap)) = try_ipc(&ControlRequest::Status).await {
                println!("velour status (live)");
                println!("  config_file   : {}", cfg_path.display());
                println!("  compositor    : {}", CompositorKind::detect());
                println!("  profile       : {}", snap.profile);
                println!("  curve         : {}", snap.scroll.curve);
                println!("  proxy_clients : {}", snap.active_proxy_clients);
                println!("  target_hz     : {:.3} Hz", snap.target_hz);
                println!(
                    "  scroll        : step_size={}, friction={}, accel={}",
                    snap.scroll.step_size, snap.scroll.friction, snap.scroll.acceleration
                );
                println!("  proxy_sock    : {}", paths::proxy_socket_path().display());
                return Ok(());
            }

            let effective_hz = cfg.scroll.effective_hz();
            let hz_mode = if cfg.scroll.target_hz.is_some() {
                "manual"
            } else {
                "auto"
            };
            println!("velour status (offline)");
            println!("  config_file : {}", cfg_path.display());
            println!("  compositor  : {}", CompositorKind::detect());
            println!("  profile     : {}", cfg.profile);
            println!("  curve       : {}", cfg.scroll.curve);
            println!("  target_hz   : {effective_hz:.3} Hz ({hz_mode})");
            println!(
                "  scroll      : step_size={}, friction={}, accel={}",
                cfg.scroll.step_size, cfg.scroll.friction, cfg.scroll.acceleration
            );
            println!("  control_sock: {}", paths::control_socket_path().display());
            println!("  proxy_sock  : {}", paths::proxy_socket_path().display());
        }
        Commands::Profile { preset } => {
            if let Some(resp) = try_ipc(&ControlRequest::SetProfile { profile: preset }).await {
                match resp {
                    ControlResponse::Ok { message } => println!("{message} (live)"),
                    ControlResponse::Error { message } => anyhow::bail!("{message}"),
                    _ => {}
                }
                return Ok(());
            }

            let manual_hz = cfg.scroll.target_hz;
            cfg.profile = preset;
            cfg.scroll = ScrollPhysics::for_preset(preset);
            cfg.scroll.target_hz = manual_hz;
            cfg.save()?;
            println!(
                "Profile set to '{preset}' and saved to {} (offline)",
                cfg_path.display()
            );
        }
        Commands::Tune {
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
            fullscreen_bypass,
        } => {
            for (name, val) in [
                ("friction", friction),
                ("acceleration", acceleration),
                ("step_size", step_size),
                ("target_hz", target_hz),
                ("accel_decay_ms", accel_decay_ms),
                ("accel_gain", accel_gain),
                ("accel_max", accel_max),
                ("touchpad_sensitivity", touchpad_sensitivity),
                ("touchpad_friction", touchpad_friction),
            ] {
                if let Some(v) = val
                    && !v.is_finite()
                {
                    anyhow::bail!("--{name} must be a finite number");
                }
            }

            if let Some(resp) = try_ipc(&ControlRequest::Tune {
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
                fullscreen_auto_bypass: fullscreen_bypass,
            })
            .await
            {
                match resp {
                    ControlResponse::Ok { message } => println!("{message} (live)"),
                    ControlResponse::Error { message } => anyhow::bail!("{message}"),
                    _ => {}
                }
                return Ok(());
            }

            if let Some(c) = curve {
                cfg.scroll.curve = c;
            }
            if let Some(f) = friction {
                cfg.scroll.friction = f;
            }
            if let Some(a) = acceleration {
                cfg.scroll.acceleration = a;
            }
            if let Some(s) = step_size {
                cfg.scroll.step_size = s;
            }
            if let Some(hz) = target_hz {
                cfg.scroll.target_hz = if hz <= 0.0 { None } else { Some(hz) };
            }
            if let Some(v) = accel_decay_ms {
                cfg.scroll.accel_decay_ms = v;
            }
            if let Some(v) = accel_gain {
                cfg.scroll.accel_gain = v;
            }
            if let Some(v) = accel_max {
                cfg.scroll.accel_max = v;
            }
            if let Some(v) = touchpad_enabled {
                cfg.touchpad.enabled = v;
            }
            if let Some(v) = touchpad_sensitivity {
                cfg.touchpad.sensitivity = v;
                cfg.touchpad.enabled = true;
            }
            if let Some(v) = touchpad_momentum {
                cfg.touchpad.momentum = v;
                cfg.touchpad.enabled = true;
            }
            if let Some(v) = touchpad_friction {
                cfg.touchpad.friction = v;
            }
            if let Some(v) = fullscreen_bypass {
                cfg.bypass.fullscreen_auto_bypass = v;
            }
            cfg.save()?;
            println!(
                "Updated config in {}: curve={}, step_size={}, friction={}, acceleration={}, touchpad=(enabled:{}, sens:{}, momentum:{})",
                cfg_path.display(),
                cfg.scroll.curve,
                cfg.scroll.step_size,
                cfg.scroll.friction,
                cfg.scroll.acceleration,
                cfg.touchpad.enabled,
                cfg.touchpad.sensitivity,
                cfg.touchpad.momentum,
            );
        }
        Commands::Bypass { action } => match action {
            BypassAction::Add { app_id } => {
                if let Some(resp) = try_ipc(&ControlRequest::BypassAdd {
                    app_id: app_id.clone(),
                })
                .await
                {
                    match resp {
                        ControlResponse::Ok { message } => println!("{message} (live)"),
                        ControlResponse::Error { message } => anyhow::bail!("{message}"),
                        _ => {}
                    }
                    return Ok(());
                }

                if cfg.bypass.add(app_id.clone()) {
                    cfg.save()?;
                    println!("Added '{app_id}' to bypass list ({})", cfg_path.display());
                } else {
                    println!("'{app_id}' is already in bypass list");
                }
            }
            BypassAction::Remove { app_id } => {
                if let Some(resp) = try_ipc(&ControlRequest::BypassRemove {
                    app_id: app_id.clone(),
                })
                .await
                {
                    match resp {
                        ControlResponse::Ok { message } => println!("{message} (live)"),
                        ControlResponse::Error { message } => anyhow::bail!("{message}"),
                        _ => {}
                    }
                    return Ok(());
                }

                if cfg.bypass.remove(&app_id) {
                    cfg.save()?;
                    println!("Removed '{app_id}' from bypass list ({})", cfg_path.display());
                } else {
                    println!("'{app_id}' was not in bypass list");
                }
            }
            BypassAction::List => {
                if let Some(ControlResponse::BypassList { app_ids }) =
                    try_ipc(&ControlRequest::BypassList).await
                {
                    println!("Bypass rules (live):");
                    for rule in app_ids {
                        println!("  - {rule}");
                    }
                    return Ok(());
                }

                println!("Bypass rules ({}):", cfg_path.display());
                for rule in &cfg.bypass.app_ids {
                    println!("  - {rule}");
                }
            }
        },
        Commands::Override { action } => match action {
            OverrideAction::Add {
                app_id,
                profile,
                curve,
                step_size,
                friction,
                acceleration,
                touchpad_sensitivity,
                touchpad_momentum,
            } => {
                for (name, val) in [
                    ("step_size", step_size),
                    ("friction", friction),
                    ("acceleration", acceleration),
                    ("touchpad_sensitivity", touchpad_sensitivity),
                ] {
                    if let Some(v) = val
                        && !v.is_finite()
                    {
                        anyhow::bail!("--{name} must be a finite number");
                    }
                }
                let rule = AppOverride {
                    profile,
                    curve,
                    step_size,
                    friction,
                    acceleration,
                    touchpad_sensitivity,
                    touchpad_momentum,
                };
                if let Some(resp) = try_ipc(&ControlRequest::OverrideSet {
                    app_id: app_id.clone(),
                    rule: rule.clone(),
                })
                .await
                {
                    match resp {
                        ControlResponse::Ok { message } => println!("{message} (live)"),
                        ControlResponse::Error { message } => anyhow::bail!("{message}"),
                        _ => {}
                    }
                    return Ok(());
                }
                cfg.app_overrides.insert(app_id.clone(), rule);
                cfg.save()?;
                println!("Saved override for '{app_id}' ({})", cfg_path.display());
            }
            OverrideAction::Remove { app_id } => {
                if let Some(resp) = try_ipc(&ControlRequest::OverrideRemove {
                    app_id: app_id.clone(),
                })
                .await
                {
                    match resp {
                        ControlResponse::Ok { message } => println!("{message} (live)"),
                        ControlResponse::Error { message } => anyhow::bail!("{message}"),
                        _ => {}
                    }
                    return Ok(());
                }
                if cfg.app_overrides.remove(&app_id).is_some() {
                    cfg.save()?;
                    println!("Removed override for '{app_id}' ({})", cfg_path.display());
                } else {
                    println!("No override found for '{app_id}'");
                }
            }
            OverrideAction::List => {
                if let Some(ControlResponse::OverrideList { overrides }) =
                    try_ipc(&ControlRequest::OverrideList).await
                {
                    println!("App overrides (live):");
                    for (k, v) in overrides {
                        println!("  - {k}: {}", serde_json::to_string(&v)?);
                    }
                    return Ok(());
                }
                println!("App overrides ({}):", cfg_path.display());
                for (k, v) in &cfg.app_overrides {
                    println!("  - {k}: {}", serde_json::to_string(v)?);
                }
            }
        },
        Commands::Hooks { action } => handle_hooks(action)?,
        Commands::Probe { samples } => run_probe(samples)?,
        Commands::Top { interval_ms } => run_top(interval_ms).await?,
        Commands::Proxy { .. } | Commands::Qos { .. } | Commands::Daemon | Commands::Ping => {
            unreachable!()
        }
    }

    Ok(())
}
