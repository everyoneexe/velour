pub mod config;
pub mod display;
pub mod ipc;
pub mod paths;

pub use config::{
    AppOverride, BypassConfig, ProfilePreset, QosConfig, ScrollCurve, ScrollPhysics,
    TouchpadConfig, VelourConfig,
};
pub use display::{detect_active_display, detect_active_refresh_hz, CompositorKind, DisplayMode};
pub use ipc::{ClientSnapshot, ControlRequest, ControlResponse, StatusSnapshot};
