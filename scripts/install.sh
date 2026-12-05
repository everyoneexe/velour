#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN_DIR="${HOME}/.local/bin"
UNIT_DIR="${XDG_CONFIG_HOME:-${HOME}/.config}/systemd/user"

echo "[1/4] Building velour (release)..."
cargo build --release --manifest-path "${ROOT_DIR}/Cargo.toml"

echo "[2/4] Installing binaries to ${BIN_DIR}..."
mkdir -p "${BIN_DIR}"
install -Dm755 "${ROOT_DIR}/target/release/velour" "${BIN_DIR}/velour"
install -Dm755 "${ROOT_DIR}/hooks/velour-run" "${BIN_DIR}/velour-run"

echo "[3/4] Installing systemd --user units to ${UNIT_DIR}..."
mkdir -p "${UNIT_DIR}"
install -Dm644 "${ROOT_DIR}/systemd/velour-proxy.service" "${UNIT_DIR}/velour-proxy.service"
install -Dm644 "${ROOT_DIR}/systemd/velour-qos.service" "${UNIT_DIR}/velour-qos.service"

echo "[4/4] Reloading systemd --user daemon..."
if command -v systemctl >/dev/null 2>&1; then
    systemctl --user daemon-reload || true
fi

echo ""
echo "Installed velour successfully!"
echo "Next steps:"
echo "  1. Ensure ${BIN_DIR} is in your PATH."
echo "  2. Enable & start services:"
echo "       systemctl --user enable --now velour-qos.service velour-proxy.service"
echo "  3. (Optional) Install toolkit hooks:"
echo "       velour hooks install"
echo "  4. Launch an app through the proxy:"
echo "       velour-run nautilus"
