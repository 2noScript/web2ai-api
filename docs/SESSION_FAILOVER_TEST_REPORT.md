# Session & Failover Verification Report

**Date:** 2026-12-03 — Scope: recognized auth/rate-limit errors (`401`, `403`, `429`, DeepSeek `40003/INVALID_TOKEN`, and `token expired`).

## Policy & Session Behavior

- DeepSeek `40003/INVALID_TOKEN` cools down the affected profile; un-scoped HTTP `429` cools down the provider. Both honor `Retry-After` and use jittered backoff when absent.
- `403` stops without automatic retry; `401` / expired credentials mark the profile as needing updated credentials (updating valid credentials clears the state and restores eligibility).
- SQLite isolates sessions by API key and session ID; migration preserves owned rows, isolates ownerless rows, and survives restarts.
- Switching profiles or hitting a pre-request cooldown drops the old upstream session/parent ID and rebuilds prompts from local history; healthy sticky profiles keep their upstream session.
- Pre-content SSE errors and buffered structured JSON failures can fail over before streaming starts (capped at 4 upstream attempts/request); once content or reasoning is emitted, no failover runs and partial assistant output is not saved.
- Per-session locks wait until the SSE response body closes so follow-up turns read complete history.

## Verification

- `cargo test --locked --manifest-path desktop/src-tauri/Cargo.toml --lib`: **67 passed, 1 ignored** (live DeepSeek test), including TCP end-to-end and migration/rate-limit tests.
- Five regression tests in `desktop/src-tauri/src/server/session_failover_tests.rs` cover 43 combinations across failover (`25`), sticky/cooldown reset (`4`), profile exhaustion (`10`), stream boundary (`3`), and concurrent same-session serialization (`1`).
- Contract suite (`./tests/run_tool_contract.sh`) and desktop TypeScript/Vite build (`tsc -b && vite build`) verified.

## Limitations

- Regression tests use the real Axum router with a mock provider to inject failures safely without burning real DeepSeek accounts; prior live HTTP checks are not re-counted for these failover changes.
- Failover policy targets session ownership and recognized auth/rate-limit errors rather than arbitrary `5xx`, timeouts, or repair turns.
