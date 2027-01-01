# Koyuki Bridge — Code-Level Walkthrough (`d:\coding\koyukibridge`)

Panduan santai buat baca kode `koyukibridge` dari ujung ke ujung. Aturan emasnya: **`koyukibridge` nggak bikin jaringan P2P/VPN sendiri** — semuanya numpang `koyukid` lewat `koyuki-ipc` (`IpcClient`).

---

## 1. Gambaran Besar (Arsitektur 1 Proses)

- Repo `koyukibridge` menyediakan **library crate** (`src/lib.rs`) + **CLI tipis** (`src/main.rs`).
- Saat `koyukid` di-build dengan `--features bridge`, `koyukid` langsung memanggil `koyukibridge::run_bridge_with_client(...)` sebagai task background — jadi di Windows & Linux cukup **1 proses (`koyukid`)**, **1 auto-start**, dan **1 system tray** (konsisten dengan `koyukimobile` yang 1 APK).
- CLI `koyukibridge drop` & `koyukibridge shot` tetap ada sebagai perintah satu-shot ringan.

---

## 2. Peta Kode Per File

### A. `src/lib.rs` — Orkestrator Bridge
- `BridgeConfig`: `drop_dir` (default `~/Downloads/KoyukiDrop`) + `enable_clipboard` (`true`).
- `run_bridge_with_client(client, cfg, shutdown)`: dipakai saat **embedded di `koyukid`**; tetap punya reconnect loop `Backoff` kalau IPC kedip dan ikut berhenti rapi saat `shutdown` dikirim.
- `run_standalone_daemon(drop_dir, no_clip)`: mode standalone (`koyukibridge run`).
- `drop_file_checked()` & `request_screenshot_checked()`: cek `ensure_peer_online()` dulu supaya langsung gagal cepat dengan pesan jelas kalau peer offline / nggak ketemu.
- `run_session()`: subscribe `WS /v1/events` (`koyuki.clip`, `koyuki.remote`), spawn `run_clipboard_watcher`, dan jalankan `accept_stream("koyuki.fs")` secara sekuensial.

### B. `src/ipc.rs` — Koneksi Lokal, Offline Guard & Backoff
- `build_ipc_client()`: cek env `KOYUKI_IPC_ADDR` + `KOYUKI_IPC_TOKEN`, fallback `KoyukiPaths::detect()` + `IpcClient::from_paths()`.
- `online_peers(client)`: panggil `client.peers()` lalu filter `presence.state == "online"`.
- `resolve_online_peer(peers, query)` / `ensure_peer_online(client, peer)`: cari peer pakai exact `node_id`, nama (case-insensitive), atau prefix unik `node_id`; kalau **offline** atau **tidak ketemu** langsung return error yang jelas.
- `Backoff`: delay eksponensial `500ms` → `15s`, reset saat koneksi sukses.

### C. `src/clip.rs` — Clipboard & Auto-OTP (`koyuki.clip`)
- `ClipPacket`: JSON bertag `type` (`clip` / `otp`) + fallback plain UTF-8 text.
- **Auto-OTP langsung ke clipboard**: `ClipPacket::clipboard_text()` mengembalikan `otp` saja begitu `extract_otp()` menemukan kode 4–8 digit (bahkan dari plain text seperti `"Kode OTP masuk Anda: 482913"` → clipboard langsung berisi `482913`).
- `LoopGuard`: hash teks (`DefaultHasher` + normalisasi CRLF→LF), TTL 10 detik, supaya copy dari remote nggak memantul balik.
- **Logging lengkap**: setiap OTP/clipboard masuk mencatat `from` (nama device), `node_id`, dan `otp`/`bytes`.
- **Offline warning**: kalau user copy teks lokal tapi tidak ada trusted peer yang online, log 1× warning (`no trusted peers are online — skipped sync`) tanpa spam setiap 500ms.

### D. `src/fs.rs` — Koyuki Drop (`koyuki.fs`)
- `sanitize_filename()` (anti path-traversal), `unique_dest_path()` (`file (1).ext`), simpan atomik lewat `.part` → `rename`.
- Log penerimaan menyertakan `from`, `node_id`, `path`, dan `bytes`.

### E. `src/remote.rs` — Remote Screenshot & Media Keys (`koyuki.remote`)
- **Aman untuk request bersamaan**: `request_screenshot()` bikin `request_id` unik (`shot-<pid>-<unix_ms>-<seq>`) dan reply channel unik `koyuki.remote.<request_id>`, jadi 2+ device yang minta screenshot di detik yang sama **tidak pernah tabrakan** di `unregister_stream_channel`.
- Capture OS native: `grim -` (Wayland/Hyprland) / fallback `scrot -` (X11) di Linux, PowerShell `System.Drawing` di Windows.
- **Media keys (`RemoteCommand::Media`)**: `play_pause`, `next`, `prev`, `vol_up`, `vol_down`, `mute` lewat `playerctl`/`wpctl` (Linux) dan `WScript.Shell` `SendKeys` (Windows).
- Log lengkap menyertakan `from`/`to`, `node_id`, `request_id`, `reply_channel`, dan `bytes`.

### F. `src/sys.rs` — System Stats, WoL & Power (`koyuki.sys`)
- `collect_stats()`: baca CPU/RAM/disk/baterai + optional `nvidia-smi` dari `/proc` & `df` (Linux) atau `Get-CimInstance` (Windows).
- `request_sys_stats()` pakai unique reply channel `koyuki.sys.<request_id>` biar aman kalau dipanggil barengan.
- `build_wol_packet()` + `send_wol()`: bangun magic packet 102-byte (6×`0xFF` + 16×MAC) dan kirim UDP broadcast port 9.
- `execute_power_action()`: allowlist ketat (`lock`, `sleep`, `reboot`).

### G. `src/app.rs` — URL Handoff & Desktop Notify (`koyuki.app`)
- `validate_http_url()`: hanya mengizinkan `http://` dan `https://` tanpa whitespace/control char (mencegah `file://` atau injection).
- `open_url_local()`: `xdg-open` (Linux) / `rundll32 url.dll,FileProtocolHandler` (Windows, tanpa `cmd.exe`).
- `notify_local()`: best-effort `notify-send` (Linux) / balloon tooltip Windows; juga otomatis dipanggil saat Auto-OTP & Koyuki Drop diterima.

### H. `src/main.rs` — CLI Tipis
- Parsing subcommand (`run`, `drop`, `shot`, `sys`, `wol`, `power`, `open`, `notify`, `media`) lalu memanggil helper dari `koyukibridge` lib.

---

## 3. Build `koyukid` dengan Bridge Tertanam
Di folder `koyuki`:
```bash
# Pastikan folder koyukibridge sejajar (sibling) dengan folder koyuki
cargo build --release -p koyukid --features bridge
```
*(Di `koyukid/Cargo.toml`, feature `bridge` diset `default = []` supaya CI standalone repo `koyuki` tetap hijau walau `koyukibridge` tidak di-clone.)*
