# koyukibridge

Cross-platform continuity engine (`Windows x86_64` + `Linux Arch/Hyprland`) built on top of `koyukid` / `koyuki-ipc`.
Runs embedded inside `koyukid` (`cargo build --release -p koyukid --features bridge`) for a **single background process**, plus thin CLI commands for one-shot actions.

## v0.3.0 Features
- **SSH TCP Tunnel** (`koyuki.term`): `ByteStream` ↔ `127.0.0.1:22` (allowlisted port 22, zero port forwarding, uses real OpenSSH auth).
- **File Explorer & Koyuki Drop** (`koyuki.fs`): `drop` (push), `ls` & `pull` (canonicalized inside home dir), atomic `.part` save, desktop notification.
- **Photo Explorer & LAN Auto-Backup** (`koyuki.photo`): `photos` list + idempotent `backup-photo` (skips identical size).
- **Universal Clipboard, Auto-OTP, History & PNG Images** (`koyuki.clip`): plain-text/JSON/PNG (`<= 2 MiB`), CRLF-safe anti-loop, short-only Auto-OTP guard (`<= 200` chars / `<= 3` lines), 50-item local history.
- **Remote Screenshot, Live Screen Peek & Media Keys** (`koyuki.remote`): concurrent-safe unique reply channel, `grim`/`scrot` (Linux) + PowerShell `System.Drawing` (Windows), framed live peek, media controls.
- **System Stats, WoL & Power** (`koyuki.sys`): CPU/RAM/disk/battery/GPU snapshot, Wake-on-LAN magic packet, allowlisted `lock`/`sleep`/`reboot`.
- **URL Handoff, App Launcher & Desktop Notify** (`koyuki.app`): validated `http(s)://`, `bridge-apps.json` allowlist, native notifications.

## CLI Examples
```bash
koyukibridge ssh-proxy laptop-hyprland -p 2222
koyukibridge ls laptop-hyprland Downloads
koyukibridge pull laptop-hyprland Downloads/note.txt -o note.txt
koyukibridge drop laptop-hyprland ./notes.pdf
koyukibridge clip-history --limit 20
koyukibridge shot pc-win -o screen.png
koyukibridge peek pc-win --frames 5 --interval-ms 1000 -o ./peek
koyukibridge media pc-win play-pause
koyukibridge sys laptop-hyprland
koyukibridge wol laptop-hyprland AA:BB:CC:DD:EE:FF
koyukibridge power laptop-hyprland lock
koyukibridge open laptop-hyprland https://github.com/deriana/koyuki
koyukibridge launch laptop-hyprland terminal
koyukibridge notify laptop-hyprland "Koyuki" "Halo dari PC"
koyukibridge photos laptop-hyprland --limit 50
koyukibridge backup-photo pc-win ./IMG_001.jpg
```
