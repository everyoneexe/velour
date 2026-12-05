use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompositorKind {
    Niri,
    Hyprland,
    Sway,
    Unknown,
}

impl CompositorKind {
    /// Detects the active Wayland compositor from standard environment variables.
    pub fn detect() -> Self {
        if std::env::var_os("NIRI_SOCKET").is_some() {
            Self::Niri
        } else if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
            Self::Hyprland
        } else if std::env::var_os("SWAYSOCK").is_some() {
            Self::Sway
        } else {
            Self::Unknown
        }
    }
}

impl std::fmt::Display for CompositorKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Niri => write!(f, "niri"),
            Self::Hyprland => write!(f, "hyprland"),
            Self::Sway => write!(f, "sway"),
            Self::Unknown => write!(f, "unknown"),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DisplayMode {
    pub output_name: String,
    pub width: u64,
    pub height: u64,
    pub refresh_hz: f64,
    pub vrr_enabled: bool,
}

/// Queries the active compositor for the primary/focused output refresh rate.
/// Falls back to `60.0` Hz if no compositor output can be queried.
pub fn detect_active_display() -> Option<DisplayMode> {
    match CompositorKind::detect() {
        CompositorKind::Niri => detect_niri_display(),
        CompositorKind::Hyprland => detect_hyprland_display(),
        CompositorKind::Sway => detect_sway_display(),
        CompositorKind::Unknown => detect_niri_display()
            .or_else(detect_hyprland_display)
            .or_else(detect_sway_display),
    }
}

pub fn detect_active_refresh_hz() -> f64 {
    detect_active_display()
        .map(|d| d.refresh_hz)
        .filter(|hz| *hz > 1.0)
        .unwrap_or(60.0)
}

fn detect_niri_display() -> Option<DisplayMode> {
    let focused_name = Command::new("niri")
        .args(["msg", "-j", "focused-output"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| serde_json::from_slice::<serde_json::Value>(&o.stdout).ok())
        .and_then(|v| v.get("name").and_then(|n| n.as_str()).map(str::to_string));

    let output = Command::new("niri")
        .args(["msg", "-j", "outputs"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let val: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    let map = val.as_object()?;

    let mut chosen = None;
    for (name, info) in map {
        if let Some(current_idx) = info.get("current_mode").and_then(|v| v.as_u64())
            && let Some(mode) = info
                .get("modes")
                .and_then(|m| m.as_array())
                .and_then(|arr| arr.get(current_idx as usize))
        {
            let width = mode.get("width").and_then(|v| v.as_u64()).unwrap_or(0);
            let height = mode.get("height").and_then(|v| v.as_u64()).unwrap_or(0);
            let mhz = mode
                .get("refresh_rate")
                .and_then(|v| v.as_u64())
                .unwrap_or(60_000);
            let vrr_enabled = info
                .get("vrr_enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let dm = DisplayMode {
                output_name: name.clone(),
                width,
                height,
                refresh_hz: mhz as f64 / 1000.0,
                vrr_enabled,
            };
            if focused_name.as_deref() == Some(name.as_str()) {
                return Some(dm);
            }
            if chosen.is_none() {
                chosen = Some(dm);
            }
        }
    }
    chosen
}

fn detect_hyprland_display() -> Option<DisplayMode> {
    let output = Command::new("hyprctl")
        .args(["monitors", "-j"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let arr: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    let list = arr.as_array()?;
    let mon = list
        .iter()
        .find(|m| m.get("focused").and_then(|v| v.as_bool()) == Some(true))
        .or_else(|| list.first())?;
    Some(DisplayMode {
        output_name: mon
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string(),
        width: mon.get("width").and_then(|v| v.as_u64()).unwrap_or(0),
        height: mon.get("height").and_then(|v| v.as_u64()).unwrap_or(0),
        refresh_hz: mon
            .get("refreshRate")
            .and_then(|v| v.as_f64())
            .unwrap_or(60.0),
        vrr_enabled: mon.get("vrr").and_then(|v| v.as_bool()).unwrap_or(false),
    })
}

fn detect_sway_display() -> Option<DisplayMode> {
    let output = Command::new("swaymsg")
        .args(["-t", "get_outputs"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let arr: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    let list = arr.as_array()?;
    let out = list
        .iter()
        .find(|o| o.get("focused").and_then(|v| v.as_bool()) == Some(true))
        .or_else(|| list.first())?;
    let mode = out.get("current_mode")?;
    let mhz = mode.get("refresh").and_then(|v| v.as_u64()).unwrap_or(60_000);
    Some(DisplayMode {
        output_name: out
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string(),
        width: mode.get("width").and_then(|v| v.as_u64()).unwrap_or(0),
        height: mode.get("height").and_then(|v| v.as_u64()).unwrap_or(0),
        refresh_hz: mhz as f64 / 1000.0,
        vrr_enabled: out
            .get("adaptive_sync_status")
            .and_then(|v| v.as_str())
            .map(|s| s == "enabled")
            .unwrap_or(false),
    })
}
