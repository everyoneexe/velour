use crate::config::{AppOverride, ProfilePreset, ScrollCurve, ScrollPhysics};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum ControlRequest {
    Status,
    SetProfile {
        profile: ProfilePreset,
    },
    Tune {
        #[serde(default)]
        curve: Option<ScrollCurve>,
        friction: Option<f64>,
        acceleration: Option<f64>,
        step_size: Option<f64>,
        #[serde(default)]
        target_hz: Option<f64>,
        #[serde(default)]
        accel_decay_ms: Option<f64>,
        #[serde(default)]
        accel_gain: Option<f64>,
        #[serde(default)]
        accel_max: Option<f64>,
        #[serde(default)]
        touchpad_enabled: Option<bool>,
        #[serde(default)]
        touchpad_sensitivity: Option<f64>,
        #[serde(default)]
        touchpad_momentum: Option<bool>,
        #[serde(default)]
        touchpad_friction: Option<f64>,
        #[serde(default)]
        fullscreen_auto_bypass: Option<bool>,
    },
    BypassAdd {
        app_id: String,
    },
    BypassRemove {
        app_id: String,
    },
    BypassList,
    OverrideSet {
        app_id: String,
        #[serde(rename = "override")]
        rule: AppOverride,
    },
    OverrideRemove {
        app_id: String,
    },
    OverrideList,
    ResolveAppPid {
        app_id: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientSnapshot {
    pub client_id: u64,
    pub app_id: Option<String>,
    pub pid: Option<u32>,
    pub keyboard_focused: bool,
    pub bypassed: bool,
    pub fullscreen: bool,
    pub commits_per_sec: f64,
    pub scroll_velocity: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusSnapshot {
    pub profile: ProfilePreset,
    pub active_proxy_clients: usize,
    pub focused_app_id: Option<String>,
    pub focused_pid: Option<u32>,
    pub target_hz: f64,
    pub scroll: ScrollPhysics,
    pub bypass_list: Vec<String>,
    #[serde(default)]
    pub clients: Vec<ClientSnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ControlResponse {
    Ok { message: String },
    Status(StatusSnapshot),
    BypassList { app_ids: Vec<String> },
    OverrideList { overrides: BTreeMap<String, AppOverride> },
    ResolvedPid { pid: Option<u32> },
    Error { message: String },
}
