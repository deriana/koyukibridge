# koyukibridge

Cross-platform continuity engine (`Windows x86_64` + `Linux Arch/Hyprland`) built on top of `koyukid` / `koyuki-ipc`.
Runs embedded inside `koyukid` (`cargo build --release -p koyukid --features bridge`) for a **single background process**, plus thin CLI commands for one-shot actions.

> **On Hold (Power-State Note):** Penambahan power-state baru (`shutdown`, `hibernate`, dan integrasi BIOS/WoL lanjutan) sengaja di-**hold** dulu sesuai keputusan project — fokus saat ini adalah mematangkan seluruh engine non-power sebelum membangun UI Tauri.

## v0.4.0 Features
- **Persistent Config & Runtime Toggles** (`bridge.toml`): `drop_dir`, `backup_dir`, `enable_clipboard`, `enable_clipboard_images`, `auto_otp`, `enable_notify`, `auto_backup_lan`, `auto_backup_peer`, `theme_sync`.
- **Universal Clipboard** (`koyuki.clip`): text + auto-send/receive PNG (`<= 2 MiB`), CRLF anti-loop, short-only Auto-OTP guard, local history (`clip-history`, `clip-pin`, `clip-rm`, `clip-clear`).
- **File Explorer & Koyuki Drop** (`koyuki.fs`): resume & progress (`resume:<offset>`), folder/multi-drop, home-scoped `ls`, `pull`, `mkdir`, `rename`, `rm`.
- **Photo Explorer & LAN Auto-Backup** (`koyuki.photo`): `photos`, `pull-photo`, `backup-photo` (idempotent `"ok"`/`"skip"` handshake), PNG thumbnail generator, LAN auto-backup watcher.
- **Remote Control** (`koyuki.remote`): concurrent-safe `shot`, delta-skip `peek`, `media` (`play-pause`/`stop`/`next`/`prev`/`vol-up`/`vol-down`/`mute`), bounded virtual `input` (`move`/`click`/`scroll`/`type`/`combo`).
- **App, Theme & Rules** (`koyuki.app`, `koyuki.theme`): `open`, `apps`, `launch`, `ring`, `notify`/mirror, `theme.json` sync, declarative `bridge-rules.json`.
- **Sys Caps & SSH** (`koyuki.sys`, `koyuki.term`): `sys`, `caps`, `lock`/`unlock` (Linux), `ssh`, `ssh-proxy`, `ssh-stdio` (`ProxyCommand`).
