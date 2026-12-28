use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use smartshare_core::{AppStreamRole, SmartShareNode};
use tokio::io::{copy_bidirectional_with_sizes, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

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
    pub prefer_usb: bool,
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
        let mut next_seq: u64 = 0;
        loop {
            let Ok((mut tcp, _)) = listener.accept().await else {
                break;
            };
            let _ = tcp.set_nodelay(true);
            let seq = next_seq;
            next_seq = next_seq.saturating_add(1);
            // Open and write the QUIC SocketTunnel prelude sequentially before spawning
            // the data pump so video (0), audio (1), and control (2) never swap order.
            match node.open_socket_tunnel_seq(&device_id, &socket_name, seq).await {
                Ok((_tid, mut q_send, mut q_recv)) => {
                    let sock_c = socket_name.clone();
                    tokio::spawn(async move {
                        let mut joined = tokio::io::join(&mut q_recv, &mut q_send);
                        if let Err(e) = copy_bidirectional_with_sizes(&mut tcp, &mut joined, 65536, 65536).await {
                            if e.kind() == std::io::ErrorKind::BrokenPipe
                                || e.kind() == std::io::ErrorKind::ConnectionReset
                            {
                                debug!(socket = %sock_c, seq = seq, "SocketTunnel closed: {e}");
                            } else {
                                warn!(socket = %sock_c, seq = seq, "SocketTunnel pump ended: {e}");
                            }
                        }
                        let _ = tcp.shutdown().await;
                    });
                }
                Err(e) => {
                    warn!(socket = %socket_name, seq = seq, "SocketTunnel open failed: {e}");
                }
            }
        }
    });

    forwards.lock().unwrap().insert(bound_port, handle);
    Ok(bound_port)
}

fn normalize_model_tag(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn find_real_adb_bin() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("HOME") {
        let local_adb = PathBuf::from(home).join(".local/bin/adb");
        if local_adb.is_file() {
            return Some(local_adb);
        }
    }
    Some(PathBuf::from("adb"))
}

async fn find_usb_adb_serial(node: &SmartShareNode, device_id: &str) -> Option<(PathBuf, String)> {
    let adb_bin = find_real_adb_bin()?;
    let target_name = node
        .paired_devices()
        .await
        .into_iter()
        .find(|d| d.device_id == device_id)
        .map(|d| normalize_model_tag(&d.name))
        .unwrap_or_default();

    let out = tokio::time::timeout(
        Duration::from_millis(700),
        Command::new(&adb_bin).args(["devices", "-l"]).output(),
    )
    .await
    .ok()?
    .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut usb_candidates = Vec::new();
    for line in text.lines().skip(1) {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 2 || parts[1] != "device" {
            continue;
        }
        let serial = parts[0];
        if serial.contains(':') || !line.contains("usb:") {
            continue;
        }
        let model = parts
            .iter()
            .find_map(|p| p.strip_prefix("model:"))
            .map(normalize_model_tag)
            .unwrap_or_default();
        usb_candidates.push((serial.to_string(), model));
    }

    if !target_name.is_empty() {
        if let Some((serial, _)) = usb_candidates.iter().find(|(_, m)| {
            !m.is_empty() && (m == &target_name || target_name.contains(m) || m.contains(&target_name))
        }) {
            return Some((adb_bin, serial.clone()));
        }
    }
    if usb_candidates.len() == 1 && target_name.is_empty() {
        return Some((adb_bin, usb_candidates[0].0.clone()));
    }
    None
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
        let usb_match = if cfg.prefer_usb && std::env::var_os("SMARTSHARE_FORCE_WIFI").is_none() {
            find_usb_adb_serial(&node, &device_id).await
        } else {
            None
        };

        let title = cfg
            .package_name
            .as_deref()
            .map(|p| format!("SmartShare — {p}"))
            .unwrap_or_else(|| "SmartShare — Phone Screen".to_string());

        let mut cmd = Command::new(&scrcpy_bin);
        cmd.env("SCRCPY_SERVER_PATH", &scrcpy_srv);

        if let Some((adb_bin, usb_serial)) = usb_match {
            cmd.env("ADB", &adb_bin)
                .args([
                    "-s",
                    &usb_serial,
                    "--no-power-on",
                    "--video-codec=h264",
                    &format!("--video-bit-rate={}M", cfg.bitrate_mbps.max(2)),
                    &format!("--max-fps={}", cfg.max_fps.max(15)),
                    "--audio-bit-rate=96K",
                    &format!("--audio-buffer={}", cfg.audio_buffer_ms.min(40)),
                    &format!("--video-buffer={}", cfg.video_buffer_ms),
                    "--no-mouse-hover",
                    "--display-ime-policy=local",
                    &format!("--window-title={title} [USB]"),
                ]);
        } else {
            cmd.env("ADB", &shim)
                .env("SMARTSHARE_DEVICE_ID", &device_id)
                .args([
                    "-s",
                    &device_id,
                    "--force-adb-forward",
                    "--no-cleanup",
                    "--no-power-on",
                    "--port=27183:27283",
                    "--video-codec=h265",
                    "--video-codec-options=i-frame-interval=1",
                    &format!("--video-bit-rate={}M", cfg.bitrate_mbps.max(1)),
                    &format!("--max-fps={}", cfg.max_fps.max(15)),
                    "--audio-bit-rate=64K",
                    &format!("--audio-buffer={}", cfg.audio_buffer_ms),
                    &format!("--video-buffer={}", cfg.video_buffer_ms),
                    "--no-mouse-hover",
                    "--display-ime-policy=local",
                    &format!("--window-title={title}"),
                ]);
        }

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
            "Interactive scrcpy session spawned"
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
            let _ = copy_bidirectional_with_sizes(&mut tcp, &mut joined, 65536, 65536).await;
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
