use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompositorKind {
    Niri,
    Hyprland,
    Sway,
    Kde,
    Gnome,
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
        } else if let Ok(desktop) = std::env::var("XDG_CURRENT_DESKTOP") {
            let lower = desktop.to_ascii_lowercase();
            if lower.split(':').any(|part| part == "hyprland") || lower.contains("hyprland") {
                Self::Hyprland
            } else if lower.split(':').any(|part| part == "sway") || lower.contains("sway") {
                Self::Sway
            } else if lower.split(':').any(|part| part == "kde") || lower.contains("kde") {
                Self::Kde
            } else if lower.split(':').any(|part| part == "gnome") || lower.contains("gnome") {
                Self::Gnome
            } else if std::env::var_os("KDE_FULL_SESSION").is_some() {
                Self::Kde
            } else if std::env::var_os("GNOME_DESKTOP_SESSION_ID").is_some() {
                Self::Gnome
            } else {
                Self::Unknown
            }
        } else if std::env::var_os("KDE_FULL_SESSION").is_some() {
            Self::Kde
        } else if std::env::var_os("GNOME_DESKTOP_SESSION_ID").is_some() {
            Self::Gnome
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
            Self::Kde => write!(f, "kde"),
            Self::Gnome => write!(f, "gnome"),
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
        CompositorKind::Kde => detect_kde_display(),
        CompositorKind::Gnome => detect_gnome_display(),
        CompositorKind::Unknown => detect_niri_display()
            .or_else(detect_hyprland_display)
            .or_else(detect_sway_display)
            .or_else(detect_kde_display)
            .or_else(detect_gnome_display),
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
    parse_hyprland_monitors_json(&output.stdout)
}

fn parse_hyprland_monitors_json(raw: &[u8]) -> Option<DisplayMode> {
    let arr: serde_json::Value = serde_json::from_slice(raw).ok()?;
    let list = arr.as_array()?;
    let mon = list
        .iter()
        .filter(|m| !m.get("disabled").and_then(|v| v.as_bool()).unwrap_or(false))
        .find(|m| m.get("focused").and_then(|v| v.as_bool()) == Some(true))
        .or_else(|| {
            list.iter()
                .find(|m| !m.get("disabled").and_then(|v| v.as_bool()).unwrap_or(false))
        })
        .or_else(|| list.first())?;
    let refresh_hz = mon
        .get("refreshRate")
        .and_then(|v| v.as_f64())
        .filter(|hz| (20.0..=1000.0).contains(hz))
        .unwrap_or(60.0);
    Some(DisplayMode {
        output_name: mon
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string(),
        width: mon.get("width").and_then(|v| v.as_u64()).unwrap_or(0),
        height: mon.get("height").and_then(|v| v.as_u64()).unwrap_or(0),
        refresh_hz,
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

fn detect_kde_display() -> Option<DisplayMode> {
    let output = Command::new("kscreen-doctor").arg("-j").output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = std::str::from_utf8(&output.stdout).ok()?;
    parse_kscreen_doctor_json(text)
}

fn parse_kscreen_doctor_json(raw: &str) -> Option<DisplayMode> {
    let root: serde_json::Value = serde_json::from_str(raw).ok()?;
    let outputs = root.get("outputs")?.as_array()?;
    let mut best: Option<DisplayMode> = None;

    for out in outputs {
        let enabled = out.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
        let connected = out.get("connected").and_then(|v| v.as_bool()).unwrap_or(true);
        if !enabled || !connected {
            continue;
        }
        let current_mode_id = out.get("currentModeId").and_then(|v| {
            v.as_str()
                .map(|s| s.to_string())
                .or_else(|| v.as_u64().map(|n| n.to_string()))
        });
        let Some(current_id) = current_mode_id else {
            continue;
        };
        let Some(modes) = out.get("modes").and_then(|v| v.as_array()) else {
            continue;
        };
        let Some(mode) = modes.iter().find(|m| {
            m.get("id").is_some_and(|id| {
                id.as_str().is_some_and(|s| s == current_id)
                    || id.as_u64().is_some_and(|n| n.to_string() == current_id)
            })
        }) else {
            continue;
        };
        let Some(refresh_hz) = mode.get("refreshRate").and_then(|v| v.as_f64()) else {
            continue;
        };
        if !(20.0..=1000.0).contains(&refresh_hz) {
            continue;
        }
        let size = mode.get("size");
        let width = size
            .and_then(|s| s.get("width"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let height = size
            .and_then(|s| s.get("height"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let vrr_enabled = out
            .get("vrrPolicy")
            .and_then(|v| v.as_u64())
            .map(|p| p > 0)
            .unwrap_or(false);
        let dm = DisplayMode {
            output_name: out
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_string(),
            width,
            height,
            refresh_hz,
            vrr_enabled,
        };
        if best.as_ref().is_none_or(|b| dm.refresh_hz > b.refresh_hz) {
            best = Some(dm);
        }
    }
    best
}

fn detect_gnome_display() -> Option<DisplayMode> {
    let output = Command::new("gdbus")
        .args([
            "call",
            "--session",
            "--dest",
            "org.gnome.Mutter.DisplayConfig",
            "--object-path",
            "/org/gnome/Mutter/DisplayConfig",
            "--method",
            "org.gnome.Mutter.DisplayConfig.GetCurrentState",
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = std::str::from_utf8(&output.stdout).ok()?;
    parse_gnome_mutter_display_config(text)
}

fn parse_gnome_mutter_display_config(raw: &str) -> Option<DisplayMode> {
    let mut best: Option<DisplayMode> = None;
    let marker = "'is-current': <true>";
    let mut search_from = 0usize;

    while let Some(rel_idx) = raw[search_from..].find(marker) {
        let marker_idx = search_from + rel_idx;
        search_from = marker_idx + marker.len();

        // Walk backward to the start of this mode tuple `('...', width, height, refresh, ...)`
        let prefix = &raw[..marker_idx];
        let Some(tuple_start) = prefix.rfind("('") else {
            continue;
        };
        let slice = &raw[tuple_start..marker_idx];
        // Format: ('2560x1440@165.00', 2560, 1440, 165.0005, ...)
        let after_quote = &slice[2..];
        let Some(end_id_quote) = after_quote.find('\'') else {
            continue;
        };
        let rest = &after_quote[end_id_quote + 1..];
        let mut parts = rest.split(',').map(str::trim).filter(|s| !s.is_empty());
        let width: u64 = match parts.next().and_then(|s| s.parse().ok()) {
            Some(v) => v,
            None => continue,
        };
        let height: u64 = match parts.next().and_then(|s| s.parse().ok()) {
            Some(v) => v,
            None => continue,
        };
        let refresh_hz: f64 = match parts.next().and_then(|s| s.parse().ok()) {
            Some(v) if (20.0..=1000.0).contains(&v) => v,
            _ => continue,
        };

        let dm = DisplayMode {
            output_name: "mutter".to_string(),
            width,
            height,
            refresh_hz,
            vrr_enabled: false,
        };
        if best.as_ref().is_none_or(|b| dm.refresh_hz > b.refresh_hz) {
            best = Some(dm);
        }
    }

    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_kscreen_doctor_json_current_mode() {
        let sample = r#"{
            "outputs": [
                {
                    "name": "HDMI-A-1",
                    "enabled": false,
                    "connected": false,
                    "currentModeId": "1",
                    "modes": [{"id": "1", "refreshRate": 60.0, "size": {"width": 1920, "height": 1080}}]
                },
                {
                    "name": "DP-1",
                    "enabled": true,
                    "connected": true,
                    "currentModeId": "42",
                    "vrrPolicy": 2,
                    "modes": [
                        {"id": "41", "refreshRate": 60.0, "size": {"width": 2560, "height": 1440}},
                        {"id": "42", "refreshRate": 165.002, "size": {"width": 2560, "height": 1440}}
                    ]
                }
            ]
        }"#;
        let dm = parse_kscreen_doctor_json(sample).expect("should parse kscreen-doctor JSON");
        assert_eq!(dm.output_name, "DP-1");
        assert_eq!(dm.width, 2560);
        assert_eq!(dm.height, 1440);
        assert!((dm.refresh_hz - 165.002).abs() < 1e-3);
        assert!(dm.vrr_enabled);
    }

    #[test]
    fn parses_gnome_mutter_display_config_current_mode() {
        let sample = "(uint32 1, [(('DP-1', 'DEL', 'DELL S2721DGF', '0x1234'), [('2560x1440@165.00', 2560, 1440, 165.00051879882812, 1.0, [1.0, 2.0], {'is-current': <true>, 'is-preferred': <true>}), ('2560x1440@60.00', 2560, 1440, 59.95, 1.0, [1.0], {'is-preferred': <false>})], {'primary': <true>})], [], {})";
        let dm =
            parse_gnome_mutter_display_config(sample).expect("should parse mutter GetCurrentState");
        assert_eq!(dm.width, 2560);
        assert_eq!(dm.height, 1440);
        assert!((dm.refresh_hz - 165.0005).abs() < 1e-3);
    }

    #[test]
    fn parses_hyprland_monitors_json() {
        let sample = br#"[
            {"name":"HDMI-A-1","width":1920,"height":1080,"refreshRate":60.0,"focused":false,"disabled":true,"vrr":false},
            {"name":"DP-1","width":2560,"height":1440,"refreshRate":143.998,"focused":true,"disabled":false,"vrr":true}
        ]"#;
        let dm = parse_hyprland_monitors_json(sample).expect("should parse hyprctl monitors");
        assert_eq!(dm.output_name, "DP-1");
        assert_eq!(dm.width, 2560);
        assert_eq!(dm.height, 1440);
        assert!((dm.refresh_hz - 143.998).abs() < 1e-3);
        assert!(dm.vrr_enabled);
    }
}
