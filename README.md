# smartshare-linux

Linux daemon, D-Bus service (`org.smartshare.Daemon1`), CLI, and GTK4/Libadwaita UI for **SmartShare** (built with first-class `niri`/Wayland support first).

Consumes `../smartshare-core` via local path dependency during development.

## Binaries
- `smartshared` — background daemon (QUIC + mDNS + Wayland `wl-paste`/`wl-copy` clipboard sync + `notify-send` interactive notifications + session D-Bus API)
- `smartshare-cli` — CLI client with terminal QR pairing (`pair-qr --accept`), `status`, `devices`, `discover`, `send`, `clip`, `receive-dir`
- `smartshare-gtk` — GTK4/Libadwaita desktop app (build with `--features gtk-ui`)

## Quick Build & Run
```bash
cargo build --release --features gtk-ui
./target/release/smartshared
```

In another terminal:
```bash
./target/release/smartshare-cli pair-qr --accept
./target/release/smartshare-cli status
./target/release/smartshare-cli send <device-id> ~/path/to/file-or-folder
```

## Systemd User Service
Copy binaries to `~/.local/bin/`, copy `packaging/smartshared.service` to `~/.config/systemd/user/`, and run:
```bash
systemctl --user daemon-reload
systemctl --user enable --now smartshared.service
```

## Waybar / niri Hook Example
`smartshare-cli status` prints compact JSON suitable for custom Waybar/Quickshell/layer-shell modules.
