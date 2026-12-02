"""Opt-in tool round trips over HTTP against the running desktop app."""
import os
import json
import time
from pathlib import Path

from openai import OpenAI
import pytest

try:
    import httpx2 as httpx
except ImportError:
    import httpx

from live_tool_cases import SCENARIOS, ToolCase, collect_message

pytestmark = pytest.mark.skipif(
    os.environ.get("WEB2AI_HTTP_TOOL_TEST") != "1",
    reason="Start the desktop app and set WEB2AI_HTTP_TOOL_TEST=1",
)


@pytest.fixture(scope="session")
def desktop_client():
    key = os.environ.get("WEB2AI_API_KEY")
    if not key:
        pytest.fail("Set WEB2AI_API_KEY to an API key from the desktop app")
    with OpenAI(
        base_url=os.environ.get("WEB2AI_BASE_URL", "http://127.0.0.1:8088/v1"),
        api_key=key,
        max_retries=0,
        timeout=120,
        http_client=httpx.Client(trust_env=False, timeout=120),
    ) as client:
        # Real HTTP; no router transport or scripted upstream responses.
        client.models.list()
        yield client


@pytest.mark.parametrize("model", ["deepseek:deepseek-chat", "deepseek:deepseek-reasoner"])
@pytest.mark.parametrize("streaming", [False, True])
@pytest.mark.parametrize("scenario", SCENARIOS)
def test_desktop_tool_round_trip(desktop_client, model, streaming, scenario, tmp_path, http_metrics):
    case = ToolCase(scenario, tmp_path)
    started = time.monotonic()
    row = dict(model=model, streaming=streaming, scenario=scenario, passed=False,
               adapter_retries=0, request_retries=[], first_tool_chunk_ms=[])
    http_metrics.append(row)
    messages = [{"role": "user", "content": case.prompt}]
    try:
        for turn in range(5):
            request_started = time.monotonic()
            first_chunk = []
            raw = desktop_client.chat.completions.with_raw_response.create(
                model=model, messages=messages, tools=case.tools,
                tool_choice=case.choice(turn),
                parallel_tool_calls=scenario == "parallel_batch", stream=streaming,
            )
            retry_header = raw.headers.get("x-web2ai-tool-retries")
            assert retry_header is not None, "Restart the desktop app with retry metrics support"
            retries = int(retry_header)
            assert retries >= 0
            row["request_retries"].append(retries)
            row["adapter_retries"] += retries
            response = raw.parse()
            def observe_chunk():
                if not first_chunk:
                    first_chunk.append(round((time.monotonic()-request_started)*1000, 3))
            message, finish = collect_message(response, streaming, observe_chunk)
            row["first_tool_chunk_ms"].extend(first_chunk)
            messages.append(message)
            if finish == "stop":
                case.verify_final(message.get("content"))
                row["passed"] = True
                return
            assert finish == "tool_calls"
            messages.extend(case.apply(message.get("tool_calls", [])))
        pytest.fail("Exceeded five model turns")
    finally:
        row.update(duration_ms=round((time.monotonic()-started)*1000, 3),
                   tool_calls_received=case.received, correctly_selected_calls=case.correct,
                   valid_argument_calls=case.valid)


@pytest.fixture(scope="session")
def http_metrics():
    rows = []
    yield rows
    destination = os.environ.get("WEB2AI_HTTP_METRICS")
    if destination:
        path = Path(destination)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps({"transport":"desktop-http", "cases":rows,
            "adapter_retry_scope":"Sum of x-web2ai-tool-retries response headers: tool-output validation correction attempts, excluding SDK retries and profile failover."}, indent=2)+"\n")
