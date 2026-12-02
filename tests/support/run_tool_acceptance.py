#!/usr/bin/env python3
"""Run real acceptance in the current environment; never silently substitute mocks."""
import argparse
from datetime import datetime,timezone
import json
import os
from pathlib import Path
import shutil
import socket
import sqlite3
import subprocess
import sys
import time
import xml.etree.ElementTree as ET

from live_results import summarize_live,complete_checklist

ROOT = Path(__file__).resolve().parents[2]

def preflight(source):
    checks = []
    missing = [command for command in ["cargo","bun","curl","python3"] if shutil.which(command) is None]
    checks.append({"name":"required_commands","passed":not missing,"detail":"Missing: "+", ".join(missing) if missing else "available"})
    try:
        with socket.socket() as listener:
            listener.bind(("127.0.0.1",0))
            listener.listen(1)
        checks.append({"name":"tcp_listener","passed":True})
    except OSError as error:
        checks.append({"name":"tcp_listener","passed":False,"error_type":type(error).__name__,"detail":str(error)})
    try:
        socket.getaddrinfo("chat.deepseek.com",443,type=socket.SOCK_STREAM)
        checks.append({"name":"deepseek_dns","passed":True})
    except OSError as error:
        checks.append({"name":"deepseek_dns","passed":False,"error_type":type(error).__name__,"detail":str(error)})
    try:
        with sqlite3.connect(source.resolve().as_uri()+"?mode=ro",uri=True) as db:
            count = db.execute("SELECT count(*) FROM profiles WHERE type='deepseek' AND is_active=1 AND token IS NOT NULL AND trim(token) != ''").fetchone()[0]
            keys = db.execute("SELECT count(*) FROM api_keys WHERE is_active=1").fetchone()[0]
        checks.append({"name":"configured_profiles","passed":count>0,"count":count})
        checks.append({"name":"configured_api_key","passed":keys>0,"detail":"active API key available" if keys else "Create an API key in the desktop app before live SDK regression"})
    except (OSError,sqlite3.Error):
        checks.append({"name":"configured_profiles","passed":False,"detail":"Cannot read active DeepSeek profile metadata from source DB"})
    return checks

def junit_passed(path):
    try:
        root = ET.parse(path).getroot()
        cases = list(root.iter("testcase"))
        return bool(cases) and all(not any(c.tag in {"failure","error","skipped"} for c in case) for case in cases)
    except (OSError,ET.ParseError):
        return False

def write_report(output,report):
    output.mkdir(parents=True,exist_ok=True)
    (output/"acceptance.json").write_text(json.dumps(report,indent=2)+"\n")
    lines = ["# Tool calling acceptance", "", f"Status: **{report['status']}**", "", "| Check | Result |", "|---|---|"]
    lines += [f"| {c['name']} | {'passed' if c['passed'] else 'blocked: '+c.get('detail','unavailable')} |" for c in report["preflight"]]
    lines += [f"| {stage['name']} | {stage['status']} |" for stage in report["stages"]]
    if "live_summary" in report:
        lines += ["", "```json", json.dumps(report["live_summary"],indent=2), "```"]
    lines += ["", "A blocked or failed run leaves live checklist items unchecked. Scripted tests cannot certify the live matrix."]
    (output/"acceptance.md").write_text("\n".join(lines)+"\n")

def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--source-db",type=Path,default=Path(os.environ.get("WEB2AI_LIVE_SOURCE_DB",Path.home()/"Library/Application Support/com.web2ai.desktop/web2ai.db")))
    parser.add_argument("--output",type=Path,default=ROOT/".test-results/tool-calling")
    parser.add_argument("--repeats",type=int,default=1,choices=range(1,11))
    args = parser.parse_args()
    output = args.output.resolve()
    checks = preflight(args.source_db)
    report = {"status":"running","created_at":datetime.now(timezone.utc).isoformat(),"preflight":checks,"stages":[]}
    names = ["rust_tests","contract_sdk_and_local_agent","live_matrix","sdk_live_regression","desktop_build"]
    if not all(check["passed"] for check in checks):
        report["status"] = "blocked"
        report["stages"] = [{"name":name,"status":"not_run"} for name in names]
        write_report(output,report)
        print("Acceptance blocked by preflight; live checklist unchanged.")
        for check in checks:
            if not check["passed"]: print(check["name"]+": "+check.get("detail","unavailable"))
        return 2
    python = ROOT/"tests/python/.venv/bin/python"
    if not python.is_file():
        report["status"] = "blocked"
        report["stages"] = [{"name":"python_environment","status":"missing; run uv sync in tests/python"}]
        write_report(output,report)
        return 2
    env = dict(os.environ,REQUIRE_API_KEY="true",DISABLE_AUTH="false",WEB2AI_AUTH_ENABLED="1",
        WEB2AI_LIVE_SOURCE_DB=str(args.source_db.resolve()),WEB2AI_LIVE_REPEATS=str(args.repeats),
        WEB2AI_LIVE_METRICS=str(output/"live-metrics.json"),UV_CACHE_DIR=os.environ.get("UV_CACHE_DIR","/tmp/web2ai-uv-cache"))
    output.mkdir(parents=True,exist_ok=True)
    # Never accept stale metrics/JUnit from an earlier successful execution.
    for name in ["live-metrics.json","live-junit.xml"]:
        (output/name).unlink(missing_ok=True)
    def run(name,command,cwd=ROOT,stage_env=None):
        started = time.monotonic()
        print(f"Running {name}...",flush=True)
        # Preserve streaming terminal output. No credential values are printed by this runner.
        code = subprocess.run(command,cwd=cwd,env=env if stage_env is None else stage_env,check=False).returncode
        report["stages"].append({"name":name,"status":"passed" if code==0 else "failed","exit_code":code,"seconds":round(time.monotonic()-started,3)})
        write_report(output,report)
        return code==0
    rust_ok = run("rust_tests",["cargo","test","--manifest-path","desktop/src-tauri/Cargo.toml","--lib"])
    contracts_ok = run("contract_sdk_and_local_agent",["bash","tests/run_tool_contract.sh"])
    if rust_ok and contracts_ok:
        live_ok = run("live_matrix",[str(python),"-m","pytest","-v","-x","test_tool_calling_live.py",f"--junitxml={output/'live-junit.xml'}"],ROOT/"tests/python")
        payload = json.loads((output/"live-metrics.json").read_text()) if (output/"live-metrics.json").is_file() else {}
        report["live_summary"] = summarize_live(payload)
        report["live_junit_passed"] = junit_passed(output/"live-junit.xml")
    else:
        live_ok = False
        report["stages"].append({"name":"live_matrix","status":"not_run; prerequisite tests failed"})
    if live_ok:
        regression_env = {k:v for k,v in env.items() if k not in {"WEB2AI_BASE_URL","WEB2AI_API_KEY","WEB2AI_PORT"}}
        run("sdk_live_regression",["bash","tests/run_all.sh"],stage_env=regression_env)
    else:
        report["stages"].append({"name":"sdk_live_regression","status":"not_run; live matrix unavailable/failed"})
    run("desktop_build",["bun","run","build"],ROOT/"desktop")
    complete = len(report["stages"])==len(names) and all(s["status"]=="passed" for s in report["stages"]) and report.get("live_junit_passed") and report.get("live_summary",{}).get("live_accepted")
    report["status"] = "passed" if complete else "failed"
    if complete:
        path = ROOT/"docs/OPENAI_TOOL_CALLING_CHECKLIST.md"
        text = complete_checklist(path.read_text())
        lines = text.splitlines()
        lines = ["Trạng thái: đã hoàn tất nghiệm thu local và ma trận live; kết quả mới nhất ở `.test-results/tool-calling/acceptance.json`." if line.startswith("Trạng thái:") else line for line in lines]
        section = "\n## Nghiệm thu live mới nhất\n"
        text = "\n".join(lines).split(section)[0]+section+"\nToàn bộ gates nghiệm thu đạt.\n\n```json\n"+json.dumps(report["live_summary"],indent=2)+"\n```\n"
        path.write_text(text)
        roadmap = ROOT/"docs/ROADMAP.md"
        lines = ["- [x] Hoàn tất nghiệm thu upstream thật và SDK live regression; xem kết quả nghiệm thu mới nhất trong checklist." if line.startswith("- [ ] Hoàn tất nghiệm thu upstream thật") else line for line in roadmap.read_text().splitlines()]
        roadmap.write_text("\n".join(lines)+"\n")
    write_report(output,report)
    print("Acceptance "+report["status"]+". Report: "+str(output/"acceptance.md"))
    return 0 if complete else 1

if __name__ == "__main__":
    raise SystemExit(main())
