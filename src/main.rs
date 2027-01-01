use anyhow::Result;
use clap::{Parser, Subcommand};
use koyukibridge::fs::default_drop_dir;
use koyukibridge::ipc::build_ipc_client;
use koyukibridge::{drop_file_checked, request_screenshot_checked, run_standalone_daemon};
use std::path::PathBuf;
use tracing::info;

#[derive(Parser)]
#[command(name = "koyukibridge", version, about = "Continuity bridge over koyukid Local IPC")]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run the standalone bridge daemon (note: koyukid built with `--features bridge` already runs this).
    Run {
        /// Folder for incoming Koyuki Drop files (default: ~/Downloads/KoyukiDrop).
        #[arg(long)]
        drop_dir: Option<PathBuf>,
        /// Disable local clipboard polling/broadcasting.
        #[arg(long)]
        no_clip: bool,
    },
    /// Send a file to an online peer over `koyuki.fs` ByteStream.
    Drop {
        peer: String,
        file: PathBuf,
    },
    /// Request a PNG screenshot from an online peer over `koyuki.remote`.
    Shot {
        peer: String,
        #[arg(short, long, default_value = "koyuki-shot.png")]
        out: PathBuf,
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
            let dir = drop_dir.unwrap_or_else(default_drop_dir);
            run_standalone_daemon(dir, no_clip).await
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
    }
}
