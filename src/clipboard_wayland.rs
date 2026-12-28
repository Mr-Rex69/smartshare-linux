use std::process::Stdio;
use std::time::Duration;

use smartshare_core::{ClipboardContent, ClipboardPayload, SmartShareNode};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tracing::{debug, warn};

/// Writes a received `ClipboardPayload` to the Wayland clipboard via `wl-copy`.
pub async fn apply_remote_clipboard(payload: &ClipboardPayload) {
    let mut cmd = Command::new("wl-copy");
    let bytes = match &payload.content {
        ClipboardContent::Text { text } => {
            cmd.arg("--type").arg("text/plain;charset=utf-8");
            text.as_bytes().to_vec()
        }
        ClipboardContent::Image { mime, .. } => {
            let Some(data) = payload.decoded_image_bytes() else {
                warn!("Failed to decode incoming clipboard image");
                return;
            };
            cmd.arg("--type").arg(mime);
            data
        }
    };

    cmd.stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    match cmd.spawn() {
        Ok(mut child) => {
            if let Some(mut stdin) = child.stdin.take() {
                if let Err(e) = stdin.write_all(&bytes).await {
                    warn!("wl-copy write failed: {e}");
                }
            }
            let _ = child.wait().await;
            debug!("Applied remote clipboard update ({} bytes)", bytes.len());
        }
        Err(e) => warn!("Failed to spawn wl-copy: {e}"),
    }
}

/// Polls the Wayland clipboard (text and PNG images) and broadcasts changes to paired devices.
/// Uses `SmartShareNode::mark_local_clipboard_seen` to prevent echo loops.
pub fn spawn_wayland_clipboard_watcher(node: SmartShareNode) {
    tokio::spawn(async move {
        let mut last_hash = String::new();
        let mut interval = tokio::time::interval(Duration::from_millis(750));
        loop {
            interval.tick().await;
            if node.paired_devices().await.is_empty() {
                continue;
            }
            let payload_opt = read_wayland_clipboard(node.identity().device_id.clone()).await;
            let Some(payload) = payload_opt else {
                continue;
            };
            if payload.sha256 == last_hash {
                continue;
            }
            last_hash = payload.sha256.clone();

            if !node.mark_local_clipboard_seen(&payload.sha256) {
                continue;
            }

            let devices = node.paired_devices().await;
            for dev in devices {
                if !dev.sync_clipboard {
                    continue;
                }
                let node_c = node.clone();
                let payload_c = payload.clone();
                let dev_id = dev.device_id.clone();
                tokio::spawn(async move {
                    if let Err(e) = node_c.send_clipboard(&dev_id, payload_c).await {
                        debug!("Clipboard sync to {dev_id} skipped: {e}");
                    }
                });
            }
        }
    });
}

async fn read_wayland_clipboard(device_id: String) -> Option<ClipboardPayload> {
    let types_out = Command::new("wl-paste")
        .arg("--list-types")
        .output()
        .await
        .ok()?;
    if !types_out.status.success() {
        return None;
    }
    let types = String::from_utf8_lossy(&types_out.stdout);

    // Prefer image/png if an image was just copied.
    if types.lines().any(|l| l.trim() == "image/png") {
        let img = Command::new("wl-paste")
            .arg("--no-newline")
            .arg("--type")
            .arg("image/png")
            .output()
            .await
            .ok()?;
        if img.status.success() && !img.stdout.is_empty() && img.stdout.len() <= 20 * 1024 * 1024 {
            return Some(ClipboardPayload::image("image/png", &img.stdout, device_id));
        }
    }

    if types
        .lines()
        .any(|l| matches!(l.trim(), "text/plain" | "text/plain;charset=utf-8" | "UTF8_STRING"))
    {
        let txt = Command::new("wl-paste")
            .arg("--no-newline")
            .arg("--type")
            .arg("text/plain")
            .output()
            .await
            .ok()?;
        if txt.status.success() && !txt.stdout.is_empty() && txt.stdout.len() <= 2 * 1024 * 1024 {
            let s = String::from_utf8_lossy(&txt.stdout).into_owned();
            return Some(ClipboardPayload::text(s, device_id));
        }
    }
    None
}
