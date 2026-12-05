use anyhow::{Context, Result};
use clap::Subcommand;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const VELOUR_GTK_CSS: &str = include_str!("../../../hooks/gtk/velour-gtk.css");
const VELOUR_ELECTRON_FLAGS: &str =
    include_str!("../../../hooks/electron/velour-electron-flags.conf");
const GTK_IMPORT_MARKER: &str = "/* velour-hook */";

#[derive(Debug, Subcommand)]
pub enum HooksAction {
    /// Show installation status of GTK, Electron, and Chromium hooks.
    Status,
    /// Non-destructively install GTK3/GTK4 CSS and Electron/Chromium Wayland flags.
    Install,
    /// Cleanly remove velour hooks from GTK and Electron/Chromium configs.
    Uninstall,
}

fn xdg_config_home() -> PathBuf {
    if let Ok(cfg) = std::env::var("XDG_CONFIG_HOME") {
        if !cfg.is_empty() {
            return PathBuf::from(cfg);
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    PathBuf::from(home).join(".config")
}

pub fn handle_hooks(action: HooksAction) -> Result<()> {
    let cfg_home = xdg_config_home();
    let velour_css_path = cfg_home.join("velour").join("velour-gtk.css");
    let gtk3_css = cfg_home.join("gtk-3.0").join("gtk.css");
    let gtk4_css = cfg_home.join("gtk-4.0").join("gtk.css");
    let electron_flags = cfg_home.join("electron-flags.conf");
    let chromium_flags = cfg_home.join("chromium-flags.conf");

    match action {
        HooksAction::Status => {
            println!("velour toolkit hooks status:");
            println!(
                "  velour-gtk.css      : {} (installed={})",
                velour_css_path.display(),
                velour_css_path.exists()
            );
            println!(
                "  GTK3 hook           : {}",
                has_marker(&gtk3_css, GTK_IMPORT_MARKER)
            );
            println!(
                "  GTK4 hook           : {}",
                has_marker(&gtk4_css, GTK_IMPORT_MARKER)
            );
            println!(
                "  electron-flags.conf : {}",
                has_marker(&electron_flags, "velour")
            );
            println!(
                "  chromium-flags.conf : {}",
                has_marker(&chromium_flags, "velour")
            );
            println!("  Flatpak socket      : {}", flatpak_status());
        }
        HooksAction::Install => {
            if let Some(parent) = velour_css_path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&velour_css_path, VELOUR_GTK_CSS)?;
            println!("Wrote {}", velour_css_path.display());

            let import_line = format!(
                "@import url(\"file://{}\"); {}",
                velour_css_path.display(),
                GTK_IMPORT_MARKER
            );
            install_gtk_import(&gtk3_css, &import_line)?;
            install_gtk_import(&gtk4_css, &import_line)?;
            install_flags_if_missing(&electron_flags, VELOUR_ELECTRON_FLAGS)?;
            install_flags_if_missing(&chromium_flags, VELOUR_ELECTRON_FLAGS)?;
            install_flatpak_override();
        }
        HooksAction::Uninstall => {
            remove_gtk_import(&gtk3_css)?;
            remove_gtk_import(&gtk4_css)?;
            if velour_css_path.exists() {
                fs::remove_file(&velour_css_path)?;
                println!("Removed {}", velour_css_path.display());
            }
            remove_flags_if_managed(&electron_flags)?;
            remove_flags_if_managed(&chromium_flags)?;
            remove_flatpak_override();
        }
    }

    Ok(())
}

fn has_marker(path: &Path, marker: &str) -> &'static str {
    match fs::read_to_string(path) {
        Ok(contents) if contents.contains(marker) => "installed",
        Ok(_) => "custom (not managed by velour)",
        Err(_) => "not installed",
    }
}

fn install_gtk_import(gtk_css: &Path, import_line: &str) -> Result<()> {
    if let Some(parent) = gtk_css.parent() {
        fs::create_dir_all(parent)?;
    }
    let existing = if gtk_css.exists() {
        fs::read_to_string(gtk_css)?
    } else {
        String::new()
    };

    if existing.contains(GTK_IMPORT_MARKER) {
        println!("GTK hook already present in {}", gtk_css.display());
        return Ok(());
    }

    let updated = if existing.is_empty() {
        format!("{import_line}\n")
    } else {
        format!("{import_line}\n{existing}")
    };
    fs::write(gtk_css, updated)
        .with_context(|| format!("failed to update {}", gtk_css.display()))?;
    println!("Added velour import to {}", gtk_css.display());
    Ok(())
}

fn remove_gtk_import(gtk_css: &Path) -> Result<()> {
    if !gtk_css.exists() {
        return Ok(());
    }
    let existing = fs::read_to_string(gtk_css)?;
    if !existing.contains(GTK_IMPORT_MARKER) {
        return Ok(());
    }
    let filtered: Vec<&str> = existing
        .lines()
        .filter(|line| !line.contains(GTK_IMPORT_MARKER))
        .collect();
    let mut out = filtered.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    fs::write(gtk_css, out)?;
    println!("Removed velour import from {}", gtk_css.display());
    Ok(())
}

fn install_flags_if_missing(path: &Path, contents: &str) -> Result<()> {
    if path.exists() {
        let cur = fs::read_to_string(path)?;
        if cur.contains("velour") {
            println!("Flags already installed at {}", path.display());
        } else {
            println!(
                "Skipped {} (existing user file preserved)",
                path.display()
            );
        }
        return Ok(());
    }
    fs::write(path, contents)?;
    println!("Installed {}", path.display());
    Ok(())
}

fn remove_flags_if_managed(path: &Path) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let cur = fs::read_to_string(path)?;
    if cur.trim() == VELOUR_ELECTRON_FLAGS.trim() {
        fs::remove_file(path)?;
        println!("Removed {}", path.display());
    } else if cur.contains("velour") {
        println!(
            "Preserved {} (contains custom user edits alongside velour flags)",
            path.display()
        );
    }
    Ok(())
}

fn flatpak_available() -> bool {
    Command::new("flatpak")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn flatpak_status() -> &'static str {
    if !flatpak_available() {
        return "flatpak not installed";
    }
    let out = Command::new("flatpak")
        .args(["override", "--user", "--show"])
        .output();
    match out {
        Ok(o) if o.status.success() => {
            let text = String::from_utf8_lossy(&o.stdout);
            if text.contains("xdg-run/velour-0") {
                "enabled (xdg-run/velour-0)"
            } else {
                "not enabled"
            }
        }
        _ => "unknown",
    }
}

fn install_flatpak_override() {
    if !flatpak_available() {
        return;
    }
    match Command::new("flatpak")
        .args(["override", "--user", "--filesystem=xdg-run/velour-0"])
        .output()
    {
        Ok(o) if o.status.success() => {
            println!("Enabled Flatpak socket access (xdg-run/velour-0)");
        }
        Ok(o) => {
            println!(
                "Warning: failed to set Flatpak override ({})",
                String::from_utf8_lossy(&o.stderr).trim()
            );
        }
        Err(err) => println!("Warning: failed to run flatpak override: {err}"),
    }
}

fn remove_flatpak_override() {
    if !flatpak_available() {
        return;
    }
    if flatpak_status().starts_with("enabled") {
        let _ = Command::new("flatpak")
            .args(["override", "--user", "--nofilesystem=xdg-run/velour-0"])
            .output();
        println!("Removed Flatpak xdg-run/velour-0 socket override");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gtk_import_install_and_remove_preserves_existing_css() {
        let dir = std::env::temp_dir().join(format!("velour-hooks-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let gtk_css = dir.join("gtk.css");
        fs::create_dir_all(&dir).unwrap();
        fs::write(&gtk_css, "window { background: #111; }\n").unwrap();

        let import_line = format!("@import url(\"file:///tmp/q.css\"); {GTK_IMPORT_MARKER}");
        install_gtk_import(&gtk_css, &import_line).unwrap();
        let after_install = fs::read_to_string(&gtk_css).unwrap();
        assert!(after_install.contains(GTK_IMPORT_MARKER));
        assert!(after_install.contains("window { background: #111; }"));

        remove_gtk_import(&gtk_css).unwrap();
        let after_remove = fs::read_to_string(&gtk_css).unwrap();
        assert!(!after_remove.contains(GTK_IMPORT_MARKER));
        assert_eq!(after_remove, "window { background: #111; }\n");

        let _ = fs::remove_dir_all(&dir);
    }
}
