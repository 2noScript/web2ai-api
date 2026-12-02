"""Opt-in real-upstream acceptance matrix; never uses scripted model replies."""
import json
import os
from pathlib import Path
import sqlite3

from openai import OpenAI
import pytest
from test_tool_calling import RouterTransport, httpx
from live_tool_cases import ToolCase, SCENARIOS, run_case

pytestmark = pytest.mark.skipif(not os.environ.get("WEB2AI_LIVE_SOURCE_DB"),reason="Set WEB2AI_LIVE_SOURCE_DB to opt into real upstream tests")
REPEATS = int(os.environ.get("WEB2AI_LIVE_REPEATS","1"))
if not 1 <= REPEATS <= 10:
    raise pytest.UsageError("WEB2AI_LIVE_REPEATS must be between 1 and 10")

@pytest.fixture
def live_db_snapshot(tmp_path,monkeypatch):
    source = Path(os.environ["WEB2AI_LIVE_SOURCE_DB"]).resolve()
    snapshot = tmp_path / "live-snapshot.db"
    with sqlite3.connect(source.as_uri()+"?mode=ro",uri=True) as src,sqlite3.connect(snapshot) as dst:
        src.backup(dst)
    monkeypatch.setenv("WEB2AI_LIVE_DB",str(snapshot))
    monkeypatch.setenv("REQUIRE_API_KEY","true")
    monkeypatch.setenv("DISABLE_AUTH","false")
    try:
        yield snapshot
    finally:
        for suffix in ["","-wal","-shm"]:
            Path(str(snapshot)+suffix).unlink(missing_ok=True)

@pytest.fixture(scope="session")
def live_rows():
    rows = []
    yield rows
    destination = os.environ.get("WEB2AI_LIVE_METRICS")
    if destination:
        path = Path(destination)
        path.parent.mkdir(parents=True,exist_ok=True)
        path.write_text(json.dumps({"live":True,"transport":"stdio-to-axum","latency_scope":"Gateway pipeline including real upstream, excluding TCP delivery to the SDK","repeats":REPEATS,"expected_cases":16*REPEATS,"cases":rows},indent=2)+"\n")

@pytest.mark.parametrize("model",["deepseek:deepseek-chat","deepseek:deepseek-reasoner"])
@pytest.mark.parametrize("streaming",[False,True])
@pytest.mark.parametrize("scenario",SCENARIOS)
@pytest.mark.parametrize("repeat",range(REPEATS))
def test_live_client_tools(model,streaming,scenario,repeat,live_db_snapshot,live_rows,tmp_path):
    transport = RouterTransport([],live=True)
    case = ToolCase(scenario,tmp_path)
    metrics = {"repeat":repeat}
    live_rows.append(metrics)
    with OpenAI(base_url="http://contract.local/v1",api_key="contract-test-key",max_retries=0,
                http_client=httpx.Client(transport=transport)) as sdk:
        run_case(sdk,transport,case,model,streaming,metrics)
