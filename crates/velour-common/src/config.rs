use crate::paths;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProfilePreset {
    #[default]
    Smooth,
    Snappy,
    Gaming,
    Off,
}

impl std::fmt::Display for ProfilePreset {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Smooth => write!(f, "smooth"),
            Self::Snappy => write!(f, "snappy"),
            Self::Gaming => write!(f, "gaming"),
            Self::Off => write!(f, "off"),
        }
    }
}

impl std::str::FromStr for ProfilePreset {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "smooth" => Ok(Self::Smooth),
            "snappy" => Ok(Self::Snappy),
            "gaming" => Ok(Self::Gaming),
            "off" => Ok(Self::Off),
            other => Err(format!(
                "unknown profile '{other}' (expected: smooth, snappy, gaming, off)"
            )),
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScrollCurve {
    #[default]
    Exponential,
    Spring,
    Linear,
}

impl std::fmt::Display for ScrollCurve {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Exponential => write!(f, "exponential"),
            Self::Spring => write!(f, "spring"),
            Self::Linear => write!(f, "linear"),
        }
    }
}

impl std::str::FromStr for ScrollCurve {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "exponential" | "exp" => Ok(Self::Exponential),
            "spring" => Ok(Self::Spring),
            "linear" => Ok(Self::Linear),
            other => Err(format!(
                "unknown curve '{other}' (expected: exponential, spring, linear)"
            )),
        }
    }
}

fn default_accel_decay_ms() -> f64 {
    180.0
}
fn default_accel_gain() -> f64 {
    2.5
}
fn default_accel_max() -> f64 {
    4.0
}
fn default_true() -> bool {
    true
}
fn default_one() -> f64 {
    1.0
}
fn default_tp_friction() -> f64 {
    8.5
}
fn default_tp_stop() -> f64 {
    0.5
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ScrollPhysics {
    /// Scroll decay curve shape.
    pub curve: ScrollCurve,
    /// Optional manual refresh rate override in Hz. When `None`, auto-detected from active display.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_hz: Option<f64>,
    /// Step multiplier for discrete wheel ticks.
    pub step_size: f64,
    /// Decay / damping factor per second (higher = stops faster).
    pub friction: f64,
    /// Base acceleration factor for rapid consecutive wheel ticks.
    pub acceleration: f64,
    /// Minimum velocity threshold (px/s) below which inertia snaps to zero.
    pub stop_threshold: f64,
    /// Decay time constant (ms) for consecutive wheel combo acceleration.
    #[serde(default = "default_accel_decay_ms")]
    pub accel_decay_ms: f64,
    /// Multiplier applied to `(acceleration - 1.0) * (combo - 1.0)`.
    #[serde(default = "default_accel_gain")]
    pub accel_gain: f64,
    /// Maximum dynamic wheel acceleration multiplier cap.
    #[serde(default = "default_accel_max")]
    pub accel_max: f64,
}

impl ScrollPhysics {
    pub fn for_preset(preset: ProfilePreset) -> Self {
        match preset {
            ProfilePreset::Smooth => Self {
                curve: ScrollCurve::Spring,
                target_hz: None,
                step_size: 1.2,
                friction: 20.0,
                acceleration: 1.05,
                stop_threshold: 0.5,
                accel_decay_ms: default_accel_decay_ms(),
                accel_gain: default_accel_gain(),
                accel_max: default_accel_max(),
            },
            ProfilePreset::Snappy => Self {
                curve: ScrollCurve::Spring,
                target_hz: None,
                step_size: 1.5,
                friction: 16.0,
                acceleration: 1.15,
                stop_threshold: 1.0,
                accel_decay_ms: 150.0,
                accel_gain: 2.0,
                accel_max: 3.5,
            },
            ProfilePreset::Gaming | ProfilePreset::Off => Self {
                curve: ScrollCurve::Linear,
                target_hz: None,
                step_size: 1.0,
                friction: 1000.0,
                acceleration: 1.0,
                stop_threshold: 1000.0,
                accel_decay_ms: default_accel_decay_ms(),
                accel_gain: 1.0,
                accel_max: 1.0,
            },
        }
    }

    /// Returns the manual `target_hz` override if set, or the auto-detected display rate.
    pub fn effective_hz(&self) -> f64 {
        self.target_hz
            .filter(|hz| *hz > 1.0)
            .unwrap_or_else(crate::display::detect_active_refresh_hz)
    }
}

impl Default for ScrollPhysics {
    fn default() -> Self {
        Self::for_preset(ProfilePreset::Smooth)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TouchpadConfig {
    /// Enable touchpad sensitivity scaling / momentum layer.
    pub enabled: bool,
    /// Scale factor applied to touchpad finger deltas (`1.0` = native 1:1).
    #[serde(default = "default_one")]
    pub sensitivity: f64,
    /// Emit smooth inertia tail when fingers lift (`wl_pointer.axis_stop`).
    pub momentum: bool,
    /// Exponential decay factor per second for touchpad momentum.
    #[serde(default = "default_tp_friction")]
    pub friction: f64,
    /// Minimum velocity threshold (px/s) for touchpad momentum.
    #[serde(default = "default_tp_stop")]
    pub stop_threshold: f64,
}

impl Default for TouchpadConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            sensitivity: 1.0,
            momentum: false,
            friction: 8.5,
            stop_threshold: 0.5,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AppOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<ProfilePreset>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub curve: Option<ScrollCurve>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_size: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub friction: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceleration: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub touchpad_sensitivity: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub touchpad_momentum: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct QosConfig {
    pub enabled: bool,
    /// Nice value applied to focused UI/render threads (-20..19; negative requires privileges or RLIMIT_NICE).
    pub focused_nice: i32,
    /// Default nice value restored when a window loses focus.
    pub unfocused_nice: i32,
    /// Thread `comm` substrings considered UI/render critical.
    pub ui_thread_patterns: Vec<String>,
}

impl Default for QosConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            focused_nice: -5,
            unfocused_nice: 0,
            ui_thread_patterns: vec![
                "render".into(),
                "wayland".into(),
                "viz".into(),
                "compositor".into(),
                "ui".into(),
                "gtk".into(),
                "qt".into(),
            ],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BypassConfig {
    /// Automatically bypass fullscreen `xdg_toplevel` windows for zero-latency games/video.
    #[serde(default = "default_true")]
    pub fullscreen_auto_bypass: bool,
    /// App IDs or glob-like prefix patterns (`steam_app_*`) that bypass scroll/QoS intervention.
    pub app_ids: Vec<String>,
}

impl Default for BypassConfig {
    fn default() -> Self {
        Self {
            fullscreen_auto_bypass: true,
            app_ids: vec![
                "steam_app_*".into(),
                "cs2".into(),
                "gamescope".into(),
                "xwayland-satellite".into(),
            ],
        }
    }
}

impl BypassConfig {
    pub fn matches(&self, app_id: &str) -> bool {
        let candidate = app_id.trim();
        self.app_ids
            .iter()
            .any(|pattern| matches_pattern(pattern, candidate))
    }

    pub fn add(&mut self, app_id: String) -> bool {
        if !self.app_ids.iter().any(|p| p.eq_ignore_ascii_case(&app_id)) {
            self.app_ids.push(app_id);
            true
        } else {
            false
        }
    }

    pub fn remove(&mut self, app_id: &str) -> bool {
        let before = self.app_ids.len();
        self.app_ids.retain(|p| !p.eq_ignore_ascii_case(app_id));
        self.app_ids.len() != before
    }
}

fn matches_pattern(pattern: &str, candidate: &str) -> bool {
    if let Some(prefix) = pattern.strip_suffix('*') {
        candidate.len() >= prefix.len()
            && candidate
                .get(..prefix.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    } else {
        candidate.eq_ignore_ascii_case(pattern)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct VelourConfig {
    pub profile: ProfilePreset,
    pub scroll: ScrollPhysics,
    pub touchpad: TouchpadConfig,
    pub qos: QosConfig,
    pub bypass: BypassConfig,
    /// Optional per-application scroll/touchpad overrides keyed by `app_id` or `prefix*`.
    #[serde(default)]
    pub app_overrides: BTreeMap<String, AppOverride>,
}

impl Default for VelourConfig {
    fn default() -> Self {
        Self {
            profile: ProfilePreset::Smooth,
            scroll: ScrollPhysics::default(),
            touchpad: TouchpadConfig::default(),
            qos: QosConfig::default(),
            bypass: BypassConfig::default(),
            app_overrides: BTreeMap::new(),
        }
    }
}

impl VelourConfig {
    /// Loads configuration from `paths::config_file_path()`, creating the default file if missing.
    pub fn load_or_create_default() -> Result<Self> {
        let path = paths::config_file_path();
        Self::load_or_create_at(&path)
    }

    pub fn load_or_create_at(path: &Path) -> Result<Self> {
        if path.exists() {
            let raw = fs::read_to_string(path)
                .with_context(|| format!("failed to read config at {}", path.display()))?;
            let mut cfg: Self = serde_json::from_str(&raw)
                .with_context(|| format!("failed to parse config JSON at {}", path.display()))?;
            cfg.sanitize();
            Ok(cfg)
        } else {
            let mut cfg = Self::default();
            cfg.save_to(path)?;
            Ok(cfg)
        }
    }

    pub fn sanitize(&mut self) {
        let clamp_finite = |v: f64, lo: f64, hi: f64, fallback: f64| -> f64 {
            if v.is_finite() {
                v.clamp(lo, hi)
            } else {
                fallback
            }
        };
        self.scroll.step_size = clamp_finite(self.scroll.step_size, 0.05, 50.0, 1.3);
        self.scroll.friction = clamp_finite(self.scroll.friction, 0.5, 1000.0, 8.5);
        self.scroll.acceleration = clamp_finite(self.scroll.acceleration, 0.1, 20.0, 1.1);
        self.scroll.stop_threshold = clamp_finite(self.scroll.stop_threshold, 0.01, 1000.0, 0.5);
        self.scroll.accel_decay_ms = clamp_finite(self.scroll.accel_decay_ms, 20.0, 2000.0, 180.0);
        self.scroll.accel_gain = clamp_finite(self.scroll.accel_gain, 0.0, 20.0, 2.5);
        self.scroll.accel_max = clamp_finite(self.scroll.accel_max, 1.0, 10.0, 4.0);
        if let Some(hz) = self.scroll.target_hz {
            self.scroll.target_hz = if !hz.is_finite() || hz <= 0.0 {
                None
            } else {
                Some(hz.clamp(10.0, 1000.0))
            };
        }

        self.touchpad.sensitivity = clamp_finite(self.touchpad.sensitivity, 0.1, 10.0, 1.0);
        self.touchpad.friction = clamp_finite(self.touchpad.friction, 0.5, 1000.0, 8.5);
        self.touchpad.stop_threshold =
            clamp_finite(self.touchpad.stop_threshold, 0.01, 1000.0, 0.5);

        for ov in self.app_overrides.values_mut() {
            if let Some(s) = ov.step_size {
                ov.step_size = Some(clamp_finite(s, 0.05, 50.0, 1.3));
            }
            if let Some(f) = ov.friction {
                ov.friction = Some(clamp_finite(f, 0.5, 1000.0, 8.5));
            }
            if let Some(a) = ov.acceleration {
                ov.acceleration = Some(clamp_finite(a, 0.1, 20.0, 1.1));
            }
            if let Some(ts) = ov.touchpad_sensitivity {
                ov.touchpad_sensitivity = Some(clamp_finite(ts, 0.1, 10.0, 1.0));
            }
        }
    }

    pub fn save(&mut self) -> Result<()> {
        let path = paths::config_file_path();
        self.save_to(&path)
    }

    pub fn save_to(&mut self, path: &Path) -> Result<()> {
        self.sanitize();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create config dir {}", parent.display()))?;
        }
        let json = serde_json::to_string_pretty(self)?;
        let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
        fs::write(&tmp, format!("{json}\n"))
            .with_context(|| format!("failed to write temp config at {}", tmp.display()))?;
        fs::rename(&tmp, path)
            .with_context(|| format!("failed to rename config to {}", path.display()))?;
        Ok(())
    }

    /// Resolves effective `(ProfilePreset, ScrollPhysics, TouchpadConfig)` for a given `app_id`.
    pub fn effective_for(&self, app_id: Option<&str>) -> (ProfilePreset, ScrollPhysics, TouchpadConfig) {
        let Some(id) = app_id else {
            return (self.profile, self.scroll.clone(), self.touchpad.clone());
        };
        let Some((_, ov)) = self
            .app_overrides
            .iter()
            .filter(|(pat, _)| matches_pattern(pat, id))
            .max_by_key(|(pat, _)| {
                if pat.ends_with('*') {
                    (0u8, pat.len())
                } else {
                    (1u8, pat.len())
                }
            })
        else {
            return (self.profile, self.scroll.clone(), self.touchpad.clone());
        };

        let profile = ov.profile.unwrap_or(self.profile);
        let mut physics = if ov.profile.is_some() {
            let mut p = ScrollPhysics::for_preset(profile);
            p.target_hz = self.scroll.target_hz;
            p
        } else {
            self.scroll.clone()
        };

        if let Some(c) = ov.curve {
            physics.curve = c;
        }
        if let Some(s) = ov.step_size {
            physics.step_size = s;
        }
        if let Some(f) = ov.friction {
            physics.friction = f;
        }
        if let Some(a) = ov.acceleration {
            physics.acceleration = a;
        }

        let mut tp = self.touchpad.clone();
        if let Some(ts) = ov.touchpad_sensitivity {
            tp.enabled = true;
            tp.sensitivity = ts;
        }
        if let Some(tm) = ov.touchpad_momentum {
            tp.enabled = true;
            tp.momentum = tm;
        }

        (profile, physics, tp)
    }

    /// Convenience helper returning `(ProfilePreset, ScrollPhysics)` for a given `app_id`.
    pub fn effective_scroll_for(&self, app_id: Option<&str>) -> (ProfilePreset, ScrollPhysics) {
        let (p, s, _) = self.effective_for(app_id);
        (p, s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bypass_matches_exact_and_wildcard() {
        let bypass = BypassConfig::default();
        assert!(bypass.matches("steam_app_730"));
        assert!(bypass.matches("cs2"));
        assert!(bypass.matches("gamescope"));
        assert!(!bypass.matches("org.gnome.Nautilus"));
    }

    #[test]
    fn profile_roundtrip() {
        for preset in [
            ProfilePreset::Smooth,
            ProfilePreset::Snappy,
            ProfilePreset::Gaming,
            ProfilePreset::Off,
        ] {
            let parsed: ProfilePreset = preset.to_string().parse().unwrap();
            assert_eq!(parsed, preset);
        }
    }

    #[test]
    fn config_save_and_load_roundtrip() {
        let dir = std::env::temp_dir().join(format!("velour-test-{}", std::process::id()));
        let cfg_path = dir.join("config.json");
        let _ = fs::remove_dir_all(&dir);

        let mut cfg = VelourConfig::load_or_create_at(&cfg_path).unwrap();
        assert_eq!(cfg.profile, ProfilePreset::Smooth);
        cfg.profile = ProfilePreset::Snappy;
        cfg.scroll.curve = ScrollCurve::Spring;
        cfg.scroll.friction = 15.5;
        cfg.touchpad.enabled = true;
        cfg.touchpad.sensitivity = 1.4;
        cfg.touchpad.momentum = true;
        cfg.bypass.add("firefox".into());
        cfg.app_overrides.insert(
            "code".into(),
            AppOverride {
                step_size: Some(3.2),
                curve: Some(ScrollCurve::Linear),
                touchpad_sensitivity: Some(0.8),
                ..Default::default()
            },
        );
        cfg.save_to(&cfg_path).unwrap();

        let reloaded = VelourConfig::load_or_create_at(&cfg_path).unwrap();
        assert_eq!(reloaded.profile, ProfilePreset::Snappy);
        assert_eq!(reloaded.scroll.curve, ScrollCurve::Spring);
        assert!((reloaded.scroll.friction - 15.5).abs() < f64::EPSILON);
        assert!(reloaded.bypass.matches("firefox"));
        assert!(reloaded.touchpad.enabled);
        assert!((reloaded.touchpad.sensitivity - 1.4).abs() < f64::EPSILON);

        let (_, code_scroll, code_tp) = reloaded.effective_for(Some("code"));
        assert_eq!(code_scroll.curve, ScrollCurve::Linear);
        assert!((code_scroll.step_size - 3.2).abs() < f64::EPSILON);
        assert!((code_tp.sensitivity - 0.8).abs() < f64::EPSILON);

        let _ = fs::remove_dir_all(&dir);
    }
}
