#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="/data/home/.cargo/bin:$PATH"
[ -f "$HOME/.cargo/env" ] && source "$HOME/.cargo/env" || true

echo "== 1. format (fast) =="
cargo fmt --all -- --check

echo "== 2. zero-comment Rust lexer gate =="
python3 - <<'PY'
import pathlib, sys

def strip_rust_literals_and_check_comments(src: str):
    comments = []
    i = 0
    n = len(src)
    line = 1
    in_block = 0
    while i < n:
        ch = src[i]
        if ch == '\n':
            line += 1
            i += 1
            continue
        if in_block > 0:
            if src.startswith('/*', i):
                in_block += 1
                i += 2
            elif src.startswith('*/', i):
                in_block -= 1
                i += 2
            else:
                i += 1
            continue
        if src.startswith('//', i):
            comments.append((line, 'line'))
            j = src.find('\n', i)
            i = n if j == -1 else j
            continue
        if src.startswith('/*', i):
            comments.append((line, 'block'))
            in_block = 1
            i += 2
            continue
        if src[i] in ('r', 'b'):
            k = i + (2 if src.startswith(('br', 'cr'), i) else 1 if src[i] == 'r' else -1)
            if k != -1 and k < n:
                hashes = 0
                while k < n and src[k] == '#':
                    hashes += 1
                    k += 1
                if k < n and src[k] == '"':
                    end_pat = '"' + '#' * hashes
                    k += 1
                    end = src.find(end_pat, k)
                    if end == -1:
                        break
                    line += src[i:end + len(end_pat)].count('\n')
                    i = end + len(end_pat)
                    continue
        if src[i] == '"' or src.startswith('b"', i) or src.startswith('c"', i):
            i += 1 if src[i] == '"' else 2
            while i < n:
                if src[i] == '\\':
                    i += 2
                    continue
                if src[i] == '\n':
                    line += 1
                if src[i] == '"':
                    i += 1
                    break
                i += 1
            continue
        if ch == '\'' and i + 2 < n:
            if src[i+1] == '\\':
                endq = src.find('\'', i + 2)
                if endq != -1 and endq - i <= 10:
                    i = endq + 1
                    continue
            elif src[i+2] == '\'':
                i += 3
                continue
        i += 1
    return comments

total = 0
for p in sorted(list(pathlib.Path('src').rglob('*.rs')) + list(pathlib.Path('tests').rglob('*.rs'))):
    found = strip_rust_literals_and_check_comments(p.read_text(encoding='utf-8'))
    if found:
        print(f"COMMENT IN {p}: {found}", file=sys.stderr)
        total += len(found)
print(f"COMMENTS_FOUND: {total}")
if total != 0:
    sys.exit(1)
PY

echo "== 3. lint + type check (warning = error) =="
cargo clippy --all-targets --all-features -- -D warnings

echo "== 4. test =="
cargo test --all-features

echo "== 5. mcp-bridge stdio JSON-RPC smoke check =="
SMOKE_OUT=$(printf '%s\n%s\n' \
  '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}' \
  '{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}' \
  | AGY_TG_IPC_SOCKET=/tmp/nonexistent.sock AGY_TG_IPC_TOKEN=smoke AGY_TG_CHAT_ID=12345 \
    cargo run --quiet -- mcp-bridge)
echo "$SMOKE_OUT" | grep -q '"telegram_bridge"'
echo "$SMOKE_OUT" | grep -q '"telegram_send_file"'
echo "$SMOKE_OUT" | grep -q '"telegram_send_media_group"'

echo "OK — check green."

