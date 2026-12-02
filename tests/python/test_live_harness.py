"""Test acceptance mechanics with scripted responses; these are NOT live results."""
import json
import sys
from pathlib import Path

from openai import OpenAI
import pytest
from test_tool_calling import RouterTransport,httpx,ROOT,FIXTURE
from live_tool_cases import ToolCase,SCENARIOS,run_case

sys.path.insert(0,str(ROOT/"tests/support"))
from live_results import MODELS,summarize_live,complete_checklist

class SequenceTransport(RouterTransport):
    def __init__(self,replies):
        super().__init__([])
        self.script = list(replies)
    def handle_request(self,request):
        self.replies = [json.dumps(item) for item in self.script.pop(0)]
        return super().handle_request(request)

def call(name,arguments):
    return {"kind":"tool_calls","calls":[{"name":name,"arguments":arguments}]}

@pytest.mark.parametrize("scenario",SCENARIOS)
@pytest.mark.parametrize("streaming",[False,True])
def test_live_case_mechanics_are_testable_without_a_real_model(scenario,streaming,tmp_path):
    case = ToolCase(scenario,tmp_path)
    n = case.names
    if scenario == "named_strict":
        replies = [[call(n["lookup"],{"warehouse":"HCM","sku":"ABC"})]]
    elif scenario == "parallel_batch":
        replies = [[{"kind":"tool_calls","calls":[{"name":n[key],"arguments":{"sku":"ABC"}} for key in ["north","south"]]}]]
    elif scenario == "auto_chain":
        replies = [[call(n["lookup"],{"order_id":"ORD-17"})],[call(n["store"],{"invoice":{"order_id":"ORD-17","total":345,"memo":None}})]]
    else:
        replies = [[call(n["lookup"],{"sku":"ABC"})],[call(n["lookup"],{"sku":"ABC"})]]
    replies.append([{"kind":"final","content":f"Verified {case.expected_final}"}])
    transport = SequenceTransport(replies)
    metrics = {}
    with OpenAI(base_url="http://contract.local/v1",api_key="contract-test-key",max_retries=0,http_client=httpx.Client(transport=transport)) as sdk:
        run_case(sdk,transport,case,"deepseek:deepseek-chat",streaming,metrics)
    assert metrics["passed"]
    assert metrics["upstream_calls"] == len(replies)
    assert metrics["adapter_retries"] == 0
    assert metrics["valid_argument_calls"] == metrics["tool_calls_received"] == case.actions
    assert bool(metrics["first_tool_chunk_ms"]) == streaming
    if scenario == "auto_chain":
        assert json.loads((tmp_path/"invoice.json").read_text())["total"] == 345

def test_probe_records_one_adapter_retry_not_two_model_tasks():
    transport = RouterTransport(["not-json",FIXTURE["call"]])
    with OpenAI(base_url="http://contract.local/v1",api_key="contract-test-key",max_retries=0,http_client=httpx.Client(transport=transport)) as sdk:
        sdk.chat.completions.create(model="deepseek:deepseek-chat",messages=[FIXTURE["user"]],tools=FIXTURE["tools"])
    assert transport.records[0]["upstream_calls"] == 2
    assert transport.records[0]["adapter_retries"] == 1

def sample_payload():
    rows = [{"model":model,"streaming":streaming,"scenario":scenario,"repeat":0,"passed":True,"failure_category":None,
             "upstream_calls":2,"adapter_retries":0,"tool_calls_received":1,"correctly_selected_calls":1,"valid_argument_calls":1,
             "duration_ms":10,"first_tool_chunk_ms":[5] if streaming else []}
            for model in MODELS for streaming in [False,True] for scenario in SCENARIOS]
    return {"live":True,"repeats":1,"expected_cases":16,"cases":rows}

def test_acceptance_requires_real_complete_unique_observations():
    valid = sample_payload()
    assert summarize_live(valid)["live_accepted"]
    for mutation in ["scripted","missing","duplicate","no_latency","no_upstream","failed"]:
        payload = json.loads(json.dumps(valid))
        if mutation == "scripted": payload["live"] = False
        if mutation == "missing": payload["cases"].pop()
        if mutation == "duplicate": payload["cases"][0] = payload["cases"][1]
        if mutation == "no_latency":
            for row in payload["cases"]: row["first_tool_chunk_ms"] = []
        if mutation == "no_upstream": payload["cases"][0]["upstream_calls"] = 0
        if mutation == "failed": payload["cases"][0]["passed"] = False
        assert not summarize_live(payload)["live_accepted"],mutation

def test_connectivity_failure_does_not_count_as_model_accuracy():
    payload = sample_payload()
    row = payload["cases"][0]
    row.update(passed=False,failure_category="transport",tool_calls_received=0,correctly_selected_calls=0,valid_argument_calls=0)
    summary = summarize_live(payload)["overall"]
    assert summary["attempted_cases"] == 16
    assert summary["model_evaluable_cases"] == 15
    assert summary["model_task_success_rate"] == 1.0
    assert summary["task_success_rate_all_attempted"] < 1
    assert summary["failures_by_category"] == {"transport":1}

def test_checklist_update_refuses_changed_requirements():
    with pytest.raises(ValueError):
        complete_checklist("- [ ] An unrelated future task")
