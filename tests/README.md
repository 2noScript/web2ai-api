# OpenAI SDK Integration Tests

End-to-end compatibility tests using the **official OpenAI SDKs** for both **Node.js / TypeScript** (`openai`) and **Python** (`openai` + `pydantic` + `pytest`) against the `web2ai-api` Rust gateway.

## Prerequisites

- At least 1 active DeepSeek profile and 1 active API key in your local `web2ai.db` (or pass `WEB2AI_BASE_URL` and `WEB2AI_API_KEY` pointing to a running server).
- **Node/Bun**: `bun` installed
- **Python**: `uv` (recommended) or `python3` + `pip`

## Quick Run (Both Node & Python)

From the repository root:

```bash
./tests/run_all.sh
```

By default, `run_all.sh` builds/starts `gateway_server` on port `18089` (so it does not collide with the desktop app on `8088`), reads an active key from `web2ai.db`, runs both SDK test suites, and stops the temporary server on exit.

## Run Individually Against a Running Server

```bash
export WEB2AI_BASE_URL="http://127.0.0.1:8088/v1"
export WEB2AI_API_KEY="sk-your-key"

# Node / TypeScript SDK
cd tests/node && bun install && bun test

# Python SDK
cd tests/python && uv sync && uv run pytest -v
```


## Tool calling without credentials or a TCP listener

```bash
./tests/run_tool_contract.sh
```

This builds the test-only `contract_gateway` binary (`--features test-support`), then runs the official Node.js and Python SDKs against the real Axum router through a stdio transport. Upstream model responses are scripted. The Python agent tests perform real file reads/writes and a verification subprocess inside temporary directories, for both JSON and streaming.

These tests do not measure real-model tool selection. For opt-in live tests, run `test_tool_calling_live.py` with `WEB2AI_LIVE_SOURCE_DB` as described in [the tool calling guide](../docs/TOOL_CALLING.md). The existing `run_all.sh` remains the full live SDK regression suite.
