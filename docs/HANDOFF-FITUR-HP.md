# Handoff: Ring HP, Notifikasi, Deck, Panggilan

Ditulis 2 Januari 2027. **Semua fitur di dokumen ini belum dikerjakan.** Isinya rencana untuk tiga repo:

| Repo | Peran |
| :--- | :--- |
| `D:\coding\koyukibridge` | Bridge di PC/laptop (Rust), CLI, dan app desktop (`desktop/`, Tauri + React) |
| `D:\coding\koyukimobile` | App HP (Kotlin + Compose) |
| `D:\coding\koyuki` | Jaringan P2P. Fitur di sini tidak perlu mengubahnya |

Urutan kerja: **0. Persiapan → 1. Ring HP → 2. Notifikasi → 3. Deck → 4. Panggilan.** Ring didahulukan karena paling kecil, dan hampir semua bagian PC-nya sudah ada.

Di luar cakupan: layar HP di PC lewat `scrcpy` (fitur "Apps", butuh USB/wireless debugging), suara telepon di PC, dan baca/kirim SMS.

## Arah fitur per device

"PC" = Windows, "laptop" = Arch Linux + Hyprland, "HP" = Android. PC dan laptop memakai kode bridge dan app desktop yang sama; yang berbeda hanya bagian yang menyentuh OS.

| Fitur | PC → HP | Laptop → HP | HP → PC | HP → laptop |
| :--- | :--- | :--- | :--- | :--- |
| 1. Ring | Bunyikan dan hentikan HP | Sama | Sudah ada | Ada, tapi suaranya perlu diperbaiki |
| 2. Notifikasi | Balas, tutup | Sama | Kirim notifikasi | Sama |
| 3. Deck | Tidak ada | Tidak ada | Mouse, keyboard, pintasan | Sama |
| 4. Panggilan | Tolak, senyapkan | Sama | Kabari siapa yang menelepon | Sama |

Mengendalikan HP dengan mouse dan keyboard dari PC/laptop masuk fitur "Apps" (`scrcpy`), bukan Deck.

### Yang dikerjakan di tiap OS

| Fitur | Windows (PC) | Linux/Hyprland (laptop) | Android (HP) |
| :--- | :--- | :--- | :--- |
| 1. Ring | Tombol dan CLI (kode bersama) | Tombol dan CLI (kode bersama), ganti bel `\a` dengan pemutar suara | Bunyi alarm, getar, tombol Ketemu |
| 2. Notifikasi | Toast tanpa proses PowerShell per notifikasi | `notify-send` dengan `--` | Baca, balas, dan tutup notifikasi |
| 3. Deck | `SendInput` | `ydotool` + `wtype` | Touchpad, kotak ketik, pintasan |
| 4. Panggilan | Kartu panggilan (kode bersama), toast | Kartu panggilan (kode bersama), `notify-send` | Deteksi, tolak, senyapkan |

Setiap fitur baru selesai kalau sudah dicoba di **ketiga device**. Kode Linux tidak ikut ter-compile di Windows, jadi bridge harus di-build dan dites juga di laptop.

---

## Kondisi sekarang

- Photos dan tampilan lima tab di `koyukimobile` sudah ditulis, tapi **belum pernah di-compile**. Build pertama lewat GitHub Actions harus lolos dulu sebelum menambah fitur.
- Belum di-push: 2 commit di `koyukimobile`, 1 commit di `koyuki` (`278570b`, perbaikan pelepasan channel).
- Perubahan di `koyukibridge` belum di-commit dan bercampur dengan perubahan lain milik pemilik repo. Jangan di-revert.
- PC dan laptop harus memakai bridge yang baru. Kalau bridge jalan di dalam `koyukid` (`--features bridge`), `koyukid` yang harus di-build ulang.

### Yang sudah bisa dipakai ulang

| Kebutuhan | Sudah ada di |
| :--- | :--- |
| Perintah dengan jawaban berhasil/gagal | PC: `confirm.rs` (`send_confirmed`, `reply`). HP: `PeerStreams.kt` (`command`) |
| Minta data lalu baca jawabannya | HP: `PeerStreams.kt` (`request`, `answer`) |
| Pesan `ring`, `notify`, `notif_mirror` | `app.rs` (`AppCommand`) |
| Tombol "Ring device" dan CLI `ring` | `desktop/src/pages/peer.tsx`, `src/main.rs` |
| Notifikasi desktop | `app.rs` (`notify_local`), dengan setelan `enable_notify` |
| Riwayat di file JSON + halaman desktop | `clip.rs` (pola untuk daftar notifikasi) |
| Pesan `input` dan `media` | `remote.rs` (`InputAction`, `MediaAction`) |
| Memilah pesan masuk di HP | `KoyukiMeshHolder.receive` |

---

## 0. Persiapan

HP sekarang hanya mencatat pesan `koyuki.app` dan `koyuki.sys` ke log, tanpa menjawab. Akibatnya tombol Ring di PC menunggu 15 detik lalu gagal, dan halaman Devices untuk HP selalu gagal memuat.

- [ ] **Jawab perintah dari PC.** Kalau pesan punya `ack_channel`, buka stream ke channel itu dan kirim `{"error":null}` atau `{"error":"alasannya"}`. Terima hanya channel yang berawalan `koyuki.ack.`.
- [ ] **Jawab `caps_request` dan `stats_request`** dengan bentuk `BridgeCaps` dan `SysStats` di `sys.rs`: model HP, RAM, penyimpanan, baterai. Isi `features` dengan kemampuan HP, misalnya `app_ring`, `notif_reply`, `call_control`. Jawab `list_apps` dengan `[]`.
- [ ] **Sembunyikan tombol yang tidak berlaku untuk HP** di `peer.tsx` (Lock, Media, daftar app). Pakai `features`, bukan tebakan dari nama OS.
- [ ] **Ganti jenis foreground service.** `dataSync` dibatasi sekitar 6 jam per hari di Android 15 ke atas. Pindah ke `connectedDevice` (butuh izin `FOREGROUND_SERVICE_CONNECTED_DEVICE` dan `CHANGE_NETWORK_STATE`), di manifest dan di `KoyukiMeshService.startForeground`.
- [ ] **Nyala lagi setelah HP restart** (`BOOT_COMPLETED`), dan tombol di tab More untuk mengecualikan Koyuki dari penghemat baterai. Tanpa ini HP bisa tidak menjawab justru saat sedang dicari.

---

## 1. Ring HP (cari HP yang lupa ditaruh di mana)

**Hasil akhir:** tekan "Ring device" di PC atau laptop, HP berbunyi keras dan bergetar walau sedang mode senyap, sampai dihentikan dari HP atau dari PC.

Berfungsi lewat LAN maupun internet, selama HP menyala, punya koneksi, dan service Koyuki masih hidup.

**Pesan (`koyuki.app`)**
```json
{"type":"ring","seconds":60,"ack_channel":"koyuki.ack.…"}
{"type":"ring_stop","ack_channel":"koyuki.ack.…"}
```
`ring` sudah ada, `ring_stop` baru.

**HP**
- [ ] File baru `Ringer.kt`: putar nada alarm bawaan berulang dengan `AudioAttributes.USAGE_ALARM`, supaya tetap bunyi di mode senyap/getar.
- [ ] Naikkan volume alarm ke maksimal, lalu **kembalikan ke nilai semula** saat berhenti, termasuk kalau terjadi error.
- [ ] Getar berulang (izin `VIBRATE`). Batasi durasi 5–120 detik.
- [ ] Notifikasi prioritas tinggi "HP dicari dari <nama PC>" dengan tombol **Ketemu** untuk berhenti.
- [ ] Ring kedua memperpanjang waktu, tidak memutar suara dobel.

**PC**
- [ ] Tambah `RingStop` di `AppCommand`, fungsi `send_ring_stop_checked`, dan command Tauri-nya.
- [ ] `peer.tsx`: kirim 60 detik untuk HP (sekarang 3), dan ubah tombol jadi "Stop ringing" selama berbunyi.

**Bug lama yang sebaiknya ikut dibereskan:** `ring_local` di Linux hanya mencetak karakter bel (`\a`). Kalau bridge jalan di latar tanpa terminal, kemungkinan besar laptop tidak bunyi sama sekali. Ganti dengan pemutar suara, misalnya `paplay`.

**Selesai kalau:** HP bunyi saat mode senyap dan layar terkunci; berhenti dari kedua sisi; volume alarm kembali seperti semula. Uji juga saat Jangan Ganggu aktif: mode "senyap total" memang bisa memblokir alarm, jadi catat hasilnya.

---

## 2. Notifikasi HP di PC, lengkap dengan balas

**Hasil akhir:** notifikasi dari app yang dipilih muncul di PC/laptop. Dari app desktop bisa dibalas (kalau app-nya mendukung) atau ditutup, dan di HP ikut tertutup.

**Pesan (`koyuki.app`)**

HP → PC. `notif_mirror` sudah ada dengan `app`, `title`, `body`. Tambahkan field opsional, supaya versi lama tetap bisa membaca:
```json
{"type":"notif_mirror","app":"WhatsApp","title":"Budi","body":"Jadi jam berapa?",
 "key":"0|com.whatsapp|…","package":"com.whatsapp","category":"msg","can_reply":true,"ts_ms":1798826990106}
{"type":"notif_removed","key":"0|com.whatsapp|…"}
```
PC → HP, dua-duanya memakai `ack_channel`:
```json
{"type":"notif_reply","key":"0|com.whatsapp|…","text":"Jam 7"}
{"type":"notif_dismiss","key":"0|com.whatsapp|…"}
```

**HP**
- [ ] `NotifMirror.kt`: turunan `NotificationListenerService`, didaftarkan di manifest dengan izin `BIND_NOTIFICATION_LISTENER_SERVICE`.
- [ ] **Lewati:** notifikasi Koyuki sendiri (mencegah bolak-balik), yang sedang berjalan (musik, unduhan), ringkasan grup, yang bertanda `LOCAL_ONLY`, dan yang isinya sama dengan kiriman terakhir untuk `key` itu.
- [ ] **Balas:** cari action yang punya `RemoteInput`, isi dengan `RemoteInput.addResultsToIntent`, lalu kirim `PendingIntent`-nya. Kalau notifikasinya sudah hilang, jawab dengan error yang jelas.
- [ ] **Tutup:** `cancelNotification(key)`.
- [ ] Kirim hanya ke peer `trusted` yang online, dari `Dispatchers.IO`. Kalau mesh mati, buang saja, jangan ditumpuk.
- [ ] Kartu "Mirror Notif ke Desktop" di tab More sesuai desain: saklar utama, lalu daftar app yang pernah mengirim notifikasi dengan saklar masing-masing. **Bawaannya mati untuk setiap app**, supaya notif bank tidak ikut terkirim tanpa sengaja.

**PC**
- [ ] Simpan 50 notifikasi terakhir di `bridge-notifs.json`, dengan pola yang sama seperti riwayat clipboard. Hapus saat `notif_removed` datang.
- [ ] Halaman baru "Notifications" di desktop: daftar, kotak balas (hanya kalau `can_reply`), tombol tutup, dan bersihkan semua.
- [ ] Toast tetap dari `notify_local`. Versi pertama cukup memberi tahu; balasnya dari halaman Notifications.
- [ ] `notify_local` di Linux: tambahkan `--` sebelum judul dan isi. Tanpa itu, isi pesan yang diawali `-` dibaca `notify-send` sebagai opsi.
- [ ] `notify_local` di Windows menyalakan satu proses PowerShell untuk tiap toast. Untuk notifikasi yang ramai, ganti ke pemanggilan WinRT langsung atau batasi jumlahnya.

**Batasan Android yang perlu diketahui**
- Akses notifikasi harus dinyalakan manual di Pengaturan. Di Android 13 ke atas, app dari APK mungkin perlu "Izinkan setelan terbatas" dulu di Info Aplikasi.
- Android 15 ke atas menyembunyikan isi notifikasi sensitif seperti OTP dari app pihak ketiga. Jangan janjikan OTP otomatis lewat jalur ini.

**Selesai kalau:** pesan WhatsApp muncul di PC, balasan dari PC sampai ke lawan bicara, menutup di satu sisi menutup di sisi lain, dan app yang tidak dipilih tidak pernah terkirim.

---

## 3. Deck (touchpad, keyboard, tombol pintasan)

**Hasil akhir:** tab Remote di HP punya touchpad, kotak ketik, dan tombol pintasan buatan sendiri untuk PC/laptop yang dipilih.

### Masalah di `remote.rs` yang harus diselesaikan dulu
- **Windows:** klik dan scroll belum ada, dan tiap gerakan mouse menyalakan satu proses PowerShell. Terlalu lambat untuk touchpad.
- **Windows:** `key_type` memakai `SendKeys` tanpa meng-escape `+ ^ % ~ ( ) { }`, jadi teks seperti `a+b` salah ketik.
- **Linux/Hyprland:** klik, scroll, dan kombinasi tombol memakai `xdotool`, yang tidak menjangkau jendela Wayland asli. Hasil perintahnya juga diabaikan, jadi HP tetap diberi tahu "berhasil".

**PC**
- [ ] **Windows:** pindahkan mouse, keyboard, dan tombol media ke `SendInput` (crate `windows-sys`). Teks memakai `KEYEVENTF_UNICODE`.
- [ ] **Linux:** mouse lewat `ydotool` (butuh `ydotoold` aktif), keyboard lewat `wtype`. Kalau alatnya tidak ada atau gagal, kembalikan error yang menyebut nama alatnya. Cek versi `ydotool` di laptop, karena argumennya berbeda antarversi.
- [ ] Tambah aksi `mouse_button` dengan `button` dan `down`, supaya bisa drag.
- [ ] **Jalur khusus untuk touchpad:** satu ByteStream di channel `koyuki.remote.input`, satu `InputAction` JSON per baris. Pesan biasa tidak cocok, karena tiap pesan diproses di task sendiri (urutannya tidak terjamin) dan membuka stream baru. Potongan data tidak selalu pas satu baris, jadi kumpulkan sampai `\n`.
- [ ] Batasi panjang baris, serta nilai `dx`, `dy`, dan scroll. Baris yang rusak menutup stream.
- [ ] Lepaskan semua tombol yang masih ditekan saat stream putus, supaya mouse tidak nyangkut dalam keadaan drag.
- [ ] Ganti daftar 7 kombinasi tetap dengan pembaca kombinasi: `ctrl/alt/shift/super` ditambah satu tombol yang dikenal. Yang tidak dikenal ditolak.
- [ ] Setelan baru `enable_remote_input` untuk mematikan seluruh kontrol dari HP.

**HP**
- [ ] Touchpad: geser satu jari, tap = klik kiri, tap dua jari = klik kanan, geser dua jari = scroll, tahan lalu geser = drag. Ditambah tombol Klik Kiri dan Klik Kanan sesuai desain.
- [ ] Gabungkan gerakan dan kirim paling sering tiap 16 ms. Buka stream saat tab Remote tampil, tutup saat ditinggal.
- [ ] Kotak ketik untuk mengirim teks dan Enter. `key_type` dibatasi 512 byte per kiriman.
- [ ] Tombol pintasan yang bisa ditambah, diubah, dan dihapus: kombinasi tombol, media, buka app, buka URL, atau Lock. Disimpan di HP.

**Batasan Windows:** input tidak sampai ke jendela yang jalan sebagai administrator, prompt UAC, dan layar terkunci. Ini aturan Windows, bukan bug.

**Selesai kalau:** kursor terasa langsung mengikuti jari di WiFi yang sama; klik, klik kanan, scroll, dan drag jalan di Windows dan Hyprland; teks `a+b (50%)` terketik persis; memutus WiFi saat drag tidak membuat tombol mouse nyangkut.

---

## 4. Panggilan ringan

**Hasil akhir:** saat ada telepon masuk, PC menampilkan siapa yang menelepon, dengan tombol **Tolak** dan **Senyapkan**. Suara tetap di HP.

Kerjakan setelah fitur 2, karena sumbernya notifikasi berkategori `call`. Dengan begitu panggilan WhatsApp ikut terbaca, dan izin log panggilan tidak diperlukan.

**Pesan (`koyuki.app`)**
```json
{"type":"call_state","state":"ringing","key":"…","app":"Telepon","caller":"Budi","can_decline":true}
{"type":"call_state","state":"ended","key":"…"}
{"type":"call_action","key":"…","action":"decline","ack_channel":"koyuki.ack.…"}
```
`action` berisi `decline` atau `silence`.

**HP**
- [ ] Deteksi dari `NotifMirror.kt` lewat `CATEGORY_CALL`, dan lewati aturan "abaikan yang sedang berjalan" khusus untuk kategori ini. Bedakan panggilan masuk dari panggilan yang sudah tersambung.
- [ ] **Tolak:** pakai `EXTRA_DECLINE_INTENT` dari notifikasi panggilan (Android 12 ke atas). Cadangan untuk telepon biasa: `TelecomManager.endCall()` dengan izin `ANSWER_PHONE_CALLS`.
- [ ] **Senyapkan:** matikan suara dering (`STREAM_RING`) lalu kembalikan saat panggilan selesai. `TelecomManager.silenceRinger()` tidak bisa dipakai app biasa. Kalau HP menolak karena izin Jangan Ganggu, arahkan ke pengaturannya.
- [ ] Saklar sendiri di tab More, terpisah dari mirror notif biasa.

**PC**
- [ ] Kartu panggilan di app desktop, tampil di halaman mana pun selama berdering, dan hilang saat `ended` atau HP offline.
- [ ] Toast "Budi menelepon" untuk saat app desktop tertutup.

**Selesai kalau:** nama penelepon muncul di PC untuk telepon biasa dan WhatsApp; Tolak memutus panggilan; Senyapkan menghentikan dering tanpa memutus; volume dering kembali seperti semula.

---

## Aturan untuk yang mengerjakan

- **Ikuti `AGENTS.md` tiap repo.** `koyukimobile` dan `koyuki`: commit setiap perubahan. `koyukibridge`: jangan commit tanpa diminta. Push di mana pun perlu izin.
- **Commit murni atas nama pemilik repo.** Jangan tambahkan `Co-Authored-By` untuk AI atau baris "Generated with …".
- **Jangan menyalin kode nectarlink** (GPL-3.0/MPL-2.0). Idenya boleh, kodenya ditulis sendiri.
- **Jangan blokir thread event FFI.** Semua panggilan `KoyukiMobileNode` dijalankan di `Dispatchers.IO`.
- **Isi notifikasi dan nama penelepon jangan ditulis ke log**, baik di PC maupun HP. `handle_app_message` sekarang mencatat judul notifikasi; hapus itu saat mengerjakan fitur 2.
- **Build ringan:** maksimal 3 thread, satu build pada satu waktu.

### Cara mengetes
- **PC:** `cargo test` di `koyukibridge`. Tambah tes yang meniru HP, seperti `phone_gallery_and_backup_e2e` di `lib.rs`.
- **Desktop:** `npx tsc --noEmit` dan `npx vite build` di `desktop/`, lalu `cargo check` di `desktop/src-tauri/`.
- **HP:** tidak bisa di-build di PC ini (tidak ada Android SDK). APK dibuat GitHub Actions saat push ke `main`, dan **mengganti APK di rilis v0.3.0**.
- Suara, izin, dan notifikasi hanya bisa dipastikan di HP asli.

## Keputusan untuk pemilik

Kalau tidak ada jawaban, pakai kolom bawaan.

| Pertanyaan | Bawaan |
| :--- | :--- |
| Berapa lama HP berbunyi? | 60 detik, bisa dihentikan dari kedua sisi |
| Notifikasi dikirim ke mana? | Semua PC/laptop `trusted` yang online |
| App apa saja yang ikut? | Tidak ada, sampai dinyalakan satu per satu |
| Riwayat notifikasi disimpan di PC? | Ya, 50 terakhir, sebagai teks biasa di folder konfigurasi Koyuki |
| Kontrol dari HP (Deck) boleh secara bawaan? | Ya, sama seperti sekarang, dengan setelan untuk mematikan |
