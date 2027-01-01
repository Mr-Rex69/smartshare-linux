use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use clap::Parser;
use smartshare_core::{
    CallState, ClipboardContent, NodeConfig, NodeEvent, NotificationActionKind,
    QuickShareDiscovery, SmartShareNode, TransferDirection,
};
use smartshare_linux::clipboard_wayland::{
    apply_remote_clipboard, copy_received_file_to_clipboard, spawn_wayland_clipboard_watcher,
};
use smartshare_linux::continuity::{
    handle_handoff_url, handle_media_control, handle_notification, handle_ring, ActiveCallSnapshot,
    CallAudioBridge,
};
use smartshare_linux::dbus_api::{
    record_peer_live, ActiveCallStore, BatterySnapshot, BatteryStore, PeerLiveMap, PeerProbeCache,
    PendingApprovals, PendingApprovalsStore, PendingPairEntry, PendingTransferEntry,
    RecentReceivedItem, RecentReceivedList, SmartShareDbusService,
};
use smartshare_linux::notify::{notify_file_received, notify_simple, NotificationBridge};
use smartshare_linux::{DBUS_NAME, DBUS_PATH};
use tokio::sync::Notify;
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

    let config_dir = cfg.config_dir.clone();
    let node = SmartShareNode::start(cfg).await?;
    let quickshare = if !args.no_mdns {
        QuickShareDiscovery::start().ok()
    } else {
        None
    };
    let recent_received: RecentReceivedList = Arc::new(Mutex::new(VecDeque::with_capacity(12)));
    let call_state: ActiveCallStore = Arc::new(Mutex::new(None));
    let pending_approvals: PendingApprovalsStore =
        Arc::new(Mutex::new(PendingApprovals::default()));
    let battery_by_device: BatteryStore = Arc::new(Mutex::new(HashMap::new()));
    let last_live_at: PeerLiveMap = Arc::new(Mutex::new(HashMap::new()));
    let last_probe: PeerProbeCache = Arc::new(Mutex::new(HashMap::new()));
    let last_unreach_warn: PeerLiveMap = Arc::new(Mutex::new(HashMap::new()));
    let call_audio = CallAudioBridge::with_config_dir(&config_dir);
    let active_cross_control = Arc::new(Mutex::new(None));
    let cc_exit_notify = Arc::new(Notify::new());
    let dbus_service = SmartShareDbusService {
        node: node.clone(),
        quickshare,
        forwards: Arc::new(Mutex::new(HashMap::new())),
        active_wifi: Arc::new(Mutex::new(HashMap::new())),
        active_cross_control: active_cross_control.clone(),
        cc_exit_notify: cc_exit_notify.clone(),
        call_state: call_state.clone(),
        call_audio: call_audio.clone(),
        pending_approvals: pending_approvals.clone(),
        battery_by_device: battery_by_device.clone(),
        last_live_at: last_live_at.clone(),
        last_probe: last_probe.clone(),
        last_unreach_warn,
        prefer_usb: Arc::new(AtomicBool::new(true)),
        display_dpi: Arc::new(AtomicU32::new(160)),
        flex_display: Arc::new(AtomicBool::new(true)),
        recent_received: recent_received.clone(),
    };
    let dbus_conn = connection::Builder::session()?
        .name(DBUS_NAME)?
        .serve_at(DBUS_PATH, dbus_service)?
        .build()
        .await?;
    info!(name = DBUS_NAME, path = DBUS_PATH, "D-Bus service active");

    // Emit CrossControlChanged when a spawned cross-control window exits on its own.
    {
        let conn_cc = dbus_conn.clone();
        let cc_ref = active_cross_control.clone();
        let cc_notify = cc_exit_notify.clone();
        tokio::spawn(async move {
            loop {
                cc_notify.notified().await;
                let payload = match cc_ref.lock().unwrap().as_ref() {
                    Some((dev_id, pid, port)) => serde_json::json!({
                        "active": true,
                        "device_id": dev_id,
                        "pid": pid,
                        "transport": if port.is_some() { "wifi" } else { "usb" }
                    })
                    .to_string(),
                    None => r#"{"active":false}"#.to_string(),
                };
                if let Ok(iface_ref) = conn_cc
                    .object_server()
                    .interface::<_, SmartShareDbusService>(DBUS_PATH)
                    .await
                {
                    let _ = SmartShareDbusService::cross_control_changed(
                        iface_ref.signal_emitter(),
                        &payload,
                    )
                    .await;
                }
            }
        });
    }

    spawn_wayland_clipboard_watcher(node.clone());
    let notif_bridge = NotificationBridge::new();
    notif_bridge.spawn_close_listener(node.clone());

    let mut events = node.subscribe();
    let node_ev = node.clone();
    let recent_ev = recent_received.clone();
    let call_ev = call_state.clone();
    let call_audio_ev = call_audio.clone();
    let approvals_ev = pending_approvals.clone();
    let battery_ev = battery_by_device.clone();
    let live_ev = last_live_at.clone();
    let probe_ev = last_probe.clone();
    let bridge_ev = notif_bridge.clone();
    let conn_ev = dbus_conn.clone();
    tokio::spawn(async move {
        let emit_iface = || {
            let conn = conn_ev.clone();
            async move {
                conn.object_server()
                    .interface::<_, SmartShareDbusService>(DBUS_PATH)
                    .await
                    .ok()
            }
        };
        let push_recent = |item: RecentReceivedItem| {
            let mut q = recent_ev.lock().unwrap();
            q.retain(|x| x.path != item.path);
            q.push_front(item);
            while q.len() > 12 {
                q.pop_back();
            }
        };
        let mut last_progress: HashMap<(String, usize), Instant> = HashMap::new();
        let mut last_peer_emit = Instant::now() - Duration::from_secs(10);
        let emit_devices_if_live_changed =
            |dev_id: &str| record_peer_live(&live_ev, &probe_ev, dev_id);
        loop {
            match events.recv().await {
                Ok(NodeEvent::PeerDiscovered(_)) => {
                    let now = Instant::now();
                    if now.duration_since(last_peer_emit) >= Duration::from_secs(2) {
                        last_peer_emit = now;
                        if let Some(iface) = emit_iface().await {
                            let _ =
                                SmartShareDbusService::devices_changed(iface.signal_emitter())
                                    .await;
                        }
                    }
                }
                Ok(NodeEvent::Paired { device, sas_code }) => {
                    let _ = record_peer_live(&live_ev, &probe_ev, &device.device_id);
                    {
                        let mut guard = approvals_ev.lock().unwrap();
                        guard.pairs.retain(|p| p.device_id != device.device_id);
                    }
                    if let Some(iface) = emit_iface().await {
                        let _ =
                            SmartShareDbusService::pending_approvals_changed(iface.signal_emitter())
                                .await;
                        let _ =
                            SmartShareDbusService::devices_changed(iface.signal_emitter()).await;
                    }
                    notify_simple(
                        "Device paired",
                        &format!("{} ({}) — SAS {sas_code}", device.name, device.os),
                    );
                }
                Ok(NodeEvent::PairingRequested {
                    device, sas_code, ..
                }) => {
                    let entry = PendingPairEntry {
                        device_id: device.device_id.clone(),
                        name: device.name.clone(),
                        os: device.os.clone(),
                        sas_code: sas_code.clone(),
                    };
                    {
                        let mut guard = approvals_ev.lock().unwrap();
                        guard.pairs.retain(|p| p.device_id != entry.device_id);
                        guard.pairs.push(entry.clone());
                    }
                    if let Some(iface) = emit_iface().await {
                        if let Ok(json) = serde_json::to_string(&entry) {
                            let _ = SmartShareDbusService::pairing_requested(
                                iface.signal_emitter(),
                                &json,
                            )
                            .await;
                        }
                        let _ =
                            SmartShareDbusService::pending_approvals_changed(iface.signal_emitter())
                                .await;
                    }
                    notify_simple(
                        "Pairing requested",
                        &format!(
                            "{} ({}) — SAS {sas_code}. Open SmartShare to approve.",
                            device.name, device.os
                        ),
                    );
                }
                Ok(NodeEvent::TransferOffered {
                    transfer_id,
                    from_device_id,
                    from_name,
                    file_count,
                    total_bytes,
                    auto_accepted,
                }) if !auto_accepted => {
                    if emit_devices_if_live_changed(&from_device_id) {
                        if let Some(iface) = emit_iface().await {
                            let _ =
                                SmartShareDbusService::devices_changed(iface.signal_emitter())
                                    .await;
                        }
                    }
                    let entry = PendingTransferEntry {
                        transfer_id: transfer_id.clone(),
                        from_device_id,
                        from_name: from_name.clone(),
                        file_count,
                        total_bytes,
                    };
                    {
                        let mut guard = approvals_ev.lock().unwrap();
                        guard.transfers.retain(|t| t.transfer_id != entry.transfer_id);
                        guard.transfers.push(entry.clone());
                    }
                    if let Some(iface) = emit_iface().await {
                        if let Ok(json) = serde_json::to_string(&entry) {
                            let _ = SmartShareDbusService::transfer_offered(
                                iface.signal_emitter(),
                                &json,
                            )
                            .await;
                        }
                        let _ =
                            SmartShareDbusService::pending_approvals_changed(iface.signal_emitter())
                                .await;
                    }
                    notify_simple(
                        "Incoming transfer request",
                        &format!(
                            "{from_name} wants to send {file_count} file(s). Open SmartShare to accept."
                        ),
                    );
                }
                Ok(NodeEvent::TransferProgress(progress)) => {
                    let finished = progress.bytes_done >= progress.total_bytes;
                    let key = (progress.transfer_id.clone(), progress.file_index);
                    let now = Instant::now();
                    if !finished {
                        if let Some(prev) = last_progress.get(&key) {
                            if now.duration_since(*prev) < Duration::from_millis(100) {
                                continue;
                            }
                        }
                        last_progress.insert(key, now);
                    } else {
                        last_progress.remove(&key);
                    }
                    let direction = match progress.direction {
                        TransferDirection::Send => "send",
                        TransferDirection::Receive => "receive",
                    };
                    let json = serde_json::json!({
                        "transfer_id": progress.transfer_id,
                        "file_index": progress.file_index,
                        "relative_path": progress.relative_path,
                        "bytes_done": progress.bytes_done,
                        "total_bytes": progress.total_bytes,
                        "direction": direction,
                    })
                    .to_string();
                    if let Some(iface) = emit_iface().await {
                        let _ = SmartShareDbusService::transfer_progress(
                            iface.signal_emitter(),
                            &json,
                        )
                        .await;
                    }
                }
                Ok(NodeEvent::TransferCompleted {
                    transfer_id,
                    file_count,
                    total_bytes,
                }) => {
                    last_progress.retain(|(tid, _), _| tid != &transfer_id);
                    let json = serde_json::json!({
                        "transfer_id": transfer_id,
                        "file_count": file_count,
                        "total_bytes": total_bytes,
                    })
                    .to_string();
                    if let Some(iface) = emit_iface().await {
                        let _ = SmartShareDbusService::transfer_completed(
                            iface.signal_emitter(),
                            &json,
                        )
                        .await;
                    }
                }
                Ok(NodeEvent::ClipboardReceived {
                    from_device_id,
                    payload,
                    from_name,
                    ..
                }) => {
                    if emit_devices_if_live_changed(&from_device_id) {
                        if let Some(iface) = emit_iface().await {
                            let _ =
                                SmartShareDbusService::devices_changed(iface.signal_emitter())
                                    .await;
                        }
                    }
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
                                if let Some(iface) = emit_iface().await {
                                    let _ = SmartShareDbusService::recent_received_changed(
                                        iface.signal_emitter(),
                                    )
                                    .await;
                                }
                            }
                        }
                    }
                }
                Ok(NodeEvent::FileReceived {
                    from_device_id,
                    relative_path,
                    saved_path,
                    size,
                    ..
                }) => {
                    if emit_devices_if_live_changed(&from_device_id) {
                        if let Some(iface) = emit_iface().await {
                            let _ =
                                SmartShareDbusService::devices_changed(iface.signal_emitter())
                                    .await;
                        }
                    }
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
                    if let Some(iface) = emit_iface().await {
                        let _ = SmartShareDbusService::recent_received_changed(
                            iface.signal_emitter(),
                        )
                        .await;
                    }
                    let node_clip = node_ev.clone();
                    let path_clip = saved_path.clone();
                    tokio::spawn(async move {
                        copy_received_file_to_clipboard(&node_clip, &path_clip).await;
                    });
                    notify_file_received(relative_path, saved_path, size);
                }
                Ok(NodeEvent::HandoffUrlReceived {
                    from_device_id,
                    from_name,
                    url,
                    title,
                    ..
                }) => {
                    if emit_devices_if_live_changed(&from_device_id) {
                        if let Some(iface) = emit_iface().await {
                            let _ =
                                SmartShareDbusService::devices_changed(iface.signal_emitter())
                                    .await;
                        }
                    }
                    handle_handoff_url(from_name, url, title);
                }
                Ok(NodeEvent::NotificationReceived {
                    from_device_id,
                    from_name,
                    id,
                    package_name,
                    app_name,
                    title,
                    body,
                    otp_code,
                    ..
                }) => {
                    if emit_devices_if_live_changed(&from_device_id) {
                        if let Some(iface) = emit_iface().await {
                            let _ =
                                SmartShareDbusService::devices_changed(iface.signal_emitter())
                                    .await;
                        }
                    }
                    handle_notification(
                        node_ev.clone(),
                        bridge_ev.clone(),
                        from_device_id,
                        from_name,
                        id,
                        package_name,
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
                    if emit_devices_if_live_changed(&from_device_id) {
                        if let Some(iface) = emit_iface().await {
                            let _ =
                                SmartShareDbusService::devices_changed(iface.signal_emitter())
                                    .await;
                        }
                    }
                    bridge_ev.dismiss_from_phone(&from_device_id, &id);
                }
                Ok(NodeEvent::MediaControlReceived {
                    from_device_id,
                    action,
                }) => {
                    if emit_devices_if_live_changed(&from_device_id) {
                        if let Some(iface) = emit_iface().await {
                            let _ =
                                SmartShareDbusService::devices_changed(iface.signal_emitter())
                                    .await;
                        }
                    }
                    handle_media_control(action);
                }
                Ok(NodeEvent::RingRequested {
                    from_device_id,
                    from_name,
                    active,
                    ..
                }) => {
                    if emit_devices_if_live_changed(&from_device_id) {
                        if let Some(iface) = emit_iface().await {
                            let _ =
                                SmartShareDbusService::devices_changed(iface.signal_emitter())
                                    .await;
                        }
                    }
                    handle_ring(&from_name, active);
                }
                Ok(NodeEvent::BatteryStatusReceived {
                    from_device_id,
                    level,
                    charging,
                    timestamp_ms,
                    ..
                }) => {
                    let live_changed = emit_devices_if_live_changed(&from_device_id);
                    let snap = BatterySnapshot {
                        device_id: from_device_id.clone(),
                        level,
                        charging,
                        timestamp_ms,
                        source: "wifi".into(),
                        stale: false,
                    };
                    battery_ev
                        .lock()
                        .unwrap()
                        .insert(from_device_id, snap.clone());
                    if let Some(iface) = emit_iface().await {
                        if live_changed {
                            let _ =
                                SmartShareDbusService::devices_changed(iface.signal_emitter())
                                    .await;
                        }
                        if let Ok(json) = serde_json::to_string(&snap) {
                            let _ = SmartShareDbusService::phone_battery_changed(
                                iface.signal_emitter(),
                                &json,
                            )
                            .await;
                        }
                    }
                }
                Ok(NodeEvent::CallEventReceived {
                    from_device_id,
                    from_name,
                    state,
                    caller_name,
                    caller_number,
                    timestamp_ms,
                }) => {
                    let live_changed = emit_devices_if_live_changed(&from_device_id);
                    let call_json = if state == CallState::Ended {
                        call_audio_ev.stop();
                        *call_ev.lock().unwrap() = None;
                        "null".to_string()
                    } else {
                        let prev_state = call_ev.lock().unwrap().as_ref().map(|c| c.state);
                        if state == CallState::Ringing && prev_state.is_none() {
                            call_audio_ev.prepare_for_ringing(from_name.clone());
                        } else if state == CallState::Active && prev_state != Some(CallState::Active)
                        {
                            call_audio_ev.start_for_device(from_name.clone());
                        }
                        let snap = ActiveCallSnapshot {
                            device_id: from_device_id.clone(),
                            device_name: from_name.clone(),
                            state,
                            caller_name: caller_name.clone(),
                            caller_number: caller_number.clone(),
                            timestamp_ms,
                        };
                        let json = serde_json::to_string(&snap).unwrap_or_else(|_| "null".into());
                        *call_ev.lock().unwrap() = Some(snap);
                        json
                    };
                    if let Some(iface) = emit_iface().await {
                        if live_changed {
                            let _ =
                                SmartShareDbusService::devices_changed(iface.signal_emitter())
                                    .await;
                        }
                        let _ = SmartShareDbusService::call_state_changed(
                            iface.signal_emitter(),
                            &call_json,
                        )
                        .await;
                    }
                    bridge_ev.notify_call(
                        from_device_id,
                        from_name,
                        state,
                        caller_name,
                        caller_number,
                    );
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
    call_audio.stop_blocking_cleanup();
    node.shutdown();
    if let Err(e) = std::io::Write::flush(&mut std::io::stdout()) {
        error!("stdout flush error: {e}");
    }
    Ok(())
}
