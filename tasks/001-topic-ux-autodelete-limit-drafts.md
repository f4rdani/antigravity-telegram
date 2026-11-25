# TASK-001: Topic Rename, 10s Auto-Delete, 100-Msg Topic Limit, Effort Footer, Draft Streaming & Settings UX

- **Status**: In progress
- **Scope**:
  1. Effort level in response footer (`Gemini 4 Hydrogen xhigh · auto`) and `/status`, plus 10-block `/usage` progress bar.
  2. Topic renaming via UI sync (`forum_topic_edited`), `/rename [name]`, interactive prompt, remote `/rename <tid> <name>`, and fix `derive_topic_title` + `SessionInfoUpdate { title }`.
  3. Centralized 10s ephemeral auto-delete (`EphemeralCleaner` + Bot API `deleteMessages`) for setting confirmations & utility cards (`[Keep]` / `[Close]`), leaving AI answers/errors/OAuth/welcome cards permanent.
  4. Per-topic max 100 messages retention (`topic_messages` table + sliding-window pruning isolated per `(chat_id, thread_id)`).
  5. Bot API 10.5 `sendRichMessageDraft` streaming (`<tg-thinking>` + `stopped_message_generation`) with fallback, plus `/settings`, `/topics`, `/autodelete`, `/msglimit`, and `/compact`.
  6. Governance (`AGENTS.md`, `scripts/check.sh` `mcp-bridge` smoke gate) + unit & E2E tests + live Chrome verification.
- **Hard constraints**: Zero Rust comments (`COMMENTS_FOUND: 0`), `scripts/check.sh` green, never touch local Windows workspace.
