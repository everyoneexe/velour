use anyhow::Result;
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
pub fn select_backend(
    override_kind: Option<CompositorKind>,
) -> Result<Option<Box<dyn FocusBackend>>> {
    let kind = override_kind.unwrap_or_else(CompositorKind::detect);
    match kind {
        CompositorKind::Niri => Ok(Some(Box::new(crate::niri::NiriBackend))),
        CompositorKind::Hyprland => Ok(Some(Box::new(crate::hyprland::HyprlandBackend))),
        CompositorKind::Sway => Ok(Some(Box::new(crate::sway::SwayBackend))),
        CompositorKind::Kde | CompositorKind::Gnome => Ok(None),
        CompositorKind::Unknown => {
            // Fallback probe for niri in case NIRI_SOCKET wasn't inherited
            if std::process::Command::new("niri")
                .args(["msg", "-j", "outputs"])
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
            {
                Ok(Some(Box::new(crate::niri::NiriBackend)))
            } else {
                Ok(None)
            }
        }
    }
}
