# Tool Calling Test Report

**Acceptance date:** 2026-12-03 — All items in the [checklist](OPENAI_TOOL_CALLING_CHECKLIST.md) verified for Chat Completions function tools.

## Live HTTP Matrix (`http://127.0.0.1:8088/v1`)

Real HTTP requests via Node/Python SDKs against 7 active DeepSeek profiles (`/health` = `ok`, no mocks). Matrix: 2 models × JSON/SSE × 4 scenarios (`named_strict`, `parallel_batch`, `auto_chain`, `tool_error_recovery`), 1 run per cell.

| Model | Tasks | Valid Calls / Args | Output Retries | Median Total | Median First Tool Chunk |
|---|---|---|---|---|---|
| `deepseek:deepseek-chat` | 8/8 | 14/14 | 0 | 2.973 s | 1.133 s |
| `deepseek:deepseek-reasoner` | 8/8 | 14/14 | 0 | 3.855 s | 1.663 s |

- **Totals:** `16/16` tasks passed, `28/28` valid calls, `0` repairs across `40` HTTP requests (measured via `x-web2ai-tool-retries`, 6 SSE samples/model). See [HTTP metrics](TOOL_CALLING_HTTP_RESULTS.json).
- `auto_chain` verified real temp-dir invoice write/read side effects.

## Local & SDK Regression

| Check | Result |
|---|---|
| `cargo test --manifest-path desktop/src-tauri/Cargo.toml --lib` | 53 passed, 1 ignored (includes TCP test) |
| `./tests/run_tool_contract.sh` | Node 8/8, Python 20/20 (mock + real file/subprocess ops) |
| Retry counter regression | `0` on clean output, `1` on repair or `502` failure, reset per request |
| Node / Python functional regression | 8/8 each against dev app (auth bypassed in debug mode) |
| Standalone HTTP auth check | Node 1/1, Python 1/1 returned `401` (`REQUIRE_API_KEY=true`, `DISABLE_AUTH=false`, snapshot cleaned up) |
| Desktop build & formatting | `tsc -b && vite build`, `rustfmt`, `git diff --check` passed |

## Key Implemented Behavior

- Arbitrary client function tools, JSON/SSE, `tool_choice`, `parallel_tool_calls`, supported `strict` schemas, stable call IDs, and multi-turn history; gateway never runs local tools.
- SSE buffers/validates tool output before streaming (max 1 repair turn); `x-web2ai-tool-retries` resets per request and is documented in `/openapi.json` and `/docs`.
- Gateway Start/Restart returns bind errors so recovery can be retried after failure.

## Limitations & Excluded Runs

- Single-iteration smoke matrix (SDK retries disabled; adapter counter excludes profile failover). Standalone auth check does not imply dev mode enforces API keys.
- Prior blocked runs (TCP/DNS/XPC) and an interrupted counter run (`12` passed before port `8088` stopped, saved under `.test-results/tool-calling/interrupted-desktop-http-*`) were excluded; clean matrix re-ran in `54.93 s`.
- Standalone stdio runner may still stop at DNS preflight. Responses API, `custom` tools, and built-in tools remain out of scope (see [guide](TOOL_CALLING.md)).
