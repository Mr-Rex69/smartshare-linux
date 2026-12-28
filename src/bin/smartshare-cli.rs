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
