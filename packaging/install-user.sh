#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
TARGET_DIR="$ROOT_DIR/target/release"

if [[ ! -x "$TARGET_DIR/smartshared" || ! -x "$TARGET_DIR/smartshare-cli" ]]; then
  echo "Building release daemon & CLI (jobs=2 for low-RAM systems)..."
  CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}" cargo build \
    --manifest-path "$ROOT_DIR/Cargo.toml" --release
fi

mkdir -p "$HOME/.local/bin" "$HOME/.config/systemd/user" "$HOME/.local/share/applications" \
  "$HOME/.local/share/nautilus/scripts" "$HOME/.local/lib/smartshare"
install -m 755 "$TARGET_DIR/smartshared" "$HOME/.local/bin/smartshared"
install -m 755 "$TARGET_DIR/smartshare-cli" "$HOME/.local/bin/smartshare-cli"
install -m 755 "$ROOT_DIR/packaging/smartshare-gtk" "$HOME/.local/bin/smartshare-gtk"
install -m 755 "$ROOT_DIR/packaging/smartshare-send-to-device" "$HOME/.local/bin/smartshare-send-to-device"
install -m 755 "$ROOT_DIR/packaging/smartshare-adb-shim" "$HOME/.local/bin/smartshare-adb-shim"
install -m 755 "$ROOT_DIR/packaging/nautilus-script-send-to-device" "$HOME/.local/share/nautilus/scripts/Send to Device"
install -m 644 "$ROOT_DIR/packaging/smartshared.service" "$HOME/.config/systemd/user/smartshared.service"
install -m 644 "$ROOT_DIR/packaging/org.smartshare.Desktop.desktop" "$HOME/.local/share/applications/org.smartshare.Desktop.desktop"

if command -v gcc >/dev/null 2>&1 && pkg-config --exists libnautilus-extension-4 2>/dev/null; then
  gcc -shared -fPIC -O2 -Wall -Wextra \
    "$ROOT_DIR/packaging/nautilus-ext/smartshare-nautilus.c" \
    $(pkg-config --cflags --libs libnautilus-extension-4) \
    -o "$HOME/.local/lib/smartshare/libnautilus-smartshare.so"
  if [[ -w /usr/lib/nautilus/extensions-4 ]]; then
    install -m 755 "$HOME/.local/lib/smartshare/libnautilus-smartshare.so" /usr/lib/nautilus/extensions-4/libnautilus-smartshare.so
  fi
fi

command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$HOME/.local/share/applications" || true

systemctl --user daemon-reload
systemctl --user enable --now smartshared.service
echo "Installed and started smartshared.service"
