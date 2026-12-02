"""Summarize observed live metrics and gate checklist updates on complete coverage."""
from collections import Counter
import math
import statistics

MODELS = ("deepseek:deepseek-chat","deepseek:deepseek-reasoner")
SCENARIOS = ("named_strict","parallel_batch","auto_chain","tool_error_recovery")
REMAINING_ITEMS = (
    'Chạy live với `deepseek:deepseek-chat`.',
    'Chạy live với `deepseek:deepseek-reasoner`.',
    'Kiểm tra tool choice, nhiều tool, strict schema và vòng lặp nhiều lượt trên upstream thật.',
    'Ghi tỷ lệ chọn đúng tool, arguments hợp lệ, số retry và số tác vụ hoàn tất.',
    'Ghi độ trễ toàn lượt và thời gian tới chunk tool đầu tiên.',
    'Chạy lại Rust tests và bộ SDK regression hiện có: chat, JSON output, vision, auth và session.',
)

def _ratio(numerator,denominator):
    return round(numerator/denominator,6) if denominator else None

def _latencies(values):
    if not values:
        return {"samples":0,"median_ms":None,"p95_ms":None}
    values = sorted(values)
    return {"samples":len(values),"median_ms":round(statistics.median(values),3),"p95_ms":round(values[math.ceil(.95*len(values))-1],3)}

def summarize_rows(rows):
    received = sum(r.get("tool_calls_received",0) for r in rows)
    evaluable = [r for r in rows if r.get("upstream_calls",0)>0 and r.get("failure_category") not in {"transport","authentication","rate_limit","upstream","sdk_or_gateway"}]
    passed = sum(r.get("passed") is True for r in rows)
    return {
        "attempted_cases":len(rows),"passed_cases":passed,
        "task_success_rate_all_attempted":_ratio(passed,len(rows)),
        "model_evaluable_cases":len(evaluable),
        "model_task_success_rate":_ratio(sum(r.get("passed") is True for r in evaluable),len(evaluable)),
        "returned_tool_calls":received,
        "correct_selection_rate_returned_calls":_ratio(sum(r.get("correctly_selected_calls",0) for r in rows),received),
        "valid_argument_rate_returned_calls":_ratio(sum(r.get("valid_argument_calls",0) for r in rows),received),
        "upstream_calls":sum(r.get("upstream_calls",0) for r in rows),
        "adapter_retries":sum(r.get("adapter_retries",0) for r in rows),
        "failures_by_category":dict(Counter(r.get("failure_category") or "unknown" for r in rows if r.get("passed") is not True)),
        "task_latency":_latencies([r["duration_ms"] for r in rows if r.get("passed") is True and "duration_ms" in r]),
        "first_tool_chunk_latency":_latencies([v for r in rows for v in r.get("first_tool_chunk_ms",[])]),
    }

def summarize_live(payload):
    rows = payload.get("cases",[])
    repeats = payload.get("repeats",0)
    valid_repeats = isinstance(repeats,int) and not isinstance(repeats,bool) and 1 <= repeats <= 10
    expected = {(m,s,c,r) for m in MODELS for s in (False,True) for c in SCENARIOS for r in range(repeats)} if valid_repeats else set()
    keys = [(r.get("model"),r.get("streaming"),r.get("scenario"),r.get("repeat")) for r in rows]
    coverage = bool(expected) and len(keys)==len(expected) and set(keys)==expected
    # No scripted results, duplicate cases, missing stream samples or zero-call passes can certify live acceptance.
    observations = all(r.get("upstream_calls",0)>0 and r.get("tool_calls_received",0)>0 and
        r.get("valid_argument_calls")==r.get("tool_calls_received") and r.get("correctly_selected_calls")==r.get("tool_calls_received") and
        r.get("duration_ms",0)>0 and (not r.get("streaming") or bool(r.get("first_tool_chunk_ms"))) for r in rows)
    accepted = payload.get("live") is True and payload.get("expected_cases")==len(expected) and coverage and observations and all(r.get("passed") is True for r in rows)
    return {"live_accepted":accepted,"complete_coverage":coverage,"expected_cases":len(expected),
        "latency_scope":payload.get("latency_scope"),"argument_rate_scope":"Returned calls only; rejected model outputs are reflected in adapter retries or failed cases.",
        "overall":summarize_rows(rows),"by_model":{model:summarize_rows([r for r in rows if r.get("model")==model]) for model in MODELS}}

def complete_checklist(text):
    """Only call after live acceptance and all independent regression/build gates pass."""
    for item in REMAINING_ITEMS:
        if f"- [ ] {item}" not in text and f"- [x] {item}" not in text:
            raise ValueError(f"Checklist changed; review required for item: {item}")
    for item in REMAINING_ITEMS:
        text = text.replace(f"- [ ] {item}",f"- [x] {item}")
    return text
