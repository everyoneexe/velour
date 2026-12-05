use std::path::PathBuf;

/// Returns `XDG_RUNTIME_DIR` if set, falling back to `/run/user/<uid>`.
pub fn runtime_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR")
        && !dir.is_empty()
    {
        return PathBuf::from(dir);
    }
    let uid = rustix::process::getuid().as_raw();
    PathBuf::from(format!("/run/user/{uid}"))
}

/// Returns the Wayland proxy socket name (e.g. `velour-0`).
pub fn proxy_socket_name() -> String {
    std::env::var("VELOUR_SOCKET").unwrap_or_else(|_| "velour-0".to_string())
}

/// Returns the full path to the Wayland proxy socket (`$XDG_RUNTIME_DIR/velour-0`).
pub fn proxy_socket_path() -> PathBuf {
    runtime_dir().join(proxy_socket_name())
}

/// Returns the full path to the control IPC socket (`$XDG_RUNTIME_DIR/velour-ctl.sock`).
pub fn control_socket_path() -> PathBuf {
    runtime_dir().join("velour-ctl.sock")
}

/// Returns the configuration file path (`$XDG_CONFIG_HOME/velour/config.json` or `~/.config/velour/config.json`).
pub fn config_file_path() -> PathBuf {
    if let Ok(cfg) = std::env::var("XDG_CONFIG_HOME")
        && !cfg.is_empty()
    {
        return PathBuf::from(cfg).join("velour").join("config.json");
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home)
            .join(".config")
            .join("velour")
            .join("config.json");
    }
    PathBuf::from("/tmp/velour-config.json")
}
