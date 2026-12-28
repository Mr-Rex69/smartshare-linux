use smartshare_core::{ClipboardPayload, MediaAction, SmartShareNode};
use tokio::process::Command;
use tracing::{debug, info, warn};

use crate::clipboard_wayland::apply_remote_clipboard;
use crate::notify::NotificationBridge;

/// Handles incoming URL Handoff from a paired phone (validates http/https scheme first).
pub fn handle_handoff_url(from_name: String, url: String, title: Option<String>) {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        warn!(url = %url, "Blocked Handoff URL with non-HTTP(S) scheme");
        return;
    }

    tokio::spawn(async move {
        let heading = title
            .as_deref()
            .filter(|t| !t.trim().is_empty())
            .unwrap_or("Handoff from phone");
        let output = Command::new("notify-send")
            .arg("--app-name=SmartShare")
            .arg("--action=open=Open Link")
            .arg(format!("{heading} ({from_name})"))
            .arg(&url)
            .output()
            .await;

        if let Ok(out) = out_action(output) {
            if out == "open" {
                let _ = Command::new("xdg-open").arg(&url).spawn();
            }
        }
    });
}

/// Shows an incoming phone notification in-place (`replaces_id`) and auto-copies 2FA OTPs.
#[allow(clippy::too_many_arguments)]
pub fn handle_notification(
    node: SmartShareNode,
    bridge: NotificationBridge,
    from_device_id: String,
    from_name: String,
    id: String,
    app_name: String,
    title: String,
    body: String,
    otp_code: Option<String>,
) {
    tokio::spawn(async move {
        if let Some(code) = otp_code {
            let payload = ClipboardPayload::text(code.clone(), node.identity().device_id.clone());
            node.mark_local_clipboard_seen(&payload.sha256);
            apply_remote_clipboard(&payload).await;
            info!(code = %code, app = %app_name, "Auto-copied 2FA OTP to clipboard");
            bridge.notify_phone(
                from_device_id,
                id,
                format!("Copied OTP {code} ({app_name})"),
                format!("{title}: {body}"),
            );
            return;
        }

        let summary = if title.is_empty() {
            format!("{app_name} ({from_name})")
        } else {
            format!("[{app_name}] {title}")
        };
        bridge.notify_phone(from_device_id, id, summary, body);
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

fn out_action(output: std::io::Result<std::process::Output>) -> Result<String, ()> {
    let out = output.map_err(|_| ())?;
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}
