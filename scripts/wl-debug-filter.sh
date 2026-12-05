#!/usr/bin/env bash
# Filter WAYLAND_DEBUG=1 output to inspect frame pacing and pointer/scroll events.
# Usage: WAYLAND_DEBUG=1 nautilus 2>&1 | ./scripts/wl-debug-filter.sh

set -euo pipefail

grep --line-buffered -E "wl_surface[@#][0-9]+\.(frame|commit)|wl_callback[@#][0-9]+\.done|wl_pointer[@#][0-9]+\.(axis|axis_discrete|axis_value120|axis_source|axis_stop|frame|motion|button)"
