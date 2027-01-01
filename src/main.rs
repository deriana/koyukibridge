use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};
use koyukibridge::fs::default_drop_dir;
use koyukibridge::ipc::build_ipc_client;
use koyukibridge::remote::MediaAction;
use koyukibridge::sys::{PowerAction, send_wol};
use koyukibridge::{
    drop_file_checked, request_screenshot_checked, request_sys_stats_checked,
    run_standalone_daemon, send_media_checked, send_notify_checked, send_open_url_checked,
    send_power_checked, send_wol_checked,
};
use std::path::PathBuf;
use tracing::info;

#[derive(Parser)]
#[command(name = "koyukibridge", version, about = "Continuity bridge over koyukid Local IPC")]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Command>,
}

#[derive(Clone, Copy, ValueEnum)]
enum PowerArg {
    Lock,
    Sleep,
    Reboot,
}

impl From<PowerArg> for PowerAction {
    fn from(v: PowerArg) -> Self {
        match v {
            PowerArg::Lock => Self::Lock,
            PowerArg::Sleep => Self::Sleep,
            PowerArg::Reboot => Self::Reboot,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum MediaArg {
    PlayPause,
    Next,
    Prev,
    VolUp,
    VolDown,
    Mute,
}

impl From<MediaArg> for MediaAction {
    fn from(v: MediaArg) -> Self {
        match v {
            MediaArg::PlayPause => Self::PlayPause,
            MediaArg::Next => Self::Next,
            MediaArg::Prev => Self::Prev,
            MediaArg::VolUp => Self::VolUp,
            MediaArg::VolDown => Self::VolDown,
            MediaArg::Mute => Self::Mute,
        }
    }
}

#[derive(Subcommand)]
enum Command {
    /// Run the standalone bridge daemon (koyukid with `--features bridge` already runs this).
    Run {
        #[arg(long)]
        drop_dir: Option<PathBuf>,
        #[arg(long)]
        no_clip: bool,
    },
    /// Send a file to an online peer over `koyuki.fs` ByteStream.
    Drop { peer: String, file: PathBuf },
    /// Request a PNG screenshot from an online peer over `koyuki.remote`.
    Shot {
        peer: String,
        #[arg(short, long, default_value = "koyuki-shot.png")]
        out: PathBuf,
    },
    /// Query live CPU/RAM/disk/battery/GPU stats from an online peer (`koyuki.sys`).
    Sys { peer: String },
    /// Send a Wake-on-LAN packet locally (`local`) or relayed via an online peer (`koyuki.sys`).
    Wol {
        peer: String,
        mac: String,
        #[arg(long)]
        broadcast: Option<String>,
    },
    /// Execute an allowlisted power action on an online peer (`koyuki.sys`).
    Power {
        peer: String,
        #[arg(value_enum)]
        action: PowerArg,
    },
    /// Open an http(s) URL in the default browser on an online peer (`koyuki.app`).
    Open { peer: String, url: String },
    /// Send a desktop notification to an online peer (`koyuki.app`).
    Notify {
        peer: String,
        title: String,
        body: String,
    },
    /// Send a media key action to an online peer (`koyuki.remote`).
    Media {
        peer: String,
        #[arg(value_enum)]
        action: MediaArg,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "koyukibridge=info".into()),
        )
        .init();

    let cli = Cli::parse();
    match cli.cmd.unwrap_or(Command::Run {
        drop_dir: None,
        no_clip: false,
    }) {
        Command::Run { drop_dir, no_clip } => {
            run_standalone_daemon(drop_dir.unwrap_or_else(default_drop_dir), no_clip).await
        }
        Command::Drop { peer, file } => {
            let client = build_ipc_client()?;
            let sent = drop_file_checked(&client, &peer, &file).await?;
            info!("sent {} ({sent} bytes) to {peer}", file.display());
            Ok(())
        }
        Command::Shot { peer, out } => {
            let client = build_ipc_client()?;
            let bytes = request_screenshot_checked(&client, &peer, &out).await?;
            info!("saved screenshot from {peer} to {} ({bytes} bytes)", out.display());
            Ok(())
        }
        Command::Sys { peer } => {
            let client = build_ipc_client()?;
            let stats = request_sys_stats_checked(&client, &peer).await?;
            println!("{}", serde_json::to_string_pretty(&stats)?);
            Ok(())
        }
        Command::Wol {
            peer,
            mac,
            broadcast,
        } => {
            if peer.eq_ignore_ascii_case("local") {
                send_wol(&mac, broadcast.as_deref())?;
            } else {
                let client = build_ipc_client()?;
                send_wol_checked(&client, &peer, &mac, broadcast).await?;
                info!("relayed Wake-on-LAN ({mac}) via {peer}");
            }
            Ok(())
        }
        Command::Power { peer, action } => {
            let client = build_ipc_client()?;
            send_power_checked(&client, &peer, action.into()).await?;
            info!("sent power command to {peer}");
            Ok(())
        }
        Command::Open { peer, url } => {
            let client = build_ipc_client()?;
            send_open_url_checked(&client, &peer, &url).await?;
            info!("handed off URL to {peer}: {url}");
            Ok(())
        }
        Command::Notify { peer, title, body } => {
            let client = build_ipc_client()?;
            send_notify_checked(&client, &peer, &title, &body).await?;
            info!("sent notification to {peer}");
            Ok(())
        }
        Command::Media { peer, action } => {
            let client = build_ipc_client()?;
            send_media_checked(&client, &peer, action.into()).await?;
            info!("sent media action to {peer}");
            Ok(())
        }
    }
}
