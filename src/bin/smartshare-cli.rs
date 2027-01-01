use std::path::PathBuf;

use clap::{Parser, Subcommand};
use qrcode::render::unicode;
use qrcode::QrCode;
use smartshare_linux::{DBUS_NAME, DBUS_PATH};
use zbus::{Connection, Proxy};

#[derive(Debug, Parser)]
#[command(name = "smartshare-cli", about = "Control the smartshared daemon over D-Bus")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Show daemon status (device ID, listen address, receive dir, counts)
    Status,
    /// List paired devices
    Devices,
    /// List nearby devices discovered over mDNS LAN
    Discover,
    /// List nearby stock Android devices advertising Google Quick Share (_FC9F5ED42C8A._tcp)
    QuickshareScan,
    /// Display pairing URI + QR code (and optionally enable incoming pairing)
    PairQr {
        /// Optional LAN IP:PORT to advertise in the QR code
        #[arg(long, default_value = "")]
        addr: String,
        /// Enable incoming pair acceptance on the daemon
        #[arg(long)]
        accept: bool,
    },
    /// Enable or disable incoming pairing mode
    PairMode {
        #[arg(value_parser = ["on", "off"])]
        state: String,
    },
    /// Pair with another device using a smartshare://pair?... URI or IP:PORT
    Pair { target: String },
    /// Approve a pending incoming pair request
    AcceptPair { device_id: String },
    /// Reject a pending incoming pair request
    RejectPair { device_id: String },
    /// Approve a pending incoming transfer offer
    AcceptTx { transfer_id: String },
    /// Reject a pending incoming transfer offer
    RejectTx { transfer_id: String },
    /// Remove a paired device by ID
    Unpair { device_id: String },
    /// Send files or folders directly to a paired device
    Send {
        device_id: String,
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
    /// Send a clipboard text snippet to a paired device
    Clip { device_id: String, text: String },
    /// Handoff a URL to open on a paired device
    Handoff {
        device_id: String,
        url: String,
        #[arg(long, default_value = "")]
        title: String,
    },
    /// Send media control action (play-pause, next, prev, stop, vol-up, vol-down, mute)
    Media { device_id: String, action: String },
    /// Ring a paired device (on/off)
    Ring {
        device_id: String,
        #[arg(value_parser = ["on", "off"], default_value = "on")]
        state: String,
    },
    /// List installed launchable apps on a paired Android device
    Apps { device_id: String },
    /// List recent/active tasks on a paired Android device (requires Shizuku)
    Recents { device_id: String },
    /// Open/focus a recent app onto the active streamed virtual display (or phone screen)
    FocusApp {
        device_id: String,
        package_name: String,
        #[arg(long, default_value_t = 0)]
        display_id: u32,
    },
    /// Toggle lightweight mouse/keyboard-only phone control (no video or audio)
    CrossControl {
        #[arg(value_parser = ["start", "stop", "status"])]
        mode: String,
        #[arg(default_value = "")]
        device_id: String,
    },
    /// Control or inspect phone calls (answer, decline, end, mute, dial, status)
    Call {
        #[arg(value_parser = ["answer", "decline", "end", "mute", "dial", "status"])]
        action: String,
        #[arg(default_value = "")]
        device_id: String,
        #[arg(default_value = "")]
        number: String,
    },
    /// Check Bluetooth HFP call audio status for a paired phone
    BtCallStatus { device_id: String },
    /// Stream an individual Android app in a desktop window (Chromebook-style)
    Launch {
        device_id: String,
        package_name: String,
        #[arg(long, default_value_t = 720)]
        width: u32,
        #[arg(long, default_value_t = 1280)]
        height: u32,
        /// Video bitrate in Mbps (lower helps 2.4 GHz Wi-Fi stability)
        #[arg(long, default_value_t = 4)]
        bitrate: u32,
        /// Maximum capture frame rate
        #[arg(long, default_value_t = 30)]
        fps: u32,
        /// Audio jitter buffer in ms
        #[arg(long, default_value_t = 60)]
        audio_buffer: u32,
        /// Video jitter buffer in ms (0 = minimum input lag)
        #[arg(long, default_value_t = 0)]
        video_buffer: u32,
        /// Keep Samsung/Android virtual display system bar instead of pure single-app window
        #[arg(long)]
        decorations: bool,
        /// Request Android 17 desktop mode on the virtual display
        #[arg(long)]
        desktop_mode: bool,
    },
    /// Stream the full phone screen into a desktop window
    Mirror {
        device_id: String,
        #[arg(long, default_value_t = 720)]
        width: u32,
        #[arg(long, default_value_t = 1600)]
        height: u32,
        #[arg(long, default_value_t = 4)]
        bitrate: u32,
        #[arg(long, default_value_t = 30)]
        fps: u32,
        #[arg(long, default_value_t = 60)]
        audio_buffer: u32,
        #[arg(long, default_value_t = 0)]
        video_buffer: u32,
    },
    /// Forward a local TCP port over QUIC to a phone localabstract socket (used by smartshare-adb-shim)
    ForwardSocket {
        device_id: String,
        local_port: u16,
        socket_name: String,
    },
    /// Remove an active local socket forwarder
    RemoveForward { local_port: u16 },
    /// Start scrcpy-server on paired Android via Shizuku
    LaunchScrcpy { device_id: String, args: String },
    /// Stop scrcpy-server on paired Android
    StopScrcpy { device_id: String, session_id: String },
    /// Get or set the receive directory
    ReceiveDir { path: Option<PathBuf> },
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    let conn = Connection::session().await?;
    let proxy = Proxy::new(&conn, DBUS_NAME, DBUS_PATH, DBUS_NAME).await?;

    match cli.cmd {
        Cmd::Status => {
            let s: String = proxy.call("GetStatus", &()).await?;
            println!("{s}");
        }
        Cmd::Devices => {
            let s: String = proxy.call("ListPairedDevices", &()).await?;
            println!("{s}");
        }
        Cmd::Discover => {
            let s: String = proxy.call("ListDiscoveredPeers", &()).await?;
            println!("{s}");
        }
        Cmd::QuickshareScan => {
            let s: String = proxy.call("ListQuicksharePeers", &()).await?;
            println!("{s}");
        }
        Cmd::PairQr { addr, accept } => {
            if accept {
                let _: () = proxy.call("SetPairingMode", &(true,)).await?;
            }
            let uri: String = proxy.call("GetPairingUri", &(addr,)).await?;
            println!("{uri}\n");
            if let Ok(code) = QrCode::new(uri.as_bytes()) {
                let art = code
                    .render::<unicode::Dense1x2>()
                    .dark_color(unicode::Dense1x2::Light)
                    .light_color(unicode::Dense1x2::Dark)
                    .build();
                println!("{art}");
            }
        }
        Cmd::PairMode { state } => {
            let enabled = state == "on";
            let _: () = proxy.call("SetPairingMode", &(enabled,)).await?;
            println!("pairing_mode={state}");
        }
        Cmd::Pair { target } => {
            let res: String = proxy.call("PairWith", &(target,)).await?;
            println!("{res}");
        }
        Cmd::AcceptPair { device_id } => {
            let ok: bool = proxy.call("ApprovePair", &(device_id, true)).await?;
            println!("approved={ok}");
        }
        Cmd::RejectPair { device_id } => {
            let ok: bool = proxy.call("ApprovePair", &(device_id, false)).await?;
            println!("rejected={ok}");
        }
        Cmd::AcceptTx { transfer_id } => {
            let ok: bool = proxy.call("ApproveTransfer", &(transfer_id, true)).await?;
            println!("approved={ok}");
        }
        Cmd::RejectTx { transfer_id } => {
            let ok: bool = proxy.call("ApproveTransfer", &(transfer_id, false)).await?;
            println!("rejected={ok}");
        }
        Cmd::Unpair { device_id } => {
            let removed: bool = proxy.call("Unpair", &(device_id,)).await?;
            println!("removed={removed}");
        }
        Cmd::Send { device_id, paths } => {
            let abs: Vec<String> = paths
                .into_iter()
                .map(|p| {
                    std::fs::canonicalize(&p)
                        .unwrap_or(p)
                        .to_string_lossy()
                        .to_string()
                })
                .collect();
            let tx_id: String = proxy.call("SendPaths", &(device_id, abs)).await?;
            println!("transfer_id={tx_id}");
        }
        Cmd::Clip { device_id, text } => {
            let _: () = proxy.call("SendClipboardText", &(device_id, text)).await?;
            println!("clipboard_sent=true");
        }
        Cmd::Handoff {
            device_id,
            url,
            title,
        } => {
            let _: () = proxy.call("SendHandoffUrl", &(device_id, url, title)).await?;
            println!("handoff_sent=true");
        }
        Cmd::Media { device_id, action } => {
            let _: () = proxy.call("SendMediaControl", &(device_id, action)).await?;
            println!("media_sent=true");
        }
        Cmd::Ring { device_id, state } => {
            let active = state == "on";
            let _: () = proxy.call("RingDevice", &(device_id, active)).await?;
            println!("ring={state}");
        }
        Cmd::Apps { device_id } => {
            let s: String = proxy.call("ListRemoteApps", &(device_id,)).await?;
            println!("{s}");
        }
        Cmd::Recents { device_id } => {
            let s: String = proxy.call("ListRecentApps", &(device_id,)).await?;
            println!("{s}");
        }
        Cmd::FocusApp {
            device_id,
            package_name,
            display_id,
        } => {
            let _: () = proxy
                .call("FocusRecentApp", &(device_id, package_name, display_id))
                .await?;
            println!("focused=true");
        }
        Cmd::CrossControl { mode, device_id } => match mode.as_str() {
            "start" => {
                let s: String = proxy.call("StartCrossControl", &(device_id,)).await?;
                println!("{s}");
            }
            "stop" => {
                let ok: bool = proxy.call("StopCrossControl", &()).await?;
                println!("stopped={ok}");
            }
            _ => {
                let s: String = proxy.call("GetCrossControlStatus", &()).await?;
                println!("{s}");
            }
        },
        Cmd::Call {
            action,
            device_id,
            number,
        } => {
            if action == "status" {
                let s: String = proxy.call("GetCallState", &()).await?;
                println!("{s}");
            } else {
                let _: () = proxy
                    .call("SendCallAction", &(device_id, action, number))
                    .await?;
                println!("call_action_sent=true");
            }
        }
        Cmd::BtCallStatus { device_id } => {
            let s: String = proxy
                .call("GetBluetoothCallAudioStatus", &(device_id,))
                .await?;
            println!("{s}");
        }
        Cmd::Launch {
            device_id,
            package_name,
            width,
            height,
            bitrate,
            fps,
            audio_buffer,
            video_buffer,
            decorations,
            desktop_mode,
        } => {
            let s: String = proxy
                .call(
                    "LaunchRemoteAppEx",
                    &(
                        device_id,
                        package_name,
                        width,
                        height,
                        bitrate,
                        fps,
                        audio_buffer,
                        video_buffer,
                        !decorations,
                        desktop_mode,
                    ),
                )
                .await?;
            println!("{s}");
        }
        Cmd::Mirror {
            device_id,
            width,
            height,
            bitrate,
            fps,
            audio_buffer,
            video_buffer,
        } => {
            let s: String = proxy
                .call(
                    "LaunchRemoteAppEx",
                    &(
                        device_id,
                        String::new(),
                        width,
                        height,
                        bitrate,
                        fps,
                        audio_buffer,
                        video_buffer,
                        false,
                        false,
                    ),
                )
                .await?;
            println!("{s}");
        }
        Cmd::ForwardSocket {
            device_id,
            local_port,
            socket_name,
        } => {
            let port: u16 = proxy
                .call("ForwardSocket", &(device_id, local_port, socket_name))
                .await?;
            println!("{port}");
        }
        Cmd::RemoveForward { local_port } => {
            let ok: bool = proxy.call("RemoveForward", &(local_port,)).await?;
            println!("{ok}");
        }
        Cmd::LaunchScrcpy { device_id, args } => {
            let sid: String = proxy.call("LaunchScrcpy", &(device_id, args)).await?;
            println!("{sid}");
        }
        Cmd::StopScrcpy {
            device_id,
            session_id,
        } => {
            let _: () = proxy.call("StopScrcpy", &(device_id, session_id)).await?;
        }
        Cmd::ReceiveDir { path } => match path {
            Some(p) => {
                let abs = std::fs::canonicalize(&p).unwrap_or(p);
                let _: () = proxy
                    .call("SetReceiveDir", &(abs.to_string_lossy().to_string(),))
                    .await?;
                println!("{}", abs.display());
            }
            None => {
                let cur: String = proxy.call("GetReceiveDir", &()).await?;
                println!("{cur}");
            }
        },
    }
    Ok(())
}
