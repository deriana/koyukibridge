mod clip;
mod fs;
mod ipc;
mod remote;

use anyhow::Result;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use clap::{Parser, Subcommand};
use clip::{CHANNEL_CLIP, LoopGuard, apply_incoming_clip, parse_incoming_clip, run_clipboard_watcher};
use fs::{CHANNEL_FS, default_drop_dir, receive_drop_stream, send_drop_file};
use ipc::{Backoff, build_ipc_client};
use koyuki_ipc::{IpcClient, IpcEvent};
use remote::{CHANNEL_REMOTE, handle_remote_message, request_screenshot};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::sync::watch;
use tracing::{error, info, warn};

#[derive(Parser)]
#[command(name = "koyukibridge", version, about = "Continuity bridge over koyukid Local IPC")]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run the persistent bridge daemon (default).
    Run {
        /// Folder for incoming Koyuki Drop files (default: ~/Downloads/KoyukiDrop).
        #[arg(long)]
        drop_dir: Option<PathBuf>,
        /// Disable local clipboard polling/broadcasting.
        #[arg(long)]
        no_clip: bool,
    },
    /// Send a file to a peer over `koyuki.fs` ByteStream.
    Drop {
        peer: String,
        file: PathBuf,
    },
    /// Request a PNG screenshot from a peer over `koyuki.remote`.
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
            run_daemon(dir, no_clip).await
        }
        Command::Drop { peer, file } => {
            let client = build_ipc_client()?;
            let sent = send_drop_file(&client, &peer, &file).await?;
            info!("sent {} ({sent} bytes) to {peer}", file.display());
            Ok(())
        }
        Command::Shot { peer, out } => {
            let client = build_ipc_client()?;
            let bytes = request_screenshot(&client, &peer, &out).await?;
            info!("saved screenshot from {peer} to {} ({bytes} bytes)", out.display());
            Ok(())
        }
    }
}

async fn run_daemon(drop_dir: PathBuf, no_clip: bool) -> Result<()> {
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        let _ = shutdown_tx.send(true);
    });

    let mut backoff = Backoff::default();
    let guard = Arc::new(Mutex::new(LoopGuard::new()));
    info!("koyukibridge started (drop_dir={})", drop_dir.display());

    loop {
        if *shutdown_rx.borrow() {
            info!("koyukibridge shutting down");
            return Ok(());
        }

        let client = match build_ipc_client() {
            Ok(c) => c,
            Err(err) => {
                let wait = backoff.next_delay();
                warn!("cannot build IPC client: {err:#}; retrying in {wait:?}");
                if sleep_or_shutdown(wait, &mut shutdown_rx).await {
                    return Ok(());
                }
                continue;
            }
        };

        let self_info = match client.self_info().await {
            Ok(info) => info,
            Err(err) => {
                let wait = backoff.next_delay();
                warn!("koyukid unavailable: {err:#}; retrying in {wait:?}");
                if sleep_or_shutdown(wait, &mut shutdown_rx).await {
                    return Ok(());
                }
                continue;
            }
        };

        backoff.reset();
        info!(
            "connected to koyukid as '{}' ({} trusted peers)",
            self_info.meta.name, self_info.trusted_peers
        );

        let err = run_session(
            client,
            self_info.meta.name,
            drop_dir.clone(),
            no_clip,
            guard.clone(),
            shutdown_rx.clone(),
        )
        .await;

        if *shutdown_rx.borrow() {
            info!("koyukibridge shutting down");
            return Ok(());
        }
        let wait = backoff.next_delay();
        warn!("IPC session ended ({err:?}); reconnecting in {wait:?}");
        if sleep_or_shutdown(wait, &mut shutdown_rx).await {
            return Ok(());
        }
    }
}

async fn sleep_or_shutdown(dur: std::time::Duration, shutdown: &mut watch::Receiver<bool>) -> bool {
    tokio::select! {
        _ = tokio::time::sleep(dur) => false,
        _ = shutdown.changed() => true,
    }
}

async fn run_session(
    client: IpcClient,
    self_name: String,
    drop_dir: PathBuf,
    no_clip: bool,
    guard: Arc<Mutex<LoopGuard>>,
    mut shutdown: watch::Receiver<bool>,
) -> Result<()> {
    let mut events = client
        .subscribe_events(&[CHANNEL_CLIP, CHANNEL_REMOTE])
        .await?;

    let (stop_tx, stop_rx) = watch::channel(false);

    if !no_clip {
        let clip_client = client.clone();
        let clip_guard = guard.clone();
        let clip_stop = stop_rx.clone();
        tokio::spawn(async move {
            run_clipboard_watcher(clip_client, self_name, clip_guard, clip_stop).await;
        });
    }

    // Sequential accept loop avoids unregister_stream_channel races in koyukid.
    let fs_client = client.clone();
    let mut fs_stop = stop_rx;
    let fs_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = fs_stop.changed() => break,
                res = fs_client.accept_stream(CHANNEL_FS) => {
                    match res {
                        Ok((notice, ws)) => {
                            if let Err(err) = receive_drop_stream(notice, ws, &drop_dir).await {
                                error!("drop receive failed: {err:#}");
                            }
                        }
                        Err(err) => {
                            warn!("fs accept_stream ended: {err:#}");
                            break;
                        }
                    }
                }
            }
        }
    });

    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            ev = events.recv() => {
                let Some(ev) = ev else { break };
                if let IpcEvent::Message { from_node_id, from_name, channel, payload_b64, .. } = ev {
                    let Ok(raw) = STANDARD.decode(&payload_b64) else { continue };
                    match channel.as_str() {
                        CHANNEL_CLIP => {
                            if let Some(pkt) = parse_incoming_clip(&raw) {
                                let clip_guard = guard.clone();
                                match tokio::task::spawn_blocking(move || {
                                    apply_incoming_clip(&pkt, &clip_guard)
                                })
                                .await
                                {
                                    Ok(Ok(())) => {}
                                    Ok(Err(err)) => {
                                        warn!("failed to apply clip from {from_name}: {err:#}");
                                    }
                                    Err(err) => warn!("clip task panicked: {err}"),
                                }
                            }
                        }
                        CHANNEL_REMOTE => {
                            let remote_client = client.clone();
                            tokio::spawn(async move {
                                if let Err(err) = handle_remote_message(&remote_client, &from_node_id, &raw).await {
                                    warn!("remote request from {from_name} failed: {err:#}");
                                }
                            });
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    let _ = stop_tx.send(true);
    fs_task.abort();
    Ok(())
}
