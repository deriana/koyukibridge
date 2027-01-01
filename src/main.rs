use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};
use koyukibridge::clip::load_history;
use koyukibridge::fs::default_drop_dir;
use koyukibridge::ipc::build_ipc_client;
use koyukibridge::remote::MediaAction;
use koyukibridge::sys::{PowerAction, send_wol};
use koyukibridge::{
    backup_photo_checked, drop_file_checked, list_remote_fs_checked, list_remote_photos_checked,
    peek_screen_checked, pull_remote_fs_checked, request_screenshot_checked,
    request_sys_stats_checked, run_standalone_daemon, send_launch_checked, send_media_checked,
    send_notify_checked, send_open_url_checked, send_power_checked, send_wol_checked,
    ssh_checked, ssh_proxy_checked,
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
    Unlock,
    Sleep,
    Reboot,
}

impl From<PowerArg> for PowerAction {
    fn from(v: PowerArg) -> Self {
        match v {
            PowerArg::Lock => Self::Lock,
            PowerArg::Unlock => Self::Unlock,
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
    /// List directory entries inside a peer's home directory (`koyuki.fs`).
    Ls { peer: String, path: Option<String> },
    /// Pull a file from inside a peer's home directory (`koyuki.fs`).
    Pull {
        peer: String,
        remote_path: String,
        #[arg(short, long)]
        out: PathBuf,
    },
    /// Show recent local clipboard history (`koyuki.clip`).
    ClipHistory {
        #[arg(short, long, default_value_t = 20)]
        limit: usize,
    },
    /// Request a PNG screenshot from an online peer over `koyuki.remote`.
    Shot {
        peer: String,
        #[arg(short, long, default_value = "koyuki-shot.png")]
        out: PathBuf,
    },
    /// Stream a bounded live screen peek from an online peer (`koyuki.remote`).
    Peek {
        peer: String,
        #[arg(long, default_value_t = 5)]
        frames: u32,
        #[arg(long, default_value_t = 1000)]
        interval_ms: u64,
        #[arg(short, long, default_value = "koyuki-peek")]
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
    /// Launch an allowlisted app alias on an online peer (`koyuki.app`).
    Launch { peer: String, alias: String },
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
    /// List recent photos from a peer's Pictures/KoyukiBackup folder (`koyuki.photo`).
    Photos {
        peer: String,
        #[arg(short, long, default_value_t = 50)]
        limit: usize,
    },
    /// Back up a photo file to a peer's Pictures/KoyukiBackup folder (`koyuki.photo`).
    BackupPhoto { peer: String, file: PathBuf },
    /// Open an interactive SSH session to an online peer in one command (`koyuki.term`).
    Ssh {
        peer: String,
        user: Option<String>,
    },
    /// Start a local TCP proxy tunneled over `koyuki.term` to a peer's `127.0.0.1:22`.
    SshProxy {
        peer: String,
        #[arg(short = 'p', long, default_value_t = 2222)]
        local_port: u16,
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
        Command::Ls { peer, path } => {
            let client = build_ipc_client()?;
            let entries = list_remote_fs_checked(&client, &peer, path).await?;
            println!("{}", serde_json::to_string_pretty(&entries)?);
            Ok(())
        }
        Command::Pull {
            peer,
            remote_path,
            out,
        } => {
            let client = build_ipc_client()?;
            let bytes = pull_remote_fs_checked(&client, &peer, &remote_path, &out).await?;
            info!("pulled {remote_path} from {peer} to {} ({bytes} bytes)", out.display());
            Ok(())
        }
        Command::ClipHistory { limit } => {
            let items = load_history(limit);
            println!("{}", serde_json::to_string_pretty(&items)?);
            Ok(())
        }
        Command::Shot { peer, out } => {
            let client = build_ipc_client()?;
            let bytes = request_screenshot_checked(&client, &peer, &out).await?;
            info!("saved screenshot from {peer} to {} ({bytes} bytes)", out.display());
            Ok(())
        }
        Command::Peek {
            peer,
            frames,
            interval_ms,
            out,
        } => {
            let client = build_ipc_client()?;
            let got = peek_screen_checked(&client, &peer, frames, interval_ms, &out).await?;
            info!("received {got} peek frame(s) from {peer} in {}", out.display());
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
        Command::Launch { peer, alias } => {
            let client = build_ipc_client()?;
            send_launch_checked(&client, &peer, &alias).await?;
            info!("launched '{alias}' on {peer}");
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
        Command::Photos { peer, limit } => {
            let client = build_ipc_client()?;
            let photos = list_remote_photos_checked(&client, &peer, limit).await?;
            println!("{}", serde_json::to_string_pretty(&photos)?);
            Ok(())
        }
        Command::BackupPhoto { peer, file } => {
            let client = build_ipc_client()?;
            let sent = backup_photo_checked(&client, &peer, &file).await?;
            if sent == 0 {
                info!("skipped {} (already backed up on {peer})", file.display());
            } else {
                info!("backed up {} ({sent} bytes) to {peer}", file.display());
            }
            Ok(())
        }
        Command::Ssh { peer, user } => {
            let client = build_ipc_client()?;
            ssh_checked(&client, &peer, user.as_deref()).await
        }
        Command::SshProxy { peer, local_port } => {
            let client = build_ipc_client()?;
            ssh_proxy_checked(&client, &peer, local_port).await
        }
    }
}
