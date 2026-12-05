use crate::control::ClientPidEntry;
use crate::pacing::FrameTimer;
use crate::scroll::ScrollEngine;
use crate::wire::{
    encode_msg, into_async_fd, parse_message_spans, read_i32, read_string, read_u32,
    recv_into_with_fds, send_all_with_fds, wl_fixed_from_f64, wl_fixed_to_f64, WireMsgSpan,
};
use anyhow::{Context, Result};
use rustix::fd::OwnedFd;
use std::collections::{HashMap, HashSet};
use std::os::unix::net::UnixStream as StdUnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Instant;
use tokio::sync::watch;
use tracing::{debug, info};
use velour_common::{ProfilePreset, ScrollPhysics, TouchpadConfig, VelourConfig};

#[derive(Debug, Default)]
struct TrackedObjects {
    registries: HashSet<u32>,
    compositors: HashSet<u32>,
    surfaces: HashSet<u32>,
    frame_callbacks: HashSet<u32>,
    seats: HashSet<u32>,
    pointers: HashSet<u32>,
    keyboards: HashSet<u32>,
    xdg_wm_bases: HashSet<u32>,
    xdg_surfaces: HashSet<u32>,
    xdg_toplevels: HashSet<u32>,
}

impl TrackedObjects {
    fn remove_id(&mut self, id: u32) {
        self.registries.remove(&id);
        self.compositors.remove(&id);
        self.surfaces.remove(&id);
        self.frame_callbacks.remove(&id);
        self.seats.remove(&id);
        self.pointers.remove(&id);
        self.keyboards.remove(&id);
        self.xdg_wm_bases.remove(&id);
        self.xdg_surfaces.remove(&id);
        self.xdg_toplevels.remove(&id);
    }
}

#[inline]
fn consume_prefix(buf: &mut Vec<u8>, consumed: usize) {
    if consumed == buf.len() {
        buf.clear();
    } else if consumed > 0 {
        buf.drain(..consumed);
    }
}

struct SessionPidGuard {
    client_id: u64,
    pids: Arc<RwLock<HashMap<u64, ClientPidEntry>>>,
}

impl Drop for SessionPidGuard {
    fn drop(&mut self) {
        self.pids.write().unwrap().remove(&self.client_id);
    }
}

#[inline]
fn emit_cancel_stop(
    scroll: &mut ScrollEngine,
    ptr_id: Option<u32>,
    ptr_version: u32,
    time_ms: u32,
    out: &mut Vec<u8>,
) {
    let was = [scroll.is_axis_active(0), scroll.is_axis_active(1)];
    scroll.cancel();
    if !was[0] && !was[1] {
        return;
    }
    if let Some(id) = ptr_id
        && ptr_version >= 5
    {
        encode_msg(id, 6, &[2], out); // axis_source(continuous)
        for (axis_idx, active) in was.into_iter().enumerate() {
            if active {
                encode_msg(id, 7, &[time_ms, axis_idx as u32], out); // axis_stop
            }
        }
        encode_msg(id, 5, &[], out); // frame
    }
}

#[inline]
fn xdg_configure_has_fullscreen(payload: &[u8]) -> Option<bool> {
    // xdg_toplevel::configure(width: i32, height: i32, states: array<u32>)
    let len_bytes = read_u32(payload, 8)? as usize;
    let slice = payload.get(12..12 + len_bytes)?;
    Some(
        slice
            .chunks_exact(4)
            .any(|c| u32::from_ne_bytes(c.try_into().unwrap()) == 2),
    )
}

#[inline]
fn emit_scroll_step(
    scroll: &mut ScrollEngine,
    ptr_id: u32,
    ptr_ver: u32,
    dt: f64,
    time_ms: u32,
    eff_scroll: &ScrollPhysics,
    eff_tp: &TouchpadConfig,
    tick_out: &mut Vec<u8>,
) -> bool {
    let was_active = [scroll.is_axis_active(0), scroll.is_axis_active(1)];
    let steps = scroll.tick(dt, eff_scroll, eff_tp);
    let now_active = [scroll.is_axis_active(0), scroll.is_axis_active(1)];

    tick_out.clear();
    let mut emitted = false;
    for (axis_idx, delta) in steps.into_iter().enumerate() {
        let should_axis = delta.abs() >= 0.004;
        let should_stop = ptr_ver >= 5 && was_active[axis_idx] && !now_active[axis_idx];
        if (should_axis || should_stop) && !emitted {
            if ptr_ver >= 5 {
                encode_msg(ptr_id, 6, &[2], tick_out); // axis_source(continuous)
            }
            emitted = true;
        }
        if should_axis {
            let fixed = wl_fixed_from_f64(delta) as u32;
            encode_msg(ptr_id, 4, &[time_ms, axis_idx as u32, fixed], tick_out);
        }
        if should_stop {
            encode_msg(ptr_id, 7, &[time_ms, axis_idx as u32], tick_out);
        }
    }
    if emitted && ptr_ver >= 5 {
        encode_msg(ptr_id, 5, &[], tick_out);
    }
    emitted
}

pub async fn run_client_session(
    client_stream: StdUnixStream,
    upstream_path: &Path,
    config: Arc<RwLock<VelourConfig>>,
    config_version: Arc<AtomicU64>,
    client_pids: Arc<RwLock<HashMap<u64, ClientPidEntry>>>,
    detected_hz: Arc<AtomicU64>,
    mut shutdown: watch::Receiver<bool>,
    client_id: u64,
) -> Result<()> {
    let _pid_guard = SessionPidGuard {
        client_id,
        pids: Arc::clone(&client_pids),
    };
    let peer_pid = rustix::net::sockopt::socket_peercred(&client_stream)
        .ok()
        .map(|cred| cred.pid.as_raw_nonzero().get() as u32);

    let upstream_stream = StdUnixStream::connect(upstream_path)
        .with_context(|| format!("failed to connect to upstream {}", upstream_path.display()))?;

    let client_fd = into_async_fd(client_stream)?;
    let upstream_fd = into_async_fd(upstream_stream)?;

    let mut objs = TrackedObjects::default();
    let mut scroll = ScrollEngine::new();

    let mut app_id: Option<String> = None;
    let mut is_fullscreen = false;
    let mut seat_versions: HashMap<u32, u32> = HashMap::new();
    let mut pointer_versions: HashMap<u32, u32> = HashMap::new();
    let mut active_pointer_id: Option<u32> = None;
    let mut pointer_entered = false;
    let mut ctrl_held = false;
    let mut current_axis_source: Option<u32> = None;
    let mut emitted_in_frame = false;

    let mut last_event_time: Option<(u32, Instant)> = None;
    let mut commit_count: u64 = 0;
    let mut metrics_window_start = Instant::now();

    if let Some(pid) = peer_pid {
        client_pids.write().unwrap().insert(
            client_id,
            ClientPidEntry {
                app_id: String::new(),
                pid,
                keyboard_focused: false,
                bypassed: false,
                fullscreen: false,
                commits_per_sec: 0.0,
                scroll_velocity: 0.0,
            },
        );
    }

    // Cached per-session config state, refreshed only when `config_version` or `app_id` changes.
    let mut cached_ver: u64;
    let (mut eff_profile, mut eff_scroll, mut eff_tp): (
        ProfilePreset,
        ScrollPhysics,
        TouchpadConfig,
    ) = {
        let g = config.read().unwrap();
        cached_ver = config_version.load(Ordering::Acquire);
        g.effective_for(None)
    };
    let mut is_bypassed = false;
    let mut fullscreen_auto_bypass = config.read().unwrap().bypass.fullscreen_auto_bypass;

    let mut c2s_buf = Vec::<u8>::with_capacity(16 * 1024);
    let mut s2c_buf = Vec::<u8>::with_capacity(16 * 1024);
    let mut c2s_scratch = [0u8; 16384];
    let mut s2c_scratch = [0u8; 16384];
    let mut c2s_fds: Vec<OwnedFd> = Vec::new();
    let mut s2c_fds: Vec<OwnedFd> = Vec::new();
    let mut c2s_spans: Vec<WireMsgSpan> = Vec::with_capacity(64);
    let mut s2c_spans: Vec<WireMsgSpan> = Vec::with_capacity(64);
    let mut s2c_out = Vec::<u8>::with_capacity(8192);
    let mut tick_out = Vec::<u8>::with_capacity(256);

    let mut active_hz = eff_scroll
        .target_hz
        .filter(|hz| *hz > 1.0)
        .unwrap_or_else(|| f64::from_bits(detected_hz.load(Ordering::Relaxed)));
    let mut frame_timer = FrameTimer::new(active_hz)?;
    let mut last_tick = Instant::now();

    let current_time_ms = |last: Option<(u32, Instant)>| -> u32 {
        match last {
            Some((base_ms, inst)) => base_ms.wrapping_add(inst.elapsed().as_millis() as u32),
            None => {
                let ts = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
                (ts.tv_sec as u64 * 1000 + ts.tv_nsec as u64 / 1_000_000) as u32
            }
        }
    };

    debug!(client_id, ?peer_pid, "client session started");

    loop {
        tokio::select! {
            biased;
            res = shutdown.changed() => {
                match res {
                    Ok(()) if *shutdown.borrow() => break,
                    Err(_) => break,
                    Ok(()) => {}
                }
            }
            c2s_res = recv_into_with_fds(&client_fd, &mut c2s_scratch, &mut c2s_buf, &mut c2s_fds) => {
                let n = c2s_res?;
                if n == 0 {
                    break;
                }

                let consumed = parse_message_spans(&c2s_buf, &mut c2s_spans)?;
                if consumed > 0 {
                    for span in &c2s_spans {
                        let payload = span.payload(&c2s_buf);
                        if span.object_id == 1 && span.opcode == 1 {
                            if let Some(reg_id) = read_u32(payload, 0) {
                                objs.registries.insert(reg_id);
                            }
                        } else if objs.registries.contains(&span.object_id) && span.opcode == 0 {
                            if let Some((iface, next)) = read_string(payload, 4)
                                && let Some(ver) = read_u32(payload, next)
                                && let Some(new_id) = read_u32(payload, next + 4)
                            {
                                match iface.as_str() {
                                    "wl_compositor" => {
                                        objs.compositors.insert(new_id);
                                    }
                                    "wl_seat" => {
                                        objs.seats.insert(new_id);
                                        seat_versions.insert(new_id, ver);
                                    }
                                    "xdg_wm_base" => {
                                        objs.xdg_wm_bases.insert(new_id);
                                    }
                                    _ => {}
                                }
                            }
                        } else if objs.compositors.contains(&span.object_id) && span.opcode == 0 {
                            if let Some(surf_id) = read_u32(payload, 0) {
                                objs.surfaces.insert(surf_id);
                            }
                        } else if objs.surfaces.contains(&span.object_id) {
                            match span.opcode {
                                3 => {
                                    if let Some(cb_id) = read_u32(payload, 0) {
                                        objs.frame_callbacks.insert(cb_id);
                                    }
                                }
                                6 => {
                                    // wl_surface::commit
                                    commit_count += 1;
                                }
                                _ => {}
                            }
                        } else if objs.seats.contains(&span.object_id) {
                            match span.opcode {
                                0 => {
                                    if let Some(ptr_id) = read_u32(payload, 0) {
                                        let ver = seat_versions.get(&span.object_id).copied().unwrap_or(1);
                                        objs.pointers.insert(ptr_id);
                                        pointer_versions.insert(ptr_id, ver);
                                        active_pointer_id = Some(ptr_id);
                                    }
                                }
                                1 => {
                                    if let Some(kbd_id) = read_u32(payload, 0) {
                                        objs.keyboards.insert(kbd_id);
                                    }
                                }
                                _ => {}
                            }
                        } else if objs.xdg_wm_bases.contains(&span.object_id) && span.opcode == 2 {
                            if let Some(surf_id) = read_u32(payload, 0) {
                                objs.xdg_surfaces.insert(surf_id);
                            }
                        } else if objs.xdg_surfaces.contains(&span.object_id) && span.opcode == 1 {
                            if let Some(top_id) = read_u32(payload, 0) {
                                objs.xdg_toplevels.insert(top_id);
                            }
                        } else if objs.xdg_toplevels.contains(&span.object_id) {
                            match span.opcode {
                                3 => {
                                    if let Some((id_str, _)) = read_string(payload, 0) {
                                        {
                                            let guard = config.read().unwrap();
                                            is_bypassed = guard.bypass.matches(&id_str);
                                            fullscreen_auto_bypass =
                                                guard.bypass.fullscreen_auto_bypass;
                                            let (p, s, tp) = guard.effective_for(Some(&id_str));
                                            eff_profile = p;
                                            eff_scroll = s;
                                            eff_tp = tp;
                                            cached_ver = config_version.load(Ordering::Acquire);
                                        }
                                        if let Some(entry) = client_pids.write().unwrap().get_mut(&client_id) {
                                            entry.app_id = id_str.clone();
                                            entry.bypassed = is_bypassed;
                                        }
                                        info!(client_id, app_id = %id_str, ?peer_pid, bypassed = is_bypassed, "identified client app_id");
                                        app_id = Some(id_str);
                                    }
                                }
                                11 => {
                                    // xdg_toplevel::set_fullscreen
                                    is_fullscreen = true;
                                }
                                12 => {
                                    // xdg_toplevel::unset_fullscreen
                                    is_fullscreen = false;
                                }
                                _ => {}
                            }
                        }
                    }

                    send_all_with_fds(&upstream_fd, &c2s_buf[..consumed], &c2s_fds).await?;
                    c2s_fds.clear();
                    consume_prefix(&mut c2s_buf, consumed);
                }
            }
            s2c_res = recv_into_with_fds(&upstream_fd, &mut s2c_scratch, &mut s2c_buf, &mut s2c_fds) => {
                let n = s2c_res?;
                if n == 0 {
                    break;
                }

                let consumed = parse_message_spans(&s2c_buf, &mut s2c_spans)?;
                if consumed > 0 {
                    let cur_ver = config_version.load(Ordering::Relaxed);
                    if cur_ver != cached_ver {
                        let guard = config.read().unwrap();
                        is_bypassed = app_id.as_deref().is_some_and(|id| guard.bypass.matches(id));
                        fullscreen_auto_bypass = guard.bypass.fullscreen_auto_bypass;
                        let (p, s, tp) = guard.effective_for(app_id.as_deref());
                        eff_profile = p;
                        eff_scroll = s;
                        eff_tp = tp;
                        cached_ver = cur_ver;

                        let desired_hz = eff_scroll
                            .target_hz
                            .filter(|hz| *hz > 1.0)
                            .unwrap_or_else(|| f64::from_bits(detected_hz.load(Ordering::Relaxed)));
                        if (desired_hz - active_hz).abs() > 0.01 {
                            active_hz = desired_hz;
                            frame_timer.set_hz(active_hz);
                        }
                    }

                    // Check compositor xdg_toplevel::configure fullscreen state in s2c batch.
                    for span in &s2c_spans {
                        if objs.xdg_toplevels.contains(&span.object_id) && span.opcode == 0
                            && let Some(fs) = xdg_configure_has_fullscreen(span.payload(&s2c_buf))
                        {
                            is_fullscreen = fs;
                        }
                    }

                    // Periodically publish lightweight session metrics (~250ms) for `velour top`.
                    let elapsed_m = metrics_window_start.elapsed().as_secs_f64();
                    if elapsed_m >= 0.25 {
                        let cps = commit_count as f64 / elapsed_m;
                        commit_count = 0;
                        metrics_window_start = Instant::now();
                        if let Some(entry) = client_pids.write().unwrap().get_mut(&client_id) {
                            entry.commits_per_sec = cps;
                            entry.scroll_velocity = scroll.max_velocity();
                            entry.bypassed = is_bypassed;
                            entry.fullscreen = is_fullscreen;
                        }
                    }

                    let smooth_active = !is_bypassed
                        && !(fullscreen_auto_bypass && is_fullscreen)
                        && !matches!(eff_profile, ProfilePreset::Off | ProfilePreset::Gaming);

                    if !smooth_active || !s2c_fds.is_empty() {
                        // Still track object deletion and pointer enter/leave so toggling profiles mid-session stays accurate.
                        for span in &s2c_spans {
                            let payload = span.payload(&s2c_buf);
                            if span.object_id == 1 && span.opcode == 1 {
                                if let Some(deleted_id) = read_u32(payload, 0) {
                                    objs.remove_id(deleted_id);
                                    seat_versions.remove(&deleted_id);
                                    pointer_versions.remove(&deleted_id);
                                    if active_pointer_id == Some(deleted_id) {
                                        active_pointer_id = None;
                                        pointer_entered = false;
                                    }
                                }
                            } else if objs.pointers.contains(&span.object_id) {
                                active_pointer_id = Some(span.object_id);
                                match span.opcode {
                                    0 => pointer_entered = true,
                                    1 => {
                                        pointer_entered = false;
                                        scroll.cancel();
                                    }
                                    _ => {}
                                }
                            } else if objs.keyboards.contains(&span.object_id) {
                                match span.opcode {
                                    1 => {
                                        if let Some(entry) = client_pids.write().unwrap().get_mut(&client_id) {
                                            entry.keyboard_focused = true;
                                        }
                                    }
                                    2 => {
                                        if let Some(entry) = client_pids.write().unwrap().get_mut(&client_id) {
                                            entry.keyboard_focused = false;
                                        }
                                    }
                                    4 => {
                                        if let Some(mods) = read_u32(payload, 4) {
                                            ctrl_held = (mods & 0x4) != 0;
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                        send_all_with_fds(&client_fd, &s2c_buf[..consumed], &s2c_fds).await?;
                        s2c_fds.clear();
                        consume_prefix(&mut s2c_buf, consumed);
                    } else {
                        s2c_out.clear();
                        let mut frame_sync_hit = false;
                        for span in &s2c_spans {
                            let payload = span.payload(&s2c_buf);
                            let raw = span.raw(&s2c_buf);

                            if span.object_id == 1 && span.opcode == 1 {
                                if let Some(deleted_id) = read_u32(payload, 0) {
                                    objs.remove_id(deleted_id);
                                    seat_versions.remove(&deleted_id);
                                    pointer_versions.remove(&deleted_id);
                                    if active_pointer_id == Some(deleted_id) {
                                        active_pointer_id = None;
                                        pointer_entered = false;
                                    }
                                }
                                s2c_out.extend_from_slice(raw);
                            } else if span.opcode == 0 && objs.frame_callbacks.remove(&span.object_id) {
                                frame_sync_hit = true;
                                s2c_out.extend_from_slice(raw);
                            } else if objs.keyboards.contains(&span.object_id) {
                                match span.opcode {
                                    1 => {
                                        if let Some(entry) = client_pids.write().unwrap().get_mut(&client_id) {
                                            entry.keyboard_focused = true;
                                        }
                                        s2c_out.extend_from_slice(raw);
                                    }
                                    2 => {
                                        if let Some(entry) = client_pids.write().unwrap().get_mut(&client_id) {
                                            entry.keyboard_focused = false;
                                        }
                                        s2c_out.extend_from_slice(raw);
                                    }
                                    3 => {
                                        if read_u32(payload, 12) == Some(1) {
                                            let t = current_time_ms(last_event_time);
                                            let ptr_ver = active_pointer_id
                                                .and_then(|id| pointer_versions.get(&id).copied())
                                                .unwrap_or(1);
                                            emit_cancel_stop(
                                                &mut scroll,
                                                active_pointer_id,
                                                ptr_ver,
                                                t,
                                                &mut s2c_out,
                                            );
                                        }
                                        s2c_out.extend_from_slice(raw);
                                    }
                                    4 => {
                                        // wl_keyboard::modifiers(serial, mods_depressed, mods_latched, mods_locked, group)
                                        if let Some(mods) = read_u32(payload, 4) {
                                            ctrl_held = (mods & 0x4) != 0;
                                        }
                                        s2c_out.extend_from_slice(raw);
                                    }
                                    _ => s2c_out.extend_from_slice(raw),
                                }
                            } else if objs.pointers.contains(&span.object_id) {
                                active_pointer_id = Some(span.object_id);
                                match span.opcode {
                                    0 => {
                                        pointer_entered = true;
                                        emitted_in_frame = true;
                                        s2c_out.extend_from_slice(raw);
                                    }
                                    1 => {
                                        pointer_entered = false;
                                        let t = current_time_ms(last_event_time);
                                        let ptr_ver = pointer_versions.get(&span.object_id).copied().unwrap_or(1);
                                        emit_cancel_stop(
                                            &mut scroll,
                                            Some(span.object_id),
                                            ptr_ver,
                                            t,
                                            &mut s2c_out,
                                        );
                                        emitted_in_frame = true;
                                        s2c_out.extend_from_slice(raw);
                                    }
                                    2 => {
                                        // motion(time, sx, sy)
                                        if let Some(t) = read_u32(payload, 0) {
                                            last_event_time = Some((t, Instant::now()));
                                        }
                                        emitted_in_frame = true;
                                        s2c_out.extend_from_slice(raw);
                                    }
                                    3 => {
                                        // button(serial, time, button, state)
                                        if let Some(t) = read_u32(payload, 4) {
                                            last_event_time = Some((t, Instant::now()));
                                        }
                                        if read_u32(payload, 12) == Some(1) {
                                            let t = current_time_ms(last_event_time);
                                            let ptr_ver = pointer_versions.get(&span.object_id).copied().unwrap_or(1);
                                            emit_cancel_stop(
                                                &mut scroll,
                                                Some(span.object_id),
                                                ptr_ver,
                                                t,
                                                &mut s2c_out,
                                            );
                                        }
                                        emitted_in_frame = true;
                                        s2c_out.extend_from_slice(raw);
                                    }
                                    6 => {
                                        // axis_source(source)
                                        current_axis_source = read_u32(payload, 0);
                                        if !pointer_entered || ctrl_held || current_axis_source != Some(0) {
                                            emitted_in_frame = true;
                                            s2c_out.extend_from_slice(raw);
                                        }
                                    }
                                    4 => {
                                        // axis(time, axis, value)
                                        if let Some(t) = read_u32(payload, 0) {
                                            last_event_time = Some((t, Instant::now()));
                                        }
                                        let src = current_axis_source.unwrap_or(0);
                                        if pointer_entered && !ctrl_held && src == 0 {
                                            if let (Some(axis), Some(val_fixed)) =
                                                (read_u32(payload, 4), read_i32(payload, 8))
                                            {
                                                let was_active = scroll.is_active();
                                                let delta = wl_fixed_to_f64(val_fixed);
                                                scroll.push_wheel(axis, delta, &eff_scroll);
                                                if !was_active && scroll.is_active() {
                                                    last_tick = Instant::now();
                                                }
                                            }
                                        } else if pointer_entered
                                            && !ctrl_held
                                            && src == 1
                                            && eff_tp.enabled
                                        {
                                            if let (Some(t), Some(axis), Some(val_fixed)) = (
                                                read_u32(payload, 0),
                                                read_u32(payload, 4),
                                                read_i32(payload, 8),
                                            ) {
                                                let scaled = wl_fixed_to_f64(val_fixed) * eff_tp.sensitivity;
                                                scroll.push_touchpad(axis, scaled, Instant::now());
                                                let fixed = wl_fixed_from_f64(scaled) as u32;
                                                encode_msg(span.object_id, 4, &[t, axis, fixed], &mut s2c_out);
                                                emitted_in_frame = true;
                                            }
                                        } else {
                                            emitted_in_frame = true;
                                            s2c_out.extend_from_slice(raw);
                                        }
                                    }
                                    7 => {
                                        // axis_stop(time, axis)
                                        let src = current_axis_source.unwrap_or(0);
                                        if pointer_entered
                                            && !ctrl_held
                                            && src == 1
                                            && eff_tp.enabled
                                            && eff_tp.momentum
                                        {
                                            if let Some(axis) = read_u32(payload, 4) {
                                                let was_active = scroll.is_active();
                                                scroll.release_touchpad(axis, &eff_tp, Instant::now());
                                                if !was_active && scroll.is_active() {
                                                    last_tick = Instant::now();
                                                }
                                                if !scroll.is_axis_active(axis as usize) {
                                                    emitted_in_frame = true;
                                                    s2c_out.extend_from_slice(raw);
                                                }
                                            }
                                        } else if !pointer_entered || ctrl_held || src != 0 {
                                            emitted_in_frame = true;
                                            s2c_out.extend_from_slice(raw);
                                        }
                                    }
                                    8..=10 => {
                                        // axis_discrete, axis_value120, axis_relative_direction
                                        if !pointer_entered || ctrl_held || current_axis_source.unwrap_or(0) != 0 {
                                            emitted_in_frame = true;
                                            s2c_out.extend_from_slice(raw);
                                        }
                                    }
                                    5 => {
                                        // frame
                                        current_axis_source = None;
                                        if emitted_in_frame {
                                            s2c_out.extend_from_slice(raw);
                                        }
                                        emitted_in_frame = false;
                                    }
                                    _ => {
                                        emitted_in_frame = true;
                                        s2c_out.extend_from_slice(raw);
                                    }
                                }
                            } else {
                                s2c_out.extend_from_slice(raw);
                            }
                        }

                        if !s2c_out.is_empty() {
                            send_all_with_fds(&client_fd, &s2c_out, &[]).await?;
                        }
                        consume_prefix(&mut s2c_buf, consumed);

                        if scroll.is_active() {
                            frame_timer.ensure_armed();
                            // If `wl_callback.done` arrives near the frame boundary (>= 65% of frame period),
                            // align `timerfd` phase without emitting tiny sub-frame micro-steps.
                            if frame_sync_hit
                                && pointer_entered
                                && let Some(ptr_id) = active_pointer_id
                            {
                                let now = Instant::now();
                                let dt = now.duration_since(last_tick).as_secs_f64();
                                let min_sync_dt = (0.65 / active_hz.max(1.0)).max(0.002);
                                if dt >= min_sync_dt {
                                    let clamped_dt = dt.clamp(0.001, 0.05);
                                    last_tick = now;
                                    let ptr_ver = pointer_versions.get(&ptr_id).copied().unwrap_or(1);
                                    let time_ms = current_time_ms(last_event_time);
                                    if emit_scroll_step(
                                        &mut scroll,
                                        ptr_id,
                                        ptr_ver,
                                        clamped_dt,
                                        time_ms,
                                        &eff_scroll,
                                        &eff_tp,
                                        &mut tick_out,
                                    ) {
                                        send_all_with_fds(&client_fd, &tick_out, &[]).await?;
                                    }
                                    let _ = frame_timer.rearm();
                                }
                            }
                        } else {
                            frame_timer.disarm();
                        }
                    }
                }
            }
            tick_res = frame_timer.wait_tick(), if scroll.is_active() => {
                tick_res?;
                let now = Instant::now();
                let dt = now.duration_since(last_tick).as_secs_f64().clamp(0.0005, 0.05);
                last_tick = now;

                if pointer_entered {
                    if let Some(ptr_id) = active_pointer_id {
                        let ptr_ver = pointer_versions.get(&ptr_id).copied().unwrap_or(1);
                        let time_ms = current_time_ms(last_event_time);
                        if emit_scroll_step(
                            &mut scroll,
                            ptr_id,
                            ptr_ver,
                            dt,
                            time_ms,
                            &eff_scroll,
                            &eff_tp,
                            &mut tick_out,
                        ) {
                            send_all_with_fds(&client_fd, &tick_out, &[]).await?;
                        }
                    } else {
                        scroll.cancel();
                    }
                } else {
                    scroll.cancel();
                }
                if !scroll.is_active() {
                    frame_timer.disarm();
                }
            }
        }
    }

    debug!(client_id, ?app_id, "client session ended");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener as StdUnixListener;
    use std::time::Duration;

    fn pack_msg(obj: u32, opcode: u16, words: &[u32]) -> Vec<u8> {
        let mut out = Vec::new();
        encode_msg(obj, opcode, words, &mut out);
        out
    }

    fn pack_bind_seat(reg_id: u32, seat_ver: u32, new_id: u32) -> Vec<u8> {
        // wl_registry::bind(name=1, interface="wl_seat", version, id)
        let mut payload = Vec::new();
        payload.extend_from_slice(&1u32.to_ne_bytes());
        let iface = b"wl_seat\0";
        payload.extend_from_slice(&(iface.len() as u32).to_ne_bytes());
        payload.extend_from_slice(iface); // 8 bytes, already 4-byte aligned
        payload.extend_from_slice(&seat_ver.to_ne_bytes());
        payload.extend_from_slice(&new_id.to_ne_bytes());
        let size = 8 + payload.len();
        let mut out = Vec::with_capacity(size);
        out.extend_from_slice(&reg_id.to_ne_bytes());
        out.extend_from_slice(&(((size as u32) << 16) | 0).to_ne_bytes());
        out.extend_from_slice(&payload);
        out
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn smooth_scroll_and_gaming_toggle_keep_pointer_entered() {
        let dir = std::env::temp_dir().join(format!("velour-sess-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let up_path = dir.join("wayland-up");
        let up_listener = StdUnixListener::bind(&up_path).unwrap();

        let (mut client_end, proxy_client_end) = StdUnixStream::pair().unwrap();
        let cfg = Arc::new(RwLock::new(VelourConfig {
            profile: ProfilePreset::Gaming,
            ..Default::default()
        }));
        let cfg_ver = Arc::new(AtomicU64::new(1));
        let pids = Arc::new(RwLock::new(HashMap::new()));
        let (sd_tx, sd_rx) = watch::channel(false);

        let cfg_clone = Arc::clone(&cfg);
        let ver_clone = Arc::clone(&cfg_ver);
        let up_clone = up_path.clone();
        let sess_handle = tokio::spawn(async move {
            let _ = run_client_session(
                proxy_client_end,
                &up_clone,
                cfg_clone,
                ver_clone,
                pids,
                Arc::new(AtomicU64::new(144.0_f64.to_bits())),
                sd_rx,
                1,
            )
            .await;
        });

        let (mut server_end, _) = up_listener.accept().unwrap();
        server_end
            .set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        client_end
            .set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();

        // Client: get_registry(2), bind wl_seat v8 -> 3, get_pointer(4)
        let mut init_bytes = Vec::new();
        init_bytes.extend_from_slice(&pack_msg(1, 1, &[2]));
        init_bytes.extend_from_slice(&pack_bind_seat(2, 8, 3));
        init_bytes.extend_from_slice(&pack_msg(3, 0, &[4]));
        client_end.write_all(&init_bytes).unwrap();

        let mut srv_buf = [0u8; 512];
        let n = server_end.read(&mut srv_buf).unwrap();
        assert_eq!(n, init_bytes.len());

        // While in Gaming mode, compositor sends wl_pointer@4::enter(serial=1, surf=5, x=0, y=0) + frame()
        let mut enter_bytes = Vec::new();
        enter_bytes.extend_from_slice(&pack_msg(4, 0, &[1, 5, 0, 0]));
        enter_bytes.extend_from_slice(&pack_msg(4, 5, &[]));
        server_end.write_all(&enter_bytes).unwrap();

        let mut cli_buf = [0u8; 512];
        let cn = client_end.read(&mut cli_buf).unwrap();
        assert_eq!(cn, enter_bytes.len());

        // Switch from Gaming -> Smooth while pointer is inside!
        {
            let mut g = cfg.write().unwrap();
            g.profile = ProfilePreset::Smooth;
            g.scroll = ScrollPhysics::for_preset(ProfilePreset::Smooth);
            cfg_ver.fetch_add(1, Ordering::Release);
        }

        // Compositor sends wheel axis_source(0), axis(1000, 0, 15.0), axis_discrete(0, 1), frame()
        let mut wheel_bytes = Vec::new();
        wheel_bytes.extend_from_slice(&pack_msg(4, 6, &[0]));
        wheel_bytes.extend_from_slice(&pack_msg(4, 4, &[1000, 0, wl_fixed_from_f64(15.0) as u32]));
        wheel_bytes.extend_from_slice(&pack_msg(4, 8, &[0, 1]));
        wheel_bytes.extend_from_slice(&pack_msg(4, 5, &[]));
        server_end.write_all(&wheel_bytes).unwrap();

        // Client should receive continuous (axis_source=2) + synthetic axis events (NOT dead scroll!)
        tokio::time::sleep(Duration::from_millis(30)).await;
        let rn = client_end.read(&mut cli_buf).unwrap();
        let mut spans = Vec::new();
        parse_message_spans(&cli_buf[..rn], &mut spans).unwrap();
        assert!(
            spans.iter().any(|s| s.object_id == 4 && s.opcode == 4),
            "expected smoothed wl_pointer.axis events after gaming->smooth toggle"
        );
        assert!(
            !spans.iter().any(|s| s.object_id == 4 && s.opcode == 8),
            "raw axis_discrete should have been replaced by continuous stream"
        );

        let _ = sd_tx.send(true);
        let _ = sess_handle.await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn v4_client_receives_no_frame_or_axis_source_events() {
        let dir = std::env::temp_dir().join(format!("velour-v4-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let up_path = dir.join("wayland-up");
        let up_listener = StdUnixListener::bind(&up_path).unwrap();

        let (mut client_end, proxy_client_end) = StdUnixStream::pair().unwrap();
        let cfg = Arc::new(RwLock::new(VelourConfig::default()));
        let cfg_ver = Arc::new(AtomicU64::new(1));
        let pids = Arc::new(RwLock::new(HashMap::new()));
        let (sd_tx, sd_rx) = watch::channel(false);

        let cfg_clone = Arc::clone(&cfg);
        let ver_clone = Arc::clone(&cfg_ver);
        let up_clone = up_path.clone();
        let sess_handle = tokio::spawn(async move {
            let _ = run_client_session(
                proxy_client_end,
                &up_clone,
                cfg_clone,
                ver_clone,
                pids,
                Arc::new(AtomicU64::new(144.0_f64.to_bits())),
                sd_rx,
                2,
            )
            .await;
        });

        let (mut server_end, _) = up_listener.accept().unwrap();
        server_end
            .set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        client_end
            .set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();

        let mut init_bytes = Vec::new();
        init_bytes.extend_from_slice(&pack_msg(1, 1, &[2]));
        init_bytes.extend_from_slice(&pack_bind_seat(2, 4, 3)); // wl_seat v4!
        init_bytes.extend_from_slice(&pack_msg(3, 0, &[4]));
        client_end.write_all(&init_bytes).unwrap();

        let mut srv_buf = [0u8; 512];
        assert_eq!(server_end.read(&mut srv_buf).unwrap(), init_bytes.len());

        // enter(4)
        let enter_bytes = pack_msg(4, 0, &[1, 5, 0, 0]);
        server_end.write_all(&enter_bytes).unwrap();
        let mut cli_buf = [0u8; 512];
        assert_eq!(client_end.read(&mut cli_buf).unwrap(), enter_bytes.len());

        // wheel axis(1000, 0, 15.0)
        let wheel_bytes = pack_msg(4, 4, &[1000, 0, wl_fixed_from_f64(15.0) as u32]);
        server_end.write_all(&wheel_bytes).unwrap();

        tokio::time::sleep(Duration::from_millis(30)).await;
        let rn = client_end.read(&mut cli_buf).unwrap();
        let mut spans = Vec::new();
        parse_message_spans(&cli_buf[..rn], &mut spans).unwrap();
        assert!(spans.iter().any(|s| s.object_id == 4 && s.opcode == 4));
        assert!(
            !spans.iter().any(|s| s.object_id == 4 && (s.opcode == 5 || s.opcode == 6 || s.opcode == 7)),
            "v4 client must never receive frame(5), axis_source(6), or axis_stop(7)"
        );

        let _ = sd_tx.send(true);
        let _ = sess_handle.await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
