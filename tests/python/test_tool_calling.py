"""SDK/agent contract tests against the real router with scripted upstream replies.

Uses stdio instead of a TCP listener so it also runs in restricted sandboxes.
This verifies protocol and local tool execution, not real-model task success.
"""
import json
import os
from pathlib import Path
import subprocess
import sys

try:
    import httpx2 as httpx  # OpenAI SDK 3.x
except ImportError:
    import httpx  # OpenAI SDK 1.x / 2.x
from openai import OpenAI, BadRequestError, InternalServerError, AuthenticationError
import pytest

ROOT = Path(__file__).resolve().parents[2]
FIXTURE = json.loads((ROOT / "tests/fixtures/tool_calling.json").read_text())
BINARY = Path(os.environ.get("WEB2AI_CONTRACT_BIN", ROOT / "desktop/src-tauri/target/debug/contract_gateway"))

class RouterTransport(httpx.BaseTransport):
    def __init__(self, replies, live=False):
        self.live = live
        self.records = []
        self.replies = [r if isinstance(r, str) else json.dumps(r) for r in replies]
    def handle_request(self, request):
        payload = {"body": json.loads(request.content), "replies": self.replies,
                   "headers": dict(request.headers), "path": request.url.path}
        self.replies = []
        result = subprocess.run([str(BINARY)] + (["--live"] if self.live else []), input=json.dumps(payload)+"\n", capture_output=True, text=True, timeout=180 if self.live else 20, check=True)
        response = json.loads(result.stdout)
        self.records.append({"status":response["status"], **response.get("metrics", {})})
        return httpx.Response(response["status"], headers=response["headers"], content=response["body"].encode(), request=request)

def client(replies, api_key="contract-test-key"):
    return OpenAI(base_url="http://contract.local/v1", api_key=api_key, max_retries=0,
                  http_client=httpx.Client(transport=RouterTransport(replies)))

def create(replies, **overrides):
    body = {"model":"deepseek:deepseek-chat", "messages":[FIXTURE["user"]], "tools":FIXTURE["tools"]}
    body.update(overrides)
    with client(replies) as sdk:
        return sdk.chat.completions.create(**body)

def call_reply(name, **arguments):
    return {"kind":"tool_calls","calls":[{"name":name,"arguments":arguments}]}

@pytest.mark.parametrize("choice", ["required", {"type":"function","function":{"name":"read_file"}}])
def test_sdk_function_choice(choice):
    response = create([FIXTURE["call"]], tool_choice=choice)
    assert response.choices[0].finish_reason == "tool_calls"
    assert response.choices[0].message.content is None
    assert json.loads(response.choices[0].message.tool_calls[0].function.arguments) == {"path":"data.json"}

def test_sdk_stream_reassembles_unicode_and_parallel_calls():
    path = 'tệp\\"\n' * 30
    reply = {"kind":"tool_calls","calls":[{"name":"read_file","arguments":{"path":path}},{"name":"read_file","arguments":{"path":"b"}}]}
    calls, ids, finish = {}, set(), None
    with create([reply], stream=True) as stream:
        for chunk in stream:
            ids.add(chunk.id)
            choice = chunk.choices[0]
            finish = choice.finish_reason or finish
            for delta in choice.delta.tool_calls or []:
                call = calls.setdefault(delta.index, {"id":None,"arguments":""})
                call["id"] = delta.id or call["id"]
                call["arguments"] += delta.function.arguments or "" if delta.function else ""
    assert len(ids) == 1 and len(calls) == 2
    assert calls[0]["id"] != calls[1]["id"]
    assert json.loads(calls[0]["arguments"])["path"] == path
    assert finish == "tool_calls"

def test_sdk_error_types_and_schema_retry():
    with pytest.raises(BadRequestError) as caught:
        create([], tool_choice={"type":"function","function":{"name":"missing"}})
    assert caught.value.param == "tool_choice"
    bad = call_reply("read_file", path=42)
    assert create([bad,FIXTURE["call"]]).choices[0].finish_reason == "tool_calls"
    with pytest.raises(InternalServerError):
        create([bad,bad], stream=True)

def test_invalid_key_is_sdk_authentication_error():
    with client([], api_key="invalid-key") as sdk, pytest.raises(AuthenticationError):
        sdk.chat.completions.create(model="deepseek:deepseek-chat", messages=[FIXTURE["user"]], tools=FIXTURE["tools"])

def test_sdk_none_and_tool_error_result():
    assert create([FIXTURE["final"]], tool_choice="none").choices[0].finish_reason == "stop"
    first = create([FIXTURE["call"]]).choices[0].message
    history = [FIXTURE["user"], first.model_dump(exclude_none=True), {"role":"tool","tool_call_id":first.tool_calls[0].id,"content":'{"error":"file missing"}'}]
    assert create([FIXTURE["final"]], messages=history).choices[0].message.content == FIXTURE["final"]["content"]

@pytest.mark.parametrize("streaming", [False, True])
def test_agent_executes_real_local_tools(tmp_path, streaming):
    """Scripted model decisions; files and verification subprocess are real."""
    (tmp_path / "data.json").write_text('{"total":1}')
    check_code = "import json; assert json.load(open('data.json'))['total'] == 3; print('verified')"
    allowed_command = [sys.executable, "-c", check_code]
    replies = [call_reply("read_file",path="data.json"),
               call_reply("write_file",path="data.json",content='{"total":3}'),
               call_reply("run_command",argv=allowed_command), FIXTURE["final"]]
    history, actions = [FIXTURE["user"]], []
    for reply in replies:  # hard limit of four model turns
        response = create([reply], messages=history, stream=streaming)
        if streaming:
            reconstructed, content, finish = {}, "", None
            with response:
                for chunk in response:
                    choice = chunk.choices[0]
                    content += choice.delta.content or ""
                    finish = choice.finish_reason or finish
                    for delta in choice.delta.tool_calls or []:
                        item = reconstructed.setdefault(delta.index, {"id":"","type":"function","function":{"name":"","arguments":""}})
                        item["id"] = delta.id or item["id"]
                        if delta.function:
                            item["function"]["name"] = delta.function.name or item["function"]["name"]
                            item["function"]["arguments"] += delta.function.arguments or ""
            message = {"role":"assistant","content":content or None}
            if reconstructed: message["tool_calls"] = list(reconstructed.values())
        else:
            message = response.choices[0].message.model_dump(exclude_none=True)
            finish = response.choices[0].finish_reason
        history.append(message)
        if finish == "stop":
            assert "Verified" in message["content"]
            break
        assert finish == "tool_calls"
        for call in message["tool_calls"]:
            name, args = call["function"]["name"], json.loads(call["function"]["arguments"])
            if name in {"read_file","write_file"}:
                path = (tmp_path / args["path"]).resolve()
                assert path.is_relative_to(tmp_path.resolve())
                if name == "read_file": result = path.read_text()
                else:
                    path.write_text(args["content"])
                    result = "written"
            elif name == "run_command":
                assert args["argv"] == allowed_command
                process = subprocess.run(args["argv"], cwd=tmp_path, capture_output=True, text=True, timeout=5, check=True)
                result = process.stdout
                assert result.strip() == "verified"
            else: raise AssertionError(f"Unknown tool {name}")
            actions.append(name)
            history.append({"role":"tool","tool_call_id":call["id"],"content":result})
    assert actions == ["read_file","write_file","run_command"]
    assert json.loads((tmp_path / "data.json").read_text()) == {"total":3}
    assert finish == "stop"
