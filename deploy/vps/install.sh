#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"

BIN_SRC="${SCRIPT_DIR}/agy-tg"
CFG_TMPL="${SCRIPT_DIR}/config.toml.example"
ENV_TMPL="${SCRIPT_DIR}/env.example"
SVC_TMPL="${SCRIPT_DIR}/agy-tg.service.example"

if [ ! -f "${BIN_SRC}" ]; then
  echo "[ERROR] Binary agy-tg tidak ditemukan di ${SCRIPT_DIR}" >&2
  exit 1
fi

BIN_DIR="${HOME}/.local/bin"
CFG_DIR="${HOME}/.config/agy-tg"
STATE_DIR="${HOME}/.local/state/agy-tg"
WORKDIR="${HOME}/workspace"

mkdir -p "${BIN_DIR}" "${CFG_DIR}" "${STATE_DIR}" "${WORKDIR}"
chmod 700 "${CFG_DIR}" "${STATE_DIR}"

install -m 755 "${BIN_SRC}" "${BIN_DIR}/agy-tg"
echo "[OK] Binary terpasang di ${BIN_DIR}/agy-tg"

AGY_BIN="$(command -v agy || true)"
if [ -z "${AGY_BIN}" ]; then
  for candidate in "${HOME}/.local/bin/agy" "/usr/local/bin/agy" "/usr/bin/agy"; do
    if [ -x "${candidate}" ]; then
      AGY_BIN="${candidate}"
      break
    fi
  done
fi
if [ -z "${AGY_BIN}" ]; then
  AGY_BIN="${HOME}/.local/bin/agy"
  echo "[WARN] Binary 'agy' CLI belum ditemukan di PATH."
  echo "       Pastikan Antigravity CLI (agy) sudah diinstall & login, lalu cek path 'agy.binary' di ${CFG_DIR}/config.toml"
else
  echo "[OK] Terdeteksi agy CLI di: ${AGY_BIN}"
fi

escape_sed() {
  printf '%s' "$1" | sed -e 's/[&|\]/\&/g'
}

AGY_BIN_ESC="$(escape_sed "${AGY_BIN}")"
WORKDIR_ESC="$(escape_sed "${WORKDIR}")"
STATE_DIR_ESC="$(escape_sed "${STATE_DIR}")"
HOME_ESC="$(escape_sed "${HOME}")"
BIN_ESC="$(escape_sed "${BIN_DIR}/agy-tg")"
CFG_ESC="$(escape_sed "${CFG_DIR}/config.toml")"
ENV_ESC="$(escape_sed "${CFG_DIR}/env")"
USER_ESC="$(escape_sed "$(id -un)")"

if [ ! -f "${CFG_DIR}/config.toml" ]; then
  sed     -e "s|__AGY_BIN__|${AGY_BIN_ESC}|g"     -e "s|__WORKDIR__|${WORKDIR_ESC}|g"     -e "s|__STATE_DIR__|${STATE_DIR_ESC}|g"     "${CFG_TMPL}" > "${CFG_DIR}/config.toml"
  chmod 600 "${CFG_DIR}/config.toml"
  echo "[OK] Template config dibuat di ${CFG_DIR}/config.toml (chmod 600)"
else
  echo "[SKIP] ${CFG_DIR}/config.toml sudah ada; tidak ditimpa."
fi

if [ ! -f "${CFG_DIR}/env" ]; then
  cp "${ENV_TMPL}" "${CFG_DIR}/env"
  chmod 600 "${CFG_DIR}/env"
  echo "[OK] Template env dibuat di ${CFG_DIR}/env (chmod 600)"
else
  echo "[SKIP] ${CFG_DIR}/env sudah ada; tidak ditimpa."
fi

IS_ROOT=0
if [ "$(id -u)" -eq 0 ]; then
  IS_ROOT=1
fi

if [ "${IS_ROOT}" -eq 1 ]; then
  SVC_DST="/etc/systemd/system/agy-tg.service"
  sed     -e "s|^# User=__USER__|User=${USER_ESC}|g"     -e "s|__HOME__|${HOME_ESC}|g"     -e "s|__BIN__|${BIN_ESC}|g"     -e "s|__CONFIG__|${CFG_ESC}|g"     -e "s|__ENV__|${ENV_ESC}|g"     -e "s|__WORKDIR__|${WORKDIR_ESC}|g"     -e "s|^WantedBy=default.target|WantedBy=multi-user.target|g"     "${SVC_TMPL}" > "${SVC_DST}"
  chmod 644 "${SVC_DST}"
  if command -v systemctl >/dev/null 2>&1; then
    systemctl daemon-reload || true
  fi
  echo "[OK] Systemd unit terpasang di ${SVC_DST}"
else
  UNIT_DIR="${HOME}/.config/systemd/user"
  mkdir -p "${UNIT_DIR}"
  SVC_DST="${UNIT_DIR}/agy-tg.service"
  sed     -e "s|__USER__|${USER_ESC}|g"     -e "s|__HOME__|${HOME_ESC}|g"     -e "s|__BIN__|${BIN_ESC}|g"     -e "s|__CONFIG__|${CFG_ESC}|g"     -e "s|__ENV__|${ENV_ESC}|g"     -e "s|__WORKDIR__|${WORKDIR_ESC}|g"     "${SVC_TMPL}" > "${SVC_DST}"
  chmod 644 "${SVC_DST}"
  if command -v systemctl >/dev/null 2>&1; then
    systemctl --user daemon-reload || true
  fi
  echo "[OK] Systemd user unit terpasang di ${SVC_DST}"
fi

echo ""
echo "================================================================"
echo "Instalasi file selesai! Langkah berikutnya:"
echo "1) Isi token BotFather di: ${CFG_DIR}/env"
echo "   (TELEGRAM_BOT_TOKEN=...)"
echo "2) Isi Telegram User ID Anda di: ${CFG_DIR}/config.toml"
echo "   (allowed_user_ids = [123456789] -> ganti dengan ID asli Anda)"
echo "3) Uji konfigurasi & koneksi:"
echo "   set -a && source "${CFG_DIR}/env" && set +a"
echo "   "${BIN_DIR}/agy-tg" check --config "${CFG_DIR}/config.toml""
if [ "${IS_ROOT}" -eq 1 ]; then
  echo "4) Jalankan service (auto-start saat VPS reboot):"
  echo "   systemctl enable --now agy-tg.service"
  echo "   journalctl -u agy-tg.service -f"
else
  echo "4) Jalankan user service & aktifkan linger agar tetap hidup setelah logout SSH:"
  echo "   sudo loginctl enable-linger "$(id -un)""
  echo "   systemctl --user enable --now agy-tg.service"
  echo "   journalctl --user -u agy-tg.service -f"
fi
echo "================================================================"
