# Skenario Pengujian Real-Human End-to-End (`agy-tg`)

Dokumen ini berisi daftar lengkap skenario pengujian nyata (real-human) untuk memverifikasi `agy-tg` sebagai remote Telegram 1:1 bagi Google Antigravity CLI (`agy`) di `agent1`.

---

## Tahap 0 — Persiapan & Pre-Flight Check

1. **Isi Bot Token dari `@BotFather`** ke `/data/config/agy-tg/env` (`chmod 600`):
   ```sh
   nano /data/config/agy-tg/env
   # TELEGRAM_BOT_TOKEN=123456789:AA...
   # RUST_LOG=info
   chmod 600 /data/config/agy-tg/env
   ```
2. **Isi Numeric Telegram User ID Anda** (cek lewat `@userinfobot` atau `@RawDataBot`) ke `/data/config/agy-tg/config.toml`:
   ```toml
   [telegram]
   allowed_user_ids = [YOUR_NUMERIC_USER_ID]
   ```
3. **Jalankan self-check binary**:
   ```sh
   agy-tg check --config /data/config/agy-tg/config.toml
   ```
   **Ekspektasi**:
   - `[OK] allowlist configured`
   - `[OK] sqlite WAL opened`
   - `[OK] agy acp initialized: Antigravity ACP Server ...`
   - `[OK] telegram bot verified: @...`
   - `[OK] table-image PNG renderer functional`
4. **Aktifkan service `systemd --user`**:
   ```sh
   systemctl --user enable --now agy-tg.service
   systemctl --user status agy-tg.service
   journalctl --user -u agy-tg.service -f
   ```

---

## Tahap 1 — Sebelum Akun `agy` Sign In (Cold Start Unauthenticated)

> Uji kondisi saat `agy` belum memiliki sesi OAuth aktif (misal hapus/backup sementara `~/.gemini/antigravity-cli/antigravity-oauth-token` atau setelah `/logout`).

1. **Prompt Pertama Saat Belum Sign In**:
   - Kirim teks biasa: `Tolong cek isi folder /data/workspace`
   - **Ekspektasi**: `agy acp` mengembalikan `-32000 Authentication required`; prompt tersimpan di SQLite (`last_prompt_json`); Telegram mengirim kartu **Antigravity Sign-In Required** dengan tombol inline **`[🔐 Login with Google]`** dan **`[🔄 Retry Last Prompt]`**.
2. **Alur Sign-In Interaktif via Telegram**:
   - Tap **`[🔐 Login with Google]`** (atau kirim `/login`).
   - **Ekspektasi**: Bot menjalankan `agy acp --login`, mengirim kartu **Google Sign-In for Antigravity** berisi tombol URL **`[🔑 Open Google Sign-In]`**.
   - Buka link di browser HP/PC, selesaikan login Google, salin authorization code (atau full redirect URL `https://antigravity.google/oauth-callback?code=...`), lalu paste ke chat Telegram.
   - **Ekspektasi**:
     - Bot **otomatis menghapus pesan Telegram berisi code/URL** Anda (`deleteMessage`) demi keamanan.
     - Bot mengirim kode ke stdin proses login, me-restart `agy acp`, dan membalas `✅ Antigravity signed in!` disertai tombol **`[🔄 Retry Last Prompt]`**.
3. **Retry Otomatis Prompt Sebelum Login**:
   - Tap **`[🔄 Retry Last Prompt]`**.
   - **Ekspektasi**: Bot menjalankan ulang prompt `Tolong cek isi folder /data/workspace` tanpa Anda perlu mengetik ulang.
4. **Pembatalan & Status Auth**:
   - Jalankan `/login`, lalu kirim `/cancel` → proses login dibatalkan bersih (`⏹ Login cancelled.`).
   - Jalankan `/auth status` → menampilkan status ACP & session ID aktif.
   - Jalankan `/logout` → memutus kredensial & membersihkan session binding.

---

## Tahap 2 — Sesudah Sign In: Link Verifikasi & Eligibility (`Verification Required`)

> Uji kondisi nyata seperti akun yang sudah login OAuth tetapi Google/Antigravity meminta verifikasi akun lanjutan (`⚠ Verification Required` / `PERMISSION_DENIED code 403` / `Eligibility check failed`).

1. **Deteksi Link Verifikasi Otomatis dari `--log-file` & Stream**:
   - Dengan akun yang butuh verifikasi, kirim prompt: `Halo agy, cek status repo`
   - **Ekspektasi**:
     - Bot menandai posisi offset `--log-file` tepat sebelum `session/prompt`, mendeteksi sinyal `⚠ Verification Required`, lalu mengekstrak `validation_url`, `validation_learn_more_url`, serta blok `google.rpc.Help.links` (dengan `\u0026` ter-unescape menjadi `&` yang valid).
     - Telegram memperbarui pesan menjadi kartu **Account Verification Required** dengan tombol URL langsung yang bisa diklik (`[🔗 Verify Your Account]`, `[🔗 Learn More]`), ditambah tombol aksi **`[🔄 Retry Last Prompt]`** dan **`[🔐 Switch Account]`**.
     - Pastikan URL tidak terpotong oleh `SecretRedactor`.
2. **Verifikasi Berhasil → Lanjut Kerja**:
   - Tap **`[🔗 Verify Your Account]`**, selesaikan verifikasi Google di browser, lalu kembali ke Telegram dan tap **`[🔄 Retry Last Prompt]`**.
   - **Ekspektasi**: Prompt langsung berjalan dan menghasilkan jawaban lengkap.
3. **Ganti Akun jika Akun Tidak Eligible**:
   - Tap **`[🔐 Switch Account]`** → langsung memulai flow `/login` untuk mengganti ke akun Google lain yang eligible.

---

## Tahap 3 — Kesetaraan 1:1 dengan `agy` CLI

1. **Switcher Live Tanpa Restart**:
   - `/model` → tap salah satu model (mis. `Gemini 3.8 Flash` / `Claude Sonnet`) → cek footer jawaban berikutnya berubah sesuai model.
   - `/effort` → ubah `low` / `medium` / `high`.
   - `/mode` → pindah ke `plan`, kirim prompt desain → cek agen merencanakan tanpa edit file; pindah balik ke `auto`.
   - `/context` → tampil visual progress bar `▓▓▓░░░░░░░ XX.X% (used / size tokens)`.
2. **Manajemen Sesi & Workspace**:
   - `/new /data/workspace` → membuat `sessionId` baru.
   - `/resume` → menampilkan daftar sesi tersimpan berhalaman; tap salah satu sesi untuk melanjutkan.
   - `/cwd /data/workspace/antigravity-telegram` → pindah direktori kerja aktif.
   - `/adddir /data/home` → menambah folder workspace tambahan.
3. **Host Tools & Diagnostic CLI**:
   - `/status` → menampilkan kesehatan ACP, load CPU, RAM, disk `/data`, mode, dan policy aktif.
   - `/mcp`, `/plugins`, `/usage` → menampilkan output resmi dari `agy`.
   - `/diff` → menampilkan git diff syntax-highlighted (atau mengirim `changes.diff` sebagai dokumen jika >3200 karakter).
   - `/file Cargo.toml` → mengirim file dari `agent1` ke Telegram.
   - `!uname -a` dan `/shell cargo --version` → eksekusi bash langsung di host (`CWD` aktif) + exit code.
4. **Dynamic Native Slash Commands**:
   - Ketik `/` di kolom chat Telegram → pastikan perintah bawaan `agy` seperti `/compact`, `/goal`, `/plan`, `/browser`, `/grill_me`, `/learn`, `/swarm` muncul di menu autocomplete Telegram.
   - Kirim `/grill_me buatkan skema caching` → diteruskan sebagai `/grill-me buatkan skema caching` ke sesi `agy`.
5. **Permission Approvals & Full-Access Mode**:
   - Di `/permissions interactive` atau `auto`, minta agen menjalankan perintah berisiko (mis. `rm -rf /tmp/test_dir` atau edit di luar workspace) → muncul kartu **Permission Required** dengan tombol **`[✅ Allow Once]`**, **`[⚡ Allow Always]`**, **`[❌ Deny]`**.
   - Uji klik **`[✅ Allow Once]`** → perintah langsung berjalan; uji **`[❌ Deny]`** → tool ditolak aman; uji biarkan 300 detik → auto-cancel agar `agy` tidak hang.
   - Kirim `/permissions full` → `agy acp` restart dengan `--dangerously-skip-permissions`; jalankan perintah serupa → langsung dieksekusi tanpa pop-up approval.

---

## Tahap 4 — Rich Markdown, Tabel Adaptif 3-Tier & Streaming

1. **Streaming & Verbosity**:
   - Minta tugas multi-langkah (baca beberapa file + jalankan command) → amati indikator `typing...`, live preview, **`<blockquote expandable>`** untuk *Thinking* & *Tools*, plan checklist (`✅`/`🔄`/`⬜`), dan tombol **`[⏹ Stop]`**.
   - Uji `/verbose low` (ringkas, hanya jumlah tool di footer), `/verbose medium` (default 1:1), `/verbose high` (detail input/output tool penuh).
   - Uji `/stop` saat streaming berjalan → turn langsung berhenti (`⏹`) dan sisa konteks tetap terjaga.
2. **Tabel Sempit (`auto` → Tier 1 Unicode Box)**:
   - Minta agen membuat tabel 3 kolom (mis. Bahasa, RAM, Latency dengan teks Indonesia/emoji) → ter-render rapi dalam `<pre>┌───┬───┐...</pre>`.
3. **Tabel Lebar (`auto` → Tier 2 Structured HTML Cards + Tier 3 PNG)**:
   - Minta agen membuat tabel perbandingan 6 kolom lengkap dengan link dan inline code → otomatis ter-render sebagai kartu `<blockquote>` per baris (tidak patah di layar HP) + muncul tombol **`[🖼 Table PNG]`**.
   - Tap **`[🖼 Table PNG]`** → bot mengirim gambar PNG bertema gelap Tokyo Night yang tajam.
   - Uji `/table image`, `/table box`, dan `/table cards`.
4. **Pesan Sangat Panjang & Alert**:
   - Minta laporan >6000 karakter berisi blok kode Rust >4000 karakter, emoji `🚀`, spoiler `||rahasia||`, task list, dan GitHub Alert (`> [!CAUTION]`) → pesan terpecah mulus ke beberapa pesan berurutan (masing-masing ≤4096 UTF-16 units) tanpa tag HTML rusak.

---

## Tahap 5 — Kompatibilitas Penuh Semua Fitur Telegram

1. **Edit Pesan (`edited_message`)**:
   - *Saat antre*: kirim prompt panjang `"slow_turn"`, kirim prompt kedua `"hitung 1+1"`, lalu segera **Edit** pesan kedua menjadi `"hitung 2+2"` sebelum turn pertama selesai → bot mengonfirmasi `✏️ Updated queued message before execution` dan mengeksekusi `"hitung 2+2"`.
   - *Sesudah selesai*: **Edit** pesan yang sudah dijawab → bot mengirim prompt koreksi kontekstual yang menyebut isi pesan lama dan isi baru.
2. **Forward Pesan (`forward_origin`)**:
   - Forward pesan teks atau gambar dari Channel, Group, User lain, dan user dengan privasi Forward tersembunyi ke bot → prompt yang diterima `agy` mencantumkan asal forward (`[Forwarded from ...]`) dan media tetap diproses.
3. **Reply & Partial Quote (`reply_to_message` + `quote`)**:
   - Reply ke pesan lama yang berisi lampiran gambar/kode sambil meng-quote sebagian kalimatnya → `agy` menerima potongan quote beserta path file pada pesan yang di-reply.
4. **Multiple Pesan & Album Media (`media_group_id` + Text Burst)**:
   - Kirim 3–4 foto sekaligus sebagai **1 Album** dengan caption → digabung menjadi **1 turn tunggal** dengan 3–4 blok gambar (`ContentBlock::Image`) sekaligus.
   - Paste teks panjang (>5000 karakter) sehingga aplikasi Telegram memecahnya menjadi 2 pesan berturut-turut → bot menyatukannya kembali dalam jendela debounce sebelum mengirim ke `agy`.
5. **Semua Tipe Media & Konten**:
   - **Foto**: kirim screenshot error → `agy` menganalisis gambar langsung via multimodal `Image` block.
   - **Dokumen**: kirim file `.rs` / `.json` / `.log` (≤128 KB) → tersimpan di `.agy-tg-uploads/` dan terlampir sebagai `embeddedContext`.
   - **Voice Note & Audio**: kirim rekaman suara/MP3 → tersimpan dan path/durasi diteruskan ke `agy`.
   - **Video, Video Note, Animation (GIF)**: kirim video pendek → tersimpan plus thumbnail dikirim sebagai gambar ke `agy`.
   - **Sticker**: kirim sticker statis → emoji, nama pack, dan gambarnya terbaca.
   - **Location / Venue / Contact / Poll**: kirim masing-masing ke chat → diteruskan sebagai metadata terstruktur.
6. **Supergroup Forum Topics (`message_thread_id`)**:
   - Masukkan bot ke grup dengan Topics aktif (pastikan ID grup ada di allowlist jika `allowed_chat_ids` diisi, dan user pengirim ada di `allowed_user_ids`).
   - Buka **Topic A** (jalankan `/cwd /data/workspace`) dan **Topic B** (jalankan `/cwd /data/home`) → kedua topik memiliki `session_id`, `cwd`, dan turn streaming yang terisolasi paralel.
7. **Antrean, Interrupt Cepat & Reaction Stop**:
   - Kirim pesan saat turn berjalan → masuk antrean dengan tombol **`[⚡ Interrupt & Send Now]`**; tap tombol tersebut untuk menghentikan turn aktif dan langsung menjalankan pesan antrean.
   - Beri reaksi emoji **`🛑`** (atau `❌`/`⛔`) pada pesan streaming yang sedang berjalan → turn langsung ter-cancel.

---

## Tahap 6 — Uji Keamanan & Ketahanan (Resilience)

1. **Akses Tanpa Izin (Fail-Closed)**:
   - Gunakan akun Telegram kedua (user ID tidak terdaftar) untuk mengirim pesan, edit pesan, dan menekan tombol inline → **nol balasan** (silent drop) dan tercatat di `/audit`.
2. **Anti Path-Traversal**:
   - Coba `/file /etc/shadow` atau `/file ../../.ssh/id_ed25519` atau dokumen bernama `../../evil.txt` → ditolak oleh `safe_join_under` / `sanitize_filename`.
   - *(Catatan: `/file` hanya mengizinkan regular file yang valid; simpan file sensitif tetap ber-izin `600`.)*
3. **Redaksi Secret**:
   - Jalankan `!echo ibk_test1234567890abcdef1234567890` → token ter-redaksi menjadi `[REDACTED_IBK]` di pesan Telegram dan log.
4. **Pemulihan Crash & Restart Service**:
   - Jalankan `!pkill -9 -f "agy acp"` lalu kirim prompt baru → supervisor `agy-tg` otomatis respawn `agy acp` dan memanggil `session/resume` tanpa kehilangan konteks.
   - Jalankan `systemctl --user restart agy-tg.service` → `last_update_id` & session binding tetap utuh di `/data/state/agy-tg/state.db` tanpa memproses ulang pesan lama.

---

## Tahap 7 — Webhook Wake-on-Demand, Keamanan Lapisan & Activity Lease

1. **Verifikasi `webhook-info` & Probe Negatif**:
   - Jalankan `agy-tg webhook-info` → URL ter-registrasi (rahasia ter-redaksi), `pending_update_count = 0`, tanpa `last_error_message`.
   - Kirim probe `curl` ke URL publik tanpa `_token` (`401` di edge Instabox), path salah (`404`), secret header salah/kosong (`404`), method `GET` (`405`), body `>1 MiB` (`413`).
2. **Isolasi Env Rahasia**:
   - Periksa `/proc/$(pgrep -f "agy acp")/environ` → nol kemunculan `TELEGRAM_BOT_TOKEN`, `INSTABOX_API_KEY`, `AGY_TG_WEBHOOK_SECRET`, `AGY_TG_WEBHOOK_PATH_SECRET`.
3. **Wake-on-Demand & Activity Lease**:
   - Biarkan `agent1` idle >30 menit sampai `instabox get agent1` berstatus `suspended` (`autoSuspendedAt` terisi).
   - Kirim pesan Telegram → proxy Instabox membangunkan `agent1` dan bot membalas otomatis; `/status` menampilkan `Ingress: webhook` dan `Lease`.
   - Jalankan task subagent panjang dengan jeda diam → `journalctl` menunjukkan `PUT` lease diambil/diperpanjang dan langsung `DELETE` setelah idle grace 3 menit usai selesai.
