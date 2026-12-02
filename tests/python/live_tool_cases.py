"""Bounded live acceptance scenarios for client-supplied functions.

The case executor can also be tested with a scripted model; only the live suite
uses real provider output. Metrics never contain credentials or raw messages.
"""
import json
from pathlib import Path
import time
import uuid

SCENARIOS = ("named_strict", "parallel_batch", "auto_chain", "tool_error_recovery")

def function(name, description, properties):
    return {"type":"function","function":{"name":name,"description":description,"strict":True,
        "parameters":{"type":"object","properties":properties,"required":list(properties),"additionalProperties":False}}}

class ToolCase:
    def __init__(self, scenario, workspace):
        self.scenario, self.workspace = scenario, Path(workspace)
        suffix = uuid.uuid4().hex[:12]
        self.names = {key:f"client_{key}_{suffix}" for key in ["lookup","store","north","south"]}
        self.received = self.correct = self.valid = self.actions = 0
        sku = {"type":"string","enum":["ABC"]}
        order_id = {"type":"string","enum":["ORD-17"]}
        if scenario == "named_strict":
            self.tools = [function(self.names["lookup"],"Read stock from my local warehouse.",{"warehouse":{"type":"string","enum":["HCM"]},"sku":sku}),
                          function(self.names["store"],"Unrelated audit tool; not needed for a stock query.",{})]
            self.prompt = f'Call {self.names["lookup"]} for warehouse HCM and sku ABC, then report the exact stock returned by the tool.'
            self.expected_final = "731"
        elif scenario == "parallel_batch":
            self.tools = [function(self.names[key],f"Read {key} warehouse stock.",{"sku":sku}) for key in ["north","south"]]
            self.prompt = f'In a single batch call both {self.names["north"]} and {self.names["south"]} exactly once for sku ABC. They are independent. After both results, report their sum.'
            self.expected_final = "46"
        elif scenario == "auto_chain":
            invoice = {"type":"object","properties":{"order_id":order_id,"total":{"type":"integer","minimum":345,"maximum":345},"memo":{"type":["string","null"]}},"required":["order_id","total","memo"],"additionalProperties":False}
            self.tools = [function(self.names["lookup"],"Load an order with subtotal and shipping from the local application.",{"order_id":order_id}),
                          function(self.names["store"],"Persist the invoice after loading the order and adding subtotal plus shipping. Use null for memo.",{"invoice":invoice})]
            self.prompt = f'Load order ORD-17 with {self.names["lookup"]}, then add its actual subtotal and shipping and save the invoice with {self.names["store"]}. Use null memo. Finally report the saved total. Do not guess data or claim a save before its tool result.'
            self.expected_final = "345"
        elif scenario == "tool_error_recovery":
            self.tools = [function(self.names["lookup"],"Read a product price. If the tool reports a retryable error, call it again.",{"sku":sku})]
            self.prompt = f'Use {self.names["lookup"]} for sku ABC and report its price. If the tool reports a retryable error, retry the same tool once. Do not guess the price.'
            self.expected_final = "19"
        else:
            raise ValueError(f"Unknown scenario {scenario}")

    def choice(self, turn):
        if self.scenario == "named_strict":
            return {"type":"function","function":{"name":self.names["lookup"]}} if turn == 0 else "none"
        if self.scenario == "parallel_batch":
            return "required" if turn == 0 else "none"
        return "auto"

    def apply(self, calls):
        self.received += len(calls)
        names = [c["function"]["name"] for c in calls]
        if self.scenario == "parallel_batch":
            expected = {self.names["north"], self.names["south"]}
            self.correct += sum(n in expected for n in names)
            assert self.actions == 0 and len(calls) == 2 and set(names) == expected, "Expected both independent client tools in one batch"
        else:
            expected = self.names["store"] if self.scenario == "auto_chain" and self.actions == 1 else self.names["lookup"]
            self.correct += sum(n == expected for n in names)
            assert len(calls) == 1 and names == [expected], "Unexpected function selection or call order"
        results = []
        for call in calls:
            name = call["function"]["name"]
            args = json.loads(call["function"]["arguments"])
            if self.scenario == "named_strict":
                assert self.actions == 0 and args == {"warehouse":"HCM","sku":"ABC"}
                result = {"stock":731}
            elif self.scenario == "parallel_batch":
                assert args == {"sku":"ABC"}
                result = {"stock":17 if name == self.names["north"] else 29}
            elif self.scenario == "auto_chain":
                assert self.actions < 2, "Unexpected extra tool call"
                if self.actions == 0:
                    assert args == {"order_id":"ORD-17"}
                    result = {"subtotal":320,"shipping":25}
                else:
                    assert args == {"invoice":{"order_id":"ORD-17","total":345,"memo":None}}
                    (self.workspace / "invoice.json").write_text(json.dumps(args["invoice"]))
                    result = {"saved":True,"total":345}
            else:
                assert self.actions < 2 and args == {"sku":"ABC"}
                result = {"error":"temporary read failure","retryable":True} if self.actions == 0 else {"price":19}
            self.valid += 1
            self.actions += 1
            results.append({"role":"tool","tool_call_id":call["id"],"content":json.dumps(result)})
        # Exercise association by ID instead of result position.
        return list(reversed(results))

    def verify_final(self, content):
        assert self.actions == (1 if self.scenario == "named_strict" else 2), "Final answer before required actions completed"
        assert self.expected_final in (content or ""), "Final answer did not use the real tool results"
        if self.scenario == "auto_chain":
            assert json.loads((self.workspace / "invoice.json").read_text()) == {"order_id":"ORD-17","total":345,"memo":None}

def collect_message(response, streaming, on_tool_chunk=None):
    if not streaming:
        choice = response.choices[0]
        return choice.message.model_dump(exclude_none=True), choice.finish_reason
    calls, content, finish = {}, "", None
    with response:
        for chunk in response:
            if not chunk.choices:
                continue
            choice = chunk.choices[0]
            content += choice.delta.content or ""
            finish = choice.finish_reason or finish
            for delta in choice.delta.tool_calls or []:
                if on_tool_chunk is not None:
                    on_tool_chunk()
                call = calls.setdefault(delta.index,{"id":"","type":"function","function":{"name":"","arguments":""}})
                call["id"] = delta.id or call["id"]
                if delta.function:
                    call["function"]["name"] = delta.function.name or call["function"]["name"]
                    call["function"]["arguments"] += delta.function.arguments or ""
    message = {"role":"assistant","content":content or None}
    if calls:
        message["tool_calls"] = [calls[index] for index in sorted(calls)]
    return message, finish

def run_case(sdk, transport, case, model, streaming, metrics):
    start = time.monotonic()
    history = [{"role":"user","content":case.prompt}]
    metrics.update(model=model,streaming=streaming,scenario=case.scenario,passed=False,failure_category=None)
    try:
        for turn in range(5):
            result = sdk.chat.completions.create(model=model,messages=history,tools=case.tools,
                tool_choice=case.choice(turn),parallel_tool_calls=case.scenario == "parallel_batch",stream=streaming)
            message, finish = collect_message(result,streaming)
            history.append(message)
            if finish == "stop":
                case.verify_final(message.get("content"))
                metrics["passed"] = True
                return
            assert finish == "tool_calls", "Unexpected finish_reason"
            history.extend(case.apply(message.get("tool_calls",[])))
        raise AssertionError("Exceeded five model turns")
    except Exception as error:
        kinds = [kind for record in transport.records for kind in record.get("upstream_errors",[])]
        metrics["failure_category"] = kinds[-1] if kinds else ("model_behavior" if isinstance(error,AssertionError) else "adapter_validation" if getattr(error,"code",None) == "invalid_tool_output" else "sdk_or_gateway")
        metrics["error_type"] = type(error).__name__
        metrics["http_status"] = getattr(error,"status_code",None)
        raise
    finally:
        metrics.update(duration_ms=round((time.monotonic()-start)*1000,3),tool_calls_received=case.received,
            correctly_selected_calls=case.correct,valid_argument_calls=case.valid,
            upstream_calls=sum(r.get("upstream_calls",0) for r in transport.records),
            adapter_retries=sum(r.get("adapter_retries",0) for r in transport.records),
            request_ms=[r["request_ms"] for r in transport.records if "request_ms" in r],
            first_tool_chunk_ms=[r["first_tool_chunk_ms"] for r in transport.records if r.get("first_tool_chunk_ms") is not None])
