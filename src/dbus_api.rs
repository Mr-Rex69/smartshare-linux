use std::net::SocketAddr;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use smartshare_core::{ClipboardPayload, PairingUri, SmartShareNode};
use zbus::{fdo, interface};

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

pub struct SmartShareDbusService {
    pub node: SmartShareNode,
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

    async fn get_receive_dir(&self) -> fdo::Result<String> {
        Ok(self.node.receive_dir().await.to_string_lossy().to_string())
    }

    async fn set_receive_dir(&self, path: String) -> fdo::Result<()> {
        self.node
            .set_receive_dir(PathBuf::from(path))
            .await
            .map_err(|e| fdo::Error::Failed(e.to_string()))
    }
}
