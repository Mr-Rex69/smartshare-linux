#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
TARGET_DIR="$ROOT_DIR/target/release"

if [[ ! -x "$TARGET_DIR/smartshared" || ! -x "$TARGET_DIR/smartshare-cli" ]]; then
  echo "Building release daemon & CLI (jobs=2 for low-RAM systems)..."
  CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}" cargo build \
    --manifest-path "$ROOT_DIR/Cargo.toml" --release
fi

mkdir -p "$HOME/.local/bin" "$HOME/.config/systemd/user" "$HOME/.local/share/applications"
install -m 755 "$TARGET_DIR/smartshared" "$HOME/.local/bin/smartshared"
install -m 755 "$TARGET_DIR/smartshare-cli" "$HOME/.local/bin/smartshare-cli"
install -m 755 "$ROOT_DIR/packaging/smartshare-gtk" "$HOME/.local/bin/smartshare-gtk"
install -m 755 "$ROOT_DIR/packaging/smartshare-adb-shim" "$HOME/.local/bin/smartshare-adb-shim"
install -m 644 "$ROOT_DIR/packaging/smartshared.service" "$HOME/.config/systemd/user/smartshared.service"
install -m 644 "$ROOT_DIR/packaging/org.smartshare.Desktop.desktop" "$HOME/.local/share/applications/org.smartshare.Desktop.desktop"

command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$HOME/.local/share/applications" || true

systemctl --user daemon-reload
systemctl --user enable --now smartshared.service
echo "Installed and started smartshared.service"
