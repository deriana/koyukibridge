# koyukibridge

Cross-platform continuity engine (`Windows x86_64` + `Linux Arch/Hyprland`) built on top of `koyukid` / `koyuki-ipc`.
Can run embedded inside `koyukid` (`cargo build --release -p koyukid --features bridge`) for a **single background process**, plus thin CLI commands for one-shot actions.

## v0.2.0 Features
- **Universal Clipboard + Auto-OTP** (`koyuki.clip`): plain-text & JSON, CRLF-safe anti-loop, auto-copy bare OTP code, desktop notification, offline warning.
- **Koyuki Drop** (`koyuki.fs`): QUIC↔WS `ByteStream`, basename sanitization, atomic `.part` save, desktop notification.
- **Remote Screenshot & Media Keys** (`koyuki.remote`): concurrent-safe unique reply channel, `grim`/`scrot` (Linux) + PowerShell `System.Drawing` (Windows), `play-pause`/`next`/`prev`/`vol-up`/`vol-down`/`mute`.
- **System Stats, WoL & Power** (`koyuki.sys`): CPU/RAM/disk/battery/GPU snapshot, Wake-on-LAN magic packet, allowlisted `lock`/`sleep`/`reboot`.
- **URL Handoff & Desktop Notify** (`koyuki.app`): validated `http(s)://` browser handoff & native notifications (`notify-send` / Windows balloon).

## CLI Examples
```bash
koyukibridge drop laptop-linux ./notes.pdf
koyukibridge shot pc-win -o screen.png
koyukibridge sys laptop-linux
koyukibridge wol laptop-linux AA:BB:CC:DD:EE:FF
koyukibridge power laptop-linux lock
koyukibridge open laptop-linux https://github.com/deriana/koyuki
koyukibridge notify laptop-linux "Koyuki" "Halo dari PC"
koyukibridge media pc-win play-pause
```
