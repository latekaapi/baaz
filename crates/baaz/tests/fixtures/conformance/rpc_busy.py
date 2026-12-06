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

class ApprovalRound:
    """Keep a real approval open until both the answer and Stop arrive."""
    def __init__(self):
        self.number = 0
        self.seen = set()

    def read_claude(self, first):
        # A peer can request a decision while its stdin is full. Advertise
        # the turn on stdout after a prefix, then wait for the racing callers.
        prefix = first + sys.stdin.buffer.readline(1024)
        if prefix.endswith(b"\n"):
            return prefix
        if b"held-round-" in prefix:
            self.number += 1
            self.seen.clear()
            turn = f"turn-{self.number}"
            ask = f"ask-{self.number}"
            if self.number == 1:
                send({"type":"system", "subtype":"init", "session_id":sys.argv[sys.argv.index("--session-id") + 1]})
            send({"type":"assistant", "message":{"id":turn, "role":"assistant",
                  "content":[{"type":"text", "text":"working"}]}})
            send({"type":"control_request", "request_id":ask, "request":{
                  "subtype":"can_use_tool", "tool_name":"Bash", "tool_use_id":ask, "input":{"command":"echo test"}}})
            while not (state / f"drain-{self.number}").exists():
                time.sleep(0.001)
        return prefix + sys.stdin.buffer.readline()

    def step(self, frame, log):
        method = frame.get("method")
        kind = frame.get("type")
        if method == "turn/start" or kind == "user":
            if dialect == "codex":
                self.number += 1
                self.seen.clear()
                turn = f"turn-{self.number}"
                ask = f"ask-{self.number}"
                self.submit_id = frame["id"]
                send({"method":"turn/started", "params":{"threadId":"thread-1",
                      "turn":{"id":turn, "status":"inProgress", "items":[]}}})
                send({"id":ask, "method":"item/commandExecution/requestApproval",
                      "params":{"threadId":"thread-1", "turnId":turn, "itemId":ask,
                                "command":"echo test", "cwd":"/test", "availableDecisions":["accept","cancel"]}})
            print("submit", file=log)
            return True
        if not self.number:
            return False
        ask = f"ask-{self.number}"
        turn = f"turn-{self.number}"
        if method == "turn/interrupt":
            assert frame["params"]["turnId"] == turn
            send({"id":self.submit_id, "result":{"turn":{"id":turn}}})
            send({"id":frame["id"], "result":{}})
            action = "stop"
        elif frame.get("request", {}).get("subtype") == "interrupt":
            send({"type":"control_response", "response":{"subtype":"success", "request_id":frame["request_id"]}})
            action = "stop"
        elif frame.get("id") == ask or frame.get("response", {}).get("request_id") == ask:
            action = "decide"
        else:
            return False
        print(action, file=log)
        self.seen.add(action)
        if self.seen == {"stop", "decide"}:
            if dialect == "codex":
                send({"method":"turn/completed", "params":{"threadId":"thread-1",
                      "turn":{"id":turn, "status":"interrupted", "items":[]}}})
            else:
                send({"type":"result", "subtype":"success", "is_error":False, "result":""})
        return True


rounds = ApprovalRound() if mode == "approval-rounds" else None
threading.Thread(target=rescue, daemon=True).start()
with (state / "methods").open("w", buffering=1) as log:
    while True:
        first = sys.stdin.buffer.read(1)
        if not first:
            break
        if rounds and dialect == "claude":
            line = rounds.read_claude(first)
        elif (state / "submitting").exists() and not (state / "blocked").exists():
            # Read only a small prefix of the large frame. A detached
            # account read can reach stdin ahead of the prompt.
            prefix = first + sys.stdin.buffer.readline(1024)
            if b"x" * 128 in prefix and not prefix.endswith(b"\n"):
                (state / "blocked").touch()
                if mode in ("rpc-quit", "rpc-timeout", "approval-timeout"):
                    while not (state / "release").exists():
                        time.sleep(0.01)
                else:
                    while not ((state / "drain").exists() or (state / "release").exists()):
                        time.sleep(0.003)
            line = prefix if prefix.endswith(b"\n") else prefix + sys.stdin.buffer.readline()
        else:
            line = first + sys.stdin.buffer.readline()
        frame = json.loads(line)
        if rounds and rounds.step(frame, log):
            continue
        method = frame.get("method")
        params = frame.get("params", {})
        if dialect == "claude":
            if frame.get("type") == "user":
                (state / "prompt-read").touch()
                if mode == "approval-timeout":
                    send({"type":"control_request", "request_id":"ask",
                          "request":{"subtype":"can_use_tool", "tool_name":"Bash",
                                     "tool_use_id":"tool", "input":{"command":"echo test"}}})
            if frame.get("response", {}).get("request_id") == "ask":
                (state / "decision-read").touch()
            subtype = frame.get("request", {}).get("subtype")
            if subtype == "interrupt":
                (state / "interrupted").touch()
            if subtype:
                send({"type":"control_response","response":{"subtype":"success",
                      "request_id":frame["request_id"],"response":{}}})
            continue
        if dialect == "acp" and method:
            print(method, file=log)
            if mode == "rpc-revive" and method == "session/prompt":
                (state / "lost").touch()
                os._exit(1)
            if method == "initialize" and (state / "lost").exists():
                (state / "reviving").touch()
                while not (state / "release").exists():
                    time.sleep(0.01)
                os._exit(1)
            if method == "session/cancel":
                (state / "interrupted").touch()
            if "id" in frame and method != "session/prompt":
                result = {"initialize":{"protocolVersion":1, "agentCapabilities":{}},
                          "session/new":{"sessionId":"s-1"}}.get(method, {})
                send({"jsonrpc":"2.0", "id":frame["id"], "result":result})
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
        if dialect == "codex" and mode == "answer-first" and method == "turn/start":
            if not (state / "first-turn").exists():
                (state / "first-turn").touch()
                for event, status in [("started", "inProgress"), ("completed", "completed")]:
                    send({"method":"turn/" + event, "params":{"threadId":"thread-1",
                          "turn":{"id":"previous", "items":[], "status":status}}})
                result = {"turn":{"id":"previous"}}
            else:
                result = {"turn":{"id":"current"}}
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
            if dialect == "codex":
                send({"method":"turn/started", "params":{"threadId":"thread-1",
                      "turn":{"id":"t-1", "status":"inProgress", "items":[]}}})
            if (state / "release").exists():
                release_answer()
            continue
        if method == "turn/interrupt":
            (state / "interrupted").touch()
            if dialect == "codex":
                (state / "target").write_text(params["turnId"])
            release_answer()
            if mode == "slow-reply":
                time.sleep(1)
        send(response)
