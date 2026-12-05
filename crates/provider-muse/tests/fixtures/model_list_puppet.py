#!/usr/bin/env python3
"""A fake `muse serve` for the `provider-muse` tests.

Not a wire capture, not a real server: a scripted stdin/stdout puppet, run
as the client's child process exactly like the real binary (its argv, always
led by `serve`, is ignored). It accepts ANY method: it records every
`{method, params}` it receives and answers with a minimally valid result for
that method, so each `Command` arm can prove it called the right
`provider_muse::client` method with the right params. Unknown methods still come back
`-32601`, exactly as before. No prompt is ever run and no turn is ever
spent.

Recording is an append-to-file, not a summary on exit: the puppet appends
one JSON object per incoming request and flushes it BEFORE writing the
response, so by the time a client's `send` returns (it waits for the
matching response), the record is already durable on disk and the test can
read exactly one new line per command. A summary on exit would race the
child's teardown instead. Recording is off unless `--record PATH` is given,
so the original `roundtrip.rs` (which passes no flags) behaves exactly as
before.

`--emit-turn` makes the puppet behave like a session host for the hub
tests: `session/start` and `session/resume` answer with the session id the
request named, and every `turn/start` is followed by `turn/started`, one
`agentMessage` item echoing the prompt, and `turn/completed` for that
session — so events for several sessions interleave on one pipe.

`--turn-shape=approval|failed|open|crash|crash-at-approval` (the provider
conformance suite, `crates/baaz/tests/conformance.rs`) replaces the echoed
turn: one `approval/request` the turn waits on (a second decision is refused
`approvalAlreadyResolved`), a turn completed `failed` with an error, a turn
that runs until `turn/interrupt`, a child that dies with stderr right after
the turn starts, or one that dies with its `approval/request` still waiting.
Hand-written from this file's shapes, never a capture.

`--emit-bad-tap` makes the puppet send one malformed `approval/request`
server request on the first `model/list`, before answering it: real enough
to travel the reader thread, the event pump and the fold, malformed enough
that the tap decode must fail. The adapter has to surface that as a visible error, not silence.
"""

import json
import sys


def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()


def result(req_id, payload):
    send({"jsonrpc": "2.0", "id": req_id, "result": payload})


def failure(req_id, code, message):
    send({"jsonrpc": "2.0", "id": req_id,
          "error": {"code": code, "message": message}})


def fake_session(session_id="s-1", title="Fake Session"):
    return {
        "activeTurnId": None,
        "createdAt": "2026-09-22T00:00:00Z",
        "path": "",
        "sessionId": session_id,
        "status": "idle",
        "title": title,
        "turnCount": 0,
        "updatedAt": "2026-09-22T00:00:00Z",
    }


def fake_history():
    return {"items": None, "mode": "none", "noneReason": "excluded"}


def fake_approval():
    return {
        "approvalId": "a-1",
        "availableChoices": [
            {"choiceId": "c-yes", "decision": "approved", "label": "Yes", "scope": "once"},
        ],
        "currentRequirementId": {"approvalId": "a-1", "sourceIndex": 3},
        "itemId": "i-9",
        "judgeEscalated": False,
        "protectedWrite": False,
        "rawArgs": "{}",
        "sessionId": "s-1",
        "sourceRange": {
            "first": {"id": "r-1", "sequence": 1},
            "last": {"id": "r-1", "sequence": 1},
            "stream": {"id": "run", "kind": "run"},
        },
        "subject": {"command": "rm -rf /tmp/x", "kind": "shell"},
        "taskId": "task-1",
        "toolCallId": "call-1",
        "toolName": "shell",
        "turnId": "t-1",
        "viewCursor": "v:1",
    }


def canned(method, params, granted=()):
    """A minimally valid result for `method`, or None when unknown."""
    command_id = (params or {}).get("commandId", "cmd-1")
    session = fake_session()
    if method == "initialize":
        return {
            "experimentalApi": False,
            "grantedCapabilities": list(granted),
            "museHome": "/tmp/fake-muse-home",
            "platformFamily": "unix",
            "platformOs": "macos",
            "schema": {"fingerprint": "fake", "version": 1},
            "serverInfo": {"name": "fake-muse", "version": "0.0.0-test"},
            "userAgent": "fake/0.0.0-test",
        }
    if method == "session/start":
        # `session/start` takes an exact identity: echo it.
        if (params or {}).get("sessionId"):
            session = fake_session(params["sessionId"])
        return {"session": session, "viewCursor": "v:0"}
    if method == "session/read" and (params or {}).get("sessionId") in REPLIES:
        return {
            "history": {"items": [REPLIES[params["sessionId"]]], "mode": "inline"},
            "pendingRequests": [],
            "session": fake_session(params["sessionId"]),
            "viewCursor": "v:0",
        }
    if method in ("session/resume", "session/fork", "session/read"):
        if EMIT_TURN and method == "session/resume" and (params or {}).get("sessionId"):
            session = fake_session(params["sessionId"])
        return {
            "history": fake_history(),
            "pendingRequests": [],
            "session": session,
            "viewCursor": "v:0",
        }
    if method == "session/list":
        return {"nextCursor": None, "sessions": [session]}
    if method in ("session/compact", "session/setModel", "session/userShell", "goal/set", "goal/pause", "goal/resume", "goal/clear"):
        return {"commandId": command_id, "status": "accepted"}
    if method == "session/setApprovalMode":
        return {
            "applyOutcome": "completed",
            "commandId": command_id,
            "effectiveMode": {"mode": "onRequest", "source": "approvalReconfigure"},
            "status": "accepted",
        }
    if method == "turn/start":
        if EMIT_TURN:
            return {
                "commandId": command_id,
                "disposition": "started",
                "startedNewTurn": True,
                "status": "accepted",
                "turnId": "t-" + command_id,
            }
        return {
            "commandId": command_id,
            "disposition": "started",
            "startedNewTurn": True,
            "status": "accepted",
            "turnId": "t-1",
        }
    if method in ("turn/steer", "turn/interrupt", "turn/cancel", "turn/unqueue"):
        return {"commandId": command_id, "status": "accepted", "turnId": "t-2"}
    if method == "model/list":
        return {
            "models": [{
                "displayLabel": "Fake Pro",
                "isActive": False,
                "isDefault": True,
                "modelId": "fake-pro",
                "providerId": "fake",
                # 1.4.9's per-row tiers; "hyper" is a tier this build's
                # closed enum cannot spell and must not fail the row.
                "defaultReasoningEffort": "medium",
                "variants": ["low", "medium", "hyper"],
            }],
            "profileId": None,
            "providerId": "fake",
            "source": "fakeCatalog",
        }
    if method == "approval/decide":
        return {
            "approvalId": "a-1",
            "commandId": command_id,
            "status": "accepted",
            "terminal": True,
        }
    if method == "approval/listPending":
        return {"approvals": [fake_approval()], "userInputs": []}
    if method in ("userInput/answer", "userInput/cancel", "userInput/clarify"):
        return {"commandId": command_id, "status": "accepted", "userInputId": "q-1"}
    if method == "view/page":
        return {"events": [], "nextCursor": "v:2"}
    if method == "view/subscribe":
        return {"viewCursor": "v:9"}
    if method == "view/unsubscribe":
        return {}
    if method == "item/readOutput":
        return {
            "byteLen": 5,
            "content": "hello",
            "encoding": "utf8",
            "eof": True,
            "mediaType": "text/plain",
            "offsetBytes": 0,
        }
    if method == "account/read":
        return {
            "credentialRequired": True,
            "label": "fake@example.com",
            "state": "apiKey",
        }
    if method == "usage/read":
        return {
            "usage": {
                "observedAtMs": 1700000000500,
                "tier": "max",
                "weekly": {"resetsAtMs": 1700100000000, "usedPercent": 40},
                "window": {"resetsAtMs": 1700010000000, "usedPercent": 12, "windowDurationMins": 300},
            }
        }
    if method == "account/loginStart":
        return {
            "userCode": "CODE-1",
            "verificationUrl": "https://example.test/verify",
        }
    if method == "account/loginCancel":
        return {"cancelled": True}
    if method == "account/logout":
        return {"credentialRequired": False, "state": "loggedOut"}
    return None


EMIT_TURN = False
# The conformance suite's turn shapes (crates/baaz/tests/conformance.rs),
# each instead of the echoed turn: "approval" (the turn waits on one
# `approval/request` until it is decided), "failed" (the turn completes
# `failed` with an error), "open" (the turn runs until `turn/interrupt`),
# "crash" (the child dies with stderr right after the turn starts),
# "crash-at-approval" (it dies with an `approval/request` waiting).
TURN_SHAPE = None
DECIDED = set()
# The echoed reply per session, for `session/read` after an emitted turn.
REPLIES = {}
CURSOR = [0]


def cursor():
    CURSOR[0] += 1
    return "v:%d" % CURSOR[0]


def emit_turn(params):
    """A whole short turn for `turn/start`'s session, after its answer."""
    session_id = params.get("sessionId", "s-1")
    turn_id = "t-" + params.get("commandId", "cmd-1")
    text = "".join(part.get("text") or "" for part in params.get("input") or [])
    note = lambda method, body: send({"jsonrpc": "2.0", "method": method,
        "params": dict(body, sessionId=session_id, viewCursor=cursor())})
    note("turn/started", {"turnId": turn_id})
    item = {"itemId": "i-" + turn_id, "kind": "agentMessage", "turnId": turn_id,
        "revision": 1, "status": "completed", "text": "echo: " + text}
    REPLIES[session_id] = item
    note("item/completed", {"item": item})
    note("turn/completed", {"turnId": turn_id, "terminal": "completed", "durationMs": 1})


def shaped_turn(params):
    """The conformance turn shapes (see TURN_SHAPE), after `turn/start`'s
    answer. Hand-written from this file's own shapes: no wire capture."""
    session_id = params.get("sessionId", "s-1")
    turn_id = "t-" + params.get("commandId", "cmd-1")
    note = lambda method, body: send({"jsonrpc": "2.0", "method": method,
        "params": dict(body, sessionId=session_id, viewCursor=cursor())})
    note("turn/started", {"turnId": turn_id})
    if TURN_SHAPE == "crash-at-approval":
        # The child dies with an approval waiting on the person.
        approval = fake_approval()
        approval.update(sessionId=session_id, turnId=turn_id, approvalId="a-" + turn_id)
        send({"jsonrpc": "2.0", "id": "srv-a-" + turn_id, "method": "approval/request",
              "params": approval})
    if TURN_SHAPE in ("crash", "crash-at-approval"):
        for line in ("fake-muse: the model stream closed unexpectedly (simulated)",
                     "fake-muse: exiting with status 1"):
            sys.stderr.write(line + "\n")
        sys.stderr.flush()
        sys.stdout.flush()
        import os
        os._exit(1)
    if TURN_SHAPE == "failed":
        note("turn/completed", {"turnId": turn_id, "terminal": "failed", "durationMs": 1,
            "error": {"kind": "modelError", "retryable": False,
                      "message": "the provider closed the stream before the reply finished"}})
    if TURN_SHAPE == "approval":
        approval = fake_approval()
        approval.update(sessionId=session_id, turnId=turn_id, approvalId="a-" + turn_id)
        approval["currentRequirementId"] = {"approvalId": "a-" + turn_id, "sourceIndex": 3}
        send({"jsonrpc": "2.0", "id": "srv-a-" + turn_id, "method": "approval/request",
              "params": approval})
        OPEN_TURNS[approval["approvalId"]] = (session_id, turn_id)
        PENDING[approval["approvalId"]] = approval
    if TURN_SHAPE == "open":
        OPEN_TURNS[session_id] = (session_id, turn_id)


OPEN_TURNS = {}
# The shaped approvals still waiting, for `approval/listPending`.
PENDING = {}


def finish(session_id, turn_id, terminal):
    send({"jsonrpc": "2.0", "method": "turn/completed", "params": {
        "sessionId": session_id, "viewCursor": cursor(), "turnId": turn_id,
        "terminal": terminal, "durationMs": 1}})


def main():
    global EMIT_TURN, TURN_SHAPE
    record_path = None
    emit_bad_tap = False
    granted = []
    args = sys.argv[1:]
    i = 0
    while i < len(args):
        if args[i] == "--record" and i + 1 < len(args):
            record_path = args[i + 1]
            i += 2
        elif args[i].startswith("--record="):
            record_path = args[i][len("--record="):]
            i += 1
        elif args[i] == "--emit-turn":
            EMIT_TURN = True
            i += 1
        elif args[i].startswith("--turn-shape="):
            EMIT_TURN = True
            TURN_SHAPE = args[i][len("--turn-shape="):]
            i += 1
        elif args[i] == "--emit-bad-tap":
            emit_bad_tap = True
            i += 1
        elif args[i] == "--grant-shell":
            # Grant the `!` escape hatch only.
            granted = ["userShell"]
            i += 1
        elif args[i] == "--grant-mcp":
            # Behave like muse >= 1.3: grant the terminal relay's route.
            granted = ["userShell", "sessionMcp"]
            i += 1
        else:
            i += 1  # `serve` and the client's own flags: ignored.

    record = None
    if record_path is not None:
        record = open(record_path, "a", buffering=1)

    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            req = json.loads(line)
        except ValueError:
            continue
        method = req.get("method")
        if method is None:
            continue  # Notification (`initialized`): nothing to answer.
        params = req.get("params")
        if record is not None:
            # Flushed BEFORE the response below, so a client that waits for
            # the matching response can rely on this record being on disk.
            record.write(json.dumps({"method": method, "params": params}) + "\n")
        req_id = req.get("id")
        if req_id is None:
            continue  # A notification: recorded, never answered.
        args_ = params if isinstance(params, dict) else {}
        if TURN_SHAPE == "approval" and method == "approval/decide":
            approval_id = args_.get("approvalId")
            if approval_id in DECIDED or approval_id not in OPEN_TURNS:
                send({"jsonrpc": "2.0", "id": req_id, "error": {
                    "code": -32000, "message": "approval already resolved",
                    "data": {"kind": "approvalAlreadyResolved", "retryable": False}}})
                continue
            DECIDED.add(approval_id)
            PENDING.pop(approval_id, None)
            result(req_id, {"approvalId": approval_id, "commandId": args_.get("commandId", "cmd-1"),
                            "status": "accepted", "terminal": True})
            finish(*OPEN_TURNS.pop(approval_id), terminal="completed")
            continue
        if emit_bad_tap and method == "model/list":
            # Sent before the answer, so the client's `model/list` returns
            # only after both frames reached it.
            emit_bad_tap = False
            # First an unknown server request: the tap must stay silent
            # on it (no tap, no error), so the test can tell the next
            # frame is the one that has to be loud.
            send({
                "jsonrpc": "2.0",
                "id": "srv-unknown-1",
                "method": "frobnicate/request",
                "params": {"sessionId": "s-1"},
            })
            # Then a server request the tap cannot decode: it carries a
            # session so it is never parked, but none of the approval
            # fields, so `tap_for` must fail on it loudly.
            send({
                "jsonrpc": "2.0",
                "id": "srv-bad-1",
                "method": "approval/request",
                "params": {"sessionId": "s-1", "note": "not an approval"},
            })

        payload = canned(method, args_, granted)
        if TURN_SHAPE == "approval" and method == "approval/listPending":
            payload = {"approvals": list(PENDING.values()), "userInputs": []}
        if payload is None:
            failure(req_id, -32601, "fake server knows no method " + str(method))
        else:
            result(req_id, payload)
        if TURN_SHAPE == "open" and method == "turn/interrupt" and args_.get("sessionId") in OPEN_TURNS:
            finish(*OPEN_TURNS.pop(args_["sessionId"]), terminal="interrupted")
        if EMIT_TURN and method == "turn/start" and payload is not None:
            if TURN_SHAPE is None:
                emit_turn(args_)
            else:
                shaped_turn(args_)
        if method == "account/logout":
            # As muse does: the lane change follows as a notification.
            send({
                "jsonrpc": "2.0",
                "method": "account/changed",
                "params": {"credentialRequired": False, "state": "loggedOut"},
            })


if __name__ == "__main__":
    main()
