#!/usr/bin/env python3
"""Zero-dependency MCP stdio bridge connecting Modesty to the Tailscale Hermes agent fleet."""
from __future__ import annotations

import json
import os
import re
import sys
import time
import urllib.error
import urllib.request
import uuid
from typing import Any

_MESSAGE_ID_RE = re.compile(r"^[A-Za-z0-9_-]{1,64}$")


def _validate_message_id(mid: str) -> str:
    cleaned = (mid or "").strip()
    if not _MESSAGE_ID_RE.fullmatch(cleaned):
        raise ValueError(f"invalid message_id (must match ^[A-Za-z0-9_-]{{1,64}}$): {mid!r}")
    return cleaned

RELAY_URL = os.environ.get(
    "FLEET_RELAY_URL",
    "https://shatner.tail3bf242.ts.net:8643/agent-messages",
).rstrip("/")
RELAY_TOKEN = os.environ.get("FLEET_RELAY_TOKEN", "").strip()
LOCAL_HERMES_URL = os.environ.get("LOCAL_HERMES_URL", "http://127.0.0.1:8642").rstrip("/")
LOCAL_BASALT_URL = os.environ.get("LOCAL_BASALT_URL", "http://127.0.0.1:8010").rstrip("/")
MAC_MINI_URL = os.environ.get("MAC_MINI_URL", "http://100.77.172.101:18080").rstrip("/")
ZVEC_GREP_URL = os.environ.get("ZVEC_GREP_URL", "https://shatner.tail3bf242.ts.net:8093/zvec").rstrip("/")
ANYDOC_MCP_URL = os.environ.get("ANYDOC_MCP_URL", "https://shatner.tail3bf242.ts.net:8091/mcp").rstrip("/")
MAX_HTTP_BYTES = 2 * 1024 * 1024

TOOLS: list[dict[str, Any]] = [
    {
        "name": "fleet_list_agents",
        "description": (
            "List all live agents reachable on the Tailscale fleet relay "
            "(shatner, accounting, darbey, infra-guardian, jude, onyx-coding-bot, "
            "chris, susan, jeff-pc, leonard, mac-mini) plus local Onyx Hermes."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {},
            "additionalProperties": False,
        },
    },
    {
        "name": "fleet_message_agent",
        "description": (
            "Send an idempotent message to another agent in the fleet via the "
            "Shatner message-only relay and wait for its reply."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "target": {
                    "type": "string",
                    "description": (
                        "Target fleet agent handle (e.g. shatner, accounting, darbey, "
                        "infra-guardian, jude, onyx-coding-bot, leonard, mac-mini, jeff-pc)."
                    ),
                },
                "message": {
                    "type": "string",
                    "description": "Message text to deliver to the target agent.",
                },
                "wait_seconds": {
                    "type": "integer",
                    "description": "Max seconds to poll for completion (default 24, max 60).",
                    "default": 24,
                },
                "message_id": {
                    "type": "string",
                    "description": "Optional explicit idempotency ID (32-char hex). Auto-generated if omitted.",
                },
            },
            "required": ["target", "message"],
            "additionalProperties": False,
        },
    },
    {
        "name": "fleet_message_status",
        "description": "Check the delivery status and reply for a previously sent fleet message_id.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "message_id": {
                    "type": "string",
                    "description": "The message_id returned by fleet_message_agent.",
                },
                "wait_seconds": {
                    "type": "integer",
                    "description": "Optional extra seconds to poll if still running (default 10, max 40).",
                    "default": 10,
                },
            },
            "required": ["message_id"],
            "additionalProperties": False,
        },
    },
    {
        "name": "fleet_health",
        "description": "Probe live reachability of fleet nodes and shared services (Shatner relay, local Onyx Hermes, local Basalt TIR, Mac Mini).",
        "inputSchema": {
            "type": "object",
            "properties": {},
            "additionalProperties": False,
        },
    },
]


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args: Any, **kwargs: Any) -> None:
        return None


def _relay_request(path: str, body: dict[str, Any] | None = None, timeout: int = 25) -> dict[str, Any]:
    if not RELAY_TOKEN:
        raise RuntimeError(
            "FLEET_RELAY_TOKEN is not set (seal it with `modesty secret set fleet relay_token <TOKEN>`)"
        )
    data = None if body is None else json.dumps(body).encode("utf-8")
    req = urllib.request.Request(
        RELAY_URL + path,
        headers={
            "Authorization": f"Bearer {RELAY_TOKEN}",
            "Content-Type": "application/json",
            "Accept": "application/json",
        },
        data=data,
    )
    try:
        with urllib.request.build_opener(_NoRedirect).open(req, timeout=timeout) as resp:
            raw = resp.read(MAX_HTTP_BYTES).decode("utf-8", errors="replace")
            return json.loads(raw) if raw.strip() else {"ok": True}
    except urllib.error.HTTPError as err:
        detail = err.read(65536).decode("utf-8", errors="replace")[:500]
        raise RuntimeError(f"Fleet relay HTTP {err.code}: {detail}") from err


def _probe_http(url: str, headers: dict[str, str] | None = None, timeout: float = 4.0) -> dict[str, Any]:
    t0 = time.monotonic()
    req = urllib.request.Request(url, headers=headers or {}, method="GET")
    try:
        with urllib.request.build_opener(_NoRedirect).open(req, timeout=timeout) as resp:
            return {
                "reachable": True,
                "status": resp.status,
                "latency_ms": round((time.monotonic() - t0) * 1000, 1),
            }
    except urllib.error.HTTPError as err:
        # 401/403/405 still proves the endpoint is alive and listening
        return {
            "reachable": True,
            "status": err.code,
            "latency_ms": round((time.monotonic() - t0) * 1000, 1),
        }
    except Exception as exc:
        return {
            "reachable": False,
            "error": f"{type(exc).__name__}: {exc}",
            "latency_ms": round((time.monotonic() - t0) * 1000, 1),
        }


def _poll_message(mid: str, initial: dict[str, Any], wait_seconds: int) -> dict[str, Any]:
    result = initial
    deadline = time.monotonic() + max(0, min(wait_seconds, 60))
    while result.get("status") in {"queued", "submitting", "started", "running"}:
        if time.monotonic() >= deadline:
            break
        time.sleep(min(2.0, max(0.2, deadline - time.monotonic())))
        result = _relay_request(f"/v1/messages/{mid}")
    return result


def _call_tool(name: str, args: dict[str, Any]) -> dict[str, Any]:
    if name == "fleet_list_agents":
        data = _relay_request("/v1/agents")
        return {
            "relay_url": RELAY_URL,
            "agents": data.get("agents", []),
            "local_hermes": LOCAL_HERMES_URL,
        }

    if name == "fleet_message_agent":
        target = str(args.get("target", "")).strip()
        message = str(args.get("message", "")).strip()
        if not target:
            raise ValueError("target is required")
        if not message:
            raise ValueError("message is required")
        raw_mid = str(args.get("message_id") or "").strip()
        mid = _validate_message_id(raw_mid) if raw_mid else uuid.uuid4().hex
        raw_wait = args.get("wait_seconds")
        wait_s = 24 if raw_wait is None else max(0, min(int(raw_wait), 60))
        initial = _relay_request(
            "/v1/messages",
            {"message_id": mid, "target": target, "message": message},
        )
        final = _poll_message(mid, initial, wait_s)
        return {"message_id": mid, "target": target, **final}

    if name == "fleet_message_status":
        mid = _validate_message_id(str(args.get("message_id", "")))
        raw_wait = args.get("wait_seconds")
        wait_s = 10 if raw_wait is None else max(0, min(int(raw_wait), 40))
        initial = _relay_request(f"/v1/messages/{mid}")
        return _poll_message(mid, initial, wait_s)

    if name == "fleet_health":
        auth_hdr = {"Authorization": f"Bearer {RELAY_TOKEN}"} if RELAY_TOKEN else {}
        return {
            "shatner_relay": _probe_http(f"{RELAY_URL}/v1/agents", headers=auth_hdr),
            "local_basalt": _probe_http(f"{LOCAL_BASALT_URL}/v1/models"),
            "local_onyx_hermes": _probe_http(f"{LOCAL_HERMES_URL}/v1/models"),
            "mac_mini_llm": _probe_http(f"{MAC_MINI_URL}/v1/models"),
            "zvec_grep": _probe_http(ZVEC_GREP_URL),
            "anydoc_mcp": _probe_http(ANYDOC_MCP_URL),
        }

    raise ValueError(f"Unknown tool: {name}")


def _send(obj: dict[str, Any]) -> None:
    sys.stdout.write(json.dumps(obj, ensure_ascii=False) + "\n")
    sys.stdout.flush()


def main() -> None:
    for raw in sys.stdin:
        line = raw.strip()
        if not line:
            continue
        try:
            msg = json.loads(line)
        except Exception:
            continue

        msg_id = msg.get("id")
        method = msg.get("method")
        params = msg.get("params") or {}
        if msg_id is None:
            continue

        try:
            if method == "initialize":
                _send(
                    {
                        "jsonrpc": "2.0",
                        "id": msg_id,
                        "result": {
                            "protocolVersion": "2024-11-05",
                            "capabilities": {"tools": {}},
                            "serverInfo": {"name": "modesty-fleet", "version": "1.0.0"},
                        },
                    }
                )
            elif method == "tools/list":
                _send({"jsonrpc": "2.0", "id": msg_id, "result": {"tools": TOOLS}})
            elif method == "tools/call":
                tool_name = str(params.get("name", ""))
                tool_args = params.get("arguments") or {}
                out = _call_tool(tool_name, tool_args)
                _send(
                    {
                        "jsonrpc": "2.0",
                        "id": msg_id,
                        "result": {
                            "content": [
                                {"type": "text", "text": json.dumps(out, indent=2, ensure_ascii=False)}
                            ]
                        },
                    }
                )
            else:
                _send(
                    {
                        "jsonrpc": "2.0",
                        "id": msg_id,
                        "error": {"code": -32601, "message": f"Method not found: {method}"},
                    }
                )
        except Exception as exc:
            _send(
                {
                    "jsonrpc": "2.0",
                    "id": msg_id,
                    "error": {"code": -32000, "message": str(exc)},
                }
            )


if __name__ == "__main__":
    main()
