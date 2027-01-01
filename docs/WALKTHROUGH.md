# Koyuki Bridge — Code-Level Walkthrough (`d:\coding\koyukibridge`)

Panduan santai buat baca kode `koyukibridge` v0.3.0. Aturan emasnya tetap: **tidak bikin jaringan P2P/VPN sendiri** — semuanya numpang `koyukid` lewat `koyuki-ipc`.

---

## 1. Gambaran Besar (1 Proses di Desktop)
- `koyukibridge` adalah **library crate** (`src/lib.rs`) + **CLI tipis** (`src/main.rs`).
- `koyukid` di-build dengan `--features bridge` sehingga otomatis mengangkat `koyukibridge::run_bridge_with_client(...)` di dalam 1 proses (`KoyukiCoreDaemon` di Windows, graphical session di Linux).

---

## 2. Peta Kode Per File

| File | Channel | Fungsi Utama |
|---|---|---|
| `src/lib.rs` | semua | `run_bridge_with_client`, `run_session`, accept loop sekuensial `koyuki.fs` & `koyuki.photo`, helper `*_checked` |
| `src/ipc.rs` | lokal | `build_ipc_client`, `online_peers`, `ensure_peer_online` (fail-fast kalau offline), `Backoff` |
| `src/clip.rs` | `koyuki.clip` | JSON/plain/PNG (`png = "0.18"`, max 2 MiB), `extract_otp` (pesan pendek `<= 200` char / `<= 3` baris), `LoopGuard`, riwayat 50 item `history.json` |
| `src/fs.rs` | `koyuki.fs` | `drop` (push atomik `.part`), `ls` & `pull` dengan `resolve_under_home()` (anti traversal keluar `$HOME`) |
| `src/photo.rs` | `koyuki.photo` | `photos` (list gambar di `~/Pictures` & `KoyukiBackup`) + `backup-photo` idempotent (skip kalau ukuran sama) |
| `src/remote.rs` | `koyuki.remote` | `shot` (unique reply channel `koyuki.remote.<req_id>`), `peek` (framed `[4B len][PNG]`), `media` (`playerctl`/`wpctl` & `WScript.Shell`) |
| `src/sys.rs` | `koyuki.sys` | `collect_stats` (`/proc` + `/etc/hostname` + `df` / `Get-CimInstance` + `nvidia-smi`), WoL 102-byte, power allowlist (`lock`/`sleep`/`reboot`) |
| `src/app.rs` | `koyuki.app` | `validate_http_url` (`http/https` saja), `notify_local`, `launch` dari allowlist `bridge-apps.json` |
| `src/term.rs` | `koyuki.term` | `ssh-proxy` (`ByteStream` ↔ `127.0.0.1:22`, allowlist port `22` saja, tetap pakai OpenSSH key/auth asli) |
| `src/main.rs` | CLI | Parsing argumen (`run`, `drop`, `ls`, `pull`, `clip-history`, `shot`, `peek`, `sys`, `wol`, `power`, `open`, `launch`, `notify`, `media`, `photos`, `backup-photo`, `ssh-proxy`) |

---

## 3. Catatan Keamanan & Status Hold
- **Power-state di-hold:** `shutdown`, `hibernate`, dan tuning BIOS/WoL lanjutan sengaja ditunda dulu; fokus v0.4.0 adalah mematangkan seluruh engine sebelum UI Tauri.
- **`koyuki.term`:** hanya mengizinkan port `22` ke `127.0.0.1` (`ssh`, `ssh-proxy`, `ssh-stdio`).
- **`koyuki.fs`:** `resolve_under_home()` wajib canonicalize dan cek `starts_with(home)`; `mkdir`/`rename` menolak `..`.
- **`koyuki.app`:** URL dibatasi `http://` / `https://`; `launch` hanya dari allowlist `bridge-apps.json`.
- **`koyuki.remote`:** `input combo` dibatasi allowlist, `key_type` dibatasi `<= 512` byte, `peek` dibatasi `1..=30` frame + delta-skip frame tidak berubah (`[0,0,0,0]`).
- **`koyuki.clip`:** Auto-OTP hanya jalan untuk pesan pendek (`<= 200` char, `<= 3` baris) dan menghormati toggle `auto_otp` / `enable_clipboard` di `bridge.toml`.
