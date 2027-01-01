# koyukibridge

Cross-platform continuity daemon (`Windows x86_64` + `Linux Arch/Hyprland`) built on top of `koyukid` / `koyuki-ipc`.

## v0.1 MVP Features
- Persistent connection + exponential backoff auto-reconnect to `koyukid` Local IPC (`IpcClient`).
- **Universal Clipboard + Auto-OTP** (`koyuki.clip`, echo anti-loop, plain-text & JSON compatible).
- **Koyuki Drop** (`koyuki.fs` via QUIC↔WS `ByteStream`, basename sanitization, atomic `.part` save).
- **Remote Screenshot** (`koyuki.remote`, `grim` on Hyprland/Wayland, PowerShell `System.Drawing` on Windows).

## Usage
```bash
# Run bridge daemon (connects to running koyukid)
koyukibridge run

# Send a file via Koyuki Drop
koyukibridge drop laptop-linux ./notes.pdf

# Request a screenshot from a peer
koyukibridge shot pc-win -o screen.png
```
