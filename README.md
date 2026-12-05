# velour

**velour** is a customizable Wayland smoothness, scroll physics, and focus-aware thread QoS engine for Linux compositors.

> **Tested on `niri` only:** `velour` has currently **only been tested on `niri`**.
> - **`Hyprland` & `Sway` (untested):** Both `velour proxy` (display Hz auto-detection) and `velour qos` focus backends are implemented, **but untested on live hardware**.
> - **KDE Plasma & GNOME (untested):** `velour proxy` (with `kscreen-doctor -j` / `org.gnome.Mutter.DisplayConfig` refresh-rate auto-detection and `wayland-0`/`wayland-1` upstream socket discovery) should work on any Wayland compositor; `velour qos` focus tracking is not yet implemented for KWin/Mutter and will idle cleanly without error.
>
> Test reports and contributions are welcome!

---

## Technical Overview

`velour` operates without modifying application source code by sitting at the boundary between Wayland clients, the compositor, and the Linux scheduler:

### 1. Zero-Copy Wayland Wire Proxy (`velour-proxy`)
- **Zero-copy buffer & fd pass-through:** Uses `rustix::net::{recvmsg, sendmsg}` wrapped in `tokio::io::unix::AsyncFd` to forward `SCM_RIGHTS` file descriptors (`dmabuf`, `wl_shm` pools, `keymap` fds) directly between clients and the compositor without `mmap`-ing or copying pixel buffers.
- **Generic wire-level forwarding:** Parses 8-byte Wayland message headers (`object_id`, `size`, `opcode`) and forwards all unrecognized/extension protocols verbatim, ensuring compatibility with newer Wayland protocols (`linux-dmabuf-v1`, `fractional-scale-v1`, etc.).
- **Minimal object tracking:** Tracks `wl_display@1::get_registry`, `wl_display@1::delete_id` (for safe ID recycling), `wl_registry::bind`, `wl_seat::get_pointer/get_keyboard`, and `xdg_toplevel::set_app_id`.
- **Zero-delay input & instant cancel:** `wl_pointer.motion`, `wl_pointer.button`, and `wl_keyboard.key` are never buffered. Any mouse button press, key press, pointer `leave`, or opposite-direction scroll immediately zeroes scroll inertia.
- **Paced wheel interpolation:** Intercepts discrete mouse wheel events (`axis_source == 0`), integrates them at the active display's refresh rate (`target_hz`, auto-detected from the compositor), emits `wl_pointer.axis_source(continuous)` + `wl_pointer.axis` + `wl_pointer.frame`, and terminates with `wl_pointer.axis_stop` when velocity settles. Touchpad events (`axis_source == finger`) pass through untouched.

### 2. Distance-Conserving Scroll Curves
All three curves (`exponential`, `spring`, `linear`) use analytical or clamped step integration so total scrolled distance per wheel notch remains consistent regardless of display refresh rate (`60Hz`–`240Hz+`):
- **`exponential`:** $v(t) = v_0 e^{-kt}$ with exact interval integration $\Delta x = (v - v_{\text{next}}) / k$.
- **`spring`:** Critically damped harmonic response ($\omega = k$, $\zeta = 1$) toward target displacement.
- **`linear`:** Constant deceleration ($a = 25k$) with predictable mechanical stop.
- **Dynamic wheel acceleration:** Single slow wheel notches stay at `1.0x` for precision, while rapid consecutive notches build up smoothly up to `acceleration`-scaled boost (capped at `4.0x`).

### 3. Focus-Aware Thread QoS (`velour-qos`)
- **Compositor-agnostic `FocusBackend` trait:** Currently implemented for `niri` (`niri msg -j event-stream`), tracking `WindowsChanged`, `WindowOpenedOrChanged`, `WindowClosed`, and `WindowFocusChanged`.
- **`/proc` thread & child discovery:** Scans `/proc/<pid>/task/*` and direct `children` (covering multi-process Electron/Chromium GPU and `viz` processes) for main threads and `comm` names matching `ui_thread_patterns` (`render`, `wayland`, `viz`, `compositor`, `ui`, `gtk`, `qt`).
- **Non-intrusive priority restore:** Records each thread's original `nice` value before boosting (`focused_nice`, e.g. `-5` within `RLIMIT_NICE`) and restores the exact original `nice` on unfocus, `SIGINT`, or `SIGTERM`—avoiding conflicts with `ananicy-cpp` and `scx_lavd`.

### 4. Non-Destructive Toolkit Hooks (`velour hooks`, `velour-run`)
- Installs a standalone `velour-gtk.css` and injects only a single `@import ... /* velour-hook */` line into `gtk-3.0/gtk.css` and `gtk-4.0/gtk.css` (preserving existing user themes; cleanly removable via `velour hooks uninstall`).
- Provides Wayland + GPU rasterization flags for Electron/Chromium (`electron-flags.conf` / `chromium-flags.conf`) and Qt environment defaults (`velour-qt-env.sh`).

---

## Architecture

```text
  GTK / Qt / Electron Apps
             |  WAYLAND_DISPLAY=velour-0 (via `velour-run`)
             v
  [ velour proxy ]  -- zero-copy fd pass-through (dmabuf / wl_shm)
                    -- 0-delay keyboard / motion / click pass-through
                    -- auto-detected Hz wheel interpolation (exponential / spring / linear)
                    -- automatic app_id bypass & per-app overrides
             |  WAYLAND_DISPLAY=wayland-0 / wayland-1
             v
  [ Wayland Compositor (tested: niri) ]
             ^
             |  event-stream
  [ velour qos ]    -- focus-aware /proc/<pid>/task/* thread prioritization
```

---

## Installation

### Requirements

- Linux with a Wayland compositor (`niri` tested)
- Rust toolchain (`cargo` >= 1.88, Rust 2024 edition)
- `systemd --user` (optional, for background services)
- Sufficient `RLIMIT_NICE` (check `ulimit -e`; `>= 25` allows `focused_nice = -5` without root)

### Quick Install (User Local)

```bash
chmod +x scripts/install.sh scripts/uninstall.sh
./scripts/install.sh
```

Enable and start the `systemd --user` services:

```bash
systemctl --user enable --now velour-qos.service velour-proxy.service
```

Optionally install non-destructive GTK3/GTK4 and Electron/Chromium hooks:

```bash
velour hooks install
```

Launch any application through the proxy:

```bash
velour-run nautilus
# or manually:
WAYLAND_DISPLAY=velour-0 qt6ct
```

### Uninstall

```bash
./scripts/uninstall.sh
```

This stops/disables the user services, removes `~/.local/bin/velour` and `velour-run`, and runs `velour hooks uninstall` while preserving `~/.config/velour/config.json`.

---

## CLI Reference (`velour`)

```bash
velour status                              # Live or offline status, display Hz, active clients
velour ping                                # Exit 0 if proxy is alive, non-zero otherwise
velour profile <smooth|snappy|gaming|off>  # Switch preset (persists to config.json & updates live)
velour tune --curve spring --step-size 1.5 --friction 16.0
velour tune --accel-decay-ms 180 --accel-gain 2.5 --accel-max 4.0
velour tune --touchpad-sensitivity 1.3 --touchpad-momentum true
velour tune --fullscreen-bypass true
velour tune --target-hz 144                # Override refresh rate (0 = auto-detect)
velour bypass add <app_id>                 # Exempt an app (supports prefix*, e.g. steam_app_*)
velour bypass remove <app_id>
velour bypass list
velour override add code --curve spring --step-size 1.6
velour override remove code
velour override list
velour hooks <status|install|uninstall>
velour probe                               # Inspect compositor, display mode, and timer jitter
velour top                                 # Live monitor: connected clients, commits/s, scroll velocity
velour daemon                              # Run both proxy and qos in foreground
```

---

## Configuration (`~/.config/velour/config.json`)

`velour` automatically generates `~/.config/velour/config.json` on first run. Every option is customizable:

```json
{
  "profile": "smooth",
  "scroll": {
    "curve": "spring",
    "step_size": 1.2,
    "friction": 20.0,
    "acceleration": 1.05,
    "stop_threshold": 0.5,
    "accel_decay_ms": 180.0,
    "accel_gain": 2.5,
    "accel_max": 4.0
  },
  "touchpad": {
    "enabled": false,
    "sensitivity": 1.0,
    "momentum": false,
    "friction": 8.5,
    "stop_threshold": 0.5
  },
  "qos": {
    "enabled": true,
    "focused_nice": -5,
    "unfocused_nice": 0,
    "ui_thread_patterns": ["render", "wayland", "viz", "compositor", "ui", "gtk", "qt"]
  },
  "bypass": {
    "fullscreen_auto_bypass": true,
    "app_ids": ["steam_app_*", "cs2", "gamescope", "xwayland-satellite"]
  },
  "app_overrides": {
    "code": {
      "curve": "spring",
      "step_size": 2.8,
      "friction": 16.0
    },
    "org.gnome.Nautilus": {
      "profile": "snappy"
    }
  }
}
```

- **Supported curves:** `exponential` (smooth decay), `spring` (critically damped), `linear` (constant deceleration).
- **Automatic bypass:** Games (`steam_app_*`, `cs2`, `gamescope`, `xwayland-satellite`) and `gaming` / `off` profiles pass through all Wayland events untouched.
- **Zero-overhead idle:** `velour proxy` only runs its frame-pacing timer while scroll inertia is active (`0` timer wakeups at idle).

---

## Scope & Limitations

- **Proxy restart disconnects proxied apps:** Wayland clients cannot reconnect to a restarted display socket. Stopping or restarting `velour proxy` (e.g. `systemctl --user restart velour-proxy.service`, `Restart=on-failure`, or running `uninstall.sh`) will terminate any apps currently running on `velour-0`.
- **Compositor support (tested on `niri` only):** `velour` has only been tested on `niri`. `Hyprland` and `Sway` `FocusBackend` + display-probing implementations are included in the codebase, **but are untested**.
- **Opt-in per app (`WAYLAND_DISPLAY=velour-0`):** `velour proxy` only intercepts applications launched with `velour-run` (or `WAYLAND_DISPLAY=velour-0`). Apps launched directly on `wayland-1` still receive `velour qos` thread prioritization, but not scroll pacing.
- **Flatpak support:** `velour hooks install` automatically grants `--filesystem=xdg-run/velour-0` to user Flatpaks when `flatpak` is installed (`velour hooks uninstall` removes it). Snap sandboxes remain unsupported.
- **Touchpad pass-through:** `wl_pointer` touchpad events (`axis_source == finger`) are passed through untouched to preserve native 1:1 tracking.
- **No internal toolkit animation / rubber-banding injection:** `velour` standardizes Wayland scroll pacing, thread QoS, and optional GTK CSS/Electron flags; it cannot rewrite internal app layout engines or add overscroll bounce effects.
- **One `app_id` per Wayland connection:** `velour-proxy` tracks the latest `xdg_toplevel::set_app_id` per client socket connection; a process opening multiple windows with different `app_id`s over one socket uses the most recent one.
- **Thread `nice` limits:** Negative `focused_nice` values (default `-5`) require sufficient `RLIMIT_NICE` (available by default on CachyOS/modern desktop setups) or appropriate user limits; otherwise `velour qos` logs a warning and skips raising priority.

---

## Performance & Latency

- **Idle overhead:** `velour proxy` only runs its pacing timer when scroll inertia is active (`0` timer wakeups at idle). `velour qos` is event-driven via `niri msg -j event-stream` (no `/proc` polling).
- **Measured wire overhead (1,000x sequential `wl_display.sync` burst, `--release`, `niri` 144.420 Hz):**
  - Direct (`wayland-1`): `avg = 18.3 µs`, `p50 = 16.2 µs`, `p99 = 60.9 µs`
  - Proxied (`velour-0`): `avg = 30.9 µs`, `p50 = 25.6 µs`, `p99 = 84.9 µs`
  - Net proxy overhead: **`~9.4 µs` (`p50`)**

---

## Debugging & Diagnostics

```bash
# Check compositor, active display Hz, sockets, and OS timer jitter
velour probe

# Run proxy or QoS with verbose debug logging
RUST_LOG=velour_proxy=debug velour proxy
RUST_LOG=velour_qos=debug velour qos

# Filter Wayland frame/pointer wire events for an app
WAYLAND_DEBUG=1 velour-run nautilus 2>&1 | ./scripts/wl-debug-filter.sh
```

---

## License

[GPL-3.0-or-later](LICENSE)
