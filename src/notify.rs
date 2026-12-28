use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use futures_lite::StreamExt;
use smartshare_core::{NotificationActionKind, SmartShareNode};
use tokio::process::Command;
use tracing::debug;
use zbus::{zvariant::Value, Connection, Proxy};

const FDO_NOTIF_DEST: &str = "org.freedesktop.Notifications";
const FDO_NOTIF_PATH: &str = "/org/freedesktop/Notifications";
const FDO_FM_DEST: &str = "org.freedesktop.FileManager1";
const FDO_FM_PATH: &str = "/org/freedesktop/FileManager1";

#[derive(Clone, Default)]
pub struct NotificationBridge {
    by_remote: Arc<Mutex<HashMap<(String, String), u32>>>,
    by_dbus: Arc<Mutex<HashMap<u32, (String, String)>>>,
    ignored_closes: Arc<Mutex<HashSet<u32>>>,
}

impl NotificationBridge {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn spawn_close_listener(&self, node: SmartShareNode) {
        let bridge = self.clone();
        tokio::spawn(async move {
            let Ok(conn) = Connection::session().await else {
                return;
            };
            let Ok(proxy) = Proxy::new(&conn, FDO_NOTIF_DEST, FDO_NOTIF_PATH, FDO_NOTIF_DEST).await
            else {
                return;
            };
            let Ok(mut stream) = proxy.receive_signal("NotificationClosed").await else {
                return;
            };
            while let Some(msg) = stream.next().await {
                let Ok((dbus_id, reason)): Result<(u32, u32), _> = msg.body().deserialize() else {
                    continue;
                };
                if bridge.ignored_closes.lock().unwrap().remove(&dbus_id) {
                    continue;
                }
                let remote = bridge.by_dbus.lock().unwrap().remove(&dbus_id);
                if let Some((dev_id, key)) = remote {
                    let mut rev = bridge.by_remote.lock().unwrap();
                    if rev.get(&(dev_id.clone(), key.clone())) == Some(&dbus_id) {
                        rev.remove(&(dev_id.clone(), key.clone()));
                    }
                    drop(rev);
                    // Reason 2 = dismissed by user (single close or Clear all); 3 = closed explicitly.
                    if reason == 2 || reason == 3 {
                        let node_c = node.clone();
                        tokio::spawn(async move {
                            let _ = node_c
                                .send_notification_action(
                                    &dev_id,
                                    key,
                                    NotificationActionKind::Dismiss,
                                )
                                .await;
                        });
                    }
                }
            }
        });
    }

    pub fn notify_phone(
        &self,
        device_id: String,
        remote_key: String,
        summary: String,
        body: String,
    ) {
        let bridge = self.clone();
        tokio::spawn(async move {
            let replaces_id = bridge
                .by_remote
                .lock()
                .unwrap()
                .get(&(device_id.clone(), remote_key.clone()))
                .copied()
                .unwrap_or(0);

            let Ok(conn) = Connection::session().await else {
                return;
            };
            let Ok(proxy) = Proxy::new(&conn, FDO_NOTIF_DEST, FDO_NOTIF_PATH, FDO_NOTIF_DEST).await
            else {
                return;
            };
            let actions: Vec<&str> = Vec::new();
            let mut hints: HashMap<&str, Value<'_>> = HashMap::new();
            hints.insert("desktop-entry", Value::from("org.smartshare.Desktop"));
            let res: Result<u32, _> = proxy
                .call(
                    "Notify",
                    &(
                        "SmartShare",
                        replaces_id,
                        "network-wireless",
                        summary.as_str(),
                        body.as_str(),
                        actions,
                        hints,
                        -1i32,
                    ),
                )
                .await;
            if let Ok(new_id) = res {
                bridge
                    .by_remote
                    .lock()
                    .unwrap()
                    .insert((device_id.clone(), remote_key.clone()), new_id);
                bridge
                    .by_dbus
                    .lock()
                    .unwrap()
                    .insert(new_id, (device_id, remote_key));
            }
        });
    }

    pub fn dismiss_from_phone(&self, device_id: &str, remote_key: &str) {
        let dbus_id = self
            .by_remote
            .lock()
            .unwrap()
            .remove(&(device_id.to_string(), remote_key.to_string()));
        let Some(id) = dbus_id else {
            return;
        };
        self.by_dbus.lock().unwrap().remove(&id);
        self.ignored_closes.lock().unwrap().insert(id);
        tokio::spawn(async move {
            if let Ok(conn) = Connection::session().await {
                if let Ok(proxy) =
                    Proxy::new(&conn, FDO_NOTIF_DEST, FDO_NOTIF_PATH, FDO_NOTIF_DEST).await
                {
                    let _: Result<(), _> = proxy.call("CloseNotification", &(id,)).await;
                }
            }
        });
    }
}

/// Opens a desktop notification via `notify-send`.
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

/// Highlights `path` inside the desktop file manager (Nautilus `FileManager1.ShowItems`),
/// never launching image viewers like Cap for the folder button.
pub async fn reveal_in_file_manager(path: &Path) {
    let uri = format!("file://{}", percent_encode(path));
    if let Ok(conn) = Connection::session().await {
        if let Ok(proxy) = Proxy::new(&conn, FDO_FM_DEST, FDO_FM_PATH, FDO_FM_DEST).await {
            let uris = vec![uri.as_str()];
            if proxy.call::<_, _, ()>("ShowItems", &(uris, "")).await.is_ok() {
                return;
            }
        }
    }
    if Command::new("nautilus")
        .arg("--select")
        .arg(path)
        .spawn()
        .is_ok()
    {
        return;
    }
    if let Some(parent) = path.parent() {
        let _ = Command::new("xdg-open").arg(parent).spawn();
    }
}

fn percent_encode(path: &Path) -> String {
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
            .arg("File received & copied")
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
                reveal_in_file_manager(&saved_path).await;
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
