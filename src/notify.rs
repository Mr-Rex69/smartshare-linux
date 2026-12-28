use std::path::PathBuf;

use tokio::process::Command;
use tracing::debug;

/// Displays a desktop notification via `notify-send` with optional Open / Folder / Copy actions.
pub fn notify_simple(summary: &str, body: &str) {
    let summary = summary.to_string();
    let body = body.to_string();
    tokio::spawn(async move {
        let _ = Command::new("notify-send")
            .arg("--app-name=SmartShare")
            .arg(&summary)
            .arg(&body)
            .output()
            .await;
    });
}

/// Shows a notification for a received file with interactive Open / Show in Folder / Copy Path actions.
pub fn notify_file_received(relative_path: String, saved_path: PathBuf, size: u64) {
    tokio::spawn(async move {
        let size_label = format_bytes(size);
        let body = format!("{relative_path} ({size_label})");
        let output = Command::new("notify-send")
            .arg("--app-name=SmartShare")
            .arg("--action=open=Open")
            .arg("--action=folder=Show in Folder")
            .arg("--action=copy=Copy Path")
            .arg("File received")
            .arg(&body)
            .output()
            .await;

        let Ok(out) = output else { return };
        let action = String::from_utf8_lossy(&out.stdout).trim().to_string();
        debug!(action = %action, "notification action clicked");
        match action.as_str() {
            "open" => {
                let _ = Command::new("xdg-open").arg(&saved_path).spawn();
            }
            "folder" => {
                if let Some(parent) = saved_path.parent() {
                    let _ = Command::new("xdg-open").arg(parent).spawn();
                }
            }
            "copy" => {
                let _ = Command::new("wl-copy")
                    .arg(saved_path.to_string_lossy().as_ref())
                    .spawn();
            }
            _ => {}
        }
    });
}

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GiB", b / GB)
    } else if b >= MB {
        format!("{:.2} MiB", b / MB)
    } else if b >= KB {
        format!("{:.1} KiB", b / KB)
    } else {
        format!("{bytes} B")
    }
}
