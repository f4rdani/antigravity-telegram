#!/usr/bin/env bash
set -euo pipefail

ENV_FILE="${AGY_TG_ENV_FILE:-/data/config/agy-tg/env}"
CFG_FILE="${AGY_TG_CONFIG_FILE:-/data/config/agy-tg/config.toml}"
UNIT_SRC="/data/workspace/antigravity-telegram/deploy/agy-tg.service"
UNIT_DST="/data/home/.config/systemd/user/agy-tg.service"

mkdir -p "$(dirname "$ENV_FILE")"
touch "$ENV_FILE"
chmod 600 "$ENV_FILE"

upsert_env_key() {
  local key="$1"
  local val="$2"
  python3 - "$ENV_FILE" "$key" "$val" <<'PY'
import os, sys
path, key, val = sys.argv[1], sys.argv[2], sys.argv[3]
lines = []
if os.path.exists(path):
    lines = open(path, encoding="utf-8").read().splitlines()
found = False
out = []
for ln in lines:
    if ln.startswith(key + "="):
        out.append(f"{key}={val}")
        found = True
    else:
        out.append(ln)
if not found:
    out.append(f"{key}={val}")
with open(path, "w", encoding="utf-8") as f:
    f.write("\n".join(out) + "\n")
os.chmod(path, 0o600)
PY
}

get_env_val() {
  local key="$1"
  python3 - "$ENV_FILE" "$key" <<'PY'
import sys
path, key = sys.argv[1], sys.argv[2]
for ln in open(path, encoding="utf-8"):
    if ln.startswith(key + "="):
        print(ln.split("=", 1)[1].strip(), end="")
        break
PY
}

if [ -z "$(get_env_val AGY_TG_WEBHOOK_PATH_SECRET)" ]; then
  upsert_env_key "AGY_TG_WEBHOOK_PATH_SECRET" "$(openssl rand -hex 32)"
  echo "[setup-webhook] generated AGY_TG_WEBHOOK_PATH_SECRET"
fi

if [ -z "$(get_env_val AGY_TG_WEBHOOK_SECRET)" ]; then
  upsert_env_key "AGY_TG_WEBHOOK_SECRET" "$(openssl rand -hex 32)"
  echo "[setup-webhook] generated AGY_TG_WEBHOOK_SECRET"
fi

PORT_INFO="$(python3 - "$CFG_FILE" <<'PY'
import sys, tomllib
cfg = tomllib.load(open(sys.argv[1], "rb"))
wh = cfg.get("webhook", {})
listen = wh.get("listen_addr", "127.0.0.1:8787")
port = listen.rsplit(":", 1)[-1]
access = wh.get("port_access", "auto").lower()
if access == "auto":
    access = "private"
print(port, access)
PY
)"
PORT_NUM="${PORT_INFO%% *}"
PORT_ACCESS="${PORT_INFO##* }"

if [ -z "$(get_env_val AGY_TG_WEBHOOK_URL)" ]; then
  if [ "$PORT_ACCESS" = "private" ]; then
    RAW_JSON="$(instabox-port publish "$PORT_NUM" --name agy-tg-webhook --private --json 2>/dev/null || true)"
    URL_VAL="$(python3 -c 'import json,sys; d=json.loads(sys.argv[1]) if sys.argv[1].strip() else {}; print(d.get("tokenUrl") or "")' "$RAW_JSON")"
    if [ -z "$URL_VAL" ]; then
      RAW_JSON="$(instabox-port publish "$PORT_NUM" --name agy-tg-webhook --private --rotate-token --json)"
      URL_VAL="$(python3 -c 'import json,sys; d=json.loads(sys.argv[1]); print(d["tokenUrl"])' "$RAW_JSON")"
    fi
  else
    RAW_JSON="$(instabox-port publish "$PORT_NUM" --name agy-tg-webhook --public --json)"
    URL_VAL="$(python3 -c 'import json,sys; d=json.loads(sys.argv[1]); print(d["url"])' "$RAW_JSON")"
  fi
  upsert_env_key "AGY_TG_WEBHOOK_URL" "$URL_VAL"
  echo "[setup-webhook] saved AGY_TG_WEBHOOK_URL ($PORT_ACCESS port $PORT_NUM)"
fi

if [ -f "$UNIT_SRC" ]; then
  mkdir -p "$(dirname "$UNIT_DST")"
  cp "$UNIT_SRC" "$UNIT_DST"
  systemctl --user daemon-reload
fi

if systemctl --user is-active --quiet agy-tg.service || systemctl --user is-enabled --quiet agy-tg.service; then
  systemctl --user restart agy-tg.service
  systemctl --user is-active --quiet agy-tg.service
  echo "[setup-webhook] agy-tg.service restarted cleanly"
fi
