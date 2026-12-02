# OpenAI Tool Calling Checklist

**Status:** Complete for Chat Completions function tools (`16/16` live app HTTP, `53` Rust unit tests). See [test report](TOOL_CALLING_TEST_REPORT.md) and [HTTP metrics](TOOL_CALLING_HTTP_RESULTS.json).

> Update `[x]` only when implemented and verified. Reopen items if code changes invalidate prior checks.

## 0. Scope & Baseline
- [x] Audited `openai.rs`, DeepSeek SSE/prompt flow, history deduplication, and Rust/Node/Python tests against [OpenAI function calling](https://developers.openai.com/api/docs/guides/function-calling).
- [x] Locked scope: `/v1/chat/completions`, function tools, JSON & SSE, local agent tool execution.
- [x] Out of scope: `/v1/responses`, `type: "custom"` tools, built-in provider tools.
- [x] Recorded pre-change baseline and error matrix for unsupported params.

## 1. Contract & Fixtures
- [x] Fixtures for `tools` (`parameters`, `strict`), `tool_choice` (`none`, `auto`, `required`, named), and `parallel_tool_calls`.
- [x] Fixtures for `tool_calls` (`content: null`, JSON-string args), `role: "tool"` results, SSE chunks, and error cases.
- [x] Defined explicit errors for `tools` + `response_format` conflicts and unsupported schemas.

## 2. Types & Validation (`openai.rs`, `server/mod.rs`)
- [x] Added tool request/message/response structs (`finish_reason: "tool_calls"`, nullable `content`).
- [x] Validated tool names, duplicates, supported `strict: true` schemas, `tool_choice`, and tool message IDs.
- [x] Standardized OpenAI error envelopes (`message`, `type`, `param`, `code`).
- [x] Tested arbitrary client-supplied tool names/schemas, round-trips, and legacy chat compatibility.

## 3. Upstream Adapter (`tool_calling.rs`)
- [x] Translated tool schemas/history to upstream prompts and parsed tool calls vs final answers.
- [x] Enforced `none`/`auto`/`required`/named `tool_choice`, `parallel_tool_calls: false`, and strict arg schemas.
- [x] Generated stable call IDs; capped repair retries at 1; never executes tools locally or fabricates calls.
- [x] Tested malformed JSON, unknown tools, schema errors, `tool_choice` violations, and JSON inside prose.

## 4. Sessions, History & Failover (`session/mod.rs`, `chat_service.rs`)
- [x] Stored structured tool messages (backward-compatible) and synced turns by order + call ID instead of 80-char prefix matching.
- [x] Group-aware history truncation; supported stateless history (no `X-Session-Id`) and continuous sessions without duplicates.
- [x] Preserved tool context across profile failover; excluded internal repair/adapter prompts from public history.
- [x] Cache bypassed/keyed for tool turns; tested out-of-order results, concurrent sessions, restarts, and failover.

## 5. JSON & SSE Streaming
- [x] Shared validated output path for JSON and SSE; buffered upstream tool turns before emitting `delta.tool_calls` chunks.
- [x] Preserved Unicode/escapes across arg chunks, consistent response `id`/`model`, `finish_reason: "tool_calls"` + `[DONE]`.
- [x] Handled pre/post-header errors, disconnects, and prevented replay/retry after chunks are sent.
- [x] Mock HTTP JSON & SSE tests passed (multi-call and malformed upstream output).

## 6. SDKs & Local Agent (`tests/node/`, `tests/python/`, `tests/run_all.sh`)
- [x] Mock contract/SDK tests run without live credentials; verified Node & Python tool loops, SSE assembly, errors, `tool_choice`, and strict schemas.
- [x] Verified sandboxed local agent (`read_file`, `write_file`, `run_command` with path/command/loop limits) via real file edits and command assertions in JSON & SSE modes.

## 7. Live Upstream & Regression
- [x] Tested `deepseek:deepseek-chat` and `deepseek:deepseek-reasoner` live (`tool_choice`, multi-tool, strict schema, multi-turn); logged accuracy, retries, latency, and split error attribution.
- [x] Re-ran Rust unit tests, SDK regressions (chat, JSON, vision, auth, session), and desktop TypeScript/Vite build.

## 8. Docs & Acceptance
- [x] Updated `/openapi.json`, `/docs`, README (Node/Python examples), [test report](TOOL_CALLING_TEST_REPORT.md), and scope/command docs.
- [x] Verified scoped diff cleanly passes `rustfmt` and `git diff --check`.

## Verification Log (2026-12-03)

| Check | Result | Notes |
|---|---|---|
| Rust suite (`cargo test --manifest-path desktop/src-tauri/Cargo.toml --lib`) | 53 passed, 1 ignored | Includes TCP test (baseline was 26 passed) |
| Contract SDK / agent (`./tests/run_tool_contract.sh`) | Node 8/8, Python 20/20 | Real temp file/command operations |
| Live HTTP via app | 16/16 passed | 2 models × JSON/SSE × 4 scenarios; 28/28 valid calls |
| Adapter retries (`x-web2ai-tool-retries`) | 0 across 40 requests | Adapter repair turns only (excludes SDK/failover) |
| SDK functional regression | Passed | Dev app: Node 8/8, Python 8/8 (chat/JSON/SSE/vision/session) |
| SDK auth regression | Passed separately | Node 1/1, Python 1/1 HTTP 401 with `REQUIRE_API_KEY=true` + DB snapshot |
| Desktop build & formatting | Passed | Vite/TS build, `rustfmt`, `git diff --check` |

**Limitations:** Single-run-per-cell smoke matrix (does not establish statistical reliability). Debug app skips auth by default, so auth was verified on a separate gateway instance. Earlier interrupted run (12 passed, 1 connection error) was excluded and replaced by a clean 16/16 run. Standalone stdio runner may still hit DNS preflight blocks.
