use std::net::SocketAddr;

use smartshare_core::{AppStreamRole, SmartShareNode};
use tokio::io::{copy_bidirectional, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::process::Command;
use tracing::{info, warn};

/// Opens an encrypted SmartShare AppStream QUIC tunnel to a paired Android phone,
/// exposes a local loopback TCP bridge, and launches a native low-latency Wayland viewer
/// (`mpv` or `ffplay`) in its own window (which niri tiles/floats seamlessly).
pub async fn launch_app_stream_viewer(
    node: SmartShareNode,
    device_id: String,
    package_name: Option<String>,
    width: u32,
    height: u32,
) -> Result<(String, SocketAddr), String> {
    let (session_id, mut quic_send, mut quic_recv) = node
        .open_app_stream(
            &device_id,
            package_name.clone(),
            width,
            height,
            240,
            true,
            AppStreamRole::Video,
        )
        .await
        .map_err(|e| e.to_string())?;

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| e.to_string())?;
    let local_addr = listener.local_addr().map_err(|e| e.to_string())?;

    let title = package_name
        .as_deref()
        .map(|p| format!("SmartShare — {p}"))
        .unwrap_or_else(|| "SmartShare — Phone Screen".to_string());

    let sid_clone = session_id.clone();
    tokio::spawn(async move {
        let mut child = spawn_viewer(local_addr, &title).await;
        if let Ok((mut tcp, _)) = listener.accept().await {
            let mut joined = tokio::io::join(&mut quic_recv, &mut quic_send);
            let _ = copy_bidirectional(&mut tcp, &mut joined).await;
            let _ = tcp.shutdown().await;
        }
        if let Some(mut proc_handle) = child.take() {
            let _ = proc_handle.wait().await;
        }
        let _ = node.stop_app_stream(&device_id, sid_clone).await;
    });

    info!(session_id = %session_id, addr = %local_addr, "AppStream viewer bridge active");
    Ok((session_id, local_addr))
}

async fn spawn_viewer(addr: SocketAddr, title: &str) -> Option<tokio::process::Child> {
    let url = format!("tcp://{addr}");
    if let Ok(child) = Command::new("mpv")
        .arg(format!("--title={title}"))
        .arg("--profile=low-latency")
        .arg("--untimed")
        .arg("--no-cache")
        .arg("--demuxer-lavf-format=h264")
        .arg("--demuxer-lavf-o=probesize=32768,analyzeduration=0")
        .arg(&url)
        .spawn()
    {
        return Some(child);
    }

    if let Ok(child) = Command::new("ffplay")
        .args([
            "-window_title",
            title,
            "-fflags",
            "nobuffer",
            "-flags",
            "low_delay",
            "-probesize",
            "32",
            "-analyzeduration",
            "0",
            "-framedrop",
            "-f",
            "h264",
        ])
        .arg(&url)
        .spawn()
    {
        return Some(child);
    }

    warn!("Neither mpv nor ffplay could be spawned; raw stream available at {url}");
    None
}
