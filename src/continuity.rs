use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use smartshare_core::{CallState, ClipboardPayload, MediaAction, SmartShareNode};
use tokio::process::{Child, Command};
use tracing::{debug, info, warn};

use crate::clipboard_wayland::apply_remote_clipboard;
use crate::dbus_api::ensure_app_icon_cached;
use crate::notify::NotificationBridge;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveCallSnapshot {
    pub device_id: String,
    pub device_name: String,
    pub state: CallState,
    pub caller_name: String,
    pub caller_number: String,
    pub timestamp_ms: i64,
}

/// Handles incoming URL Handoff from a paired phone (validates http/https scheme and auto-opens immediately).
pub fn handle_handoff_url(from_name: String, url: String, title: Option<String>) {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        warn!(url = %url, "Blocked Handoff URL with non-HTTP(S) scheme");
        return;
    }

    tokio::spawn(async move {
        match Command::new("xdg-open").arg(&url).spawn() {
            Ok(_) => {
                info!(url = %url, from = %from_name, "Auto-opened handoff URL in default browser");
                let heading = title
                    .as_deref()
                    .filter(|t| !t.trim().is_empty())
                    .map(|t| format!("Opened link: {t} ({from_name})"))
                    .unwrap_or_else(|| format!("Opened link from {from_name}"));
                crate::notify::notify_simple(&heading, &url);
            }
            Err(e) => {
                warn!(url = %url, "xdg-open failed: {e}");
                crate::notify::notify_simple(&format!("Failed to open link from {from_name}"), &url);
            }
        }
    });
}

/// Shows an incoming phone notification in-place (`replaces_id`) using the phone app's real
/// icon when available, and auto-copies 2FA OTPs.
#[allow(clippy::too_many_arguments)]
pub fn handle_notification(
    node: SmartShareNode,
    bridge: NotificationBridge,
    from_device_id: String,
    from_name: String,
    id: String,
    package_name: Option<String>,
    app_name: String,
    title: String,
    body: String,
    otp_code: Option<String>,
) {
    tokio::spawn(async move {
        let icon_path = if let Some(pkg) = package_name.as_deref() {
            ensure_app_icon_cached(&node, &from_device_id, pkg)
                .await
                .map(|p| format!("file://{}", p.to_string_lossy()))
        } else {
            None
        };
        let has_icon = icon_path.is_some();

        if let Some(code) = otp_code {
            let payload = ClipboardPayload::text(code.clone(), node.identity().device_id.clone());
            node.mark_local_clipboard_seen(&payload.sha256);
            apply_remote_clipboard(&payload).await;
            info!(code = %code, app = %app_name, "Auto-copied 2FA OTP to clipboard");
            let summary = if has_icon {
                format!("Copied OTP {code}")
            } else {
                format!("Copied OTP {code} ({app_name})")
            };
            bridge.notify_phone(
                from_device_id,
                id,
                app_name,
                icon_path,
                summary,
                format!("{title}: {body}"),
            );
            return;
        }

        let summary = if title.is_empty() {
            if has_icon {
                app_name.clone()
            } else {
                format!("{app_name} ({from_name})")
            }
        } else if has_icon {
            title
        } else {
            format!("[{app_name}] {title}")
        };
        bridge.notify_phone(from_device_id, id, app_name, icon_path, summary, body);
    });
}

/// Dispatches remote media/volume commands via `playerctl` and `wpctl`.
pub fn handle_media_control(action: MediaAction) {
    tokio::spawn(async move {
        let res = match action {
            MediaAction::PlayPause => Command::new("playerctl").arg("play-pause").status().await,
            MediaAction::Next => Command::new("playerctl").arg("next").status().await,
            MediaAction::Previous => Command::new("playerctl").arg("previous").status().await,
            MediaAction::Stop => Command::new("playerctl").arg("stop").status().await,
            MediaAction::VolumeUp => {
                Command::new("wpctl")
                    .args(["set-volume", "-l", "1.0", "@DEFAULT_AUDIO_SINK@", "5%+"])
                    .status()
                    .await
            }
            MediaAction::VolumeDown => {
                Command::new("wpctl")
                    .args(["set-volume", "@DEFAULT_AUDIO_SINK@", "5%-"])
                    .status()
                    .await
            }
            MediaAction::Mute => {
                Command::new("wpctl")
                    .args(["set-mute", "@DEFAULT_AUDIO_SINK@", "toggle"])
                    .status()
                    .await
            }
        };
        if let Err(e) = res {
            debug!("Media command error: {e}");
        }
    });
}

pub fn handle_ring(from_name: &str, active: bool) {
    if active {
        crate::notify::notify_simple(
            "Find My Linux",
            &format!("{from_name} is ringing this device!"),
        );
    }
}

fn norm_bt_name(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

async fn find_paired_bt_device(target_name: &str) -> Result<Option<(String, String)>, String> {
    let devices_out = Command::new("bluetoothctl")
        .args(["devices", "Paired"])
        .output()
        .await
        .map_err(|_| "bluetoothctl unavailable".to_string())?;
    let text = String::from_utf8_lossy(&devices_out.stdout);
    let target_norm = norm_bt_name(target_name);
    let mut entries: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        let rest = line.strip_prefix("Device ").unwrap_or("");
        let mut parts = rest.splitn(2, ' ');
        let Some(mac) = parts.next() else { continue };
        let name = parts.next().unwrap_or("").trim();
        let name_norm = norm_bt_name(name);
        if !target_norm.is_empty()
            && !name_norm.is_empty()
            && (name_norm.contains(&target_norm) || target_norm.contains(&name_norm))
        {
            return Ok(Some((mac.to_string(), name.to_string())));
        }
        entries.push((mac.to_string(), name.to_string()));
    }
    // Fallback for custom Bluetooth phone names (e.g., aliases that don't match Build.MODEL):
    // pick a paired phone advertising Handsfree Audio Gateway (0000111f), preferring connected.
    let mut fallback: Option<(String, String)> = None;
    for (mac, name) in entries {
        let Ok(out) = Command::new("bluetoothctl").args(["info", &mac]).output().await else {
            continue;
        };
        let info = String::from_utf8_lossy(&out.stdout);
        let is_phone = info.contains("Icon: phone");
        let is_hfp_ag = info.contains("Handsfree Audio Gateway") || info.contains("0000111f");
        if is_phone && is_hfp_ag {
            if info.contains("Connected: yes") {
                return Ok(Some((mac, name)));
            }
            if fallback.is_none() {
                fallback = Some((mac, name));
            }
        }
    }
    Ok(fallback)
}

/// Checks whether a paired Android device name/model is paired/connected over Bluetooth (for HFP call audio).
pub async fn bluetooth_call_audio_status(target_name: &str) -> serde_json::Value {
    let matched = match find_paired_bt_device(target_name).await {
        Ok(m) => m,
        Err(detail) => {
            return serde_json::json!({
                "available": false,
                "paired": false,
                "connected": false,
                "detail": detail
            });
        }
    };
    let Some((mac, matched_name)) = matched else {
        return serde_json::json!({
            "available": true,
            "paired": false,
            "connected": false,
            "detail": "Pair your phone in Bluetooth settings for two-way call audio (HFP)."
        });
    };
    let info_out = Command::new("bluetoothctl")
        .args(["info", &mac])
        .output()
        .await;
    let info_txt = info_out
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();
    let connected = info_txt.contains("Connected: yes");
    let has_hfp = info_txt.contains("Handsfree") || info_txt.contains("0000111f");
    serde_json::json!({
        "available": true,
        "paired": true,
        "connected": connected,
        "hfp": has_hfp,
        "device": matched_name,
        "mac": mac,
        "detail": if connected {
            "Bluetooth call audio connected"
        } else {
            "Paired via Bluetooth — connect phone for call audio (HFP)"
        }
    })
}

/// Attempts to connect an already-paired phone over Bluetooth (for HFP two-way call audio).
pub async fn connect_bluetooth_call_audio(target_name: &str) -> serde_json::Value {
    if let Ok(Some((mac, _))) = find_paired_bt_device(target_name).await {
        let _ = Command::new("bluetoothctl")
            .args(["connect", &mac])
            .output()
            .await;
    }
    bluetooth_call_audio_status(target_name).await
}

/// Bridges a paired phone's Bluetooth HFP SCO PipeWire nodes to the user's default
/// sink/source (e.g. Bluetooth earbuds or laptop speakers/mic) during active calls,
/// auto-connecting Bluetooth only while a call is ringing/active to avoid idle dual-BT cutoffs,
/// and resuming media players paused by the call once audio switches back.
#[derive(Clone, Default)]
pub struct CallAudioBridge {
    gen: Arc<AtomicU64>,
    in_call: Arc<AtomicBool>,
    route_to_laptop: Arc<AtomicBool>,
    config_path: Arc<Mutex<Option<PathBuf>>>,
    children: Arc<Mutex<Vec<Child>>>,
    bt_connected_by_us: Arc<Mutex<Option<String>>>,
    paused_players: Arc<Mutex<Vec<String>>>,
    saved_sink_vol: Arc<Mutex<Option<String>>>,
    saved_default_src: Arc<Mutex<Option<String>>>,
    saved_earbuds_profile: Arc<Mutex<Option<(String, String)>>>,
    bt_lock: Arc<tokio::sync::Mutex<()>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CallAudioConfig {
    #[serde(default)]
    route_to_laptop: bool,
}

#[derive(Debug, Clone)]
struct PhoneAudioNode {
    id: u64,
    name: String,
    media_class: String,
}

impl CallAudioBridge {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_config_dir(config_dir: &Path) -> Self {
        let path = config_dir.join("call_audio.json");
        let enabled = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<CallAudioConfig>(&s).ok())
            .map(|c| c.route_to_laptop)
            .unwrap_or(false);
        info!(route_to_laptop = enabled, path = %path.display(), "Loaded call audio routing preference");
        Self {
            route_to_laptop: Arc::new(AtomicBool::new(enabled)),
            config_path: Arc::new(Mutex::new(Some(path))),
            ..Self::default()
        }
    }

    pub fn route_to_laptop_enabled(&self) -> bool {
        self.route_to_laptop.load(Ordering::SeqCst)
    }

    pub fn set_route_to_laptop(&self, enabled: bool) {
        self.route_to_laptop.store(enabled, Ordering::SeqCst);
        let path = self.config_path.lock().unwrap().clone();
        if let Some(path) = path {
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Ok(json) = serde_json::to_string_pretty(&CallAudioConfig {
                route_to_laptop: enabled,
            }) {
                let tmp = path.with_extension("json.tmp");
                if std::fs::write(&tmp, json).is_ok() {
                    let _ = std::fs::rename(&tmp, &path);
                }
            }
        }
        info!(route_to_laptop = enabled, "Updated call audio routing preference");
    }

    fn stop_internal(&self, call_ended: bool) {
        if call_ended {
            self.in_call.store(false, Ordering::SeqCst);
        }
        let my_gen = self.gen.fetch_add(1, Ordering::SeqCst) + 1;
        self.kill_loopbacks();
        let mac_opt = self.bt_connected_by_us.lock().unwrap().take();
        let bridge = self.clone();
        tokio::spawn(async move {
            bridge.restore_call_sink_volume().await;
            if let Some(mac) = mac_opt {
                let _guard = bridge.bt_lock.lock().await;
                let still_wanted = bridge.in_call.load(Ordering::SeqCst)
                    && bridge.route_to_laptop.load(Ordering::SeqCst);
                if still_wanted || bridge.gen.load(Ordering::SeqCst) != my_gen {
                    let mut slot = bridge.bt_connected_by_us.lock().unwrap();
                    if slot.is_none() {
                        *slot = Some(mac);
                    }
                    return;
                }
                tokio::time::sleep(Duration::from_millis(400)).await;
                let still_wanted = bridge.in_call.load(Ordering::SeqCst)
                    && bridge.route_to_laptop.load(Ordering::SeqCst);
                if still_wanted || bridge.gen.load(Ordering::SeqCst) != my_gen {
                    let mut slot = bridge.bt_connected_by_us.lock().unwrap();
                    if slot.is_none() {
                        *slot = Some(mac);
                    }
                    return;
                }
                info!(mac = %mac, "Disconnecting auto-connected phone Bluetooth");
                let _ = Command::new("bluetoothctl")
                    .args(["disconnect", &mac])
                    .output()
                    .await;
            }
            bridge.restore_earbuds_profile().await;
            bridge.restore_default_source().await;
            if call_ended {
                // Wait briefly for WirePlumber to switch earbuds back to AAC before resuming.
                tokio::time::sleep(Duration::from_millis(700)).await;
                if !bridge.in_call.load(Ordering::SeqCst) {
                    bridge.resume_paused_players().await;
                }
            }
        });
    }

    pub fn stop_bt_routing_only(&self) {
        self.stop_internal(false);
    }

    fn kill_loopbacks(&self) {
        let mut procs = self.children.lock().unwrap();
        for mut child in procs.drain(..) {
            let _ = child.start_kill();
        }
    }

    async fn snapshot_playing_players(&self) {
        if !self.paused_players.lock().unwrap().is_empty() {
            return;
        }
        let Ok(out) = Command::new("playerctl").arg("-l").output().await else {
            return;
        };
        let list = String::from_utf8_lossy(&out.stdout);
        let mut playing = Vec::new();
        for player in list.lines().map(str::trim).filter(|s| !s.is_empty()) {
            let st = Command::new("playerctl")
                .args(["-p", player, "status"])
                .output()
                .await;
            if st
                .ok()
                .is_some_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "Playing")
            {
                playing.push(player.to_string());
            }
        }
        if !playing.is_empty() {
            info!(players = ?playing, "Pausing playing media for call (will resume after call)");
            for player in &playing {
                let _ = Command::new("playerctl")
                    .args(["-p", player, "pause"])
                    .status()
                    .await;
            }
            *self.paused_players.lock().unwrap() = playing;
        }
    }

    async fn resume_paused_players(&self) {
        let players: Vec<String> = self.paused_players.lock().unwrap().drain(..).collect();
        if players.is_empty() {
            return;
        }
        for player in players {
            let st = Command::new("playerctl")
                .args(["-p", &player, "status"])
                .output()
                .await;
            let is_paused = st
                .ok()
                .is_some_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "Paused");
            if is_paused {
                info!(player = %player, "Resuming media paused during call");
                let _ = Command::new("playerctl")
                    .args(["-p", &player, "play"])
                    .status()
                    .await;
            }
        }
    }

    async fn boost_call_sink_volume_if_low(&self) {
        let Ok(out) = Command::new("wpctl")
            .args(["get-volume", "@DEFAULT_AUDIO_SINK@"])
            .output()
            .await
        else {
            return;
        };
        let txt = String::from_utf8_lossy(&out.stdout);
        // Format: "Volume: 0.21" or "Volume: 0.21 [MUTED]"
        let Some(vol_str) = txt.split_whitespace().nth(1) else {
            return;
        };
        let Ok(vol) = vol_str.parse::<f32>() else {
            return;
        };
        if vol < 0.45 {
            {
                let mut slot = self.saved_sink_vol.lock().unwrap();
                if slot.is_none() {
                    *slot = Some(format!("{vol:.2}"));
                }
            }
            info!(prev = %vol_str, next = "0.75", "Boosting low call sink volume temporarily");
            let _ = Command::new("wpctl")
                .args(["set-volume", "@DEFAULT_AUDIO_SINK@", "0.75"])
                .status()
                .await;
        }
    }

    async fn prepare_pc_audio_for_call(&self) -> (Option<String>, Option<String>) {
        let (def_sink, def_src) = find_default_sink_and_source().await;
        // Switch away from any Bluetooth earbud mic so phone HFP eSCO + earbud SCO never collide
        // on combo adapters (RTL8822CE crashes with -90 errors on dual-SCO).
        let use_src = if def_src
            .as_deref()
            .is_some_and(|s| s.starts_with("bluez_input."))
        {
            if let Some(alsa_src) = find_local_alsa_source().await {
                if let Some(prev) = def_src.clone() {
                    let mut slot = self.saved_default_src.lock().unwrap();
                    if slot.is_none() {
                        *slot = Some(prev);
                    }
                }
                info!(
                    alsa_mic = %alsa_src,
                    "Switching call mic from Bluetooth headset mic to local ALSA mic (single-SCO)"
                );
                let _ = Command::new("pactl")
                    .args(["set-default-source", &alsa_src])
                    .status()
                    .await;
                Some(alsa_src)
            } else {
                def_src
            }
        } else {
            def_src
        };
        // Only downgrade Bluetooth earbuds to SBC if they are the CURRENT default output sink.
        // Leave speakers, wired/USB headphones, HDMI, and idle earbuds completely untouched.
        if let Some(sink) = def_sink.as_deref() {
            if sink.starts_with("bluez_output.") {
                self.switch_bt_earbuds_to_sbc_for_call(sink).await;
            }
        }
        let (cur_sink, _) = find_default_sink_and_source().await;
        (cur_sink.or(def_sink), use_src)
    }

    async fn switch_bt_earbuds_to_sbc_for_call(&self, target_sink: &str) {
        let Some((card_name, active_profile, has_sbc)) =
            find_bt_earbuds_card_info_for_sink(target_sink).await
        else {
            return;
        };
        if active_profile == "a2dp-sink-sbc" || !has_sbc {
            return;
        }
        let restore_to = if active_profile.starts_with("a2dp-sink") {
            active_profile.clone()
        } else {
            "a2dp-sink".to_string()
        };
        {
            let mut slot = self.saved_earbuds_profile.lock().unwrap();
            if slot.is_none() {
                *slot = Some((card_name.clone(), restore_to.clone()));
            }
        }
        info!(
            card = %card_name,
            prev = %active_profile,
            next = "a2dp-sink-sbc",
            restore_to = %restore_to,
            "Switching active Bluetooth earbuds output to lighter SBC profile during call"
        );
        let _ = Command::new("pactl")
            .args(["set-card-profile", &card_name, "a2dp-sink-sbc"])
            .status()
            .await;
        let sink_prefix = card_name.replace("bluez_card.", "bluez_output.");
        // Allow WirePlumber to tear down the previous codec sink and publish the SBC sink.
        tokio::time::sleep(Duration::from_millis(250)).await;
        for _ in 0..10 {
            if let (Some(sink), _) = find_default_sink_and_source().await {
                if sink.starts_with(&sink_prefix) {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    async fn restore_earbuds_profile(&self) {
        let prev = self.saved_earbuds_profile.lock().unwrap().take();
        if let Some((card_name, profile)) = prev {
            info!(card = %card_name, profile = %profile, "Restoring Bluetooth earbuds profile after call");
            let _ = Command::new("pactl")
                .args(["set-card-profile", &card_name, &profile])
                .status()
                .await;
            tokio::time::sleep(Duration::from_millis(350)).await;
        }
    }

    async fn restore_default_source(&self) {
        let prev = self.saved_default_src.lock().unwrap().take();
        if let Some(prev) = prev {
            info!(source = %prev, "Restoring default audio source after call");
            let _ = Command::new("pactl")
                .args(["set-default-source", &prev])
                .status()
                .await;
        }
    }

    async fn restore_call_sink_volume(&self) {
        let prev = self.saved_sink_vol.lock().unwrap().take();
        if let Some(prev) = prev {
            let _ = Command::new("wpctl")
                .args(["set-volume", "@DEFAULT_AUDIO_SINK@", &prev])
                .status()
                .await;
        }
    }

    pub fn stop(&self) {
        self.stop_internal(true);
    }

    pub fn stop_blocking_cleanup(&self) {
        self.in_call.store(false, Ordering::SeqCst);
        self.gen.fetch_add(1, Ordering::SeqCst);
        self.kill_loopbacks();
        if let Some((card_name, profile)) = self.saved_earbuds_profile.lock().unwrap().take() {
            let _ = std::process::Command::new("pactl")
                .args(["set-card-profile", &card_name, &profile])
                .output();
        }
        if let Some(prev_src) = self.saved_default_src.lock().unwrap().take() {
            let _ = std::process::Command::new("pactl")
                .args(["set-default-source", &prev_src])
                .output();
        }
        if let Some(prev) = self.saved_sink_vol.lock().unwrap().take() {
            let _ = std::process::Command::new("wpctl")
                .args(["set-volume", "@DEFAULT_AUDIO_SINK@", &prev])
                .output();
        }
        if let Some(mac) = self.bt_connected_by_us.lock().unwrap().take() {
            let _ = std::process::Command::new("bluetoothctl")
                .args(["disconnect", &mac])
                .output();
        }
    }

    async fn ensure_bt_connected(&self, target_name: &str) -> Option<(String, String)> {
        let _guard = self.bt_lock.lock().await;
        if !self.in_call.load(Ordering::SeqCst) || !self.route_to_laptop.load(Ordering::SeqCst) {
            return None;
        }
        let Ok(Some((mac, bt_name))) = find_paired_bt_device(target_name).await else {
            debug!(device = %target_name, "No paired Bluetooth phone found for call audio bridge");
            return None;
        };
        let info_out = Command::new("bluetoothctl")
            .args(["info", &mac])
            .output()
            .await;
        let already_connected = info_out
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).contains("Connected: yes"))
            .unwrap_or(false);
        if !already_connected {
            info!(bt_device = %bt_name, mac = %mac, "Auto-connecting phone Bluetooth for call audio");
            *self.bt_connected_by_us.lock().unwrap() = Some(mac.clone());
            let res = tokio::time::timeout(
                Duration::from_secs(15),
                Command::new("bluetoothctl")
                    .args(["connect", &mac])
                    .output(),
            )
            .await;
            let mut ok = res
                .ok()
                .and_then(|r| r.ok())
                .is_some_and(|o| o.status.success());
            if !ok {
                // BlueZ sometimes finishes connecting shortly after bluetoothctl times out or errors.
                let recheck = Command::new("bluetoothctl")
                    .args(["info", &mac])
                    .output()
                    .await;
                ok = recheck
                    .ok()
                    .map(|o| String::from_utf8_lossy(&o.stdout).contains("Connected: yes"))
                    .unwrap_or(false);
                if ok {
                    info!(bt_device = %bt_name, mac = %mac, "Phone Bluetooth completed connecting despite bluetoothctl error/timeout");
                }
            }
            if !ok {
                warn!(bt_device = %bt_name, mac = %mac, "Auto-connect phone Bluetooth failed");
                let mut slot = self.bt_connected_by_us.lock().unwrap();
                if slot.as_deref() == Some(mac.as_str()) {
                    *slot = None;
                }
                return None;
            }
            if !self.in_call.load(Ordering::SeqCst) || !self.route_to_laptop.load(Ordering::SeqCst) {
                info!(mac = %mac, "Call ended or routing disabled during auto-connect; disconnecting phone Bluetooth");
                let _ = Command::new("bluetoothctl")
                    .args(["disconnect", &mac])
                    .output()
                    .await;
                let mut slot = self.bt_connected_by_us.lock().unwrap();
                if slot.as_deref() == Some(mac.as_str()) {
                    *slot = None;
                }
                return None;
            }
        }
        Some((mac, bt_name))
    }

    /// Pre-connects phone Bluetooth when a call begins ringing (only when laptop routing is enabled).
    pub fn prepare_for_ringing(&self, target_name: String) {
        self.in_call.store(true, Ordering::SeqCst);
        self.gen.fetch_add(1, Ordering::SeqCst);
        self.kill_loopbacks();
        let bridge = self.clone();
        tokio::spawn(async move {
            bridge.snapshot_playing_players().await;
            if !bridge.route_to_laptop.load(Ordering::SeqCst) {
                info!("Laptop call audio routing is off; keeping call audio on phone");
                return;
            }
            let _ = bridge.prepare_pc_audio_for_call().await;
            let _ = bridge.ensure_bt_connected(&target_name).await;
        });
    }

    pub fn start_for_device(&self, target_name: String) {
        self.in_call.store(true, Ordering::SeqCst);
        let my_gen = self.gen.fetch_add(1, Ordering::SeqCst) + 1;
        self.kill_loopbacks();
        let bridge = self.clone();
        tokio::spawn(async move {
            bridge.snapshot_playing_players().await;
            if !bridge.route_to_laptop.load(Ordering::SeqCst) {
                info!("Laptop call audio routing is off; keeping call audio on phone");
                return;
            }
            let (_init_sink, preferred_src) = bridge.prepare_pc_audio_for_call().await;
            let Some((mac, bt_name)) = bridge.ensure_bt_connected(&target_name).await else {
                return;
            };
            let mac_under = mac.replace(':', "_");
            let mut found_rx: Option<PhoneAudioNode> = None;
            let mut found_tx: Option<PhoneAudioNode> = None;
            let mut last_bluez_nodes: Vec<String> = Vec::new();

            for _ in 0..32 {
                if bridge.gen.load(Ordering::SeqCst) != my_gen {
                    return;
                }
                let (rx, tx, all_bt) = find_phone_pw_nodes(&mac, &mac_under).await;
                last_bluez_nodes = all_bt;
                if rx.is_some() || tx.is_some() {
                    found_rx = rx;
                    found_tx = tx;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }

            if bridge.gen.load(Ordering::SeqCst) != my_gen {
                return;
            }

            if found_rx.is_none() && found_tx.is_none() {
                warn!(
                    bt_device = %bt_name,
                    mac = %mac,
                    bluez_nodes = ?last_bluez_nodes,
                    "No PipeWire HFP SCO nodes appeared for active call"
                );
                return;
            }

            // Ensure phone call stream nodes themselves are unmuted and at full unity gain.
            for n in [found_rx.as_ref(), found_tx.as_ref()].into_iter().flatten() {
                let id_s = n.id.to_string();
                let _ = Command::new("wpctl")
                    .args(["set-mute", &id_s, "0"])
                    .status()
                    .await;
                let _ = Command::new("wpctl")
                    .args(["set-volume", &id_s, "1.0"])
                    .status()
                    .await;
            }

            let is_stream_mode = found_rx
                .as_ref()
                .is_some_and(|n| n.media_class == "Stream/Output/Audio")
                || found_tx
                    .as_ref()
                    .is_some_and(|n| n.media_class == "Stream/Input/Audio");

            if is_stream_mode {
                // Route strictly to the current default PC output (speakers, wired/USB, or active
                // BT earbuds downgraded to SBC) and current non-BT PC mic (falling back from BT
                // earbud mic to local ALSA mic to avoid dual-SCO crashes). Never jump volume.
                let (cur_sink, cur_src) = find_default_sink_and_source().await;
                if let Some(sink) = cur_sink.as_deref() {
                    if sink.starts_with("bluez_output.") {
                        bridge.switch_bt_earbuds_to_sbc_for_call(sink).await;
                    }
                }
                let (def_sink, latest_src) = find_default_sink_and_source().await;
                let def_sink = def_sink.or(cur_sink);
                let use_src = match latest_src.as_deref() {
                    Some(s) if !s.starts_with("bluez_input.") => latest_src,
                    _ => preferred_src.or(cur_src),
                };
                if let (Some(rx), Some(sink)) = (found_rx.as_ref(), def_sink.as_deref()) {
                    unlink_other_targets_from(&rx.name, sink).await;
                }
                if let (Some(tx), Some(src)) = (found_tx.as_ref(), use_src.as_deref()) {
                    unlink_other_sources_from(&tx.name, src).await;
                } else if let Some(tx) = found_tx.as_ref() {
                    unlink_bt_inputs_from(&tx.name).await;
                }
                let out_ports = list_pw_ports("-o").await;
                let in_ports = list_pw_ports("-i").await;
                let rx_ports: Vec<String> = found_rx
                    .as_ref()
                    .map(|rx| {
                        out_ports
                            .iter()
                            .filter(|p| p.starts_with(&format!("{}:", rx.name)))
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default();
                let tx_ports: Vec<String> = found_tx
                    .as_ref()
                    .map(|tx| {
                        in_ports
                            .iter()
                            .filter(|p| p.starts_with(&format!("{}:", tx.name)))
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default();
                let sink_ports: Vec<String> = def_sink
                    .as_ref()
                    .map(|sink| {
                        in_ports
                            .iter()
                            .filter(|p| p.starts_with(&format!("{sink}:playback_")))
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default();
                let src_ports: Vec<String> = use_src
                    .as_ref()
                    .map(|src| {
                        out_ports
                            .iter()
                            .filter(|p| p.starts_with(&format!("{src}:capture_")))
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default();

                let mut link_results = Vec::new();
                for (out_p, in_p) in match_audio_port_pairs(&rx_ports, &sink_ports, "output_", "playback_") {
                    link_results.push(try_pw_link(&out_p, &in_p).await);
                }
                if rx_ports.is_empty() || sink_ports.is_empty() {
                    warn!(rx_ports = ?rx_ports, sink_ports = ?sink_ports, "Missing PipeWire ports for phone RX -> sink link");
                }
                for (out_p, in_p) in match_audio_port_pairs(&src_ports, &tx_ports, "capture_", "input_") {
                    link_results.push(try_pw_link(&out_p, &in_p).await);
                }
                if tx_ports.is_empty() || src_ports.is_empty() {
                    warn!(tx_ports = ?tx_ports, src_ports = ?src_ports, "Missing PipeWire ports for mic -> phone TX link");
                }
                let node_states = describe_pw_nodes(&[
                    found_rx.as_ref().map(|n| n.id).unwrap_or(0),
                    found_tx.as_ref().map(|n| n.id).unwrap_or(0),
                ])
                .await;
                info!(
                    bt_device = %bt_name,
                    phone_rx = ?found_rx.as_ref().map(|n| &n.name),
                    phone_tx = ?found_tx.as_ref().map(|n| &n.name),
                    default_sink = ?def_sink,
                    call_mic = ?use_src,
                    link_results = ?link_results,
                    node_states = ?node_states,
                    "Linked PipeWire HFP AG call streams (single-SCO SBC mode)"
                );
                return;
            }

            bridge.boost_call_sink_volume_if_low().await;
            let mut spawned = Vec::new();
            if let Some(ref rx) = found_rx {
                match Command::new("pw-loopback")
                    .args([
                        "-n",
                        "smartshare-call-rx",
                        "-l",
                        "30",
                        "-c",
                        "1",
                        "-m",
                        "[ MONO ]",
                        "-C",
                        &rx.name,
                    ])
                    .kill_on_drop(true)
                    .spawn()
                {
                    Ok(child) => spawned.push(child),
                    Err(e) => warn!("Failed spawning pw-loopback RX: {e}"),
                }
            }
            if let Some(ref tx) = found_tx {
                match Command::new("pw-loopback")
                    .args([
                        "-n",
                        "smartshare-call-tx",
                        "-l",
                        "30",
                        "-c",
                        "1",
                        "-m",
                        "[ MONO ]",
                        "-P",
                        &tx.name,
                    ])
                    .kill_on_drop(true)
                    .spawn()
                {
                    Ok(child) => spawned.push(child),
                    Err(e) => warn!("Failed spawning pw-loopback TX: {e}"),
                }
            }
            if bridge.gen.load(Ordering::SeqCst) != my_gen {
                for mut c in spawned {
                    let _ = c.start_kill();
                }
                return;
            }
            info!(
                bt_device = %bt_name,
                phone_src = ?found_rx.as_ref().map(|n| &n.name),
                phone_sink = ?found_tx.as_ref().map(|n| &n.name),
                "Bridged Bluetooth HFP call audio to default PipeWire sink/source"
            );
            bridge.children.lock().unwrap().extend(spawned);
        });
    }
}

async fn find_local_alsa_source() -> Option<String> {
    let out = Command::new("pactl")
        .args(["list", "short", "sources"])
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        let name = line.split_whitespace().nth(1)?;
        if name.starts_with("alsa_input.") && !name.ends_with(".monitor") {
            return Some(name.to_string());
        }
    }
    None
}

async fn find_bt_earbuds_card_info_for_sink(target_sink: &str) -> Option<(String, String, bool)> {
    let expected_card = target_sink
        .strip_prefix("bluez_output.")
        .and_then(|rest| rest.split('.').next())
        .map(|mac| format!("bluez_card.{mac}"))?;
    let out = Command::new("pw-dump").output().await.ok()?;
    let items = serde_json::from_slice::<Vec<serde_json::Value>>(&out.stdout).ok()?;
    for obj in items {
        if obj.get("type").and_then(|v| v.as_str()) != Some("PipeWire:Interface:Device") {
            continue;
        }
        let Some(props) = obj.pointer("/info/props") else {
            continue;
        };
        if props.get("device.api").and_then(|v| v.as_str()) != Some("bluez5") {
            continue;
        }
        if props.get("device.form-factor").and_then(|v| v.as_str()) == Some("phone") {
            continue;
        }
        let Some(card_name) = props.get("device.name").and_then(|v| v.as_str()) else {
            continue;
        };
        if card_name != expected_card {
            continue;
        }
        let active_profile = obj
            .pointer("/info/params/Profile")
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.first())
            .and_then(|p| p.get("name"))
            .and_then(|n| n.as_str())
            .unwrap_or("")
            .to_string();
        let has_sbc = obj
            .pointer("/info/params/EnumProfile")
            .and_then(|v| v.as_array())
            .is_some_and(|arr| {
                arr.iter().any(|p| {
                    p.get("name").and_then(|n| n.as_str()) == Some("a2dp-sink-sbc")
                })
            });
        return Some((card_name.to_string(), active_profile, has_sbc));
    }
    None
}

fn port_channel<'a>(port: &'a str, prefix: &str) -> &'a str {
    port.rsplit_once(':')
        .map(|(_, ch)| ch.strip_prefix(prefix).unwrap_or(ch))
        .unwrap_or("")
}

fn match_audio_port_pairs(
    out_ports: &[String],
    in_ports: &[String],
    out_prefix: &str,
    in_prefix: &str,
) -> Vec<(String, String)> {
    if out_ports.is_empty() || in_ports.is_empty() {
        return Vec::new();
    }
    let mut pairs = Vec::new();
    // If output is a single MONO port, fan it out to every input channel (FL/FR or MONO).
    if out_ports.len() == 1 && port_channel(&out_ports[0], out_prefix) == "MONO" {
        for ip in in_ports {
            pairs.push((out_ports[0].clone(), ip.clone()));
        }
        return pairs;
    }
    for op in out_ports {
        let ch = port_channel(op, out_prefix);
        if let Some(ip) = in_ports.iter().find(|p| port_channel(p, in_prefix) == ch) {
            pairs.push((op.clone(), ip.clone()));
        }
    }
    if pairs.is_empty() {
        pairs.push((out_ports[0].clone(), in_ports[0].clone()));
    }
    pairs
}

async fn list_pw_ports(flag: &str) -> Vec<String> {
    let Ok(out) = Command::new("pw-link").arg(flag).output().await else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

async fn try_pw_link(out_port: &str, in_port: &str) -> String {
    match Command::new("pw-link").args([out_port, in_port]).output().await {
        Ok(out) if out.status.success() => format!("ok:{out_port}->{in_port}"),
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            if err.contains("File exists") {
                format!("already_ok:{out_port}->{in_port}")
            } else {
                format!("err({}):{out_port}->{in_port}: {err}", out.status)
            }
        }
        Err(e) => format!("spawn_err:{out_port}->{in_port}: {e}"),
    }
}

async fn describe_pw_nodes(ids: &[u64]) -> Vec<String> {
    let Ok(out) = Command::new("pw-dump").output().await else {
        return Vec::new();
    };
    let Ok(items) = serde_json::from_slice::<Vec<serde_json::Value>>(&out.stdout) else {
        return Vec::new();
    };
    let mut out_lines = Vec::new();
    for obj in items {
        let id = obj.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
        if id == 0 || !ids.contains(&id) {
            continue;
        }
        let name = obj
            .pointer("/info/props/node.name")
            .and_then(|v| v.as_str())
            .unwrap_or("?");
        let state = obj
            .pointer("/info/state")
            .and_then(|v| v.as_str())
            .unwrap_or("?");
        let err = obj
            .pointer("/info/error")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let props = obj.pointer("/info/params/Props").and_then(|v| v.as_array());
        let mute = props
            .and_then(|a| a.first())
            .and_then(|p| p.get("mute"))
            .and_then(|v| v.as_bool());
        let vols = props
            .and_then(|a| a.first())
            .and_then(|p| p.get("channelVolumes"));
        out_lines.push(format!(
            "id={id} name={name} state={state} err={err:?} mute={mute:?} vols={vols:?}"
        ));
    }
    out_lines
}

async fn unlink_other_targets_from(rx_node_name: &str, keep_sink: &str) {
    let out_prefix = format!("{rx_node_name}:");
    let keep_prefix = format!("{keep_sink}:");
    let Ok(out) = Command::new("pw-link").arg("-l").output().await else {
        return;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut cur_out: Option<String> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if line.starts_with(' ') || line.starts_with('\t') {
            if let Some(rest) = trimmed.split_once("|->").map(|(_, r)| r.trim()) {
                let in_port = rest.split_whitespace().last().unwrap_or(rest);
                if let Some(ref out_p) = cur_out {
                    if out_p.starts_with(&out_prefix) && !in_port.starts_with(&keep_prefix) {
                        let _ = Command::new("pw-link")
                            .args(["-d", out_p, in_port])
                            .stdout(std::process::Stdio::null())
                            .stderr(std::process::Stdio::null())
                            .status()
                            .await;
                    }
                }
            }
        } else if !trimmed.is_empty() {
            let port = trimmed.split_whitespace().last().unwrap_or(trimmed);
            cur_out = Some(port.to_string());
        }
    }
}

async fn unlink_other_sources_from(tx_node_name: &str, keep_src: &str) {
    let tx_prefix = format!("{tx_node_name}:");
    let keep_prefix = format!("{keep_src}:");
    let Ok(out) = Command::new("pw-link").arg("-l").output().await else {
        return;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut cur_out: Option<String> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if line.starts_with(' ') || line.starts_with('\t') {
            if let Some(rest) = trimmed.split_once("|->").map(|(_, r)| r.trim()) {
                let in_port = rest.split_whitespace().last().unwrap_or(rest);
                if in_port.starts_with(&tx_prefix) {
                    if let Some(ref out_p) = cur_out {
                        if !out_p.starts_with(&keep_prefix) {
                            let _ = Command::new("pw-link")
                                .args(["-d", out_p, in_port])
                                .stdout(std::process::Stdio::null())
                                .stderr(std::process::Stdio::null())
                                .status()
                                .await;
                        }
                    }
                }
            }
        } else if !trimmed.is_empty() {
            let port = trimmed.split_whitespace().last().unwrap_or(trimmed);
            cur_out = Some(port.to_string());
        }
    }
}

async fn unlink_bt_inputs_from(tx_node_name: &str) {
    let prefix = format!("{tx_node_name}:");
    let Ok(out) = Command::new("pw-link").arg("-l").output().await else {
        return;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut cur_out: Option<String> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if line.starts_with(' ') || line.starts_with('\t') {
            if let Some(rest) = trimmed.split_once("|->").map(|(_, r)| r.trim()) {
                let in_port = rest.split_whitespace().last().unwrap_or(rest);
                if in_port.starts_with(&prefix) {
                    if let Some(ref out_p) = cur_out {
                        if out_p.starts_with("bluez_input.") {
                            let _ = Command::new("pw-link")
                                .args(["-d", out_p, in_port])
                                .stdout(std::process::Stdio::null())
                                .stderr(std::process::Stdio::null())
                                .status()
                                .await;
                        }
                    }
                }
            }
        } else if !trimmed.is_empty() {
            let port = trimmed.split_whitespace().last().unwrap_or(trimmed);
            cur_out = Some(port.to_string());
        }
    }
}

async fn find_default_sink_and_source() -> (Option<String>, Option<String>) {
    let sink = Command::new("pactl")
        .args(["get-default-sink"])
        .output()
        .await
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty());
    let src = Command::new("pactl")
        .args(["get-default-source"])
        .output()
        .await
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty());
    (sink, src)
}

async fn find_phone_pw_nodes(
    mac: &str,
    mac_under: &str,
) -> (Option<PhoneAudioNode>, Option<PhoneAudioNode>, Vec<String>) {
    let Ok(out) = Command::new("pw-dump").output().await else {
        return (None, None, Vec::new());
    };
    let Ok(items) = serde_json::from_slice::<Vec<serde_json::Value>>(&out.stdout) else {
        return (None, None, Vec::new());
    };
    let mac_upper = mac.to_ascii_uppercase();
    let mac_u_upper = mac_under.to_ascii_uppercase();
    let mut phone_rx: Option<PhoneAudioNode> = None;
    let mut phone_tx: Option<PhoneAudioNode> = None;
    let mut all_bt = Vec::new();
    for obj in items {
        if obj.get("type").and_then(|v| v.as_str()) != Some("PipeWire:Interface:Node") {
            continue;
        }
        let node_id = obj.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
        let Some(props) = obj.pointer("/info/props") else {
            continue;
        };
        let node_name = props
            .get("node.name")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let media_class = props
            .get("media.class")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if node_name.contains("bluez") {
            all_bt.push(format!("{node_name} ({media_class})"));
        }
        let bt_addr = props
            .get("api.bluez5.address")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_uppercase();
        let node_upper = node_name.to_ascii_uppercase();
        let matches_phone = (!bt_addr.is_empty() && bt_addr == mac_upper)
            || node_upper.contains(&mac_upper)
            || node_upper.contains(&mac_u_upper);
        if !matches_phone {
            continue;
        }
        let entry = PhoneAudioNode {
            id: node_id,
            name: node_name.to_string(),
            media_class: media_class.to_string(),
        };
        // PipeWire 1.6+ uses Stream/Output/Audio (caller -> speakers) and Stream/Input/Audio (mic -> phone).
        // Older PipeWire uses Audio/Source and Audio/Sink.
        if (media_class == "Stream/Output/Audio" || media_class == "Audio/Source")
            && phone_rx.is_none()
        {
            phone_rx = Some(entry);
        } else if (media_class == "Stream/Input/Audio" || media_class == "Audio/Sink")
            && phone_tx.is_none()
        {
            phone_tx = Some(entry);
        }
    }
    (phone_rx, phone_tx, all_bt)
}
