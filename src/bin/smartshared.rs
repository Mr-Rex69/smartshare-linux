use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use clap::Parser;
use smartshare_core::{
    ClipboardContent, NodeConfig, NodeEvent, NotificationActionKind, QuickShareDiscovery,
    SmartShareNode,
};
use smartshare_linux::clipboard_wayland::{
    apply_remote_clipboard, copy_received_file_to_clipboard, spawn_wayland_clipboard_watcher,
};
use smartshare_linux::continuity::{
    handle_handoff_url, handle_media_control, handle_notification, handle_ring,
};
use smartshare_linux::dbus_api::{RecentReceivedItem, RecentReceivedList, SmartShareDbusService};
use smartshare_linux::notify::{notify_file_received, notify_simple, NotificationBridge};
use smartshare_linux::{DBUS_NAME, DBUS_PATH};
use tracing::{error, info, warn};
use zbus::connection;

#[derive(Debug, Parser)]
#[command(name = "smartshared", about = "SmartShare background daemon for Linux")]
struct Args {
    /// QUIC listen address (default: 0.0.0.0:49200)
    #[arg(long, default_value = "0.0.0.0:49200")]
    bind: SocketAddr,

    /// Optional custom config directory
    #[arg(long)]
    config_dir: Option<PathBuf>,

    /// Optional custom receive directory (default: ~/Downloads/SmartShare)
    #[arg(long)]
    receive_dir: Option<PathBuf>,

    /// Optional device display name
    #[arg(long)]
    name: Option<String>,

    /// Disable mDNS LAN advertisement/discovery
    #[arg(long)]
    no_mdns: bool,

    /// Start with incoming pairing enabled
    #[arg(long)]
    accept_pairs: bool,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    let args = Args::parse();
    let mut cfg = NodeConfig::desktop_default();
    cfg.bind_addr = args.bind;
    cfg.device_name = args.name;
    cfg.enable_mdns = !args.no_mdns;
    cfg.accept_incoming_pairs = args.accept_pairs;
    if let Some(dir) = args.config_dir {
        cfg.config_dir = dir;
    }
    if let Some(dir) = args.receive_dir {
        cfg.receive_dir = Some(dir);
    }

    let node = SmartShareNode::start(cfg).await?;
    let quickshare = if !args.no_mdns {
        QuickShareDiscovery::start().ok()
    } else {
        None
    };
    let recent_received: RecentReceivedList = Arc::new(Mutex::new(VecDeque::with_capacity(12)));
    let dbus_service = SmartShareDbusService {
        node: node.clone(),
        quickshare,
        forwards: Arc::new(Mutex::new(HashMap::new())),
        prefer_usb: Arc::new(AtomicBool::new(true)),
        recent_received: recent_received.clone(),
    };
    let _dbus_conn = connection::Builder::session()?
        .name(DBUS_NAME)?
        .serve_at(DBUS_PATH, dbus_service)?
        .build()
        .await?;
    info!(name = DBUS_NAME, path = DBUS_PATH, "D-Bus service active");

    spawn_wayland_clipboard_watcher(node.clone());
    let notif_bridge = NotificationBridge::new();
    notif_bridge.spawn_close_listener(node.clone());

    let mut events = node.subscribe();
    let node_ev = node.clone();
    let recent_ev = recent_received.clone();
    let bridge_ev = notif_bridge.clone();
    tokio::spawn(async move {
        let push_recent = |item: RecentReceivedItem| {
            let mut q = recent_ev.lock().unwrap();
            q.retain(|x| x.path != item.path);
            q.push_front(item);
            while q.len() > 12 {
                q.pop_back();
            }
        };
        loop {
            match events.recv().await {
                Ok(NodeEvent::Paired { device, sas_code }) => {
                    notify_simple(
                        "Device paired",
                        &format!("{} ({}) — SAS {sas_code}", device.name, device.os),
                    );
                }
                Ok(NodeEvent::PairingRequested {
                    device, sas_code, ..
                }) => {
                    notify_simple(
                        "Pairing requested",
                        &format!(
                            "{} ({}) — SAS {sas_code}. Run: smartshare-cli accept-pair {}",
                            device.name, device.os, device.device_id
                        ),
                    );
                }
                Ok(NodeEvent::TransferOffered {
                    transfer_id,
                    from_name,
                    file_count,
                    auto_accepted,
                    ..
                }) if !auto_accepted => {
                    notify_simple(
                        "Incoming transfer request",
                        &format!(
                            "{from_name} wants to send {file_count} file(s). Run: smartshare-cli accept-tx {transfer_id}"
                        ),
                    );
                }
                Ok(NodeEvent::ClipboardReceived {
                    payload, from_name, ..
                }) => {
                    info!(from = %from_name, "Applying incoming clipboard update");
                    apply_remote_clipboard(&payload).await;
                    if matches!(payload.content, ClipboardContent::Image { .. }) {
                        if let Some(bytes) = payload.decoded_image_bytes() {
                            let clip_dir = std::env::temp_dir().join("smartshare-clip");
                            let _ = std::fs::create_dir_all(&clip_dir);
                            let clip_path = clip_dir.join("phone-clipboard.png");
                            if std::fs::write(&clip_path, &bytes).is_ok() {
                                push_recent(RecentReceivedItem {
                                    label: format!("Clipboard image from {from_name}"),
                                    path: clip_path.to_string_lossy().to_string(),
                                    size: bytes.len() as u64,
                                    kind: "image".into(),
                                });
                            }
                        }
                    }
                }
                Ok(NodeEvent::FileReceived {
                    relative_path,
                    saved_path,
                    size,
                    ..
                }) => {
                    info!(path = %saved_path.display(), "File received");
                    let label = saved_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(&relative_path)
                        .to_string();
                    push_recent(RecentReceivedItem {
                        label,
                        path: saved_path.to_string_lossy().to_string(),
                        size,
                        kind: "file".into(),
                    });
                    let node_clip = node_ev.clone();
                    let path_clip = saved_path.clone();
                    tokio::spawn(async move {
                        copy_received_file_to_clipboard(&node_clip, &path_clip).await;
                    });
                    notify_file_received(relative_path, saved_path, size);
                }
                Ok(NodeEvent::HandoffUrlReceived {
                    from_name,
                    url,
                    title,
                    ..
                }) => {
                    handle_handoff_url(from_name, url, title);
                }
                Ok(NodeEvent::NotificationReceived {
                    from_device_id,
                    from_name,
                    id,
                    app_name,
                    title,
                    body,
                    otp_code,
                    ..
                }) => {
                    handle_notification(
                        node_ev.clone(),
                        bridge_ev.clone(),
                        from_device_id,
                        from_name,
                        id,
                        app_name,
                        title,
                        body,
                        otp_code,
                    );
                }
                Ok(NodeEvent::NotificationActionReceived {
                    from_device_id,
                    id,
                    action: NotificationActionKind::Dismiss,
                }) => {
                    bridge_ev.dismiss_from_phone(&from_device_id, &id);
                }
                Ok(NodeEvent::MediaControlReceived { action, .. }) => {
                    handle_media_control(action);
                }
                Ok(NodeEvent::RingRequested {
                    from_name, active, ..
                }) => {
                    handle_ring(&from_name, active);
                }
                Ok(NodeEvent::Error(msg)) => {
                    warn!("SmartShare error: {msg}");
                }
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    warn!("Event listener lagged by {n} events");
                }
                Err(_) => break,
            }
        }
    });

    info!("smartshared running — press Ctrl-C to stop");
    tokio::signal::ctrl_c().await?;
    info!("Shutting down smartshared");
    node.shutdown();
    if let Err(e) = std::io::Write::flush(&mut std::io::stdout()) {
        error!("stdout flush error: {e}");
    }
    Ok(())
}
