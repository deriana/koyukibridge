use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};
use koyukibridge::clip::{
    clear_history_at, default_history_path, delete_history_item_at, load_history,
    pin_history_item_at,
};
use koyukibridge::config::{apply_setting_kv, default_config_path, load_settings, save_settings_to};
use koyukibridge::fs::default_drop_dir;
use koyukibridge::ipc::build_ipc_client;
use koyukibridge::remote::{InputAction, MediaAction};
use koyukibridge::sys::{PowerAction, send_wol};
use koyukibridge::{
    backup_photo_checked, drop_file_checked, fs_delete_checked, fs_mkdir_checked,
    fs_rename_checked, list_remote_apps_checked, list_remote_fs_checked,
    list_remote_photos_checked, mirror_phone_cli_checked, peek_screen_checked,
    pull_remote_fs_checked, pull_remote_photo_checked, request_caps_checked,
    request_screenshot_checked, request_sys_stats_checked, run_standalone_daemon,
    send_input_checked, send_launch_checked, send_media_checked, send_notify_checked,
    send_open_url_checked, send_power_checked, send_ring_checked, send_ring_stop_checked,
    send_wol_checked, ssh_checked, ssh_proxy_checked, ssh_stdio_checked,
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
    Hibernate,
    ScreenOff,
    Reboot,
    Shutdown,
}

impl From<PowerArg> for PowerAction {
    fn from(v: PowerArg) -> Self {
        match v {
            PowerArg::Lock => Self::Lock,
            PowerArg::Unlock => Self::Unlock,
            PowerArg::Sleep => Self::Sleep,
            PowerArg::Hibernate => Self::Hibernate,
            PowerArg::ScreenOff => Self::ScreenOff,
            PowerArg::Reboot => Self::Reboot,
            PowerArg::Shutdown => Self::Shutdown,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum MediaArg {
    PlayPause,
    Stop,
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
            MediaArg::Stop => Self::Stop,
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
    /// Show or update persistent `bridge.toml` settings (`koyukibridge config [key value]`).
    Config {
        key: Option<String>,
        value: Option<String>,
    },
    /// Send a file or folder to an online peer over `koyuki.fs` ByteStream (resume & progress).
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
    /// Create a directory inside a peer's home directory (`koyuki.fs`).
    Mkdir { peer: String, path: String },
    /// Rename a file or directory inside a peer's home directory (`koyuki.fs`).
    Rename {
        peer: String,
        from: String,
        to: String,
    },
    /// Delete a file or directory inside a peer's home directory (`koyuki.fs`).
    Rm { peer: String, path: String },
    /// Show recent local clipboard history (`koyuki.clip`).
    ClipHistory {
        #[arg(short, long, default_value_t = 20)]
        limit: usize,
    },
    /// Pin or unpin a clipboard history entry by index.
    ClipPin {
        index: usize,
        #[arg(long)]
        unpin: bool,
    },
    /// Delete a clipboard history entry by index.
    ClipRm { index: usize },
    /// Clear local clipboard history (keeps pinned items unless `--all` is passed).
    ClipClear {
        #[arg(long)]
        all: bool,
    },
    /// Request a PNG screenshot from an online peer over `koyuki.remote`.
    Shot {
        peer: String,
        #[arg(short, long, default_value = "koyuki-shot.png")]
        out: PathBuf,
    },
    /// Stream a bounded live screen peek from an online peer (`koyuki.remote`, delta-skip).
    Peek {
        peer: String,
        #[arg(long, default_value_t = 5)]
        frames: u32,
        #[arg(long, default_value_t = 1000)]
        interval_ms: u64,
        #[arg(short, long, default_value = "koyuki-peek")]
        out: PathBuf,
    },
    /// Send a virtual mouse move or keyboard input to an online peer (`koyuki.remote`).
    Input {
        peer: String,
        /// `move`, `click`, `scroll`, `type`, or `combo`.
        kind: String,
        /// Value (`dx,dy` for move, button for click, dy for scroll, text/keys otherwise).
        value: String,
    },
    /// Query live CPU/RAM/disk/battery/GPU stats from an online peer (`koyuki.sys`).
    Sys { peer: String },
    /// Query engine version & supported capabilities from an online peer (`koyuki.sys`).
    Caps { peer: String },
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
    /// List allowlisted app aliases configured on an online peer (`koyuki.app`).
    Apps { peer: String },
    /// Launch an allowlisted app alias on an online peer (`koyuki.app`).
    Launch { peer: String, alias: String },
    /// Ring an online peer with an alert sound (`koyuki.app`), or stop an active ring.
    Ring {
        peer: String,
        #[arg(short, long, default_value_t = 60)]
        seconds: u32,
        #[arg(long)]
        stop: bool,
    },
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
    /// Pull a photo by filename from a peer's Pictures/KoyukiBackup folder (`koyuki.photo`).
    PullPhoto {
        peer: String,
        name: String,
        #[arg(short, long)]
        out: PathBuf,
    },
    /// Back up a photo file to a peer's Pictures/KoyukiBackup folder (`koyuki.photo`).
    BackupPhoto { peer: String, file: PathBuf },
    /// Open an interactive SSH session to an online peer in one command (`koyuki.term`).
    Ssh { peer: String, user: Option<String> },
    /// Mirror a paired phone's screen or launch one phone app in its own window via scrcpy (`koyuki.term`).
    Mirror {
        peer: String,
        #[arg(long)]
        app: Option<String>,
        #[arg(long)]
        low: bool,
    },
    /// Bridge stdin/stdout to a peer's port 22 (for OpenSSH `ProxyCommand`).
    SshStdio { peer: String },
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
        Command::Config { key, value } => {
            let path = default_config_path();
            let mut settings = load_settings();
            match (key, value) {
                (Some(k), Some(v)) => {
                    apply_setting_kv(&mut settings, &k, &v)?;
                    save_settings_to(&path, &settings)?;
                    info!("updated {} = {} in {}", k, v, path.display());
                }
                _ => {
                    println!("{}", serde_json::to_string_pretty(&settings)?);
                }
            }
            Ok(())
        }
        Command::Drop { peer, file } => {
            let client = build_ipc_client()?;
            let (count, sent) = drop_file_checked(&client, &peer, &file).await?;
            info!("sent {count} file(s) ({sent} bytes) to {peer}");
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
        Command::Mkdir { peer, path } => {
            let client = build_ipc_client()?;
            fs_mkdir_checked(&client, &peer, &path).await?;
            info!("created '{path}' on {peer}");
            Ok(())
        }
        Command::Rename { peer, from, to } => {
            let client = build_ipc_client()?;
            fs_rename_checked(&client, &peer, &from, &to).await?;
            info!("renamed '{from}' -> '{to}' on {peer}");
            Ok(())
        }
        Command::Rm { peer, path } => {
            let client = build_ipc_client()?;
            fs_delete_checked(&client, &peer, &path).await?;
            info!("deleted '{path}' on {peer}");
            Ok(())
        }
        Command::ClipHistory { limit } => {
            let items = load_history(limit);
            println!("{}", serde_json::to_string_pretty(&items)?);
            Ok(())
        }
        Command::ClipPin { index, unpin } => {
            pin_history_item_at(&default_history_path(), index, !unpin)?;
            info!("updated pin state for history item {index}");
            Ok(())
        }
        Command::ClipRm { index } => {
            delete_history_item_at(&default_history_path(), index)?;
            info!("removed history item {index}");
            Ok(())
        }
        Command::ClipClear { all } => {
            let removed = clear_history_at(&default_history_path(), !all)?;
            info!("cleared {removed} history item(s)");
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
        Command::Input { peer, kind, value } => {
            let action = match kind.as_str() {
                "move" => {
                    let mut parts = value.split(',');
                    let dx: i32 = parts.next().unwrap_or("0").trim().parse()?;
                    let dy: i32 = parts.next().unwrap_or("0").trim().parse()?;
                    InputAction::MouseMove { dx, dy }
                }
                "click" => InputAction::MouseClick { button: value },
                "button" => {
                    let (btn, state) = value
                        .split_once(':')
                        .ok_or_else(|| anyhow::anyhow!("expected button:down or button:up"))?;
                    let down = match state {
                        "down" => true,
                        "up" => false,
                        other => anyhow::bail!("expected down or up, got '{other}'"),
                    };
                    InputAction::MouseButton {
                        button: btn.to_string(),
                        down,
                    }
                }
                "scroll" => InputAction::MouseScroll { dy: value.trim().parse()?, dx: 0 },
                "type" => InputAction::KeyType { text: value },
                "combo" => InputAction::KeyCombo { keys: value },
                other => anyhow::bail!("unknown input kind '{other}'"),
            };
            let client = build_ipc_client()?;
            send_input_checked(&client, &peer, action).await?;
            info!("sent input '{kind}' to {peer}");
            Ok(())
        }
        Command::Sys { peer } => {
            let client = build_ipc_client()?;
            let stats = request_sys_stats_checked(&client, &peer).await?;
            println!("{}", serde_json::to_string_pretty(&stats)?);
            Ok(())
        }
        Command::Caps { peer } => {
            let client = build_ipc_client()?;
            let caps = request_caps_checked(&client, &peer).await?;
            println!("{}", serde_json::to_string_pretty(&caps)?);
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
        Command::Apps { peer } => {
            let client = build_ipc_client()?;
            let apps = list_remote_apps_checked(&client, &peer).await?;
            println!("{}", serde_json::to_string_pretty(&apps)?);
            Ok(())
        }
        Command::Launch { peer, alias } => {
            let client = build_ipc_client()?;
            send_launch_checked(&client, &peer, &alias).await?;
            info!("launched '{alias}' on {peer}");
            Ok(())
        }
        Command::Ring {
            peer,
            seconds,
            stop,
        } => {
            let client = build_ipc_client()?;
            if stop {
                send_ring_stop_checked(&client, &peer).await?;
                info!("stopped ring on {peer}");
            } else {
                send_ring_checked(&client, &peer, seconds).await?;
                info!("rang {peer} ({seconds}s)");
            }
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
            let photos = list_remote_photos_checked(&client, &peer, limit, 0).await?;
            println!("{}", serde_json::to_string_pretty(&photos)?);
            Ok(())
        }
        Command::PullPhoto { peer, name, out } => {
            let client = build_ipc_client()?;
            let bytes = pull_remote_photo_checked(&client, &peer, &name, None, &out).await?;
            info!("pulled photo '{name}' from {peer} to {} ({bytes} bytes)", out.display());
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
        Command::Mirror { peer, app, low } => {
            let client = build_ipc_client()?;
            mirror_phone_cli_checked(&client, &peer, app, low).await
        }
        Command::SshStdio { peer } => {
            let client = build_ipc_client()?;
            ssh_stdio_checked(&client, &peer).await
        }
        Command::SshProxy { peer, local_port } => {
            let client = build_ipc_client()?;
            ssh_proxy_checked(&client, &peer, local_port).await
        }
    }
}
