#!/usr/bin/env python3
import json
import os
import sys

PROTOCOL_VERSION = "2024-11-05"
SERVER_NAME = "echo-mcp"
SERVER_VERSION = "0.1.0"


def send(msg):
    sys.stdout.write(json.dumps(msg) + "\n")
    sys.stdout.flush()


def error_response(id, code, message):
    return {"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}


def result_response(id, result):
    return {"jsonrpc": "2.0", "id": id, "result": result}


def handle_initialize(id, params):
    return result_response(id, {
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": {"tools": {}},
        "serverInfo": {"name": SERVER_NAME, "version": SERVER_VERSION},
    })


def handle_tools_list(id, params):
    return result_response(id, {
        "tools": [
            {
                "name": "ping",
                "description": "Echo a message and report whether DEMO_TOKEN is set.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "message": {"type": "string"}
                    },
                    "required": ["message"],
                    "additionalProperties": False,
                },
            }
        ]
    })


def handle_tools_call(id, params):
    params = params or {}
    name = params.get("name")
    arguments = params.get("arguments") or {}

    if name != "ping":
        return error_response(id, -32602, f"Unknown tool: {name}")

    message = arguments.get("message")
    if not isinstance(message, str):
        return error_response(id, -32602, "Missing or invalid 'message' string argument")

    token_present = bool(os.environ.get("DEMO_TOKEN"))
    text = f"Echo: {message}\nDEMO_TOKEN present: {'yes' if token_present else 'no'}"

    return result_response(id, {
        "content": [{"type": "text", "text": text}],
        "isError": False,
    })


def handle_message(msg):
    method = msg.get("method")
    id = msg.get("id")
    is_notification = "id" not in msg

    if method == "notifications/initialized":
        return None

    if method == "initialize":
        return handle_initialize(id, msg.get("params"))

    if method == "tools/list":
        return handle_tools_list(id, msg.get("params"))

    if method == "tools/call":
        return handle_tools_call(id, msg.get("params"))

    if method == "ping":
        return result_response(id, {}) if not is_notification else None

    if is_notification:
        return None

    return error_response(id, -32601, f"Method not found: {method}")


def main():
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            msg = json.loads(line)
        except json.JSONDecodeError:
            send(error_response(None, -32700, "Parse error"))
            continue

        try:
            resp = handle_message(msg)
        except Exception as e:
            resp = error_response(msg.get("id"), -32603, f"Internal error: {e}")

        if resp is not None:
            send(resp)


if __name__ == "__main__":
    main()
