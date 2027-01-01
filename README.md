<img src="assets/logo/koyukibridge.svg" width="96" alt="">

# Koyuki Bridge (`koyukibridge`)

Penghubung antar perangkat untuk **Koyuki Ecosystem**: clipboard dan OTP, kirim file, foto, screenshot, kontrol media, statistik sistem, dan SSH, antara **Windows** dan **Linux (Arch/Hyprland)**.

Berjalan di atas [`koyukid`](https://github.com/deriana/koyuki) lewat `koyuki-ipc`, tanpa jaringan P2P atau VPN sendiri. Isinya tiga bagian:

- **Engine** (`src/lib.rs`): tertanam di `koyukid`, jadi cukup **satu proses latar belakang**.
- **CLI** (`koyukibridge`): perintah sekali jalan dari terminal.
- **Aplikasi desktop** ([`desktop/`](desktop)): React di dalam Tauri v2.

![Devices & Control](docs/images/devices.webp)

| | |
| --- | --- |
| ![Files & Drop](docs/images/files.webp) Files & Drop | ![Clipboard & OTP](docs/images/clipboard.webp) Clipboard & OTP |
| ![Screen & Photos](docs/images/screen.webp) Screen & Photos | ![System Monitor](docs/images/monitor.webp) System Monitor |
| ![Applications](docs/images/applications.webp) Applications | ![Terminal & SSH](docs/images/terminal.webp) Terminal & SSH |
| ![Automation](docs/images/automation.webp) Automation | ![Settings](docs/images/settings.webp) Settings |

*Gambar di atas memakai data contoh.*

## Aplikasi desktop

| Halaman | Isi |
| --- | --- |
| **Devices & Control** | Ringkasan sistem peer, kunci layar, dering, kontrol media, buka URL, kirim notifikasi |
| **Files & Drop** | Jelajah folder home peer, buat folder, ganti nama, hapus (dengan konfirmasi), ambil file, kirim file atau folder dengan drag & drop |
| **Clipboard & OTP** | Riwayat clipboard lokal, pin, kode OTP yang terdeteksi, saklar sinkronisasi |
| **Screen & Photos** | Screenshot layar peer, daftar dan unduh foto, status auto-backup LAN |
| **System Monitor** | CPU, RAM, disk, baterai, GPU NVIDIA, dan kemampuan engine peer |
| **Applications** | Jalankan aplikasi yang diizinkan di `bridge-apps.json` milik peer |
| **Terminal & SSH** | Nyalakan proxy SSH per peer dan salin perintah koneksinya |
| **Automation** | Lihat dan nyalakan atau matikan aturan di `bridge-rules.json` |
| **Settings** | Semua isi `bridge.toml`, termasuk folder drop dan backup |

Font dan ikon ikut di dalam aplikasi, jadi tampilannya tidak butuh internet.

## Menjalankan

Butuh Rust, Node.js, [prasyarat Tauri](https://v2.tauri.app/start/prerequisites/), dan repo [`koyuki`](https://github.com/deriana/koyuki) di folder sebelah (`../koyuki`).

Engine, dari folder `koyuki`:

```powershell
cargo build --release -p koyukid --features bridge
```

Aplikasi desktop, dengan `koyukid` sudah menyala:

```powershell
cd desktop
npm install
npm run tauri dev
```

Membuat installer, atau hanya exe-nya dengan `--no-bundle`:

```powershell
npm run tauri -- build
npm run tauri -- build --no-bundle
```

Hasil exe ada di `desktop/src-tauri/target/release/`. Pakai perintah di atas, bukan `cargo build`, karena `cargo build` biasa menghasilkan exe yang mencari dev server.

CLI:

```powershell
cargo run --release -- sys laptop-hyprland
cargo run --release -- drop laptop-hyprland .\foto.zip
cargo run --release -- --help
```

## Fitur engine v0.4.0

- **Konfigurasi & saklar runtime** (`bridge.toml`): `drop_dir`, `backup_dir`, `enable_clipboard`, `enable_clipboard_images`, `auto_otp`, `enable_notify`, `auto_backup_lan`, `auto_backup_peer`, `theme_sync`.
- **Universal Clipboard** (`koyuki.clip`): teks dan PNG (`<= 2 MiB`) otomatis, anti-loop CRLF, Auto-OTP khusus pesan pendek, riwayat lokal (`clip-history`, `clip-pin`, `clip-rm`, `clip-clear`).
- **File Explorer & Koyuki Drop** (`koyuki.fs`): lanjut setelah terputus (`resume:<offset>`), kirim folder, `ls`, `pull`, `mkdir`, `rename`, `rm`, semuanya dibatasi ke folder home.
- **Photo Explorer & LAN Auto-Backup** (`koyuki.photo`): `photos`, `pull-photo`, `backup-photo` (handshake idempotent `"ok"`/`"skip"`), thumbnail PNG, pemantau auto-backup LAN.
- **Remote Control** (`koyuki.remote`): `shot`, `peek` dengan delta-skip, `media` (`play-pause`/`stop`/`next`/`prev`/`vol-up`/`vol-down`/`mute`), `input` virtual terbatas (`move`/`click`/`scroll`/`type`/`combo`).
- **App, Theme & Rules** (`koyuki.app`, `koyuki.theme`): `open`, `apps`, `launch`, `ring`, `notify` dan mirror, sinkronisasi `theme.json`, aturan deklaratif `bridge-rules.json`.
- **Sys Caps & SSH** (`koyuki.sys`, `koyuki.term`): `sys`, `caps`, `lock`/`unlock` (unlock hanya Linux), `ssh`, `ssh-proxy`, `ssh-stdio` (`ProxyCommand`).

> **Ditunda:** power-state baru (`shutdown`, `hibernate`, integrasi BIOS/WoL lanjutan) sengaja di-hold sesuai keputusan project.

Penjelasan kode per file ada di [docs/WALKTHROUGH.md](docs/WALKTHROUGH.md).

## Contoh aturan otomatis

Simpan sebagai `bridge-rules.json` di folder data Koyuki. Lokasi pastinya tertulis di halaman Automation.

```json
[
  {
    "name": "Drop arrival alert",
    "trigger": "drop_received",
    "enabled": true,
    "action": "notify",
    "title": "Koyuki Drop",
    "body": "A file has arrived"
  }
]
```

Trigger: `lan_connected`, `otp_received`, `drop_received`. Aksi: `notify` (`title`, `body`) atau `log` (`message`).

## Koyuki Ecosystem

| Project | Description |
| --- | --- |
| **[Koyuki](https://github.com/deriana/koyuki)** | Core P2P networking & multi-device mesh engine (`koyukid`) |
| **[Koyuki Bridge](https://github.com/deriana/koyukibridge)** | Clipboard, files, remote control and SSH between devices *(this repo)* |
| **[Koyuki Shell](https://github.com/deriana/koyukishell)** | Hyprland desktop shell built with Quickshell |
| **[KoyukiPlay](https://github.com/deriana/koyukiplay)** | Native C++20 media playback & SIMD audio DSP engine |
| **[KoyukiWatch](https://github.com/deriana/koyukiwatch)** | Local & multi-source desktop media app |
| **[KoyukiPet](https://github.com/deriana/koyukipet)** | Live2D AI desktop companion |
| **[KoyukiStudy](https://github.com/deriana/koyukistudy-fe)** · **[API](https://github.com/deriana/koyukistudy-be)** | Offline-first JLPT Japanese study app with Live2D AI sensei & VOICEVOX |

Ikon: [Material Symbols](https://github.com/google/material-design-icons) (Apache-2.0). Font: Alatsi, Instrument Sans, dan Spline Sans Mono (OFL).
