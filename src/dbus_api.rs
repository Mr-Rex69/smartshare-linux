use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use smartshare_core::{
    AppEntry, CallActionKind, ClipboardPayload, MediaAction, PairingUri, QuickShareDiscovery,
    RecentAppEntry, SmartShareNode,
};
use tokio::sync::Notify;
use tracing::{info, warn};
use zbus::{fdo, interface, object_server::SignalEmitter};

use crate::app_stream::{
    is_usb_adb_connected, launch_app_stream_viewer, launch_cross_control, read_usb_battery_status,
    read_usb_recent_apps, read_usb_remote_apps, send_usb_call_keyevent, start_socket_forwarder,
    stop_cross_control, stop_socket_forwarder, ActiveCrossControl, ActiveWifiStreams, ForwardMap,
    StreamLaunchConfig,
};
use crate::clipboard_wayland::sync_clipboard_now;
use crate::continuity::{
    bluetooth_call_audio_status, connect_bluetooth_call_audio, ActiveCallSnapshot, CallAudioBridge,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub device_id: String,
    pub name: String,
    pub os: String,
    pub listen_addr: String,
    pub receive_dir: String,
    pub paired_count: usize,
    pub discovered_count: usize,
    pub version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingPairEntry {
    pub device_id: String,
    pub name: String,
    pub os: String,
    pub sas_code: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingTransferEntry {
    pub transfer_id: String,
    pub from_device_id: String,
    pub from_name: String,
    pub file_count: usize,
    pub total_bytes: u64,
}

#[derive(Debug, Default)]
pub struct PendingApprovals {
    pub pairs: Vec<PendingPairEntry>,
    pub transfers: Vec<PendingTransferEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecentReceivedItem {
    pub label: String,
    pub path: String,
    pub size: u64,
    pub kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatterySnapshot {
    pub device_id: String,
    pub level: u8,
    pub charging: bool,
    pub timestamp_ms: i64,
    pub source: String,
    #[serde(default)]
    pub stale: bool,
}

pub type RecentReceivedList = Arc<Mutex<VecDeque<RecentReceivedItem>>>;
pub type ActiveCallStore = Arc<Mutex<Option<ActiveCallSnapshot>>>;
pub type PendingApprovalsStore = Arc<Mutex<PendingApprovals>>;
pub type BatteryStore = Arc<Mutex<HashMap<String, BatterySnapshot>>>;
pub type PeerLiveMap = Arc<Mutex<HashMap<String, Instant>>>;
pub type PeerProbeCache = Arc<Mutex<HashMap<String, (Instant, bool)>>>;

const PEER_LIVE_TTL: Duration = Duration::from_secs(30);
const PROBE_FAIL_CACHE_TTL: Duration = Duration::from_secs(8);
const PROBE_TIMEOUT: Duration = Duration::from_millis(900);
const UNREACH_WARN_INTERVAL: Duration = Duration::from_secs(60);
const BATTERY_STALE_MS: i64 = 5 * 60 * 1000;
const BATTERY_EXPIRE_MS: i64 = 30 * 60 * 1000;

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Records confirmed live peer activity; returns `true` when transitioning from non-live to live.
pub fn record_peer_live(
    last_live_at: &PeerLiveMap,
    last_probe: &PeerProbeCache,
    device_id: &str,
) -> bool {
    let now = Instant::now();
    let was_live = last_live_at
        .lock()
        .unwrap()
        .insert(device_id.to_string(), now)
        .is_some_and(|prev| now.duration_since(prev) < PEER_LIVE_TTL);
    last_probe
        .lock()
        .unwrap()
        .insert(device_id.to_string(), (now, true));
    !was_live
}

/// Clears live peer state after a failed probe/RPC; returns `true` if the peer was previously live.
pub fn record_peer_unreachable(
    last_live_at: &PeerLiveMap,
    last_probe: &PeerProbeCache,
    device_id: &str,
) -> bool {
    let now = Instant::now();
    let was_live = last_live_at
        .lock()
        .unwrap()
        .remove(device_id)
        .is_some_and(|prev| now.duration_since(prev) < PEER_LIVE_TTL);
    last_probe
        .lock()
        .unwrap()
        .insert(device_id.to_string(), (now, false));
    was_live
}

pub struct SmartShareDbusService {
    pub node: SmartShareNode,
    pub quickshare: Option<QuickShareDiscovery>,
    pub forwards: ForwardMap,
    pub active_wifi: ActiveWifiStreams,
    pub active_cross_control: ActiveCrossControl,
    pub cc_exit_notify: Arc<Notify>,
    pub call_state: ActiveCallStore,
    pub call_audio: CallAudioBridge,
    pub pending_approvals: PendingApprovalsStore,
    pub battery_by_device: BatteryStore,
    pub last_live_at: PeerLiveMap,
    pub last_probe: PeerProbeCache,
    pub last_unreach_warn: PeerLiveMap,
    pub prefer_usb: Arc<AtomicBool>,
    pub display_dpi: Arc<AtomicU32>,
    pub flex_display: Arc<AtomicBool>,
    pub recent_received: RecentReceivedList,
}

pub fn app_icons_cache_dir(device_id: &str) -> Option<PathBuf> {
    if !is_safe_cache_key(device_id) {
        return None;
    }
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))?;
    Some(base.join("smartshare").join("app-icons").join(device_id))
}

fn device_state_cache_dir(device_id: &str) -> Option<PathBuf> {
    if !is_safe_cache_key(device_id) {
        return None;
    }
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))?;
    Some(base.join("smartshare").join("state").join(device_id))
}

fn load_cached_app_labels(device_id: &str) -> HashMap<String, String> {
    let Some(path) = device_state_cache_dir(device_id).map(|d| d.join("apps.json")) else {
        return HashMap::new();
    };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return HashMap::new();
    };
    let Ok(apps) = serde_json::from_str::<Vec<AppEntry>>(&raw) else {
        return HashMap::new();
    };
    apps.into_iter()
        .filter(|a| !a.label.is_empty())
        .map(|a| (a.package_name, a.label))
        .collect()
}

fn save_cached_apps(device_id: &str, apps: &[AppEntry]) {
    let Some(dir) = device_state_cache_dir(device_id) else {
        return;
    };
    let _ = std::fs::create_dir_all(&dir);
    let dest = dir.join("apps.json");
    let tmp = dir.join(".apps.json.tmp");
    if let Ok(json) = serde_json::to_vec(apps) {
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(&tmp, &dest);
        }
    }
}

fn save_cached_recent_apps(device_id: &str, apps: &[RecentAppEntry]) {
    let Some(dir) = device_state_cache_dir(device_id) else {
        return;
    };
    let _ = std::fs::create_dir_all(&dir);
    let dest = dir.join("recent_apps.json");
    let tmp = dir.join(".recent_apps.json.tmp");
    if let Ok(json) = serde_json::to_vec(apps) {
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(&tmp, &dest);
        }
    }
}

fn pretty_pkg_label(pkg: &str) -> String {
    let parts: Vec<&str> = pkg.split('.').collect();
    let skip = ["android", "app", "main", "mobile", "client"];
    let raw = parts
        .iter()
        .rev()
        .find(|p| !skip.contains(&p.to_ascii_lowercase().as_str()) && p.len() > 1)
        .or_else(|| parts.last())
        .copied()
        .unwrap_or(pkg);
    let mut chars = raw.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
        None => pkg.to_string(),
    }
}

fn merge_app_labels(device_id: &str, mut apps: Vec<AppEntry>) -> Vec<AppEntry> {
    let labels = load_cached_app_labels(device_id);
    for a in &mut apps {
        if a.label.is_empty() {
            a.label = labels
                .get(&a.package_name)
                .cloned()
                .unwrap_or_else(|| pretty_pkg_label(&a.package_name));
        }
    }
    apps.sort_by(|a, b| a.label.to_lowercase().cmp(&b.label.to_lowercase()));
    apps
}

fn merge_recent_labels(device_id: &str, mut apps: Vec<RecentAppEntry>) -> Vec<RecentAppEntry> {
    let labels = load_cached_app_labels(device_id);
    for a in &mut apps {
        if a.label.is_empty() {
            a.label = labels
                .get(&a.package_name)
                .cloned()
                .unwrap_or_else(|| pretty_pkg_label(&a.package_name));
        }
    }
    apps
}

pub fn is_safe_cache_key(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && !name.contains("..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Returns the cached PNG icon path for `package_name` on `device_id`, fetching it
/// on-demand from the paired phone if not yet cached.
pub async fn ensure_app_icon_cached(
    node: &SmartShareNode,
    device_id: &str,
    package_name: &str,
) -> Option<PathBuf> {
    if !is_safe_cache_key(package_name) {
        return None;
    }
    let dir = app_icons_cache_dir(device_id)?;
    let dest = dir.join(format!("{package_name}.png"));
    if dest.is_file() {
        return Some(dest);
    }
    let _ = std::fs::create_dir_all(&dir);
    let fetched = node
        .request_app_icons(device_id, vec![package_name.to_string()], 96)
        .await
        .ok()?;
    for entry in fetched {
        if entry.package_name != package_name {
            continue;
        }
        let bytes = entry.decoded_png_bytes()?;
        let tmp = dir.join(format!(".{package_name}.tmp"));
        if std::fs::write(&tmp, &bytes).is_ok() && std::fs::rename(&tmp, &dest).is_ok() {
            return Some(dest);
        }
        let _ = std::fs::remove_file(&tmp);
    }
    None
}

#[interface(name = "org.smartshare.Daemon1")]
impl SmartShareDbusService {
    #[zbus(signal)]
    pub async fn transfer_progress(ctxt: &SignalEmitter<'_>, payload: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn transfer_completed(ctxt: &SignalEmitter<'_>, payload: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn devices_changed(ctxt: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn recent_received_changed(ctxt: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn call_state_changed(ctxt: &SignalEmitter<'_>, payload: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn pairing_requested(ctxt: &SignalEmitter<'_>, payload: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn transfer_offered(ctxt: &SignalEmitter<'_>, payload: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn cross_control_changed(ctxt: &SignalEmitter<'_>, payload: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn pending_approvals_changed(ctxt: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn phone_battery_changed(ctxt: &SignalEmitter<'_>, payload: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn call_audio_routing_changed(
        ctxt: &SignalEmitter<'_>,
        enabled: bool,
    ) -> zbus::Result<()>;

    async fn get_battery_status(&self, device_id: String) -> fdo::Result<String> {
        let now_ms = now_epoch_ms();
        if let Some((level, charging)) = read_usb_battery_status(&self.node, &device_id).await {
            let snap = BatterySnapshot {
                device_id: device_id.clone(),
                level,
                charging,
                timestamp_ms: now_ms,
                source: "usb".into(),
                stale: false,
            };
            self.battery_by_device
                .lock()
                .unwrap()
                .insert(device_id, snap.clone());
            return serde_json::to_string(&snap).map_err(|e| fdo::Error::Failed(e.to_string()));
        }
        let snap = self
            .battery_by_device
            .lock()
            .unwrap()
            .get(&device_id)
            .cloned()
            .and_then(|mut s| {
                let age_ms = now_ms.saturating_sub(s.timestamp_ms);
                if age_ms > BATTERY_EXPIRE_MS {
                    return None;
                }
                if s.source == "usb" {
                    // Cable is unplugged now, so never report stale USB charging state.
                    s.charging = false;
                    s.stale = true;
                } else if age_ms > BATTERY_STALE_MS {
                    s.stale = true;
                }
                Some(s)
            });
        serde_json::to_string(&snap).map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    async fn get_status(&self) -> fdo::Result<String> {
        let info = self.node.device_info().await;
        let status = DaemonStatus {
            device_id: info.device_id,
            name: info.name,
            os: info.os,
            listen_addr: self.node.local_addr().to_string(),
            receive_dir: self.node.receive_dir().await.to_string_lossy().to_string(),
            paired_count: self.node.paired_devices().await.len(),
            discovered_count: self.node.discovered_peers().len(),
            version: env!("CARGO_PKG_VERSION").to_string(),
        };
        serde_json::to_string(&status).map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    async fn get_pending_approvals(&self) -> fdo::Result<String> {
        let guard = self.pending_approvals.lock().unwrap();
        serde_json::to_string(&serde_json::json!({
            "pairs": guard.pairs,
            "transfers": guard.transfers,
        }))
        .map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    async fn get_transport_status(&self, device_id: String) -> fdo::Result<String> {
        let paired = self
            .node
            .paired_devices()
            .await
            .into_iter()
            .find(|d| d.device_id == device_id);
        let Some(dev) = paired else {
            return Err(fdo::Error::Failed(format!("Device not paired: {device_id}")));
        };
        let usb = is_usb_adb_connected(&self.node, &device_id).await;
        let nearby = self
            .node
            .discovered_peers()
            .into_iter()
            .any(|p| p.device_id == device_id);
        let has_addr = dev
            .last_addr
            .as_deref()
            .and_then(|s| s.parse::<SocketAddr>().ok())
            .is_some_and(|a| !a.ip().is_unspecified());
        let mode = if usb {
            "usb"
        } else {
            let now = Instant::now();
            let recently_live = self
                .last_live_at
                .lock()
                .unwrap()
                .get(&device_id)
                .is_some_and(|prev| now.duration_since(*prev) < PEER_LIVE_TTL);
            if recently_live {
                "wifi"
            } else if nearby || has_addr {
                let cached_fail = self
                    .last_probe
                    .lock()
                    .unwrap()
                    .get(&device_id)
                    .is_some_and(|(at, ok)| !*ok && now.duration_since(*at) < PROBE_FAIL_CACHE_TTL);
                if cached_fail {
                    "idle"
                } else if self.node.ping_paired(&device_id, PROBE_TIMEOUT).await.is_ok() {
                    record_peer_live(&self.last_live_at, &self.last_probe, &device_id);
                    "wifi"
                } else {
                    record_peer_unreachable(&self.last_live_at, &self.last_probe, &device_id);
                    if nearby {
                        let should_warn = {
                            let mut guard = self.last_unreach_warn.lock().unwrap();
                            match guard.get(&device_id) {
                                Some(prev) if now.duration_since(*prev) < UNREACH_WARN_INTERVAL => {
                                    false
                                }
                                _ => {
                                    guard.insert(device_id.clone(), now);
                                    true
                                }
                            }
                        };
                        if should_warn {
                            warn!(
                                device_id = %device_id,
                                last_addr = ?dev.last_addr,
                                "Peer responds to mDNS but QUIC probe failed (unicast/ARP may be dropped on Wi-Fi or peer is sleeping)"
                            );
                        }
                    }
                    "idle"
                }
            } else {
                "offline"
            }
        };
        let reachable = mode == "usb" || mode == "wifi";
        serde_json::to_string(&serde_json::json!({
            "device_id": device_id,
            "usb": usb,
            "nearby": nearby,
            "reachable": reachable,
            "mode": mode,
            "last_addr": dev.last_addr,
            "last_seen_at": dev.last_seen_at,
        }))
        .map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    async fn list_paired_devices(&self) -> fdo::Result<String> {
        let devices = self.node.paired_devices().await;
        serde_json::to_string(&devices).map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    async fn list_discovered_peers(&self) -> fdo::Result<String> {
        let peers = self.node.discovered_peers();
        serde_json::to_string(&peers).map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    async fn list_quickshare_peers(&self) -> fdo::Result<String> {
        let peers = self
            .quickshare
            .as_ref()
            .map(|q| q.current_peers())
            .unwrap_or_default();
        serde_json::to_string(&peers).map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    async fn get_pairing_uri(&self, advertise_addr: String) -> fdo::Result<String> {
        let addr_opt = if advertise_addr.trim().is_empty() {
            None
        } else {
            Some(
                advertise_addr
                    .parse::<SocketAddr>()
                    .map_err(|e| fdo::Error::InvalidArgs(e.to_string()))?,
            )
        };
        Ok(self.node.pairing_uri(addr_opt).await.encode())
    }

    async fn set_pairing_mode(&self, enabled: bool) -> fdo::Result<()> {
        self.node.set_accept_incoming_pairs(enabled);
        Ok(())
    }

    async fn approve_pair(
        &self,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
        device_id: String,
        accept: bool,
    ) -> fdo::Result<bool> {
        let ok = self.node.approve_pair(&device_id, accept);
        {
            let mut guard = self.pending_approvals.lock().unwrap();
            guard.pairs.retain(|p| p.device_id != device_id);
        }
        let _ = Self::pending_approvals_changed(&ctxt).await;
        if ok && accept {
            let _ = Self::devices_changed(&ctxt).await;
        }
        Ok(ok)
    }

    async fn approve_transfer(
        &self,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
        transfer_id: String,
        accept: bool,
    ) -> fdo::Result<bool> {
        let ok = self.node.approve_transfer(&transfer_id, accept);
        {
            let mut guard = self.pending_approvals.lock().unwrap();
            guard.transfers.retain(|t| t.transfer_id != transfer_id);
        }
        let _ = Self::pending_approvals_changed(&ctxt).await;
        Ok(ok)
    }

    async fn pair_with(
        &self,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
        uri_or_addr: String,
    ) -> fdo::Result<String> {
        let (addr, fp) = if uri_or_addr.starts_with("smartshare://") {
            let parsed =
                PairingUri::parse(&uri_or_addr).map_err(|e| fdo::Error::InvalidArgs(e.to_string()))?;
            (parsed.addr, Some(parsed.fingerprint))
        } else {
            let addr = uri_or_addr
                .parse::<SocketAddr>()
                .map_err(|e| fdo::Error::InvalidArgs(e.to_string()))?;
            (addr, None)
        };

        let (paired, sas) = self
            .node
            .pair_with(addr, fp)
            .await
            .map_err(|e| fdo::Error::Failed(e.to_string()))?;
        let _ = Self::devices_changed(&ctxt).await;
        serde_json::to_string(&serde_json::json!({ "device": paired, "sas_code": sas }))
            .map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    async fn unpair(
        &self,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
        device_id: String,
    ) -> fdo::Result<bool> {
        let ok = self
            .node
            .unpair(&device_id)
            .await
            .map_err(|e| fdo::Error::Failed(e.to_string()))?;
        let _ = Self::devices_changed(&ctxt).await;
        Ok(ok)
    }

    async fn send_paths(&self, device_id: String, paths: Vec<String>) -> fdo::Result<String> {
        let pb: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
        self.node
            .send_paths(&device_id, &pb)
            .await
            .map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    async fn send_clipboard_text(&self, device_id: String, text: String) -> fdo::Result<()> {
        let payload = ClipboardPayload::text(text, self.node.identity().device_id.clone());
        self.node.mark_local_clipboard_seen(&payload.sha256);
        self.node
            .send_clipboard(&device_id, payload)
            .await
            .map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    async fn sync_clipboard_now(&self, device_id: String) -> fdo::Result<String> {
        sync_clipboard_now(&self.node, &device_id)
            .await
            .map_err(fdo::Error::Failed)
    }

    async fn send_handoff_url(
        &self,
        device_id: String,
        url: String,
        title: String,
    ) -> fdo::Result<()> {
        let title_opt = if title.trim().is_empty() {
            None
        } else {
            Some(title)
        };
        self.node
            .send_handoff_url(&device_id, url, title_opt)
            .await
            .map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    async fn send_media_control(
        &self,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
        device_id: String,
        action: String,
    ) -> fdo::Result<()> {
        let parsed = match action.as_str() {
            "play-pause" | "play_pause" => MediaAction::PlayPause,
            "next" => MediaAction::Next,
            "prev" | "previous" => MediaAction::Previous,
            "stop" => MediaAction::Stop,
            "vol-up" | "volume_up" => MediaAction::VolumeUp,
            "vol-down" | "volume_down" => MediaAction::VolumeDown,
            "mute" => MediaAction::Mute,
            _ => return Err(fdo::Error::InvalidArgs(format!("Unknown action: {action}"))),
        };
        match self.node.send_media_control(&device_id, parsed).await {
            Ok(()) => {
                if record_peer_live(&self.last_live_at, &self.last_probe, &device_id) {
                    let _ = Self::devices_changed(&ctxt).await;
                }
                Ok(())
            }
            Err(e) => {
                if record_peer_unreachable(&self.last_live_at, &self.last_probe, &device_id) {
                    let _ = Self::devices_changed(&ctxt).await;
                }
                Err(fdo::Error::Failed(e.to_string()))
            }
        }
    }

    async fn ring_device(&self, device_id: String, active: bool) -> fdo::Result<()> {
        self.node
            .send_ring(&device_id, active)
            .await
            .map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    async fn list_remote_apps(
        &self,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
        device_id: String,
    ) -> fdo::Result<String> {
        let recently_live = self
            .last_live_at
            .lock()
            .unwrap()
            .get(&device_id)
            .is_some_and(|prev| Instant::now().duration_since(*prev) < PEER_LIVE_TTL);
        let usb = is_usb_adb_connected(&self.node, &device_id).await;
        if usb && !recently_live {
            if let Some(usb_apps) = read_usb_remote_apps(&self.node, &device_id).await {
                let merged = merge_app_labels(&device_id, usb_apps);
                return serde_json::to_string(&merged)
                    .map_err(|e| fdo::Error::Failed(e.to_string()));
            }
        }
        let apps = match self.node.request_app_list(&device_id).await {
            Ok(apps) => {
                if record_peer_live(&self.last_live_at, &self.last_probe, &device_id) {
                    let _ = Self::devices_changed(&ctxt).await;
                }
                let merged = merge_app_labels(&device_id, apps);
                save_cached_apps(&device_id, &merged);
                merged
            }
            Err(e) => {
                if record_peer_unreachable(&self.last_live_at, &self.last_probe, &device_id) {
                    let _ = Self::devices_changed(&ctxt).await;
                }
                if usb {
                    if let Some(usb_apps) = read_usb_remote_apps(&self.node, &device_id).await {
                        let merged = merge_app_labels(&device_id, usb_apps);
                        return serde_json::to_string(&merged)
                            .map_err(|e| fdo::Error::Failed(e.to_string()));
                    }
                }
                return Err(fdo::Error::Failed(e.to_string()));
            }
        };
        serde_json::to_string(&apps).map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    async fn get_cached_app_icons(&self, device_id: String) -> fdo::Result<String> {
        let mut map = serde_json::Map::new();
        if let Some(dir) = app_icons_cache_dir(&device_id) {
            if let Ok(entries) = std::fs::read_dir(&dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.extension().and_then(|e| e.to_str()) != Some("png") {
                        continue;
                    }
                    if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                        if is_safe_cache_key(stem) {
                            map.insert(
                                stem.to_string(),
                                serde_json::Value::String(path.to_string_lossy().to_string()),
                            );
                        }
                    }
                }
            }
        }
        serde_json::to_string(&map).map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    async fn fetch_app_icons(
        &self,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
        device_id: String,
        packages: Vec<String>,
        size_px: u32,
    ) -> fdo::Result<String> {
        let dir = app_icons_cache_dir(&device_id)
            .ok_or_else(|| fdo::Error::InvalidArgs("Invalid device_id".into()))?;
        let _ = std::fs::create_dir_all(&dir);

        let mut result = serde_json::Map::new();
        let mut missing = Vec::new();
        for pkg in packages.into_iter().take(64) {
            if !is_safe_cache_key(&pkg) {
                continue;
            }
            let cached = dir.join(format!("{pkg}.png"));
            if cached.is_file() {
                result.insert(
                    pkg,
                    serde_json::Value::String(cached.to_string_lossy().to_string()),
                );
            } else if !missing.contains(&pkg) {
                missing.push(pkg);
            }
        }

        if !missing.is_empty() {
            let fetched = match self
                .node
                .request_app_icons(&device_id, missing, size_px.clamp(48, 192))
                .await
            {
                Ok(list) => {
                    if record_peer_live(&self.last_live_at, &self.last_probe, &device_id) {
                        let _ = Self::devices_changed(&ctxt).await;
                    }
                    list
                }
                Err(e) => {
                    if record_peer_unreachable(&self.last_live_at, &self.last_probe, &device_id) {
                        let _ = Self::devices_changed(&ctxt).await;
                    }
                    return Err(fdo::Error::Failed(e.to_string()));
                }
            };
            for entry in fetched {
                if !is_safe_cache_key(&entry.package_name) {
                    continue;
                }
                let Some(bytes) = entry.decoded_png_bytes() else {
                    continue;
                };
                let dest = dir.join(format!("{}.png", entry.package_name));
                let tmp = dir.join(format!(".{}.tmp", entry.package_name));
                if std::fs::write(&tmp, &bytes).is_ok() && std::fs::rename(&tmp, &dest).is_ok() {
                    result.insert(
                        entry.package_name,
                        serde_json::Value::String(dest.to_string_lossy().to_string()),
                    );
                } else {
                    let _ = std::fs::remove_file(&tmp);
                }
            }
        }

        serde_json::to_string(&result).map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    async fn list_recent_apps(
        &self,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
        device_id: String,
    ) -> fdo::Result<String> {
        let recently_live = self
            .last_live_at
            .lock()
            .unwrap()
            .get(&device_id)
            .is_some_and(|prev| Instant::now().duration_since(*prev) < PEER_LIVE_TTL);
        let usb = is_usb_adb_connected(&self.node, &device_id).await;
        if usb && !recently_live {
            if let Some(usb_recents) = read_usb_recent_apps(&self.node, &device_id).await {
                let merged = merge_recent_labels(&device_id, usb_recents);
                save_cached_recent_apps(&device_id, &merged);
                return serde_json::to_string(&merged)
                    .map_err(|e| fdo::Error::Failed(e.to_string()));
            }
        }
        let apps = match self.node.request_recent_apps(&device_id).await {
            Ok(apps) => {
                if record_peer_live(&self.last_live_at, &self.last_probe, &device_id) {
                    let _ = Self::devices_changed(&ctxt).await;
                }
                let merged = merge_recent_labels(&device_id, apps);
                save_cached_recent_apps(&device_id, &merged);
                merged
            }
            Err(e) => {
                if record_peer_unreachable(&self.last_live_at, &self.last_probe, &device_id) {
                    let _ = Self::devices_changed(&ctxt).await;
                }
                if usb {
                    if let Some(usb_recents) = read_usb_recent_apps(&self.node, &device_id).await {
                        let merged = merge_recent_labels(&device_id, usb_recents);
                        save_cached_recent_apps(&device_id, &merged);
                        return serde_json::to_string(&merged)
                            .map_err(|e| fdo::Error::Failed(e.to_string()));
                    }
                }
                return Err(fdo::Error::Failed(e.to_string()));
            }
        };
        serde_json::to_string(&apps).map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    async fn focus_recent_app(
        &self,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
        device_id: String,
        package_name: String,
        display_id: u32,
    ) -> fdo::Result<()> {
        match self
            .node
            .send_launch_on_display(&device_id, package_name, display_id)
            .await
        {
            Ok(()) => {
                if record_peer_live(&self.last_live_at, &self.last_probe, &device_id) {
                    let _ = Self::devices_changed(&ctxt).await;
                }
                Ok(())
            }
            Err(e) => {
                if record_peer_unreachable(&self.last_live_at, &self.last_probe, &device_id) {
                    let _ = Self::devices_changed(&ctxt).await;
                }
                Err(fdo::Error::Failed(e.to_string()))
            }
        }
    }

    async fn start_cross_control(
        &self,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
        device_id: String,
    ) -> fdo::Result<String> {
        let res = launch_cross_control(
            self.node.clone(),
            self.forwards.clone(),
            self.active_wifi.clone(),
            self.active_cross_control.clone(),
            device_id,
            self.prefer_usb.load(Ordering::Relaxed),
            Some(self.cc_exit_notify.clone()),
        )
        .await
        .map_err(fdo::Error::Failed)?;
        let json = serde_json::to_string(&res).map_err(|e| fdo::Error::Failed(e.to_string()))?;
        let _ = Self::cross_control_changed(&ctxt, &json).await;
        Ok(json)
    }

    async fn stop_cross_control(
        &self,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> fdo::Result<bool> {
        let stopped = stop_cross_control(&self.active_cross_control, &self.forwards).await;
        let _ = Self::cross_control_changed(&ctxt, r#"{"active":false}"#).await;
        Ok(stopped)
    }

    async fn get_cross_control_status(&self) -> fdo::Result<String> {
        let status = match self.active_cross_control.lock().unwrap().as_ref() {
            Some((dev_id, pid, port)) => serde_json::json!({
                "active": true,
                "device_id": dev_id,
                "pid": pid,
                "transport": if port.is_some() { "wifi" } else { "usb" }
            }),
            None => serde_json::json!({ "active": false }),
        };
        serde_json::to_string(&status).map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    async fn get_call_state(&self) -> fdo::Result<String> {
        let snap = self.call_state.lock().unwrap().clone();
        serde_json::to_string(&snap).map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    async fn send_call_action(
        &self,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
        device_id: String,
        action: String,
        number: String,
    ) -> fdo::Result<()> {
        let parsed = match action.as_str() {
            "answer" => CallActionKind::Answer,
            "decline" => CallActionKind::Decline,
            "end" | "hangup" => CallActionKind::End,
            "mute" => CallActionKind::Mute,
            "dial" => CallActionKind::Dial { number },
            _ => return Err(fdo::Error::InvalidArgs(format!("Unknown call action: {action}"))),
        };
        info!(device_id = %device_id, action = %action, "Forwarding call action");
        match self.node.send_call_action(&device_id, parsed).await {
            Ok(()) => {
                if record_peer_live(&self.last_live_at, &self.last_probe, &device_id) {
                    let _ = Self::devices_changed(&ctxt).await;
                }
                Ok(())
            }
            Err(e) => {
                warn!(device_id = %device_id, action = %action, "QUIC SendCallAction failed: {e}");
                if record_peer_unreachable(&self.last_live_at, &self.last_probe, &device_id) {
                    let _ = Self::devices_changed(&ctxt).await;
                }
                if matches!(action.as_str(), "answer" | "decline" | "end" | "hangup")
                    && send_usb_call_keyevent(&self.node, &device_id, &action).await
                {
                    info!(device_id = %device_id, action = %action, "Call action dispatched via USB ADB fallback");
                    return Ok(());
                }
                Err(fdo::Error::Failed(e.to_string()))
            }
        }
    }

    async fn get_call_audio_routing(&self) -> fdo::Result<bool> {
        Ok(self.call_audio.route_to_laptop_enabled())
    }

    async fn set_call_audio_routing(
        &self,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
        enabled: bool,
    ) -> fdo::Result<()> {
        self.call_audio.set_route_to_laptop(enabled);
        let active_call = self.call_state.lock().unwrap().clone();
        if enabled {
            if let Some(call) = active_call {
                match call.state {
                    smartshare_core::CallState::Ringing => {
                        self.call_audio.prepare_for_ringing(call.device_name);
                    }
                    smartshare_core::CallState::Active => {
                        self.call_audio.start_for_device(call.device_name);
                    }
                    smartshare_core::CallState::Ended => {}
                }
            }
        } else {
            self.call_audio.stop_bt_routing_only();
        }
        let _ = Self::call_audio_routing_changed(&ctxt, enabled).await;
        Ok(())
    }

    async fn get_bluetooth_call_audio_status(&self, device_id: String) -> fdo::Result<String> {
        let target_name = self
            .node
            .paired_devices()
            .await
            .into_iter()
            .find(|d| d.device_id == device_id)
            .map(|d| d.name)
            .unwrap_or_default();
        let status = bluetooth_call_audio_status(&target_name).await;
        serde_json::to_string(&status).map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    async fn connect_bluetooth_call_audio(&self, device_id: String) -> fdo::Result<String> {
        let target_name = self
            .node
            .paired_devices()
            .await
            .into_iter()
            .find(|d| d.device_id == device_id)
            .map(|d| d.name)
            .unwrap_or_default();
        let status = connect_bluetooth_call_audio(&target_name).await;
        serde_json::to_string(&status).map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    async fn launch_remote_app(
        &self,
        device_id: String,
        package_name: String,
        width: u32,
        height: u32,
    ) -> fdo::Result<String> {
        self.launch_remote_app_ex(device_id, package_name, width, height, 4, 30, 60, 0, true, false)
            .await
    }

    async fn get_recent_received(&self) -> fdo::Result<String> {
        let items: Vec<RecentReceivedItem> =
            self.recent_received.lock().unwrap().iter().cloned().collect();
        serde_json::to_string(&items).map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    async fn get_prefer_usb(&self) -> fdo::Result<bool> {
        Ok(self.prefer_usb.load(Ordering::Relaxed))
    }

    async fn set_prefer_usb(&self, enabled: bool) -> fdo::Result<()> {
        self.prefer_usb.store(enabled, Ordering::Relaxed);
        Ok(())
    }

    async fn get_display_dpi(&self) -> fdo::Result<u32> {
        Ok(self.display_dpi.load(Ordering::Relaxed))
    }

    async fn set_display_dpi(&self, dpi: u32) -> fdo::Result<()> {
        self.display_dpi.store(dpi.clamp(100, 480), Ordering::Relaxed);
        Ok(())
    }

    async fn get_flex_display(&self) -> fdo::Result<bool> {
        Ok(self.flex_display.load(Ordering::Relaxed))
    }

    async fn set_flex_display(&self, enabled: bool) -> fdo::Result<()> {
        self.flex_display.store(enabled, Ordering::Relaxed);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn launch_remote_app_ex(
        &self,
        device_id: String,
        package_name: String,
        width: u32,
        height: u32,
        bitrate_mbps: u32,
        max_fps: u32,
        audio_buffer_ms: u32,
        video_buffer_ms: u32,
        no_decorations: bool,
        desktop_mode: bool,
    ) -> fdo::Result<String> {
        let pkg = if package_name.trim().is_empty() {
            None
        } else {
            Some(package_name)
        };
        let cfg = StreamLaunchConfig {
            package_name: pkg,
            width,
            height,
            dpi: self.display_dpi.load(Ordering::Relaxed),
            flex_display: self.flex_display.load(Ordering::Relaxed),
            bitrate_mbps,
            max_fps,
            audio_buffer_ms,
            video_buffer_ms,
            no_decorations,
            desktop_mode,
            prefer_usb: self.prefer_usb.load(Ordering::Relaxed),
        };
        let (session_id, addr) = launch_app_stream_viewer(
            self.node.clone(),
            self.forwards.clone(),
            self.active_wifi.clone(),
            device_id,
            cfg,
        )
            .await
            .map_err(fdo::Error::Failed)?;
        serde_json::to_string(&serde_json::json!({
            "session_id": session_id,
            "local_stream_addr": addr.to_string()
        }))
        .map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    async fn get_receive_dir(&self) -> fdo::Result<String> {
        Ok(self.node.receive_dir().await.to_string_lossy().to_string())
    }

    async fn forward_socket(
        &self,
        device_id: String,
        local_port: u16,
        socket_name: String,
    ) -> fdo::Result<u16> {
        start_socket_forwarder(
            self.node.clone(),
            self.forwards.clone(),
            device_id,
            local_port,
            socket_name,
        )
        .await
        .map_err(fdo::Error::Failed)
    }

    async fn remove_forward(&self, local_port: u16) -> fdo::Result<bool> {
        Ok(stop_socket_forwarder(&self.forwards, local_port))
    }

    async fn launch_scrcpy(&self, device_id: String, args: String) -> fdo::Result<String> {
        self.node
            .launch_scrcpy(&device_id, args)
            .await
            .map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    async fn stop_scrcpy(&self, device_id: String, session_id: String) -> fdo::Result<()> {
        self.node
            .stop_scrcpy(&device_id, session_id)
            .await
            .map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    async fn set_receive_dir(&self, path: String) -> fdo::Result<()> {
        self.node
            .set_receive_dir(PathBuf::from(path))
            .await
            .map_err(|e| fdo::Error::Failed(e.to_string()))
    }
}
