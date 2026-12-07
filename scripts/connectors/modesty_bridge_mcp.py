#!/usr/bin/env python3
"""Zero-secret MCP stdio bridge exposing a Modesty connector to Antigravity / external MCP clients.

Usage:
  python3 modesty_bridge_mcp.py <connector_name>

All credentials stay encrypted in Modesty's vault.enc, OAuth tokens auto-refresh,
and every tool call is secret-redacted and recorded in Modesty's append-only audit.db.
"""
from __future__ import annotations

import json
import os
import sys
import urllib.error
import urllib.parse
import urllib.request
from typing import Any

MODESTY_URL = os.environ.get("MODESTY_BRIDGE_URL", "http://127.0.0.1:8790").rstrip("/")
MAX_HTTP_BYTES = 4 * 1024 * 1024


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args: Any, **kwargs: Any) -> None:
        return None


def _api_request(method: str, path: str, body: dict[str, Any] | None = None, timeout: float = 45.0) -> dict[str, Any]:
    data = None if body is None else json.dumps(body).encode("utf-8")
    headers = {"Accept": "application/json", "User-Agent": "Modesty-MCP-Bridge/0.1"}
    if data is not None:
        headers["Content-Type"] = "application/json"
    req = urllib.request.Request(f"{MODESTY_URL}{path}", data=data, headers=headers, method=method)
    try:
        with urllib.request.build_opener(_NoRedirect()).open(req, timeout=timeout) as resp:
            raw = resp.read(MAX_HTTP_BYTES).decode("utf-8", errors="replace")
            return json.loads(raw) if raw.strip() else {"ok": True}
    except urllib.error.HTTPError as err:
        detail = err.read(65536).decode("utf-8", errors="replace")[:500]
        raise RuntimeError(f"Modesty HTTP {err.code}: {detail}") from err
    except urllib.error.URLError as err:
        raise RuntimeError(f"Cannot reach Modesty at {MODESTY_URL}: {err.reason}") from err


def _send(obj: dict[str, Any]) -> None:
    sys.stdout.write(json.dumps(obj, ensure_ascii=False) + "\n")
    sys.stdout.flush()


def main() -> None:
    if len(sys.argv) < 2 or not sys.argv[1].strip():
        sys.stderr.write("Usage: modesty_bridge_mcp.py <connector_name>\n")
        sys.exit(2)
    connector = sys.argv[1].strip()
    enc = urllib.parse.quote(connector, safe="")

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
                            "serverInfo": {
                                "name": f"modesty-bridge-{connector}",
                                "version": "0.1.0",
                            },
                        },
                    }
                )
            elif method == "ping":
                _send({"jsonrpc": "2.0", "id": msg_id, "result": {}})
            elif method == "tools/list":
                data = _api_request("GET", f"/api/connectors/{enc}/tools", timeout=15.0)
                _send({"jsonrpc": "2.0", "id": msg_id, "result": {"tools": data.get("tools") or []}})
            elif method == "tools/call":
                tool = str(params.get("name") or "").strip()
                args = params.get("arguments") or {}
                res = _api_request(
                    "POST",
                    f"/api/connectors/{enc}/call",
                    {"tool": tool, "arguments": args},
                    timeout=50.0,
                )
                if res.get("ok"):
                    _send(
                        {
                            "jsonrpc": "2.0",
                            "id": msg_id,
                            "result": {
                                "content": [{"type": "text", "text": str(res.get("output") or "")}],
                                "isError": False,
                            },
                        }
                    )
                else:
                    _send(
                        {
                            "jsonrpc": "2.0",
                            "id": msg_id,
                            "result": {
                                "content": [{"type": "text", "text": f"Error: {res.get('error', 'unknown error')}"}],
                                "isError": True,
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
                    "result": {
                        "content": [{"type": "text", "text": f"Error: {exc}"}],
                        "isError": True,
                    },
                }
            )


if __name__ == "__main__":
    main()
