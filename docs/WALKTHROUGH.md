# Koyuki Bridge — Code-Level Walkthrough (`d:\coding\koyukibridge`)

Panduan santai buat baca kode `koyukibridge` v0.1 dari ujung ke ujung. Ingat aturan emasnya: **`koyukibridge` nggak bikin jaringan P2P/VPN sendiri** — semuanya numpang `koyukid` lewat `koyuki-ipc` (`IpcClient`).

---

## 1. Gambaran Besar (4 Tugas v0.1)

1. **Nempel ke `koyukid` (`src/ipc.rs` + `src/main.rs`)**: buka koneksi Local IPC (`IpcClient`), subscribe event `WS /v1/events`, dan kalau `koyukid` mati/restart otomatis reconnect pakai exponential backoff (`500ms` → `15s`).
2. **Universal Clipboard + Auto-OTP (`src/clip.rs`)**: pantau clipboard lokal tiap 500ms, broadcast ke peer online di channel `koyuki.clip`, terima clipboard/OTP dari peer lain, plus **anti-loop** biar nggak saling lempar bolak-balik.
3. **Koyuki Drop (`src/fs.rs`)**: kirim & terima file lewat `ByteStream` (`koyuki.fs`) dengan sanitasi nama file (anti path-traversal) dan simpan atomik pakai file sementara `.part`.
4. **Remote Screenshot (`src/remote.rs`)**: terima perintah `screenshot_request` di `koyuki.remote`, jepret layar pakai tool bawaan OS (`grim`/`scrot` di Linux, PowerShell `System.Drawing` di Windows), lalu kirim PNG balik lewat `ByteStream`.

---

## 2. Peta Kode Per File

### A. `src/ipc.rs` — Koneksi Lokal & Backoff
- `build_ipc_client()`: cek env `KOYUKI_IPC_ADDR` + `KOYUKI_IPC_TOKEN` dulu (enak buat testing/custom port); kalau kosong langsung pakai `KoyukiPaths::detect()` + `IpcClient::from_paths()`.
- `online_peers(client)`: panggil `client.peers()` lalu filter `presence.state == "online"`.
- `Backoff`: delay dobel tiap gagal (`500ms`, `1s`, `2s`, `4s`, ... mentok `15s`), dan di-`reset()` begitu koneksi sukses lagi.

### B. `src/clip.rs` — Clipboard & Auto-OTP (`koyuki.clip`)
- `ClipPacket`: enum JSON bertag `type`:
  - `clip`: `{ "type": "clip", "text": "...", "ts_ms": ..., "source": "...", "otp": "..." }`
  - `otp`: `{ "type": "otp", "otp": "123456", ... }` (langsung taruh angkanya doang di clipboard biar tinggal `Ctrl+V`).
- `parse_incoming_clip(raw)`: coba parse JSON `ClipPacket`, kalau gagal fallback ke plain UTF-8 text (jadi `koyuki send pc-win koyuki.clip "halo"` dan contoh `curl` di `PROTOCOL.md` tetap jalan!).
- `extract_otp(text)`: cari keyword Indo/Inggris (`otp`, `kode`, `verifikasi`, `code`, `pin`, `2fa`, dll.), lalu ambil token angka 4–8 digit terdekat sambil skip nomor HP (`+62...`), harga (`Rp25000`, `$1234`), atau tanggal (`2026-01`).
- `LoopGuard`: simpan hash teks (`DefaultHasher` di atas line-ending yang dinormalisasi `\r\n` → `\n`) plus timestamp TTL 10 detik:
  - `record_remote()`: dipanggil **sebelum** `clipboard.set_text(...)`, jadi watcher lokal nggak bakal ngira itu kopian baru dari user.
  - `should_broadcast()`: nolak string kosong, oversized (`> 256 KiB`), duplikat lokal, dan echo dari remote.
- `run_clipboard_watcher()`: seed hash clipboard awal pas start (biar nggak langsung nyebar clipboard lama), lalu polling `arboard::Clipboard` tiap 500ms di `spawn_blocking`.

### C. `src/fs.rs` — Koyuki Drop (`koyuki.fs`)
- `default_drop_dir()`: baca `KOYUKIBRIDGE_DROP_DIR`, default ke `~/Downloads/KoyukiDrop`.
- `sanitize_filename(raw)`: ubah `\` jadi `/`, ambil nama file paling ujung saja, buang karakter kontrol/ilegal Windows, dan tolak `.`/`..` (fallback `"drop.bin"`).
- `unique_dest_path(dir, name)`: kalau file sudah ada, otomatis jadi `note (1).txt`, `note (2).txt`, dst.
- `receive_drop_stream(notice, ws, drop_dir)`: decode `meta_b64` → tulis chunk binary ke `*.part` → `flush()` → `fs::rename` ke nama final (kalau putus di tengah, file `.part` langsung dihapus biar nggak ninggalin sampah rusak).
- `send_drop_file(client, peer, path)`: buka `client.open_stream(peer, "koyuki.fs", meta)` lalu kirim file per chunk 64 KiB.

### D. `src/remote.rs` — Remote Screenshot (`koyuki.remote`)
- `RemoteCommand::ScreenshotRequest { request_id, reply_channel }`: perintah JSON kecil yang dikirim via `koyuki.remote`.
- `capture_screen_png()`:
  - **Linux:** coba `grim -` (native Wayland/Hyprland), fallback `scrot -` (X11).
  - **Windows:** panggil PowerShell `System.Windows.Forms` + `System.Drawing` simpan ke temp PNG lalu baca byte-nya & hapus temp.
- `handle_remote_message()`: tangkap layar di `spawn_blocking`, lalu buka `ByteStream` balik ke `from_node_id` sambil bawa `ScreenshotMeta { type: "screenshot", request_id, format: "png", size }`.
- `request_screenshot()`: pasang `accept_stream("koyuki.remote")` duluan → kasih jeda 80ms supaya channel sempat terdaftar di `koyukid` → kirim `screenshot_request` → tunggu stream balik (timeout 15s) → cek `request_id` → simpan atomik ke `out_path`.

### E. `src/main.rs` — CLI & Loop Daemon
- Subcommand:
  - `koyukibridge` / `koyukibridge run [--drop-dir ...] [--no-clip]`
  - `koyukibridge drop <peer> <file>`
  - `koyukibridge shot <peer> [-o koyuki-shot.png]`
- `run_daemon()`: outer loop `Backoff` + `Ctrl+C` (`watch::channel`).
- `run_session()`:
  - subscribe `WS /v1/events` untuk `koyuki.clip` dan `koyuki.remote`.
  - spawn `run_clipboard_watcher`.
  - spawn `fs_task` yang manggil `accept_stream("koyuki.fs")` **secara sekuensial** (sengaja nggak paralel karena di `koyukid`, `unregister_stream_channel` dipanggil saat stream selesai — kalau tumpang tindih bisa hapus handler stream baru).
  - dispatch `IpcEvent::Message` ke `apply_incoming_clip` atau `handle_remote_message`.

---

## 3. Trace Cepat 3 Alur Utama

1. **Copy teks / OTP di PC → muncul di Laptop:**
   `run_clipboard_watcher` → `LoopGuard::should_broadcast` → `client.send_message(peer, "koyuki.clip", json)` → (lewat `koyukid`) → `WS /v1/events` di Laptop → `parse_incoming_clip` → `apply_incoming_clip` (`LoopGuard::record_remote` + `set_text`).
2. **Kirim file (`koyukibridge drop laptop notes.pdf`):**
   `send_drop_file` → `open_stream("koyuki.fs", meta)` → chunk 64 KiB → `fs_task` di Laptop (`accept_stream`) → `receive_drop_stream` → `.part` → `rename` ke `~/Downloads/KoyukiDrop/notes.pdf`.
3. **Ambil screenshot (`koyukibridge shot pc-win -o screen.png`):**
   `request_screenshot` (pasang `accept_stream` duluan) → `send_message("koyuki.remote", screenshot_request)` → `handle_remote_message` di PC → `capture_screen_png` → `open_stream` balik → simpan atomik ke `screen.png`.

---

## 4. Batasan v0.1 (Sengaja Sederhana)
- Clipboard watcher masih polling 500ms (teks saja, belum gambar).
- `accept_stream("koyuki.fs")` jalan satu-satu (aman dari race `unregister_stream_channel` di `koyukid`).
- Belum ada Web UI / live screen peek / notif mirror (masuk target v0.2).
