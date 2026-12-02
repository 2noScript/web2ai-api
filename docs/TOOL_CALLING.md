# OpenAI function tool calling

Web2AI exposes function tool calling through `POST /v1/chat/completions`. The agent/client supplies its own tools in each request, including arbitrary function names, descriptions and argument schemas, executes returned calls locally, and submits their results for the next model turn. No provider-native tool catalog is used. The gateway does not execute tools.

This is a text-to-tool adapter over web upstreams. It implements the documented function-tool contract below; it does not provide every OpenAI endpoint or guarantee a model will choose the right action.

## Supported contract

| Feature | Behavior |
|---|---|
| `tools` | Up to 128 unique function tools; names use 1–64 ASCII letters, digits, `_`, `-` |
| `tool_choice` omitted | `auto` when tools exist, otherwise `none` |
| `none` / `auto` / `required` | Prohibit calls / allow a final answer or calls / require one or more calls |
| Named function choice | Exactly one call to that declared function |
| `parallel_tool_calls` | Defaults to true; false permits zero or one call, subject to tool choice |
| Assistant tool response | `content: null`, `tool_calls`, `finish_reason: "tool_calls"` |
| Arguments | A JSON-encoded string; generated arguments are checked against the function schema |
| Tool results | `role: "tool"`, string `content`, matching `tool_call_id`; results may arrive in any order within a batch |
| History | Full message history works without custom headers; optional `X-Session-Id` also supports incremental tool results |
| Streaming | OpenAI SSE `delta.tool_calls` with stable IDs and indexes, fragmented arguments, finish chunk and `[DONE]` |
| Invalid requests | HTTP 400 with an OpenAI error envelope and the relevant `param` when known |
| `x-web2ai-tool-retries` response header | Count of tool-output correction attempts for this HTTP request; available for buffered tool JSON/SSE and adapter output errors; excludes SDK retries and profile failover |
| Invalid upstream output | Including upstream-reported truncation: one correction attempt, then HTTP 502; no invalid call is exposed or stored |

The initial tool streaming implementation buffers and validates the upstream response before opening SSE. It then emits the validated result as chunks. Time to the first tool chunk therefore includes the upstream generation and any correction attempt. Reasoning text and internal adapter prompts are not included in the portable tool transcript.

Each tool turn rebuilds the complete transcript in a fresh upstream session. Completed messages are saved in the gateway session. History compaction cuts at user boundaries so tool call/result groups remain intact; a large single group can exceed the soft 50-message limit. Full histories sent by clients are authoritative, while incremental batches merge by exact ordered overlap.

The current chat path does not read or write the legacy `assistant_cache` lookup table, so tool requests cannot reuse a response cached for a different tool configuration.

## Strict schemas and limitations

`strict: true` requires an object root. Every object must set `additionalProperties: false` and list every property in `required`; nullable types can represent optional values.

The supported strict subset includes object properties, arrays/items, scalar and nullable types, enums, nested `anyOf`, local `$defs`/`$ref`, string `pattern`/`format`, numeric bounds/`multipleOf`, and array `minItems`/`maxItems`. Metadata `title`, `description`, and `default` is accepted. Other keywords and external references are rejected. Schema validation uses the existing Rust JSON Schema validator; this is output validation with a bounded retry rather than native constrained decoding.

JSON `response_format` together with function tools or a tool transcript returns HTTP 400. `response_format: {"type":"text"}` is allowed. Responses API, OpenAI free-form tools (`type: "custom"`), provider built-in tools, legacy `functions`/`function_call`, and streaming usage options are not implemented by this feature. Use clients configured for Chat Completions. Other existing chat parameters retain their existing gateway behavior.

## Node.js example

```ts
import OpenAI from "openai";

const client = new OpenAI({
  baseURL: "http://127.0.0.1:8088/v1",
  apiKey: process.env.WEB2AI_API_KEY!,
});
const tools: OpenAI.Chat.Completions.ChatCompletionTool[] = [{
  type: "function",
  function: {
    name: "get_working_directory",
    description: "Get the actual working directory of this local agent.",
    strict: true,
    parameters: { type: "object", properties: {}, required: [], additionalProperties: false },
  },
}];
const messages: OpenAI.Chat.Completions.ChatCompletionMessageParam[] = [
  { role: "user", content: "What is your current local working directory? Use the tool." },
];
for (let turn = 0; turn < 10; turn++) {
  const result = await client.chat.completions.create({
    model: "deepseek:deepseek-chat", messages, tools,
  });
  const message = result.choices[0].message;
  messages.push(message);
  if (!message.tool_calls?.length) {
    console.log(message.content);
    break;
  }
  for (const call of message.tool_calls) {
    if (call.type !== "function") throw new Error("Unsupported tool type");
    JSON.parse(call.function.arguments);
    if (call.function.name !== "get_working_directory") throw new Error("Unknown tool");
    messages.push({ role: "tool", tool_call_id: call.id, content: process.cwd() });
  }
  if (turn === 9) throw new Error("Agent turn limit reached");
}
```

## Python example

```python
import json
import os
from openai import OpenAI

client = OpenAI(base_url="http://127.0.0.1:8088/v1", api_key=os.environ["WEB2AI_API_KEY"])
tools = [{"type": "function", "function": {
    "name": "get_working_directory",
    "description": "Get the actual working directory of this local agent.",
    "strict": True,
    "parameters": {"type": "object", "properties": {}, "required": [], "additionalProperties": False},
}}]
messages = [{"role": "user", "content": "What is your current local working directory? Use the tool."}]
for _ in range(10):
    result = client.chat.completions.create(model="deepseek:deepseek-chat", messages=messages, tools=tools)
    message = result.choices[0].message
    messages.append(message.model_dump(exclude_none=True))
    if not message.tool_calls:
        print(message.content)
        break
    for call in message.tool_calls:
        if call.type != "function" or call.function.name != "get_working_directory":
            raise ValueError("Unknown tool")
        json.loads(call.function.arguments)
        messages.append({"role": "tool", "tool_call_id": call.id, "content": os.getcwd()})
else:
    raise RuntimeError("Agent turn limit reached")
```

## Verification

```bash
# Rust unit and router tests; requires permission to open a local TCP socket for the existing TCP test.
cargo test --manifest-path desktop/src-tauri/Cargo.toml --lib

# In a sandbox that blocks TCP listeners, explicitly exclude only that existing socket test.
cargo test --manifest-path desktop/src-tauri/Cargo.toml --lib -- --skip openai_real_tcp_http_end_to_end_json_and_stream

# Official Node/Python SDKs plus actual local file and subprocess operations; no credentials needed.
./tests/run_tool_contract.sh

# Explicitly opt into real upstream calls with an existing profile database.
# Tests make disposable SQLite snapshots and do not modify the source profile DB.
cd tests/python
WEB2AI_LIVE_SOURCE_DB="$HOME/Library/Application Support/com.web2ai.desktop/web2ai.db" \
  .venv/bin/python -m pytest -v -x test_tool_calling_live.py
```

The test-only `contract_gateway` binary is built exclusively with the `test-support` Cargo feature. It transports requests over stdin/stdout into the real Axum router. Default mode supplies scripted upstream responses; `--live` explicitly uses real providers and requires `WEB2AI_LIVE_DB` pointing to a disposable snapshot. Neither mode adds production routes.

Scripted tests establish protocol behavior and local execution mechanics. Live results measure upstream behavior separately. See [implementation checklist](OPENAI_TOOL_CALLING_CHECKLIST.md) for checked work, pending cases, and verification evidence.

### Full acceptance runner

```bash
./tests/run_tool_acceptance.sh --repeats 1
```

The runner checks TCP listener access, DeepSeek DNS and profile/key metadata, then runs Rust tests, SDK contracts, the 16-case real-upstream matrix, SDK live regression and the desktop build. Reports are written to `.test-results/tool-calling/acceptance.json` and `acceptance.md`. It updates live checklist items only when all acceptance gates pass. A failed preflight leaves live items unchecked; local contract tests can still be run separately.

### Test the running desktop app over HTTP

Start the desktop app, then run from the repository root:

```bash
WEB2AI_HTTP_TOOL_TEST=1 WEB2AI_API_KEY='your-app-api-key' \
  tests/python/.venv/bin/python -m pytest -v -x tests/python/test_tool_calling_http.py
```

This uses the official Python SDK over HTTP to `http://127.0.0.1:8088/v1`, without a mock or stdio transport. It covers both DeepSeek models, JSON/SSE and four tool scenarios (16 cases), including executing a client function and posting its result back to the app. The invoice scenario writes and verifies a file in pytest's temporary directory. Local HTTP requests ignore environment proxy settings. Set `WEB2AI_BASE_URL` to override the app endpoint.

To record observed task and first-tool-chunk latency during the HTTP matrix, also set `WEB2AI_HTTP_METRICS=/path/to/http-metrics.json`. The test records each response’s `x-web2ai-tool-retries` header and sums tool-output correction attempts per task. This excludes SDK retries and profile failover; a missing header fails the test so older app versions cannot silently report zero. Debug desktop builds disable API-key auth by default; launch with `REQUIRE_API_KEY=true DISABLE_AUTH=false` to include the invalid-key regression on that app instance.
