use std::collections::VecDeque;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use smartshare_core::{ClipboardPayload, MediaAction, PairingUri, QuickShareDiscovery, SmartShareNode};
use zbus::{fdo, interface};

use crate::app_stream::{
    launch_app_stream_viewer, start_socket_forwarder, stop_socket_forwarder, ForwardMap,
    StreamLaunchConfig,
};
use crate::clipboard_wayland::sync_clipboard_now;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub device_id: String,
    pub name: String,
    pub os: String,
    pub listen_addr: String,
    pub receive_dir: String,
    pub paired_count: usize,
    pub discovered_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecentReceivedItem {
    pub label: String,
    pub path: String,
    pub size: u64,
    pub kind: String,
}

pub type RecentReceivedList = Arc<Mutex<VecDeque<RecentReceivedItem>>>;

pub struct SmartShareDbusService {
    pub node: SmartShareNode,
    pub quickshare: Option<QuickShareDiscovery>,
    pub forwards: ForwardMap,
    pub prefer_usb: Arc<AtomicBool>,
    pub recent_received: RecentReceivedList,
}

#[interface(name = "org.smartshare.Daemon1")]
impl SmartShareDbusService {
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
        };
        serde_json::to_string(&status).map_err(|e| fdo::Error::Failed(e.to_string()))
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

    async fn approve_pair(&self, device_id: String, accept: bool) -> fdo::Result<bool> {
        Ok(self.node.approve_pair(&device_id, accept))
    }

    async fn approve_transfer(&self, transfer_id: String, accept: bool) -> fdo::Result<bool> {
        Ok(self.node.approve_transfer(&transfer_id, accept))
    }

    async fn pair_with(&self, uri_or_addr: String) -> fdo::Result<String> {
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
        serde_json::to_string(&serde_json::json!({ "device": paired, "sas_code": sas }))
            .map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    async fn unpair(&self, device_id: String) -> fdo::Result<bool> {
        self.node
            .unpair(&device_id)
            .await
            .map_err(|e| fdo::Error::Failed(e.to_string()))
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

    async fn send_media_control(&self, device_id: String, action: String) -> fdo::Result<()> {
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
        self.node
            .send_media_control(&device_id, parsed)
            .await
            .map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    async fn ring_device(&self, device_id: String, active: bool) -> fdo::Result<()> {
        self.node
            .send_ring(&device_id, active)
            .await
            .map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    async fn list_remote_apps(&self, device_id: String) -> fdo::Result<String> {
        let apps = self
            .node
            .request_app_list(&device_id)
            .await
            .map_err(|e| fdo::Error::Failed(e.to_string()))?;
        serde_json::to_string(&apps).map_err(|e| fdo::Error::Failed(e.to_string()))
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
            bitrate_mbps,
            max_fps,
            audio_buffer_ms,
            video_buffer_ms,
            no_decorations,
            desktop_mode,
            prefer_usb: self.prefer_usb.load(Ordering::Relaxed),
        };
        let (session_id, addr) = launch_app_stream_viewer(self.node.clone(), device_id, cfg)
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
