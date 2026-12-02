#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
GATEWAY_TEST_HOST="${WEB2AI_HOST:-127.0.0.1}"
GATEWAY_TEST_PID=""
GATEWAY_TEST_DATA=""
cleanup() {
  if [ -n "$GATEWAY_TEST_PID" ]; then
    kill "$GATEWAY_TEST_PID" 2>/dev/null || true
    wait "$GATEWAY_TEST_PID" 2>/dev/null || true
  fi
  if [ -n "$GATEWAY_TEST_DATA" ]; then rm -rf -- "$GATEWAY_TEST_DATA"; fi
}
trap cleanup EXIT

export UV_CACHE_DIR="${UV_CACHE_DIR:-${TMPDIR:-/tmp}/web2ai-uv-cache}"

if [ -z "${WEB2AI_BASE_URL:-}" ]; then
  GATEWAY_TEST_DATA="$(mktemp -d "${TMPDIR:-/tmp}/web2ai-regression.XXXXXX")"
  GATEWAY_TEST_SOURCE="${WEB2AI_LIVE_SOURCE_DB:-${HOME}/Library/Application Support/com.web2ai.desktop/web2ai.db}"
  python3 - "$GATEWAY_TEST_SOURCE" "$GATEWAY_TEST_DATA/web2ai.db" <<'PY'
from pathlib import Path
import sqlite3,sys
source=Path(sys.argv[1]).resolve()
if not source.is_file(): raise SystemExit('Source profile database not found')
with sqlite3.connect(source.as_uri()+'?mode=ro',uri=True) as src,sqlite3.connect(sys.argv[2]) as dst:
    src.backup(dst)
PY
  if [ -z "${WEB2AI_API_KEY:-}" ]; then
    WEB2AI_API_KEY="$(python3 - "$GATEWAY_TEST_DATA/web2ai.db" <<'PY'
import sqlite3,sys
with sqlite3.connect(sys.argv[1]) as db:
    row=db.execute('SELECT key FROM api_keys WHERE is_active=1 LIMIT 1').fetchone()
if not row: raise SystemExit('No active API key in source profile database')
print(row[0])
PY
)"
  fi
  export WEB2AI_API_KEY
  if [ -n "${WEB2AI_PORT:-}" ]; then
    GATEWAY_TEST_PORT="$WEB2AI_PORT"
  else
    GATEWAY_TEST_PORT="$(python3 - <<'PY'
import socket
with socket.socket() as listener:
    listener.bind(('127.0.0.1',0))
    print(listener.getsockname()[1])
PY
)"
  fi
  echo "Building isolated regression gateway..."
  (cd "$ROOT_DIR/desktop/src-tauri" && cargo build --release --bin gateway_server)
  WEB2AI_HOST="$GATEWAY_TEST_HOST" WEB2AI_PORT="$GATEWAY_TEST_PORT" WEB2AI_DATA_DIR="$GATEWAY_TEST_DATA" \
    REQUIRE_API_KEY=true DISABLE_AUTH=false \
    "$ROOT_DIR/desktop/src-tauri/target/release/gateway_server" \
    >"$GATEWAY_TEST_DATA/gateway.log" 2>&1 &
  GATEWAY_TEST_PID=$!
  GATEWAY_TEST_READY=0
  for _ in $(seq 1 30); do
    if ! kill -0 "$GATEWAY_TEST_PID" 2>/dev/null; then
      echo "Regression gateway exited during startup." >&2
      exit 1
    fi
    if curl -sf -m 1 "http://${GATEWAY_TEST_HOST}:${GATEWAY_TEST_PORT}/health" >/dev/null 2>&1; then
      GATEWAY_TEST_READY=1
      break
    fi
    sleep 0.5
  done
  if [ "$GATEWAY_TEST_READY" != "1" ]; then
    echo "Regression gateway did not become ready." >&2
    exit 1
  fi
  export WEB2AI_BASE_URL="http://${GATEWAY_TEST_HOST}:${GATEWAY_TEST_PORT}/v1"
  export WEB2AI_AUTH_ENABLED=1
elif [ -z "${WEB2AI_API_KEY:-}" ]; then
  echo "WEB2AI_API_KEY is required when testing an existing server." >&2
  exit 1
fi

echo "Running original Node SDK regression, including vision..."
(cd "$ROOT_DIR/tests/node" && bun install --frozen-lockfile --silent && bun test openai_sdk.test.ts --timeout 180000)

echo "Running original Python SDK regression, including vision..."
if [ -x "$ROOT_DIR/tests/python/.venv/bin/python" ]; then
  (cd "$ROOT_DIR/tests/python" && .venv/bin/python -m pytest -v test_openai_sdk.py)
else
  (cd "$ROOT_DIR/tests/python" && uv sync --quiet && uv run pytest -v test_openai_sdk.py)
fi

echo "Original Node and Python SDK regression passed."
