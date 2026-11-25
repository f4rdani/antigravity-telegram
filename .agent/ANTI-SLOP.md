# ANTI-SLOP — Universal Guide for AI-Agent Projects

> **Main source:** Lauren Tan (poteto), SpaceXSI / Grok Bot, *"All Code Is Slop (Except Mine)"*, AI Engineer Code Summit, 11 Nov 2026.

---

## 0. How to use this file (2 minutes)

1. **Section 0.1 is filled in specifically for `agy-tg`.** Do not leave placeholders unconfigured.
2. **Do not add prose rules casually.** This file is ONLY for things needing human judgement. Anything machine-checkable belongs in lint / type system / tests / `scripts/check.sh`, not as a paragraph here.
3. **One change = one small task.** See **Section 9**.
4. **Done = green gate (`scripts/check.sh`), not "looks good".** See **Section 8** and **Appendix A**.
5. **Every correction must escalate.** See **Principle 3** and **Appendix B**.

### 0.1. Project identity — FILLED IN FOR `agy-tg`

```text
Project name   : agy-tg (antigravity-telegram)
Main language  : Rust
Version/edition: Rust edition 2024
Package manager: cargo
Run            : cargo run -- run --config /data/config/agy-tg/config.toml
Test           : cargo test --all-features
Formatter      : cargo fmt --all -- --check
Linter         : cargo clippy --all-targets --all-features -- -D warnings
Type checker   : rustc / cargo check --all-targets --all-features
Architecture   : Telegram polling+webhook/IPC (router, webhook, ipc, mcp_bridge) -> app orchestration (cmd_exec, callbacks, turn_runner, permissions, auth_flow) -> Instabox activity lease keeper -> ACP client / Markdown rich compiler / Telegram Bot API 10.5 client / SQLite storage.
Golden examples: src/markdown/rich.rs, src/telegram/api.rs, src/ipc.rs, src/app/turn_runner.rs, tests/real_human_e2e_tests.rs
Banned patterns: (1) any Rust comments //, ///, //!, /* */ in src/ & tests/; (2) legacy plain sendMessage/editMessageText(text) instead of sendRichMessage/editMessageText(rich_message); (3) unwrap/panic in production code (src/); (4) leaking TELEGRAM_BOT_TOKEN or IPC secrets to agy or logs; (5) raw byte slicing on UTF-8 strings; (6) swallowing errors silently.
```

---

## 1. Thesis

In the agent era, a software engineer's job is no longer writing every line by hand. It is **keeping code quality up — or improving it — while massively increasing productivity**. That is only possible by building *trust* in agents: not blind trust, but trust earned by investing in the agent's environment — a clean codebase, machine-checkable rules, and strong verification.

---

## 2. What slop is — and how to spot it

### 2.1. Definition

**Slop is AI output that looks convincing on the surface but is low quality underneath.** What matters is quality, not who wrote it. AI code that passes every verification gate and follows project patterns is not slop.

### 2.2. 12 signs of slop in code

1. **Looks right, ignores project context.** Generic names, not the project's domain terms.
2. **Copies an existing bad pattern.**
3. **Happy-path only.** Success tested; failure not: empty input, expired token, duplicate request, missing data, timeout.
4. **Shortcut hidden by a comment.**
5. **Duplication.** Same logic rewritten in 2-3 places instead of reusing a helper.
6. **Unneeded abstraction.**
7. **Hallucinated API / package.**
8. **Security skipped.**
9. **Errors swallowed.**
10. **Untestable.**
11. **Over-rotating on one correction.**
12. **Confident without evidence.**

---

## 3. Inverted Pyramid of Trust

1. **LAYER 1 — THE CODE ITSELF (deterministic):** API design, architecture, refactoring, type system, compiler
2. **LAYER 2 — LINT, TESTS, STATIC ANALYSIS (deterministic):** `cargo fmt`, `cargo clippy -D warnings`, Rust comment lexer gate, `cargo test --all-features`
3. **LAYER 3 — VERIFICATION:** Runtime verification, property-based/E2E tests, live Chrome verification
4. **LAYER 4 — PROSE (a little only):** Rules, `.agent/ANTI-SLOP.md`

> **Golden rule:** Never write as a natural-language instruction what you can enforce deterministically in code or `scripts/check.sh`.

---

## 4. 12 Anti-Slop Principles

- **Principle 1 — The codebase is the biggest prompt:** delete dead code and deprecated patterns cleanly.
- **Principle 2 — Make the right way the easiest way:** design APIs so invalid states are unrepresentable.
- **Principle 3 — Every correction must escalate into a machine rule:** log in Appendix B + enforce via lint/type/test.
- **Principle 4 — Verify, don't review line by line:** inspect verification evidence (`scripts/check.sh`, E2E tests, screenshots, logs).
- **Principle 5 — Shrink tasks until any model can do them.**
- **Principle 6 — Don't rely on prose. Prose is the last layer.**
- **Principle 7 — Zero comments policy in this repository (`COMMENTS_FOUND: 0`)** enforced by `scripts/check.sh`.
- **Principle 8 — Separate pure logic from side effects** (e.g., `src/markdown/rich.rs` & `src/markdown/chunker.rs` pure transforms vs I/O).
- **Principle 9 — Tests written by the same agent need an independent runtime/E2E layer.**
- **Principle 10 — Strong and ordinary models are not interchangeable.**
- **Principle 11 — Don't automate a loop that still produces slop.**
- **Principle 12 — Maintain the garden regularly.**

---

## 5. Verification Layer — Evidence, Not Claims

Verification is how the agent proves its work is correct — not by saying "done", but by running `scripts/check.sh` and showing runtime evidence.

### 5.1. Verification ladder (fastest first)

| # | Layer | What it catches | When required |
|---|---|---|---|
| 1 | Format + build / compile | Syntax errors, inconsistent format | Every change |
| 2 | Zero-comment lexer + clippy (`-D warnings`) | Banned comments, wrong types, warnings | Every change |
| 3 | Unit tests (happy-path + error-path) | Wrong logic in one function / module | Every change |
| 4 | Integration & E2E tests | Broken module contracts, ACP/IPC/Telegram flows | Every change |
| 5 | Runtime verification (Chrome + `journalctl`) | Live UI table rendering, topic sidebar, file uploads | Every feature change |
| 6 | Security check | Path boundaries, token redaction, `0600` sockets | Every change |

### 5.2. Good tests vs deceptive tests

- Test **behaviour from requirements**, including **negative cases** (invalid paths, bad tokens, 400/429 API responses, empty/oversized inputs).
- Do not mock the logic under test; mock only external boundaries (`TelegramApi`, `MockAcp`).
- Test edge cases directly (UTF-8 multi-byte boundaries, table splitting >28k chars / >20 cols, `sendPhoto` -> `sendDocument` fallback).

---

## 6. Task System — One Small Task, One Brief, One PR

### TASK-BRIEF Template (copy per task)

```markdown
# TASK-BRIEF — [number] [one-line title]

## Task
[One sentence: what is built / changed.]

## Context (golden example)
- Pattern copied: [golden example file path]
- Files allowed to change: [explicit list]
- Files NOT to touch: [explicit list]

## Constraints
- Run on Instabox agent1; ZERO comments in *.rs files (`COMMENTS_FOUND: 0`)
- Use `sendRichMessage` / `editMessageText(rich_message)` for all bot text messages

## Done criteria (must be machine-checkable)
- [ ] `scripts/check.sh` green (fmt + zero-comment + clippy `-D warnings` + `cargo test --all-features`)
- [ ] New unit/E2E tests proving requirements + error paths
- [ ] Release build + runtime evidence attached (screenshot + clean `journalctl`)
```

### Stop rule — 3x verification failure
If one task fails verification 3x in a row, **STOP** and split the task or re-evaluate root cause before retrying.

---

## 7. Categorical Bans Summary (`agy-tg`)

| Banned pattern | Why | Correct replacement |
|---|---|---|
| Rust comments (`//`, `///`, `//!`, `/* */`) | Repository strict zero-comment policy + anti-slop | Expressive function/type names; enforced by `scripts/check.sh` |
| Legacy `sendMessage` / `editMessageText(text)` | User requirement: 100% Bot API 10.5 Rich Messages | `sendRichMessage` / `editMessageText(rich_message)` |
| Passing `TELEGRAM_BOT_TOKEN` to `agy` | Credential isolation | Built-in `agy-tg mcp-bridge` over `0600` Unix socket + per-session token |
| Raw `&s[..n]` slicing on arbitrary UTF-8 strings | Runtime panics on multi-byte box-drawing/emoji | `char_indices()` boundaries & tests |
| `unwrap()` / `panic!()` in `src/` runtime handlers | Daemon crash or worker lockup | Propagated `AppError` + `WorkerGuard` recovery |
| Blocking 31s inline inside `tokio::select!` on 429 | Turn freezes | Non-blocking preview + `chat_backoff_until` + `cooldown_until` |

---

## 8. Appendix B — Correction Log (`agy-tg`)

| Date | Correction (what was wrong) | Bug class | Machine rule / fix created | Old pattern removed? |
|---|---|---|---|---|
| 2026-11-23 | Chunker panicked slicing `&` before multi-byte `│` | UTF-8 raw byte slice | `next_token_end` uses `char_indices()` + regression test | Yes (`chunker.rs`) |
| 2026-11-23 | Panic in turn locked chat permanently in `Queued` | Uncaught worker panic | RAII `WorkerGuard` + `tokio::spawn` recovery + E2E test | Yes (`turn_runner.rs`) |
| 2026-11-23 | Preview elapsed timer caused 429 loop & 186s stall | Non-deterministic preview hash & blocking sleep | Semantic hash, `edit_message_preview`, `chat_backoff_until` | Yes (`streamer.rs`, `api.rs`) |
| 2026-11-23 | Tables rendered as ASCII/cards & `agy` couldn't send files | Missing Bot API 10.5 Rich Messages, Topic Sidebar & MCP file bridge | Native `<table bordered striped>`, 100% `rich_message`, `setMySettings` topics, `mcp-bridge` + IPC | Yes (this milestone) |
| 2026-11-25 | Windows PowerShell UTF-8 pipe mangling & NUL byte literal | CP1252 stdin & non-raw Python string | Base64-encode scratch Python scripts & use raw strings `r'''...'''` | Yes (workflow + check) |
| 2026-11-25 | `mcp_telegram_bridge` blocked by permission card in `auto` mode | Unrecognized MCP tool title in `router.rs` | Auto-approve `mcp_telegram_bridge_*` unless policy is `interactive` | Yes (`router.rs`) |
| 2026-11-25 | `agy` child processes inherited `TELEGRAM_BOT_TOKEN` & daemon secrets | Child env secret leak | `CHILD_ENV_DENYLIST` + `strip_child_env` at all `Command::new` sites + regression test | Yes (`security.rs`, `client.rs`, `auth.rs`, `commands.rs`) |
