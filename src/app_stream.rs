use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use smartshare_core::{AppStreamRole, SmartShareNode};
use tokio::io::{copy_bidirectional, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio::task::JoinHandle;
use tracing::{info, warn};

pub type ForwardMap = Arc<Mutex<HashMap<u16, JoinHandle<()>>>>;

#[derive(Debug, Clone)]
pub struct StreamLaunchConfig {
    pub package_name: Option<String>,
    pub width: u32,
    pub height: u32,
    pub bitrate_mbps: u32,
    pub max_fps: u32,
    pub audio_buffer_ms: u32,
    pub video_buffer_ms: u32,
    pub no_decorations: bool,
    pub desktop_mode: bool,
}

/// Starts a local TCP listener on `127.0.0.1:<port>` that forwards each accepted connection
/// over a dedicated encrypted SmartShare QUIC `SocketTunnel` to `localabstract:<socket_name>` on Android.
pub async fn start_socket_forwarder(
    node: SmartShareNode,
    forwards: ForwardMap,
    device_id: String,
    local_port: u16,
    socket_name: String,
) -> Result<u16, String> {
    if let Some(old) = forwards.lock().unwrap().remove(&local_port) {
        old.abort();
    }

    let listener = TcpListener::bind(("127.0.0.1", local_port))
        .await
        .map_err(|e| format!("bind 127.0.0.1:{local_port} failed: {e}"))?;
    let bound_port = listener.local_addr().map_err(|e| e.to_string())?.port();
    info!(port = bound_port, socket = %socket_name, "Socket forwarder listening");

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut tcp, _)) = listener.accept().await else {
                break;
            };
            let _ = tcp.set_nodelay(true);
            let node_c = node.clone();
            let dev_c = device_id.clone();
            let sock_c = socket_name.clone();
            tokio::spawn(async move {
                match node_c.open_socket_tunnel(&dev_c, &sock_c).await {
                    Ok((_tid, mut q_send, mut q_recv)) => {
                        let mut joined = tokio::io::join(&mut q_recv, &mut q_send);
                        let _ = copy_bidirectional(&mut tcp, &mut joined).await;
                        let _ = tcp.shutdown().await;
                    }
                    Err(e) => {
                        warn!(socket = %sock_c, "SocketTunnel open failed: {e}");
                    }
                }
            });
        }
    });

    forwards.lock().unwrap().insert(bound_port, handle);
    Ok(bound_port)
}

pub fn stop_socket_forwarder(forwards: &ForwardMap, local_port: u16) -> bool {
    if let Some(handle) = forwards.lock().unwrap().remove(&local_port) {
        handle.abort();
        true
    } else {
        false
    }
}

fn find_scrcpy_paths() -> Option<(PathBuf, PathBuf, PathBuf)> {
    let home = std::env::var_os("HOME")?;
    let base = PathBuf::from(home).join(".local");
    let scrcpy_bin = base.join("share/smartshare/scrcpy/scrcpy");
    let scrcpy_srv = base.join("share/smartshare/scrcpy/scrcpy-server");
    let shim = base.join("bin/smartshare-adb-shim");
    if scrcpy_bin.is_file() && shim.is_file() {
        Some((scrcpy_bin, scrcpy_srv, shim))
    } else {
        None
    }
}

/// Launches an interactive Chromebook-style Android App window (or full-screen mirror).
/// Tuned for smooth Wi-Fi streaming with configurable bitrate, FPS, audio/video jitter buffers,
/// clean borderless single-app mode (`--no-vd-system-decorations`), and drag-and-drop push.
pub async fn launch_app_stream_viewer(
    node: SmartShareNode,
    device_id: String,
    cfg: StreamLaunchConfig,
) -> Result<(String, SocketAddr), String> {
    if let Some((scrcpy_bin, scrcpy_srv, shim)) = find_scrcpy_paths() {
        let title = cfg
            .package_name
            .as_deref()
            .map(|p| format!("SmartShare — {p}"))
            .unwrap_or_else(|| "SmartShare — Phone Screen".to_string());

        let mut cmd = Command::new(&scrcpy_bin);
        cmd.env("ADB", &shim)
            .env("SMARTSHARE_DEVICE_ID", &device_id)
            .env("SCRCPY_SERVER_PATH", &scrcpy_srv)
            .args([
                "-s",
                &device_id,
                "--force-adb-forward",
                "--no-cleanup",
                "--no-power-on",
                "--port=27183:27283",
                &format!("--video-bit-rate={}M", cfg.bitrate_mbps.max(1)),
                &format!("--max-fps={}", cfg.max_fps.max(15)),
                "--audio-bit-rate=64K",
                &format!("--audio-buffer={}", cfg.audio_buffer_ms),
                &format!("--video-buffer={}", cfg.video_buffer_ms),
                &format!("--window-title={title}"),
            ]);

        if let Some(pkg) = &cfg.package_name {
            cmd.args([
                &format!("--new-display={}x{}/240", cfg.width, cfg.height),
                "--flex-display",
                "--no-vd-destroy-content",
                &format!("--start-app={pkg}"),
            ]);
            if cfg.no_decorations {
                cmd.arg("--no-vd-system-decorations");
            }
            if cfg.desktop_mode {
                cmd.arg("--vd-desktop-mode");
            }
        } else {
            let max_dim = cfg.width.max(cfg.height);
            cmd.arg(format!("--max-size={max_dim}"));
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to spawn scrcpy: {e}"))?;
        let pid = child.id().unwrap_or(0);
        tokio::spawn(async move {
            let _ = child.wait().await;
        });
        info!(
            device_id = %device_id,
            pid = pid,
            bitrate_mbps = cfg.bitrate_mbps,
            max_fps = cfg.max_fps,
            "Interactive scrcpy-over-QUIC session spawned"
        );
        return Ok((format!("scrcpy-pid-{pid}"), "127.0.0.1:27183".parse().unwrap()));
    }

    // Fallback: view-only raw H.264 stream via mpv / ffplay.
    let (session_id, mut quic_send, mut quic_recv) = node
        .open_app_stream(
            &device_id,
            cfg.package_name.clone(),
            cfg.width,
            cfg.height,
            240,
            false,
            AppStreamRole::Video,
        )
        .await
        .map_err(|e| e.to_string())?;

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| e.to_string())?;
    let local_addr = listener.local_addr().map_err(|e| e.to_string())?;

    let title = cfg
        .package_name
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

    info!(session_id = %session_id, addr = %local_addr, "AppStream viewer bridge active (fallback)");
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

    warn!("Neither scrcpy, mpv, nor ffplay could be spawned; raw stream available at {url}");
    None
}
