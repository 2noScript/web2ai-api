# Web2AI Desktop

Desktop application for **Web2AI API**, managing DeepSeek, Gemini, and Meta AI profiles, API keys, and the local OpenAI-compatible gateway on `http://127.0.0.1:8088`.

---

## Features

- **Embedded Local Gateway**: Automatically starts on `http://127.0.0.1:8088` on launch and stops cleanly on exit.
- **System Tray Menu**:
  - **Open Web2AI API** — Show and focus the main window
  - **Open API Docs** — Open `http://127.0.0.1:8088/docs` in your browser
  - **Restart Backend** — Restart the embedded HTTP server
  - **Quit** — Stop the server and exit
- **Unified Dashboard**: Manage profiles, generate/revoke API keys, monitor gateway health, and test completions in the Playground.
- **Function Tool Calling**: Client-defined functions, strict argument validation, parallel calls and JSON/SSE tool results. The client executes tools; see the [SDK examples and limits](../docs/TOOL_CALLING.md).
- **Backend Error Reporting**: Failed API starts report permission or port errors in the Gateway panel and can be retried.

---

## Development

```bash
cd desktop
bun install
bun run desktop:dev
```

The frontend uses port `5290`; the embedded API uses port `8088`. Debug builds skip API-key checks by default. To test authentication, launch with `REQUIRE_API_KEY=true DISABLE_AUTH=false bun run desktop:dev`.

| Command | Description |
|---|---|
| `bun run dev` | Run frontend dev server only (`http://localhost:5290`) |
| `bun run desktop:dev` | Launch the desktop app with hot-reload |
| `bun run typecheck` | Run TypeScript type checking |
| `bun run lint` | Run ESLint |
| `bun run desktop:build` | Build production frontend and desktop bundle |
