# smartshare-linux

Linux daemon, D-Bus service (`org.smartshare.Daemon1`), CLI, and GTK4/Libadwaita UI for **SmartShare** (built with first-class `niri`/Wayland support first).

Consumes `../smartshare-core` via local path dependency during development.

## Low-RAM Host Tuning
- `.cargo/config.toml` sets `jobs = 2` so Cargo builds don't overwhelm ~6 GiB RAM laptops.
- Default build compiles **only** `smartshared` and `smartshare-cli` (skipping `gtk4-rs` compile overhead unless `--features gtk-ui` is passed).

## Binaries
- `smartshared` — background daemon (QUIC + mDNS + Wayland `wl-paste`/`wl-copy` clipboard sync + `notify-send` interactive notifications + session D-Bus API)
- `smartshare-cli` — CLI client with terminal QR pairing (`pair-qr --accept`), `status`, `devices`, `discover`, `send`, `clip`, `receive-dir`
- `smartshare-gtk` — optional GTK4/Libadwaita desktop app (`--features gtk-ui`)

## Quick Install (User Service)
```bash
./packaging/install-user.sh
smartshare-cli pair-qr --accept
```

## Pushing Cloud-Built Android APKs (Ultra-Light Setup)
To avoid building Android NDK/Gradle locally, download the APK from `smartshare-android` GitHub Actions and install only `adb`:
```bash
sudo pacman -S android-tools
adb install -r app-debug.apk
```
