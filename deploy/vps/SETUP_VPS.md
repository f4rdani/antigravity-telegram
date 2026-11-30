# Panduan Setup `agy-tg` di VPS Linux (x86_64)

Paket ini berisi binary rilis `agy-tg` yang sudah terkompilasi, template konfigurasi aman tanpa secret, unit `systemd`, dan installer otomatis untuk menjalankan Antigravity CLI (`agy`) remote 1:1 via Telegram di VPS Anda sendiri.

## 1. Isi Paket & Spesifikasi Binary

- **Arsitektur**: Linux `x86_64` (`amd64`), compiled `x86_64-unknown-linux-musl` (**fully statically linked**).
- **Portabilitas**: Jalan langsung tanpa ketergantungan versi glibc di Ubuntu 20.04/22.04/24.04+, Debian 11/12/13+, Rocky/AlmaLinux, Fedora, maupun Alpine.

Isi folder `agy-tg-vps/`:
- `agy-tg` — binary executable `agy-tg`
- `install.sh` — installer otomatis & idempoten
- `config.toml.example` — template konfigurasi mode `polling` (siap pakai untuk VPS, `[instabox]` dinonaktifkan)
- `env.example` — template environment (`TELEGRAM_BOT_TOKEN`, `RUST_LOG`)
- `agy-tg.service.example` — template service `systemd`
- `SETUP_VPS.md` — panduan ini

---

## 2. Prasyarat di VPS

1. VPS Linux **x86_64** (`uname -m` menghasilkan `x86_64`).
2. **`agy` CLI** (Antigravity CLI) sudah terinstall dan sudah login akun Google Anda di VPS:
   ```bash
   which agy
   agy --version
   ```
   *(Jika belum login di VPS, Anda juga bisa login lewat bot Telegram nanti via perintah `/login`, selama binary `agy` sudah terpasang.)*
3. Package dasar `unzip` (untuk ekstrak ZIP) dan **opsional** `fonts-dejavu-core` jika ingin tombol `[View Table as PNG]` menampilkan font yang rapi pada VPS headless:
   ```bash
   sudo apt-get update && sudo apt-get install -y unzip fonts-dejavu-core
   ```

---

## 3. Cara Extract & Install

Upload `agy-tg-vps-linux-amd64.zip` ke VPS Anda (misal via `scp`), lalu jalankan:

```bash
unzip agy-tg-vps-linux-amd64.zip
cd agy-tg-vps
chmod +x agy-tg install.sh
./install.sh
```

Script `./install.sh` otomatis:
- Memasang binary ke `~/.local/bin/agy-tg`
- Membuat `~/.config/agy-tg/config.toml` dan `~/.config/agy-tg/env` (`chmod 600`) jika belum ada
- Mendeteksi lokasi `agy` CLI dan mengisi path absolut di `config.toml`
- Memasang service systemd (`/etc/systemd/system/agy-tg.service` jika berjalan sebagai `root`, atau `~/.config/systemd/user/agy-tg.service` jika user non-root)

> Catatan jika `~/.local/bin` belum ada di `PATH`: tambahkan `export PATH="$HOME/.local/bin:$PATH"` ke `~/.bashrc`.

---

## 4. Konfigurasi Token & Allowlist

### A. Isi Bot Token di `~/.config/agy-tg/env`

```bash
nano ~/.config/agy-tg/env
```
Ganti placeholder menjadi token asli dari `@BotFather`:
```dotenv
TELEGRAM_BOT_TOKEN=REPLACE_WITH_YOUR_BOTFATHER_TOKEN
RUST_LOG=info
```

### B. Isi User ID Telegram di `~/.config/agy-tg/config.toml`

`agy-tg` memakai keamanan **fail-closed**: bot akan menolak semua chat jika `allowed_user_ids` belum diisi ID Telegram Anda.

1. Cek ID numerik Telegram Anda dengan mengirim `/start` ke `@userinfobot` atau `@RawDataBot`.
2. Edit `~/.config/agy-tg/config.toml`:
   ```bash
   nano ~/.config/agy-tg/config.toml
   ```
   Pastikan baris berikut terisi ID Anda (dan cek `agy.binary` serta `agy.default_cwd`):
   ```toml
   [telegram]
   ingress = "polling"
   allowed_user_ids = [ISI_NUMERIC_ID_ANDA]

   [agy]
   binary = "/path/ke/agy"
   default_cwd = "/home/user/workspace"

   [instabox]
   activity_lease_enabled = false
   ```

---

## 5. Verifikasi Sebelum Menjalankan Service

Jalankan `check` untuk memvalidasi config, SQLite state, koneksi ke `agy acp`, token Telegram, dan renderer PNG:

```bash
set -a && source ~/.config/agy-tg/env && set +a
~/.local/bin/agy-tg check --config ~/.config/agy-tg/config.toml
```

Output ideal harus menampilkan `[OK]` pada semua komponen (allowlist, sqlite WAL, `agy acp initialized`, `telegram bot verified`, `table-image PNG renderer functional`).

---

## 6. Menjalankan 24/7 dengan Systemd

### Jika memakai user non-root:
Aktifkan **linger** agar service user tetap berjalan setelah sesi SSH ditutup maupun saat VPS reboot:
```bash
sudo loginctl enable-linger "$USER"
systemctl --user enable --now agy-tg.service
systemctl --user status agy-tg.service
journalctl --user -u agy-tg.service -f
```

### Jika langsung login sebagai `root`:
```bash
systemctl enable --now agy-tg.service
systemctl status agy-tg.service
journalctl -u agy-tg.service -f
```

---

## 7. PENTING: Hindari Konflik Token Instabox vs VPS!

> **PERINGATAN:** Satu `TELEGRAM_BOT_TOKEN` **TIDAK BOLEH** dijalankan di dua tempat sekaligus (Instabox + VPS), atau Telegram akan menolak `getUpdates` (`409 Conflict`) / mengarahkan webhook ke Instabox alih-alih ke VPS!

Pilih salah satu:
1. **Opsi A — Bot baru khusus VPS (Paling aman jika Instabox masih dipakai):**
   Buat bot kedua lewat `@BotFather` (`/newbot`) dan gunakan token baru tersebut di VPS.
2. **Opsi B — Pindahkan bot yang sama dari Instabox ke VPS:**
   - Hentikan bot di Instabox `agent1` agar tidak berebut sesi:
     ```bash
     systemctl --user disable --now agy-tg.service
     ```
   - Hapus webhook lama milik Instabox sebelum menyalakan `polling` di VPS (jalankan di mana saja):
     ```bash
     curl -sS "https://api.telegram.org/bot<TOKEN_BOT_ANDA>/deleteWebhook"
     ```
   - Setelah muncul `"ok":true,"result":true`, baru jalankan `agy-tg.service` di VPS.

---

## 8. Opsional: Mode Webhook di VPS (Jika Memakai Domain + Caddy/Nginx)

Secara default template ini memakai `ingress = "polling"` karena VPS menyala terus 24 jam sehingga jauh lebih simpel dan tidak perlu domain/port terbuka. Jika suatu saat Anda ingin memakai mode `webhook`:
1. Ubah `ingress = "webhook"` di `config.toml` (pastikan `webhook.listen_addr = "127.0.0.1:8787"` tetap di localhost).
2. Generate dua secret acak (>=32 karakter alfanumerik/hex, misal `openssl rand -hex 32`) dan set di `~/.config/agy-tg/env`:
   - `TELEGRAM_INGRESS=webhook`
   - `AGY_TG_WEBHOOK_URL=https://domain-vps-anda.com`
   - `AGY_TG_WEBHOOK_PATH_SECRET=<random_secret_1>`
   - `AGY_TG_WEBHOOK_SECRET=<random_secret_2>`
3. Arahkan reverse proxy HTTPS (Caddy atau Nginx + Certbot) ke `127.0.0.1:8787`.

---

## 9. Daftar Perintah Utama di Telegram

- `/start`, `/status` — cek status host, ACP, sesi aktif, dan workspace
- `/project <nama_atau_path>` — buat topic/folder proyek baru di sidebar bot
- `/topics`, `/rename [nama]`, `/deltopic [thread_id]` — daftar, ganti nama, atau hapus topic (hanya menghapus topic Telegram & binding DB; **file workspace tetap aman**)
- `/new [path]`, `/resume`, `/compact`, `/stop` — kelola sesi `agy`
- `/model [id|indeks|nama]`, `/effort`, `/mode`, `/permissions`, `/settings` — atur model AI, reasoning effort, mode kerja (`default`/`accept-edits`/`auto`/`plan`), dan panel kontrol
- `/cwd [path]`, `/adddir <path>`, `/diff`, `/shell <cmd>` — kelola workspace & jalankan command
- `/file <path>` — minta bot mengirim file/gambar dari VPS langsung ke chat Telegram
- `/login`, `/logout`, `/usage`, `/audit`, `/mcp`, `/plugins`, `/help` — kelola autentikasi, kuota `agy`, audit keamanan, & daftar perintah
