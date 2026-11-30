# agy-tg (`antigravity-telegram`)

Ultra-lightweight **Rust** (`edition = 2024`) 1:1 Telegram remote bridge for Google **Antigravity CLI (`agy`)** over **ACP JSON-RPC (`agy acp`)**, with Private Forum Topics, Bot API 10.5 Rich Messages & draft streaming, inline interactive pickers, and MCP file/media delivery.

---

## Key Features

- **Native Rust Runtime (`~10.6 MB` static `musl` binary):** Zero external runtime dependencies (no Node.js, Python, or Electron daemon required for the bridge). Built with `lto = "thin"`, `opt-level = "s"`, `strip = true`.
- **ACP JSON-RPC Session Engine (`src/acp/`):**
  - Connects directly to `agy acp` over stdio with session generation tracking (`acp_gen`), automatic child process recovery, and automatic `session/resume` recovery across restarts.
  - Per-topic session binding (`bindings` table in SQLite WAL) with isolated workspace (`cwd`), `extra_dirs`, model, reasoning effort (`thought_level`), mode (`default`, `accept-edits`, `auto`, `plan`), and permission policy (`auto`, `interactive`, `full`).
- **Private Forum Topics Sidebar & Lifecycle:**
  - Create project-bound topics (`/project <name_or_path>`), rename interactively or sync Telegram topic edits (`/rename`), inspect counts (`/topics`), and delete cleanly (`/deltopic`).
  - Per-topic sliding message retention (`/msglimit`, default `100`) and ephemeral auto-delete timers (`/autodelete`, default `10s`) with `[Keep]` / `[Close]` controls.
- **Bot API 10.5 Rich Messages & Streaming (`src/markdown/`, `src/telegram/`):**
  - Renders CommonMark/GFM tables, headings, code blocks, collapsible `<tg-thinking>` reasoning, alerts, and optional PNG table snapshots (`resvg`, `table-image` feature).
  - Live `sendRichMessageDraft` streaming with rate-limit backoff (`429`) and automatic fallback editing.
- **Built-in `mcp-bridge` (`telegram_send_file`, `telegram_send_media_group`):**
  - Over Unix socket IPC (`src/ipc.rs`), lets `agy` send images, videos, audio, voice notes, animations, and documents straight to Telegram while blocking workspace traversal and secret files (`.env`, `config.toml`, `acp.log`, private keys).
- **Flexible Ingress & Security (`src/security.rs`, `src/telegram/webhook.rs`):**
  - Supports **long polling** (`ingress = "polling"`, recommended for 24/7 VPS) and hardened **webhook** (`ingress = "webhook"` behind Caddy/Nginx with constant-time secret verification, body limits, timeouts, rate limiting, and SQLite update deduplication).
  - Fail-closed `allowed_user_ids` allowlist, secret redaction in logs/errors, and automatic stripping of `TELEGRAM_BOT_TOKEN`, `INSTABOX_API_KEY`, and `AGY_TG_WEBHOOK_*` env vars from child processes (`!shell`, `agy acp`, etc.).
- **Smart Context Compaction:** `/compact [focus]` creates a structured handoff summary, spins up a clean fresh session preserving model/effort/mode, and reports old-to-new context state cleanly.

---

## Quickstart (Build from Source)

### Prerequisites
- Rust toolchain (`rustup`, stable Rust with edition 2024 support)
- Google Antigravity CLI (`agy`) installed and accessible in `PATH`

### 1. Clone & Build
```bash
git clone https://github.com/f4rdani/antigravity-telegram.git
cd antigravity-telegram
cargo build --release
```

For a **fully statically linked `x86_64` Linux binary** (portable across Ubuntu/Debian/Alpine/AlmaLinux):
```bash
rustup target add x86_64-unknown-linux-musl
CC_x86_64_unknown_linux_musl=musl-gcc cargo build --release --target x86_64-unknown-linux-musl
```

### 2. Configure (Placeholders Only — Never Commit Real Tokens)
Copy the VPS templates or `config.example.toml`:
```bash
mkdir -p ~/.config/agy-tg ~/.local/state/agy-tg ~/workspace
cp deploy/vps/env.example ~/.config/agy-tg/env
cp deploy/vps/config.toml.example ~/.config/agy-tg/config.toml
chmod 600 ~/.config/agy-tg/env ~/.config/agy-tg/config.toml
```
Edit:
- `~/.config/agy-tg/env`: set `TELEGRAM_BOT_TOKEN=REPLACE_WITH_YOUR_BOTFATHER_TOKEN`
- `~/.config/agy-tg/config.toml`: set `allowed_user_ids = [YOUR_TELEGRAM_USER_ID]`, `agy.binary`, `agy.default_cwd`, `agy.acp_log_file`, and `storage.db_path`.

Or run the automated installer in `deploy/vps/`:
```bash
cd deploy/vps
./install.sh
```
See [`deploy/vps/SETUP_VPS.md`](deploy/vps/SETUP_VPS.md) for the complete Linux VPS guide (polling, systemd service, linger, and optional HTTPS webhook setup).

### 3. Verify & Run
```bash
set -a && source ~/.config/agy-tg/env && set +a
./target/release/agy-tg check --config ~/.config/agy-tg/config.toml
./target/release/agy-tg run --config ~/.config/agy-tg/config.toml
```

---

## CLI Subcommands

| Command | Description |
| :--- | :--- |
| `agy-tg run --config <PATH>` | Start the Telegram remote bridge daemon (`polling` or `webhook`) |
| `agy-tg check --config <PATH>` | Verify config, allowlist, SQLite WAL, `agy acp`, Telegram bot auth, and PNG renderer |
| `agy-tg webhook-info --config <PATH>` | Inspect live Telegram webhook configuration |
| `agy-tg render-test <FILE> [--table-mode auto] [--png-out OUT.png]` | Render Markdown file offline for layout/PNG testing |
| `agy-tg mcp-bridge` | Internal stdio MCP server wired into `agy` sessions for `telegram_send_file` / `telegram_send_media_group` |

---

## Telegram `/` Commands Reference

- **Topics & Projects:** `/project <name_or_path>`, `/rename [name]` (or `/rename <tid> <name>`), `/topics`, `/deltopic [thread_id]`
- **Sessions & AI Controls:** `/new [path]` (`/clear`), `/resume` (`/sessions`), `/compact [focus]`, `/model [id|index|name]`, `/effort` (`/thinking`), `/mode`, `/stop` (`/cancel`), `/context`, `/settings`
- **Workspace & Host Tools:** `/cwd [path]`, `/adddir <path>`, `/diff [args]`, `/file [--photo|--video|--audio|--voice|--animation|--doc] <path>`, `/shell <cmd>` / `!<cmd>`
- **Formatting, Policy & Diagnostics:** `/verbose [low|medium|high]`, `/table [rich|auto|box|cards|image]`, `/permissions [auto|interactive|full]`, `/autodelete [off|secs]`, `/msglimit [off|count]`, `/status`, `/mcp`, `/plugins`, `/usage`, `/audit`, `/login` (`/auth`), `/logout`, `/start`, `/help`
- **Native `agy` Slash Commands:** Commands advertised dynamically by `agy acp` (such as `/plan`, `/goal`, `/schedule`, `/browser`, `/grill_me`, `/teamwork`, `/learn`, `/boost`, `/run_workflow`, `/swarm`) are registered automatically in the bot menu and forwarded to the active ACP session.

---

## Development & Quality Gate

Run the repository verification gate before any commit:
```bash
./scripts/check.sh
```
This runs:
1. `cargo fmt --all -- --check`
2. Zero-comment Rust lexer check (`COMMENTS_FOUND: 0` across `src/**/*.rs` and `tests/**/*.rs`)
3. `cargo clippy --all-targets --all-features -- -D warnings`
4. `cargo test --all-features`
5. `mcp-bridge` stdio JSON-RPC `initialize` + `tools/list` smoke test

---

## License

MIT — see [`LICENSE`](LICENSE).
