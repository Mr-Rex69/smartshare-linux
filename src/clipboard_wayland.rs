use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use smartshare_core::{ClipboardContent, ClipboardPayload, SmartShareNode};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tracing::{debug, warn};

/// Writes raw bytes with a specific MIME type to the Wayland clipboard via `wl-copy`.
async fn run_wl_copy(mime: &str, bytes: &[u8]) {
    let mut cmd = Command::new("wl-copy");
    cmd.arg("--type")
        .arg(mime)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    match cmd.spawn() {
        Ok(mut child) => {
            if let Some(mut stdin) = child.stdin.take() {
                if let Err(e) = stdin.write_all(bytes).await {
                    warn!("wl-copy write failed: {e}");
                }
            }
            let _ = child.wait().await;
            debug!("Applied Wayland clipboard ({mime}, {} bytes)", bytes.len());
        }
        Err(e) => warn!("Failed to spawn wl-copy: {e}"),
    }
}

/// Writes a received `ClipboardPayload` to the Wayland clipboard via `wl-copy`.
pub async fn apply_remote_clipboard(payload: &ClipboardPayload) {
    match &payload.content {
        ClipboardContent::Text { text } => {
            run_wl_copy("text/plain;charset=utf-8", text.as_bytes()).await;
        }
        ClipboardContent::Image { mime, .. } => {
            let Some(data) = payload.decoded_image_bytes() else {
                warn!("Failed to decode incoming clipboard image");
                return;
            };
            run_wl_copy(mime, &data).await;
        }
    }
}

/// Auto-copies a file received from the phone (drag-and-drop or Share) directly to Wayland clipboard:
/// - Images <= 20 MiB are converted to PNG (`image/png`) for universal paste into Chrome/Discord/editors.
/// - Other files are copied as `text/uri-list` (`file:///...`) so Ctrl+V pastes the file into Files/apps.
pub async fn copy_received_file_to_clipboard(node: &SmartShareNode, saved_path: &Path) {
    let Ok(meta) = tokio::fs::metadata(saved_path).await else {
        return;
    };
    let ext = saved_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    let is_image = matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp"
    );

    if is_image && meta.len() > 0 && meta.len() <= 20 * 1024 * 1024 {
        let png_bytes = if ext == "png" {
            tokio::fs::read(saved_path).await.ok()
        } else {
            let path_str = saved_path.to_string_lossy().to_string();
            Command::new("python3")
                .args([
                    "-c",
                    "import io, sys; from PIL import Image; im = Image.open(sys.argv[1]); buf = io.BytesIO(); im.save(buf, format='PNG'); sys.stdout.buffer.write(buf.getvalue())",
                    &path_str,
                ])
                .output()
                .await
                .ok()
                .filter(|o| o.status.success() && !o.stdout.is_empty())
                .map(|o| o.stdout)
        };

        if let Some(bytes) = png_bytes {
            let payload = ClipboardPayload::image("image/png", &bytes, node.identity().device_id.clone());
            node.mark_local_clipboard_seen(&payload.sha256);
            run_wl_copy("image/png", &bytes).await;
            return;
        }
    }

    let uri = format!("file://{}\r\n", percent_encode_path(saved_path));
    run_wl_copy("text/uri-list", uri.as_bytes()).await;
}

fn percent_encode_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let mut out = String::with_capacity(raw.len());
    for b in raw.as_bytes() {
        let ch = *b as char;
        if ch.is_ascii_alphanumeric() || matches!(ch, '/' | '-' | '_' | '.' | '~') {
            out.push(ch);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Immediately reads the current Wayland clipboard and pushes it to `device_id`.
pub async fn sync_clipboard_now(node: &SmartShareNode, device_id: &str) -> Result<String, String> {
    let payload = read_wayland_clipboard(node.identity().device_id.clone())
        .await
        .ok_or_else(|| "Desktop clipboard is empty (or non-text/image)".to_string())?;
    let kind = match &payload.content {
        ClipboardContent::Text { .. } => "text",
        ClipboardContent::Image { .. } => "image",
    };
    node.mark_local_clipboard_seen(&payload.sha256);
    node.send_clipboard(device_id, payload)
        .await
        .map_err(|e| e.to_string())?;
    Ok(kind.to_string())
}

/// Polls the Wayland clipboard (text and images) and broadcasts changes to paired devices.
/// Uses `SmartShareNode::mark_local_clipboard_seen` to prevent echo loops.
pub fn spawn_wayland_clipboard_watcher(node: SmartShareNode) {
    tokio::spawn(async move {
        let mut last_hash = String::new();
        let mut interval = tokio::time::interval(Duration::from_millis(750));
        loop {
            interval.tick().await;
            let devices = node.paired_devices().await;
            if devices.is_empty() {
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
    let types_str = String::from_utf8_lossy(&types_out.stdout);
    let types: Vec<&str> = types_str.lines().map(str::trim).filter(|s| !s.is_empty()).collect();

    // Do not treat local file-manager copy (`text/uri-list`) as plain text clipboard sync.
    if types.contains(&"text/uri-list") && !types.iter().any(|t| t.starts_with("image/")) {
        return None;
    }

    for img_mime in ["image/png", "image/jpeg", "image/webp"] {
        if types.contains(&img_mime) {
            let img = Command::new("wl-paste")
                .arg("--no-newline")
                .arg("--type")
                .arg(img_mime)
                .output()
                .await
                .ok()?;
            if img.status.success() && !img.stdout.is_empty() && img.stdout.len() <= 20 * 1024 * 1024 {
                return Some(ClipboardPayload::image(img_mime, &img.stdout, device_id));
            }
        }
    }

    for text_mime in ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING"] {
        if types.contains(&text_mime) {
            let txt = Command::new("wl-paste")
                .arg("--no-newline")
                .arg("--type")
                .arg(text_mime)
                .output()
                .await
                .ok()?;
            if txt.status.success() && !txt.stdout.is_empty() && txt.stdout.len() <= 2 * 1024 * 1024 {
                let s = String::from_utf8_lossy(&txt.stdout).into_owned();
                return Some(ClipboardPayload::text(s, device_id));
            }
        }
    }
    None
}
