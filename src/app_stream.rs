use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use smartshare_core::{AppEntry, AppStreamRole, RecentAppEntry, SmartShareNode};
use tokio::io::{copy_bidirectional_with_sizes, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

pub type ForwardMap = Arc<Mutex<HashMap<u16, JoinHandle<()>>>>;
pub type ActiveWifiStreams = Arc<Mutex<HashMap<String, (u32, u16)>>>;
pub type ActiveCrossControl = Arc<Mutex<Option<(String, u32, Option<u16>)>>>;

#[derive(Debug, Clone)]
pub struct StreamLaunchConfig {
    pub package_name: Option<String>,
    pub width: u32,
    pub height: u32,
    pub dpi: u32,
    pub flex_display: bool,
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
                        // On scrcpy video stream (seq 0), the server immediately sends a dummy byte.
                        // Fail fast if Shizuku is stopped or scrcpy-server dies instead of hanging forever.
                        if seq == 0 {
                            let mut first = [0u8; 1024];
                            match tokio::time::timeout(
                                Duration::from_secs(12),
                                q_recv.read(&mut first),
                            )
                            .await
                            {
                                Ok(Ok(Some(n))) if n > 0 => {
                                    if let Err(e) = tcp.write_all(&first[..n]).await {
                                        debug!(socket = %sock_c, "TCP write of initial bytes failed: {e}");
                                        let _ = tcp.shutdown().await;
                                        return;
                                    }
                                    let _ = tcp.flush().await;
                                }
                                Ok(Ok(_)) => {
                                    warn!(socket = %sock_c, "scrcpy-server closed video tunnel before sending header");
                                    let _ = tcp.shutdown().await;
                                    return;
                                }
                                Ok(Err(e)) => {
                                    warn!(socket = %sock_c, "Video tunnel read error before header: {e}");
                                    let _ = tcp.shutdown().await;
                                    return;
                                }
                                Err(_) => {
                                    warn!(socket = %sock_c, "Timed out waiting for scrcpy-server (is Shizuku running?)");
                                    let _ = tcp.shutdown().await;
                                    return;
                                }
                            }
                        }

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
                    let _ = tcp.shutdown().await;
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

pub async fn is_usb_adb_connected(node: &SmartShareNode, device_id: &str) -> bool {
    find_usb_adb_serial(node, device_id).await.is_some()
}

pub async fn read_usb_battery_status(node: &SmartShareNode, device_id: &str) -> Option<(u8, bool)> {
    let (adb_bin, serial) = find_usb_adb_serial(node, device_id).await?;
    let out = tokio::time::timeout(
        Duration::from_millis(900),
        Command::new(&adb_bin)
            .args(["-s", &serial, "shell", "dumpsys", "battery"])
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut level: Option<u8> = None;
    let mut charging = false;
    for line in text.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("level:") {
            level = rest.trim().parse::<u8>().ok().map(|v| v.min(100));
        } else if t == "AC powered: true"
            || t == "USB powered: true"
            || t == "Wireless powered: true"
        {
            charging = true;
        }
    }
    Some((level?, charging))
}

fn is_valid_android_pkg(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 200
        && s.contains('.')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_'))
}

fn extract_pkg_before_slash(s: &str) -> Option<String> {
    let pkg = s.split('/').next()?.trim();
    if is_valid_android_pkg(pkg) {
        Some(pkg.to_string())
    } else {
        None
    }
}

fn parse_recent_task_id(line: &str) -> Option<(u32, bool)> {
    if !line.starts_with("* Recent #") {
        return None;
    }
    let after_task = line.split("Task{").nth(1)?;
    let hash_pos = after_task.find('#')?;
    let id_str: String = after_task[hash_pos + 1..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    let tid = id_str.parse::<u32>().ok()?;
    let is_std = after_task.contains("type=standard");
    Some((tid, is_std))
}

/// Reads recent apps directly over USB ADB when Wi-Fi QUIC is unavailable.
pub async fn read_usb_recent_apps(
    node: &SmartShareNode,
    device_id: &str,
) -> Option<Vec<RecentAppEntry>> {
    let (adb_bin, serial) = find_usb_adb_serial(node, device_id).await?;
    let out = tokio::time::timeout(
        Duration::from_millis(2000),
        Command::new(&adb_bin)
            .args(["-s", &serial, "shell", "dumpsys", "activity", "recents"])
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !out.status.success() {
        return None;
    }

    let excluded = [
        "com.android.systemui",
        "org.smartshare.android",
        "com.sec.android.app.launcher",
        "com.google.android.apps.nexuslauncher",
    ];
    let text = String::from_utf8_lossy(&out.stdout);
    let mut hidden_pkgs: HashSet<String> = HashSet::new();
    let mut seen_pkgs: HashSet<String> = HashSet::new();
    let mut results: Vec<RecentAppEntry> = Vec::new();
    let mut cur_task_id: u32 = 0;
    let mut cur_is_std = false;
    let mut cur_pkg: Option<String> = None;

    let mut flush = |tid: &mut u32, is_std: &mut bool, pkg: &mut Option<String>| {
        if *is_std && *tid > 0 {
            if let Some(p) = pkg.take() {
                if !excluded.contains(&p.as_str()) && seen_pkgs.insert(p.clone()) {
                    results.push(RecentAppEntry {
                        package_name: p,
                        label: String::new(),
                        task_id: *tid,
                        display_id: 0,
                    });
                }
            }
        }
        *tid = 0;
        *is_std = false;
        *pkg = None;
    };

    for line in text.lines() {
        let t = line.trim();
        if t.starts_with("mHiddenTasks=") {
            for tok in t.split(|c: char| c.is_whitespace() || c == ']' || c == ',' || c == '[') {
                if let Some((_, pkg)) = tok.split_once(':') {
                    if is_valid_android_pkg(pkg) {
                        hidden_pkgs.insert(pkg.to_string());
                    }
                }
            }
            continue;
        }
        if let Some((tid, is_std)) = parse_recent_task_id(t) {
            flush(&mut cur_task_id, &mut cur_is_std, &mut cur_pkg);
            cur_task_id = tid;
            cur_is_std = is_std;
            continue;
        }
        if cur_is_std && cur_pkg.is_none() {
            if let Some(rest) = t.strip_prefix("mActivityComponent=") {
                cur_pkg = extract_pkg_before_slash(rest);
            } else if let Some(rest) = t.strip_prefix("baseActivity={") {
                cur_pkg = extract_pkg_before_slash(rest);
            }
        }
    }
    flush(&mut cur_task_id, &mut cur_is_std, &mut cur_pkg);
    results.retain(|r| !hidden_pkgs.contains(&r.package_name));
    results.truncate(20);
    Some(results)
}

/// Reads launchable Android apps directly over USB ADB when Wi-Fi QUIC is unavailable.
pub async fn read_usb_remote_apps(
    node: &SmartShareNode,
    device_id: &str,
) -> Option<Vec<AppEntry>> {
    let (adb_bin, serial) = find_usb_adb_serial(node, device_id).await?;
    let out = tokio::time::timeout(
        Duration::from_millis(3000),
        Command::new(&adb_bin)
            .args([
                "-s",
                &serial,
                "shell",
                "cmd",
                "package",
                "query-activities",
                "--brief",
                "-a",
                "android.intent.action.MAIN",
                "-c",
                "android.intent.category.LAUNCHER",
            ])
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !out.status.success() {
        return None;
    }

    let text = String::from_utf8_lossy(&out.stdout);
    let mut seen: HashSet<String> = HashSet::new();
    let mut apps: Vec<AppEntry> = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with("priority=") || !t.contains('/') {
            continue;
        }
        if let Some(pkg) = extract_pkg_before_slash(t) {
            if pkg != "org.smartshare.android" && seen.insert(pkg.clone()) {
                apps.push(AppEntry {
                    package_name: pkg,
                    label: String::new(),
                });
            }
        }
    }
    if apps.is_empty() {
        None
    } else {
        Some(apps)
    }
}

/// Sends a call answer/decline/end keyevent directly over USB ADB when Wi-Fi QUIC fails.
pub async fn send_usb_call_keyevent(
    node: &SmartShareNode,
    device_id: &str,
    action: &str,
) -> bool {
    let key = match action {
        "answer" => "KEYCODE_CALL",
        "decline" | "end" | "hangup" => "KEYCODE_ENDCALL",
        _ => return false,
    };
    let Some((adb_bin, serial)) = find_usb_adb_serial(node, device_id).await else {
        return false;
    };
    tokio::time::timeout(
        Duration::from_millis(1500),
        Command::new(&adb_bin)
            .args(["-s", &serial, "shell", "input", "keyevent", key])
            .status(),
    )
    .await
    .ok()
    .and_then(|r| r.ok())
    .is_some_and(|s| s.success())
}

async fn find_usb_adb_serial(node: &SmartShareNode, device_id: &str) -> Option<(PathBuf, String)> {
    let adb_bin = find_real_adb_bin()?;
    let target = node
        .paired_devices()
        .await
        .into_iter()
        .find(|d| d.device_id == device_id)?;
    let target_name = normalize_model_tag(&target.name);
    if target_name.is_empty() {
        return None;
    }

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

    usb_candidates
        .iter()
        .find(|(_, m)| {
            !m.is_empty() && (m == &target_name || target_name.contains(m) || m.contains(&target_name))
        })
        .map(|(serial, _)| (adb_bin, serial.clone()))
}

fn pick_free_forward_port(forwards: &ForwardMap) -> u16 {
    let active = forwards.lock().unwrap();
    for port in 27183u16..=27283u16 {
        if active.contains_key(&port) {
            continue;
        }
        if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
    27183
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
async fn stop_previous_wifi_stream(
    active_wifi: &ActiveWifiStreams,
    forwards: &ForwardMap,
    device_id: &str,
) {
    let prev = active_wifi.lock().unwrap().remove(device_id);
    let Some((old_pid, old_port)) = prev else {
        return;
    };
    let _ = stop_socket_forwarder(forwards, old_port);
    if old_pid > 0 {
        let pid_str = old_pid.to_string();
        let _ = Command::new("kill").args(["-TERM", &pid_str]).status().await;
        tokio::time::sleep(Duration::from_millis(120)).await;
        let alive = Command::new("kill")
            .args(["-0", &pid_str])
            .status()
            .await
            .is_ok_and(|s| s.success());
        if alive {
            let _ = Command::new("kill").args(["-KILL", &pid_str]).status().await;
        }
    }
}

pub async fn launch_app_stream_viewer(
    node: SmartShareNode,
    forwards: ForwardMap,
    active_wifi: ActiveWifiStreams,
    device_id: String,
    cfg: StreamLaunchConfig,
) -> Result<(String, SocketAddr), String> {
    if !node
        .paired_devices()
        .await
        .iter()
        .any(|d| d.device_id == device_id)
    {
        return Err(format!("Device not paired: {device_id}"));
    }

    if let Some((scrcpy_bin, scrcpy_srv, shim)) = find_scrcpy_paths() {
        let usb_match = if cfg.prefer_usb && std::env::var_os("SMARTSHARE_FORCE_WIFI").is_none() {
            find_usb_adb_serial(&node, &device_id).await
        } else {
            None
        };
        let is_usb = usb_match.is_some();
        if !is_usb {
            // ShizukuShellService manages one scrcpy-server process per device at a time.
            stop_previous_wifi_stream(&active_wifi, &forwards, &device_id).await;
        }
        let wifi_port = if is_usb {
            27183
        } else {
            pick_free_forward_port(&forwards)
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
                    &format!("--port={wifi_port}:{wifi_port}"),
                    "--video-codec=h265",
                    "--video-codec-options=i-frame-interval=1",
                    &format!("--video-bit-rate={}M", cfg.bitrate_mbps.max(1)),
                    &format!("--max-fps={}", cfg.max_fps.max(15)),
                    "--audio-bit-rate=64K",
                    &format!("--audio-buffer={}", cfg.audio_buffer_ms),
                    &format!("--video-buffer={}", cfg.video_buffer_ms),
                    "--no-mouse-hover",
                    &format!("--window-title={title}"),
                ]);
        }

        if let Some(pkg) = &cfg.package_name {
            let dpi = cfg.dpi.clamp(100, 480);
            cmd.args([
                &format!("--new-display={}x{}/{dpi}", cfg.width, cfg.height),
                "--no-vd-destroy-content",
                "--display-ime-policy=hide",
                &format!("--start-app={pkg}"),
            ]);
            if cfg.flex_display {
                cmd.arg("--flex-display");
            } else {
                cmd.arg("--render-fit=letterbox");
            }
            if cfg.no_decorations {
                cmd.arg("--no-vd-system-decorations");
            }
            if cfg.desktop_mode {
                cmd.arg("--vd-desktop-mode");
            }
        } else if cfg.desktop_mode {
            let dpi = cfg.dpi.clamp(100, 480);
            cmd.args([
                &format!("--new-display={}x{}/{dpi}", cfg.width, cfg.height),
                "--no-vd-destroy-content",
                "--display-ime-policy=hide",
                "--vd-desktop-mode",
            ]);
            if cfg.flex_display {
                cmd.arg("--flex-display");
            }
        } else {
            let max_dim = cfg.width.max(cfg.height);
            cmd.arg(format!("--max-size={max_dim}"));
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to spawn scrcpy: {e}"))?;
        let pid = child.id().unwrap_or(0);
        if !is_usb && pid > 0 {
            active_wifi
                .lock()
                .unwrap()
                .insert(device_id.clone(), (pid, wifi_port));
        }
        let fw_cleanup = forwards.clone();
        let aw_cleanup = active_wifi.clone();
        let dev_cleanup = device_id.clone();
        tokio::spawn(async move {
            let _ = child.wait().await;
            if !is_usb {
                let mut guard = aw_cleanup.lock().unwrap();
                if guard.get(&dev_cleanup).is_some_and(|(p, _)| *p == pid) {
                    guard.remove(&dev_cleanup);
                    drop(guard);
                    let _ = stop_socket_forwarder(&fw_cleanup, wifi_port);
                }
            }
        });
        info!(
            device_id = %device_id,
            pid = pid,
            transport = if is_usb { "usb" } else { "wifi" },
            port = wifi_port,
            width = cfg.width,
            height = cfg.height,
            dpi = cfg.dpi,
            flex_display = cfg.flex_display,
            bitrate_mbps = cfg.bitrate_mbps,
            max_fps = cfg.max_fps,
            "Interactive scrcpy session spawned"
        );
        return Ok((
            format!("scrcpy-pid-{pid}"),
            format!("127.0.0.1:{wifi_port}").parse().unwrap(),
        ));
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

/// Stops any active lightweight mouse/keyboard-only cross-control session.
pub async fn stop_cross_control(
    active_cc: &ActiveCrossControl,
    forwards: &ForwardMap,
) -> bool {
    let prev = active_cc.lock().unwrap().take();
    let Some((_dev, pid, port_opt)) = prev else {
        return false;
    };
    if let Some(port) = port_opt {
        let _ = stop_socket_forwarder(forwards, port);
    }
    if pid > 0 {
        let pid_str = pid.to_string();
        let _ = Command::new("kill").args(["-TERM", &pid_str]).status().await;
        tokio::time::sleep(Duration::from_millis(120)).await;
        let alive = Command::new("kill")
            .args(["-0", &pid_str])
            .status()
            .await
            .is_ok_and(|s| s.success());
        if alive {
            let _ = Command::new("kill").args(["-KILL", &pid_str]).status().await;
        }
    }
    true
}

/// Launches lightweight mouse + keyboard only phone control (`--no-video --no-audio`),
/// zero video decoding overhead — ideal for weak PCs.
pub async fn launch_cross_control(
    node: SmartShareNode,
    forwards: ForwardMap,
    active_wifi: ActiveWifiStreams,
    active_cc: ActiveCrossControl,
    device_id: String,
    prefer_usb: bool,
    on_exit: Option<Arc<tokio::sync::Notify>>,
) -> Result<serde_json::Value, String> {
    let target = node
        .paired_devices()
        .await
        .into_iter()
        .find(|d| d.device_id == device_id)
        .ok_or_else(|| format!("Device not paired: {device_id}"))?;

    let (scrcpy_bin, scrcpy_srv, shim) = find_scrcpy_paths()
        .ok_or_else(|| "scrcpy binary or smartshare-adb-shim not found".to_string())?;

    let _ = stop_cross_control(&active_cc, &forwards).await;

    let usb_match = if prefer_usb && std::env::var_os("SMARTSHARE_FORCE_WIFI").is_none() {
        find_usb_adb_serial(&node, &device_id).await
    } else {
        None
    };
    let is_usb = usb_match.is_some();
    if !is_usb {
        stop_previous_wifi_stream(&active_wifi, &forwards, &device_id).await;
    }
    let wifi_port = if is_usb {
        None
    } else {
        Some(pick_free_forward_port(&forwards))
    };
    let title = format!(
        "SmartShare Cross Control — {}{}",
        target.name,
        if is_usb { " [USB]" } else { "" }
    );

    let mut cmd = Command::new(&scrcpy_bin);
    cmd.env("SCRCPY_SERVER_PATH", &scrcpy_srv);
    if let Some((adb_bin, usb_serial)) = usb_match {
        cmd.env("ADB", &adb_bin).args([
            "-s",
            &usb_serial,
            "--no-video",
            "--no-audio",
            "--no-power-on",
            "--mouse=uhid",
            "--keyboard=sdk",
            &format!("--window-title={title}"),
        ]);
    } else {
        let port = wifi_port.unwrap_or(27183);
        cmd.env("ADB", &shim)
            .env("SMARTSHARE_DEVICE_ID", &device_id)
            .args([
                "-s",
                &device_id,
                "--force-adb-forward",
                "--no-cleanup",
                "--no-video",
                "--no-audio",
                "--no-power-on",
                &format!("--port={port}:{port}"),
                "--mouse=uhid",
                "--keyboard=sdk",
                &format!("--window-title={title}"),
            ]);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to spawn cross-control scrcpy: {e}"))?;
    let pid = child.id().unwrap_or(0);
    *active_cc.lock().unwrap() = Some((device_id.clone(), pid, wifi_port));
    if let Some(port) = wifi_port {
        active_wifi
            .lock()
            .unwrap()
            .insert(device_id.clone(), (pid, port));
    }

    let cc_cleanup = active_cc.clone();
    let aw_cleanup = active_wifi.clone();
    let fw_cleanup = forwards.clone();
    let dev_cleanup = device_id.clone();
    tokio::spawn(async move {
        let _ = child.wait().await;
        {
            let mut cc = cc_cleanup.lock().unwrap();
            if cc.as_ref().is_some_and(|(_, p, _)| *p == pid) {
                *cc = None;
            }
        }
        if let Some(port) = wifi_port {
            let mut aw = aw_cleanup.lock().unwrap();
            if aw.get(&dev_cleanup).is_some_and(|(p, _)| *p == pid) {
                aw.remove(&dev_cleanup);
                drop(aw);
                let _ = stop_socket_forwarder(&fw_cleanup, port);
            }
        }
        if let Some(n) = on_exit {
            n.notify_waiters();
        }
    });

    info!(
        device_id = %device_id,
        pid = pid,
        transport = if is_usb { "usb" } else { "wifi" },
        "Cross control session spawned"
    );
    Ok(serde_json::json!({
        "active": true,
        "device_id": device_id,
        "pid": pid,
        "transport": if is_usb { "usb" } else { "wifi" }
    }))
}
