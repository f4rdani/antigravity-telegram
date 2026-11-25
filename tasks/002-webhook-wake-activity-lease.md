# TASK-002: Telegram Webhook + Wake-on-Demand + Activity Lease & Secret Isolation

- **Status**: Done
- **Scope**:
  1. Strip sensitive bridge env vars (`TELEGRAM_BOT_TOKEN`, `INSTABOX_API_KEY`, `AGY_TG_WEBHOOK_*`) from all spawned child processes (`agy acp`, `agy acp --login`, `!shell`, `/mcp`, `/usage`, `/diff`, `instabox-port`).
  2. Telegram Webhook ingress (`axum` on `127.0.0.1:8787` exposed via Instabox private published port) with layered security (constant-time path & `X-Telegram-Bot-Api-Secret-Token`, body limit, timeout, concurrency cap, token-bucket rate limit, SQLite `seen_updates` dedupe, `AccessGuard`) plus idempotent `setWebhook` and health check; polling fallback preserved.
  3. ToS-compliant in-sandbox Instabox Activity Lease (`PUT`/`DELETE /v1/machines/{id}/activity-leases/agy-tg-work`) tied strictly to 6 genuine work signals (active turn, recent ACP stream, `/proc` `agy` tree CPU, non-`mcp-bridge` child processes, pending permissions, active bridge jobs) with 180s idle grace, 8h continuous cap, 401/403 auto-disable alert, and max-run warning.
  4. `/status` Ingress & Lease telemetry, `agy-tg webhook-info` CLI, `scripts/setup-webhook.sh`, and unit/E2E verification suites.
- **Hard constraints**: Zero Rust comments (`COMMENTS_FOUND: 0`), `./scripts/check.sh` green, 100% Rich Messages, never add synthetic keepalives/busy loops.
