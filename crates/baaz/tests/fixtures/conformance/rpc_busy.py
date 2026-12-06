"""Pause a real stdin pipe and keep the turn/start answer until an interrupt."""
import json
import os
from pathlib import Path
import runpy
import signal
import sys
import threading
import time

dialect, mode, folder = sys.argv[1:4]
state = Path(folder)
if "--version" in sys.argv:
    print("codex-cli 0.200.0" if dialect == "codex" else "2.1.300 (Claude Code)")
    sys.exit()

def terminate(*_):
    (state / "terminated").touch()
    os._exit(0)

signal.signal(signal.SIGTERM, terminate)
muse = runpy.run_path(str(Path(__file__).resolve().parents[4] /
                          "provider-muse/tests/fixtures/model_list_puppet.py")) if dialect == "muse" else None
held = None
def send(frame):
    print(json.dumps(frame), flush=True)

def release_answer():
    global held
    if held is not None:
        send(held)
        held = None

def rescue():
    while not (state / "release").exists():
        time.sleep(0.01)
    release_answer()

threading.Thread(target=rescue, daemon=True).start()
with (state / "methods").open("w", buffering=1) as log:
    while True:
        # Consume just one byte of a huge Claude submit. Stop can enqueue an
        # interrupt while the submit's writer is still blocked in the kernel.
        first = sys.stdin.buffer.read(1)
        if not first:
            break
        if dialect == "claude" and (state / "submitting").exists() and not (state / "blocked").exists():
            (state / "blocked").touch()
            if mode == "rpc-quit":
                while not (state / "release").exists():
                    time.sleep(0.01)
            else:
                time.sleep(0.12)
        frame = json.loads(first + sys.stdin.buffer.readline())
        method = frame.get("method")
        params = frame.get("params", {})
        if dialect == "claude":
            subtype = frame.get("request", {}).get("subtype")
            if subtype == "interrupt":
                (state / "interrupted").touch()
            if subtype:
                send({"type":"control_response","response":{"subtype":"success",
                      "request_id":frame["request_id"],"response":{}}})
            continue
        if "id" not in frame:
            continue
        print(method, file=log)
        if muse:
            result = muse["canned"](method, params, ["userShell", "sessionMcp"])
        else:
            result = {"model/list":{"data":[{"id":"model","isDefault":True}]},
                      "thread/start":{"thread":{"id":"thread-1","sessionId":"s-1"}},
                      "turn/start":{"turn":{"id":"t-1"}}}.get(method, {})
        response = {"jsonrpc":"2.0","id":frame["id"],"result":result}
        if mode == "rpc-revive":
            if method == "turn/start":
                (state / "lost").touch()
                os._exit(1)
            if method == "initialize" and (state / "lost").exists():
                (state / "reviving").touch()
                while not (state / "release").exists():
                    time.sleep(0.01)
                os._exit(1)
        if method == "turn/start" and mode == "rpc-busy":
            held = response
            (state / "blocked").touch()
            time.sleep(0.12)
            continue
        if method == "turn/interrupt":
            (state / "interrupted").touch()
            release_answer()
        send(response)
