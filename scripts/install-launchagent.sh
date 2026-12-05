#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
PLIST_SRC="${PROJECT_DIR}/launchd/com.ddc-agent.server.plist"
PLIST_NAME="com.ddc-agent.server.plist"
LAUNCH_AGENTS_DIR="${HOME}/Library/LaunchAgents"
PLIST_DEST="${LAUNCH_AGENTS_DIR}/${PLIST_NAME}"
BIN_DEST="${1:-${HOME}/.local/bin/ddc-agent}"
BIN_DIR="$(dirname "${BIN_DEST}")"
LOG_DIR="${HOME}/Library/Logs/ddc-agent"
UID_NUM="$(id -u)"

echo "==> Building release binary..."
(cd "${PROJECT_DIR}" && cargo build --release)

echo "==> Installing binary to ${BIN_DEST}..."
if mkdir -p "${BIN_DIR}" 2>/dev/null && [ -w "${BIN_DIR}" ]; then
  cp "${PROJECT_DIR}/target/release/ddc-agent" "${BIN_DEST}"
  chmod 755 "${BIN_DEST}"
else
  echo "    (Directory ${BIN_DIR} requires elevated privileges; using sudo)"
  sudo mkdir -p "${BIN_DIR}"
  sudo cp "${PROJECT_DIR}/target/release/ddc-agent" "${BIN_DEST}"
  sudo chmod 755 "${BIN_DEST}"
fi

echo "==> Installing LaunchAgent to ${PLIST_DEST}..."
mkdir -p "${LAUNCH_AGENTS_DIR}" "${LOG_DIR}"
sed \
  -e "s|/usr/local/bin/ddc-agent|${BIN_DEST}|g" \
  -e "s|/tmp/ddc-agent.out.log|${LOG_DIR}/stdout.log|g" \
  -e "s|/tmp/ddc-agent.err.log|${LOG_DIR}/stderr.log|g" \
  "${PLIST_SRC}" > "${PLIST_DEST}"

echo "==> Reloading LaunchAgent..."
launchctl bootout "gui/${UID_NUM}/com.ddc-agent.server" 2>/dev/null || true
launchctl bootstrap "gui/${UID_NUM}" "${PLIST_DEST}"
launchctl kickstart -k "gui/${UID_NUM}/com.ddc-agent.server"

echo "==> Done! Check status with:"
echo "    launchctl print gui/${UID_NUM}/com.ddc-agent.server"
echo "    curl http://127.0.0.1:8765/health"
