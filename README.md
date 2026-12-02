# Web2AI API

> **Unofficial & Experimental**
>
> This project interfaces with **undocumented web APIs** from DeepSeek, Google Gemini, and Meta AI. It is not affiliated with or endorsed by any provider. Credentials (tokens/cookies) may expire, and rate limits or upstream changes can occur without notice. Intended for personal use, research, and local prototyping.

**Web2AI API** is a desktop application and local **OpenAI-compatible API gateway** (`http://127.0.0.1:8088`) currently focused on **DeepSeek** (`deepseek:deepseek-chat`, `deepseek:deepseek-reasoner`), featuring multi-profile Round-Robin load balancing, virtual session continuity, SSE streaming, Vision, **function tool calling**, and **Structured JSON Outputs (`response_format`)**.

## What's New in v0.1.12

- Client-defined function tools, tool choice, strict argument validation, parallel calls, and multi-turn tool results through Chat Completions.
- Validated tool-call responses in JSON and buffered SSE, with per-request correction counts in `x-web2ai-tool-retries`.
- Tool-aware session history and tests using the official Node.js/Python SDKs and real local tool execution.
- Backend startup errors shown in the Gateway panel; failed starts can be retried.
- Frontend development server moved to `http://localhost:5290`; the API stays on port `8088`.

HTTP acceptance passed **16/16 scenarios** across both DeepSeek models and JSON/SSE. See the [test report](docs/TOOL_CALLING_TEST_REPORT.md) for measurements, auth configuration, and the scope of these results.

## Supported Providers

| Logo | Provider | Status | Auth | Features | Docs |
| :---: | --- | :---: | --- | --- | :---: |
| <img src="desktop/public/providers/deepseek.svg" width="24" height="24" alt="DeepSeek" /> | [**DeepSeek**](docs/providers/deepseek.md) | ✅ Active | `token` | Streaming, Reasoning (`deepseek-reasoner`), Function Tools, Structured JSON (`response_format`), Vision, Sticky Sessions | [Guide](docs/providers/deepseek.md) |
| <img src="desktop/public/providers/gemini.svg" width="24" height="24" alt="Gemini" /> | **Google Gemini** | 🚧 In Progress | `cookie` | Planned (hidden from `/v1/models` until complete) | Coming soon |
| <img src="desktop/public/providers/metaai.svg" width="24" height="24" alt="Meta AI" /> | **Meta AI** | 🚧 In Progress | `cookie` | Planned (hidden from `/v1/models` until complete) | Coming soon |

---

## Quick Start

```bash
# Install dependencies (first time)
cd desktop && bun install && cd ..

# Launch the desktop app
bun run dev
```

The frontend dev server uses `http://localhost:5290`. The desktop app starts the API at `http://127.0.0.1:8088`; add a DeepSeek profile and create an API key in the app before using SDK clients.

To require API keys during development:

```bash
REQUIRE_API_KEY=true DISABLE_AUTH=false bun run dev
```

---

## See It in Action

![Floating Pet Chat Preview](docs/images/chat-demo.gif)

## Desktop Gateway & API Playground

| Provider Profiles | API Playground |
|---|---|
| ![Provider Profiles](docs/images/app-main.png) | ![API Playground](docs/images/app-chat.png) |

## Pet Store & Floating Desktop Pet

| Pet Store (5 Pixel-Art Companions) | Floating Pet Chat |
|---|---|
| ![Pet Store](docs/images/app-pets.png) | ![Floating Pet Chat](docs/images/pet-chat.png) |

---

## Floating Desktop Pet

Web2AI API Desktop includes an always-on-top **Floating Desktop Pet** that lets you chat with your local models right from your desktop.

- **5 Pixel-Art Companions (Pet Store)**: **Cyber Fox** (Electric Guitar), **Terminal Bot** (Cyber Mic), **Pixel Neko** (Bamboo Flute), **Night Owl** (Star Wand), and **Shiba Dev** (Taiko Drum).
- **Expressive Reactions**: Reacts live while you type, wait for replies, or stream responses — and responds with playful moods when you click on the pet.
- **Quick Chat**: Click the toolbar or status bar below the pet to expand quick chat, switch between recent threads, or start a new conversation.
- **Easy Controls**: Use **Bring Pet Here** in **Pet Store** or the system tray menu (**Show/Hide Pet**) to find or toggle your pet anytime.

---

## API Reference

Base URL: `http://127.0.0.1:8088`

### System

| Method | Endpoint | Description |
|---|---|---|
| `GET` | `/health` | Gateway status and active profile counts per provider |
| `GET` | `/docs` | Interactive API documentation |

### OpenAI-Compatible Chat & Models

Base URL for OpenAI SDKs & clients: `http://127.0.0.1:8088/v1`

> **Authentication (Production vs Development)**
> - **Release builds**: API key authentication is **required** (`Authorization: Bearer <key>` or `X-Api-Key`). Create and copy a key from the **API Keys** tab in the desktop app.
> - **Development (`tauri dev` / debug builds)**: API key checks are skipped by default (SDK clients can pass a dummy key such as `"sk-dev"`). Set `REQUIRE_API_KEY=true` to enforce checks, including in debug builds. This setting takes precedence over `DISABLE_AUTH=true`.

| Method | Endpoint | Description |
|---|---|---|
| `GET` | `/v1/models` | List active models in `provider:model` format (`deepseek:deepseek-chat`, `deepseek:deepseek-reasoner`) |
| `POST` | `/v1/chat/completions` | Chat with `stream`, function `tools`, `tool_choice`, `parallel_tool_calls`, `response_format`, `image_url`, and `X-Session-Id` |

### Profiles & API Keys

| Method | Endpoint | Description |
|---|---|---|
| `GET` | `/v1/profiles` | List profiles (optional `?type=deepseek`) |
| `POST` | `/v1/profiles` | Create profile (`token` for DeepSeek) |
| `GET` / `PUT` / `DELETE` | `/v1/profiles/{id}` | Read, update, or delete a profile |
| `GET` / `POST` | `/v1/keys` | List or create API keys |
| `POST` | `/v1/keys/revoke` | Revoke an API key |
| `DELETE` | `/v1/keys/{key}` | Delete an API key |

---

## Examples

### Chat Completion

```bash
curl -s http://127.0.0.1:8088/v1/chat/completions \
  -H "Authorization: Bearer YOUR_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "deepseek:deepseek-chat",
    "messages": [{"role": "user", "content": "Hello!"}],
    "stream": false
  }'
```

### Structured JSON Output (`response_format`)

Web2AI supports OpenAI's `response_format` parameter (`text`, `json_object`, and `json_schema`). Upstream responses are automatically extracted from markdown fences, repaired with `jsonrepair-rs`, validated against your JSON Schema (with a 1-shot self-correction retry if needed), and returned cleanly for both `stream: false` and `stream: true` without polluting virtual session history.

#### Node.js / TypeScript (Official `openai` SDK)

```ts
import OpenAI from "openai";

const client = new OpenAI({
  baseURL: "http://127.0.0.1:8088/v1",
  apiKey: process.env.WEB2AI_API_KEY ?? "YOUR_API_KEY",
});

const res = await client.chat.completions.create({
  model: "deepseek:deepseek-chat",
  messages: [{ role: "user", content: "Create an invoice for 2 books at 15 USD each." }],
  response_format: {
    type: "json_schema",
    json_schema: {
      name: "invoice",
      strict: true,
      schema: {
        type: "object",
        properties: {
          currency: { type: "string", enum: ["USD", "VND"] },
          total_amount: { type: "number", minimum: 0 },
        },
        required: ["currency", "total_amount"],
        additionalProperties: false,
      },
    },
  },
});

console.log(JSON.parse(res.choices[0].message.content ?? "{}"));
```

#### Python (Official `openai` SDK + Pydantic)

```python
from openai import OpenAI
from pydantic import BaseModel

class CityCard(BaseModel):
    name: str
    country: str

client = OpenAI(base_url="http://127.0.0.1:8088/v1", api_key="YOUR_API_KEY")
schema = {**CityCard.model_json_schema(), "additionalProperties": False}

res = client.chat.completions.create(
    model="deepseek:deepseek-chat",
    messages=[{"role": "user", "content": "Describe Hanoi."}],
    response_format={
        "type": "json_schema",
        "json_schema": {"name": "city_card", "strict": True, "schema": schema},
    },
)
print(CityCard.model_validate_json(res.choices[0].message.content))
```

### Function Tool Calling

Clients declare their own function names and JSON Schemas. The gateway returns `tool_calls`; the client executes each function and sends back a `role: "tool"` message with the matching `tool_call_id`. Full message histories work without a custom session header.

```bash
curl -s http://127.0.0.1:8088/v1/chat/completions \
  -H "Authorization: Bearer YOUR_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "deepseek:deepseek-chat",
    "messages": [{"role": "user", "content": "Get my current working directory using the tool."}],
    "tools": [{
      "type": "function",
      "function": {
        "name": "get_working_directory",
        "description": "Read the working directory of the local client.",
        "strict": true,
        "parameters": {"type": "object", "properties": {}, "required": [], "additionalProperties": false}
      }
    }],
    "tool_choice": "required",
    "parallel_tool_calls": false
  }'
```

This request asks for a call; your client still needs to execute it and submit the result. Complete [Node.js and Python agent-loop examples](docs/TOOL_CALLING.md) show that round trip.

Tool SSE buffers the upstream output until validation finishes. `x-web2ai-tool-retries` counts tool-output correction attempts per request, excluding SDK retries and profile failover. The gateway does not execute local tools. Responses API, custom/built-in tools, and JSON `response_format` combined with tool messages are outside this feature's scope. See the guide for supported strict-schema keywords.

### Multi-Turn Session (`X-Session-Id`)

```bash
curl -s http://127.0.0.1:8088/v1/chat/completions \
  -H "Authorization: Bearer YOUR_API_KEY" \
  -H "X-Session-Id: my-session-001" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "deepseek:deepseek-chat",
    "messages": [{"role": "user", "content": "Remember this code: 42"}]
  }'
```

### Multimodal Vision (`image_url`)

```bash
curl -s http://127.0.0.1:8088/v1/chat/completions \
  -H "Authorization: Bearer YOUR_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "deepseek:deepseek-chat",
    "messages": [
      {
        "role": "user",
        "content": [
          { "type": "text", "text": "Describe this image." },
          {
            "type": "image_url",
            "image_url": { "url": "https://raw.githubusercontent.com/PokeAPI/sprites/master/sprites/pokemon/25.png" }
          }
        ]
      }
    ]
  }'
```

---

## Testing

Run these commands from the repository root:

```bash
# Rust unit & mock HTTP contract tests
cargo test --manifest-path desktop/src-tauri/Cargo.toml --lib

# Node/Python contracts and local agent tools; no provider credentials required
./tests/run_tool_contract.sh

# Tool calling over HTTP against the running desktop app (16 real-model cases)
WEB2AI_HTTP_TOOL_TEST=1 WEB2AI_API_KEY='YOUR_API_KEY' \
  tests/python/.venv/bin/python -m pytest -v tests/python/test_tool_calling_http.py

# Official Node.js & Python OpenAI SDK E2E tests (see tests/README.md)
./tests/run_all.sh
```

Set up SDK dependencies as described in [tests/README.md](tests/README.md). The full regression script uses a temporary database snapshot when it starts its own gateway. For a running app, set `WEB2AI_BASE_URL=http://127.0.0.1:8088/v1` and `WEB2AI_API_KEY`; enable `WEB2AI_AUTH_ENABLED=1` only when that app was launched with auth enabled. Live tests make real upstream requests.

---

## Documentation

- [Desktop App Guide](desktop/README.md)
- [Architecture Overview](docs/ARCHITECTURE.md)
- [Authentication & Session Management](docs/auth.md)
- [Function Tool Calling: SDK Examples and Limits](docs/TOOL_CALLING.md)
- [Tool Calling Acceptance Checklist](docs/OPENAI_TOOL_CALLING_CHECKLIST.md)
- [Tool Calling Test Results](docs/TOOL_CALLING_TEST_REPORT.md)

---

## Installation Notes (macOS & Windows)

Prebuilt binaries from GitHub Releases are not yet signed with paid Apple Developer or Windows Code Signing certificates, so your OS may show an "unidentified developer" warning on first launch:

- **macOS (Gatekeeper)**: After dragging `Web2AI.app` to `Applications`, run once in Terminal:
  ```bash
  xattr -cr /Applications/Web2AI.app
  ```
  *(Or go to **System Settings → Privacy & Security → Open Anyway**.)*
- **Windows (SmartScreen)**: Click **More info → Run anyway** on the Windows Defender SmartScreen prompt.
