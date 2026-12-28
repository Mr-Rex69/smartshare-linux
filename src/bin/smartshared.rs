use std::net::SocketAddr;
use std::path::PathBuf;

use clap::Parser;
use smartshare_core::{NodeConfig, NodeEvent, SmartShareNode};
use smartshare_linux::clipboard_wayland::{apply_remote_clipboard, spawn_wayland_clipboard_watcher};
use smartshare_linux::dbus_api::SmartShareDbusService;
use smartshare_linux::notify::{notify_file_received, notify_simple};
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
    let dbus_service = SmartShareDbusService { node: node.clone() };
    let _dbus_conn = connection::Builder::session()?
        .name(DBUS_NAME)?
        .serve_at(DBUS_PATH, dbus_service)?
        .build()
        .await?;
    info!(name = DBUS_NAME, path = DBUS_PATH, "D-Bus service active");

    // Start Wayland clipboard watcher.
    spawn_wayland_clipboard_watcher(node.clone());

    // Handle node events -> OS clipboard & desktop notifications.
    let mut events = node.subscribe();
    tokio::spawn(async move {
        loop {
            match events.recv().await {
                Ok(NodeEvent::Paired { device, sas_code }) => {
                    notify_simple(
                        "Device paired",
                        &format!("{} ({}) — SAS {sas_code}", device.name, device.os),
                    );
                }
                Ok(NodeEvent::PairingRequested { device, sas_code, .. }) => {
                    notify_simple(
                        "Pairing requested",
                        &format!("{} ({}) — code {sas_code}", device.name, device.os),
                    );
                }
                Ok(NodeEvent::ClipboardReceived { payload, from_name, .. }) => {
                    info!(from = %from_name, "Applying incoming clipboard update");
                    apply_remote_clipboard(&payload).await;
                }
                Ok(NodeEvent::FileReceived {
                    relative_path,
                    saved_path,
                    size,
                    ..
                }) => {
                    info!(path = %saved_path.display(), "File received");
                    notify_file_received(relative_path, saved_path, size);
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
