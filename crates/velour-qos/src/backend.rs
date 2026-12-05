use anyhow::{bail, Result};
use velour_common::CompositorKind;
use std::future::Future;
use std::pin::Pin;
use tokio::sync::{mpsc, watch};

/// Compositor-agnostic representation of the currently focused window.
#[derive(Debug, Clone, Eq)]
pub struct FocusTarget {
    pub window_id: u64,
    pub pid: u32,
    pub app_id: String,
    #[allow(dead_code)]
    pub title: String,
}

impl PartialEq for FocusTarget {
    fn eq(&self, other: &Self) -> bool {
        self.window_id == other.window_id && self.pid == other.pid && self.app_id == other.app_id
    }
}

/// Trait implemented by compositor-specific focus event backends (niri, Hyprland, Sway, ...).
pub trait FocusBackend: Send + Sync {
    fn name(&self) -> &'static str;

    /// Streams focus changes into `tx` until `shutdown` becomes `true` or an unrecoverable error occurs.
    fn run<'a>(
        &'a self,
        tx: mpsc::Sender<Option<FocusTarget>>,
        shutdown: watch::Receiver<bool>,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>;
}

/// Auto-detects or selects the requested compositor backend.
pub fn select_backend(override_kind: Option<CompositorKind>) -> Result<Box<dyn FocusBackend>> {
    let kind = override_kind.unwrap_or_else(CompositorKind::detect);
    match kind {
        CompositorKind::Niri => Ok(Box::new(crate::niri::NiriBackend)),
        CompositorKind::Hyprland => {
            bail!("detected Hyprland, but HyprlandFocusBackend is not yet implemented")
        }
        CompositorKind::Sway => {
            bail!("detected Sway, but SwayFocusBackend is not yet implemented")
        }
        CompositorKind::Unknown => {
            // Fallback probe for niri in case NIRI_SOCKET wasn't inherited
            if std::process::Command::new("niri")
                .args(["msg", "-j", "outputs"])
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
            {
                Ok(Box::new(crate::niri::NiriBackend))
            } else {
                bail!("could not detect a supported Wayland compositor (NIRI_SOCKET / HYPRLAND_INSTANCE_SIGNATURE / SWAYSOCK not set)")
            }
        }
    }
}
