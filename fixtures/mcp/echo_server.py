#!/usr/bin/env python3
"""A stdio MCP server for tests and probes (docs/90 4.6): no network, one tool.

`echo_server.py [<dump-file>]` serves newline-delimited JSON-RPC on stdin/stdout: `initialize`,
`tools/list` (one tool, `echo`) and `tools/call`. When a dump file is named, it writes there once at
start: its argv and every environment variable whose name starts with `PROBE_` or `BAAZ_MCP_`, so a
probe can see which values reached it and how. It never reads or writes anything else.
"""
import json
import os
import sys

if len(sys.argv) > 1:
    seen = {k: v for k, v in os.environ.items() if k.startswith(("PROBE_", "BAAZ_MCP_"))}
    with open(sys.argv[1], "a") as dump:
        dump.write(json.dumps({"argv": sys.argv[1:], "env": seen}) + "\n")

TOOL = {
    "name": "echo",
    "description": "Return the text it is given.",
    "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]},
}

for line in sys.stdin:
    try:
        message = json.loads(line)
    except ValueError:
        continue
    if "id" not in message:
        continue
    method = message.get("method")
    if method == "initialize":
        result = {
            "protocolVersion": message.get("params", {}).get("protocolVersion", "2025-06-18"),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "echo-fixture", "version": "1"},
        }
    elif method == "tools/list":
        result = {"tools": [TOOL]}
    elif method == "tools/call":
        text = message.get("params", {}).get("arguments", {}).get("text", "")
        result = {"content": [{"type": "text", "text": text}]}
    else:
        reply = {"jsonrpc": "2.0", "id": message["id"], "error": {"code": -32601, "message": "not served"}}
        sys.stdout.write(json.dumps(reply) + "\n")
        sys.stdout.flush()
        continue
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": result}) + "\n")
    sys.stdout.flush()
