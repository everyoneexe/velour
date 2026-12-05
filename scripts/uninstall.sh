#!/usr/bin/env bash
set -euo pipefail

BIN_DIR="${HOME}/.local/bin"
UNIT_DIR="${XDG_CONFIG_HOME:-${HOME}/.config}/systemd/user"

if command -v systemctl >/dev/null 2>&1; then
    if systemctl --user is-active --quiet velour-proxy.service 2>/dev/null; then
        echo "Warning: stopping velour-proxy.service will close any apps currently running on velour-0."
    fi
    systemctl --user disable --now velour-proxy.service velour-qos.service 2>/dev/null || true
    systemctl --user daemon-reload || true
fi

if [ -x "${BIN_DIR}/velour" ]; then
    "${BIN_DIR}/velour" hooks uninstall 2>/dev/null || true
fi

rm -f "${UNIT_DIR}/velour-proxy.service" "${UNIT_DIR}/velour-qos.service"
rm -f "${BIN_DIR}/velour" "${BIN_DIR}/velour-run"

echo "Uninstalled velour binaries and systemd --user services."
echo "User config (if any) was preserved at ${XDG_CONFIG_HOME:-${HOME}/.config}/velour/config.json"
