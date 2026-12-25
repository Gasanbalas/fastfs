#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PLUGIN_DEST="${HOME}/.gemini/config/plugins/fastfs"
BIN="${SCRIPT_DIR}/target/release/fastfs"

if [[ "${SKIP_BUILD:-0}" == "1" && -x "${BIN}" ]]; then
  echo "Skipping release build (SKIP_BUILD=1, using existing binary)."
else
  if ! command -v cargo >/dev/null 2>&1; then
    echo "Error: cargo is required to build fastfs but was not found on PATH." >&2
    exit 1
  fi
  echo "Building fastfs release binary..."
  cargo build --release --manifest-path "${SCRIPT_DIR}/Cargo.toml"
fi

if [[ ! -x "${BIN}" ]]; then
  echo "Error: release binary not found or not executable: ${BIN}" >&2
  exit 1
fi

echo "Installing Antigravity plugin to ${PLUGIN_DEST}..."
rm -rf "${PLUGIN_DEST}"
mkdir -p "${PLUGIN_DEST}/rules" "${PLUGIN_DEST}/skills/fastfs"

cp "${SCRIPT_DIR}/plugin.json" "${PLUGIN_DEST}/plugin.json"
cp "${SCRIPT_DIR}/rules/AGENTS.md" "${PLUGIN_DEST}/rules/AGENTS.md"
cp "${SCRIPT_DIR}/skills/fastfs/SKILL.md" "${PLUGIN_DEST}/skills/fastfs/SKILL.md"

if command -v python3 >/dev/null 2>&1; then
  python3 -c '
import json, sys
cfg = {"mcpServers": {"fastfs": {"command": sys.argv[1], "args": ["mcp"]}}}
with open(sys.argv[2], "w", encoding="utf-8") as f:
    json.dump(cfg, f, indent=2)
    f.write("\n")
' "${BIN}" "${PLUGIN_DEST}/mcp_config.json"
else
  escaped="${BIN//\\/\\\\}"
  escaped="${escaped//\"/\\\"}"
  escaped="${escaped//$'\t'/\\t}"
  escaped="${escaped//$'\r'/\\r}"
  escaped="${escaped//$'\n'/\\n}"
  printf '{\n  "mcpServers": {\n    "fastfs": {\n      "command": "%s",\n      "args": ["mcp"]\n    }\n  }\n}\n' "${escaped}" > "${PLUGIN_DEST}/mcp_config.json"
fi

for f in plugin.json rules/AGENTS.md skills/fastfs/SKILL.md mcp_config.json; do
  if [[ ! -s "${PLUGIN_DEST}/${f}" ]]; then
    echo "Error: expected installed file is missing or empty: ${PLUGIN_DEST}/${f}" >&2
    exit 1
  fi
done

if command -v python3 >/dev/null 2>&1; then
  python3 -c '
import json, sys
with open(sys.argv[1], "r", encoding="utf-8") as f:
    data = json.load(f)
cmd = data["mcpServers"]["fastfs"]["command"]
assert cmd == sys.argv[2], f"unexpected command: {cmd!r}"
' "${PLUGIN_DEST}/mcp_config.json" "${BIN}"
fi

echo "Installed fastfs plugin successfully!"
echo "Binary: ${BIN}"
echo "Verify with: ${BIN} bench"
