#!/usr/bin/env bash
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export REQUIRE_API_KEY=true
export DISABLE_AUTH=false
cargo build --manifest-path "$ROOT_DIR/desktop/src-tauri/Cargo.toml" --features test-support --bin contract_gateway
export WEB2AI_CONTRACT_BIN="$ROOT_DIR/desktop/src-tauri/target/debug/contract_gateway"
(cd "$ROOT_DIR/tests/node" && bun test tool_calling.test.ts --timeout 60000)
if [ -x "$ROOT_DIR/tests/python/.venv/bin/python" ]; then
  (cd "$ROOT_DIR/tests/python" && .venv/bin/python -m pytest -v test_tool_calling.py test_live_harness.py)
else
  (cd "$ROOT_DIR/tests/python" && UV_CACHE_DIR="${TMPDIR:-/tmp}/web2ai-uv-cache" uv run --offline pytest -v test_tool_calling.py test_live_harness.py)
fi
