#!/usr/bin/env python3
"""Shared zero-dependency helpers for Modesty built-in MCP stdio connectors."""
from __future__ import annotations

import json
import re
import ssl
import sys
import urllib.error
import urllib.parse
import urllib.request
from typing import Any, Callable

MAX_HTTP_BYTES = 2 * 1024 * 1024
_SEGMENT_RE = re.compile(r"^[A-Za-z0-9._:@+-]{1,128}$")


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    """Prevent cross-origin credential leakage via HTTP redirects."""

    def redirect_request(self, *args: Any, **kwargs: Any) -> None:
        return None


def tool_spec(
    name: str,
    description: str,
    properties: dict[str, Any] | None = None,
    required: list[str] | None = None,
    *,
    read_only: bool = False,
    destructive: bool = False,
) -> dict[str, Any]:
    schema: dict[str, Any] = {
        "type": "object",
        "properties": properties or {},
        "additionalProperties": False,
    }
    if required:
        schema["required"] = required
    return {
        "name": name,
        "description": description,
        "inputSchema": schema,
        "annotations": {
            "readOnlyHint": bool(read_only),
            "destructiveHint": bool(destructive),
        },
    }


def validate_path_segment(value: Any, field_name: str = "id") -> str:
    cleaned = str(value or "").strip()
    if not cleaned or ".." in cleaned or "/" in cleaned or "\\" in cleaned:
        raise ValueError(f"invalid {field_name}: must be a single path segment")
    if not _SEGMENT_RE.fullmatch(cleaned):
        raise ValueError(f"invalid {field_name}: contains disallowed characters")
    return cleaned


def clamp_int(value: Any, default: int, lo: int, hi: int) -> int:
    if value is None or value == "":
        return default
    try:
        num = int(value)
    except (TypeError, ValueError) as exc:
        raise ValueError(f"expected integer, got {value!r}") from exc
    return max(lo, min(hi, num))


def truncate_text(text: str, max_chars: int = 8000) -> str:
    if len(text) <= max_chars:
        return text
    return text[:max_chars] + f"\n… [truncated {len(text) - max_chars} chars]"


def encode_stripe_form(params: dict[str, Any], prefix: str = "") -> list[tuple[str, str]]:
    """Encode nested dicts/lists into Stripe's bracket form notation."""
    pairs: list[tuple[str, str]] = []
    for k, v in params.items():
        if v is None:
            continue
        key = f"{prefix}[{k}]" if prefix else str(k)
        if isinstance(v, dict):
            pairs.extend(encode_stripe_form(v, key))
        elif isinstance(v, list):
            for idx, item in enumerate(v):
                item_key = f"{key}[{idx}]"
                if isinstance(item, dict):
                    pairs.extend(encode_stripe_form(item, item_key))
                elif item is not None:
                    pairs.append((item_key, "true" if item is True else "false" if item is False else str(item)))
        elif isinstance(v, bool):
            pairs.append((key, "true" if v else "false"))
        else:
            pairs.append((key, str(v)))
    return pairs


def http_json_request(
    method: str,
    url: str,
    *,
    headers: dict[str, str] | None = None,
    params: dict[str, Any] | None = None,
    json_body: Any = None,
    form_body: list[tuple[str, str]] | dict[str, Any] | None = None,
    timeout: float = 20.0,
    allow_http: bool = False,
) -> Any:
    parsed = urllib.parse.urlparse(url)
    if parsed.scheme not in (("https", "http") if allow_http else ("https",)):
        raise ValueError(f"disallowed URL scheme: {parsed.scheme!r}")
    if not parsed.netloc:
        raise ValueError("URL host is required")

    full_url = url
    if params:
        clean_params = [
            (str(k), "true" if v is True else "false" if v is False else str(v))
            for k, v in params.items()
            if v is not None and v != ""
        ]
        if clean_params:
            sep = "&" if parsed.query else "?"
            full_url = f"{url}{sep}{urllib.parse.urlencode(clean_params)}"

    hdrs = {"Accept": "application/json", "User-Agent": "Modesty-Connector/0.1"}
    if headers:
        hdrs.update(headers)

    data: bytes | None = None
    if json_body is not None:
        data = json.dumps(json_body).encode("utf-8")
        hdrs.setdefault("Content-Type", "application/json")
    elif form_body is not None:
        encoded = urllib.parse.urlencode(form_body)
        data = encoded.encode("utf-8")
        hdrs.setdefault("Content-Type", "application/x-www-form-urlencoded")

    req = urllib.request.Request(full_url, data=data, headers=hdrs, method=method.upper())
    ctx = ssl.create_default_context()
    opener = urllib.request.build_opener(
        _NoRedirect(),
        urllib.request.HTTPSHandler(context=ctx),
    )
    try:
        with opener.open(req, timeout=timeout) as resp:
            raw = resp.read(MAX_HTTP_BYTES).decode("utf-8", errors="replace")
            if not raw.strip():
                return {"ok": True, "status": resp.status}
            try:
                return json.loads(raw)
            except json.JSONDecodeError:
                return {"text": raw}
    except urllib.error.HTTPError as err:
        detail = err.read(65536).decode("utf-8", errors="replace")[:600]
        raise RuntimeError(f"HTTP {err.code}: {detail}") from err
    except urllib.error.URLError as err:
        raise RuntimeError(f"network error: {err.reason}") from err


def _send_json(obj: dict[str, Any]) -> None:
    sys.stdout.write(json.dumps(obj, ensure_ascii=False) + "\n")
    sys.stdout.flush()


def run_mcp_server(
    server_name: str,
    tools: list[dict[str, Any]],
    call_tool_fn: Callable[[str, dict[str, Any]], Any],
    *,
    version: str = "0.1.0",
) -> None:
    """Run a newline-delimited JSON-RPC 2.0 MCP stdio server."""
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
                _send_json(
                    {
                        "jsonrpc": "2.0",
                        "id": msg_id,
                        "result": {
                            "protocolVersion": "2024-11-05",
                            "capabilities": {"tools": {}},
                            "serverInfo": {"name": server_name, "version": version},
                        },
                    }
                )
            elif method == "ping":
                _send_json({"jsonrpc": "2.0", "id": msg_id, "result": {}})
            elif method == "tools/list":
                _send_json({"jsonrpc": "2.0", "id": msg_id, "result": {"tools": tools}})
            elif method == "tools/call":
                name = str(params.get("name") or "")
                args = params.get("arguments") or {}
                if not isinstance(args, dict):
                    raise ValueError("arguments must be a JSON object")
                out = call_tool_fn(name, args)
                text = out if isinstance(out, str) else json.dumps(out, ensure_ascii=False, indent=2)
                _send_json(
                    {
                        "jsonrpc": "2.0",
                        "id": msg_id,
                        "result": {
                            "content": [{"type": "text", "text": text}],
                            "isError": False,
                        },
                    }
                )
            else:
                _send_json(
                    {
                        "jsonrpc": "2.0",
                        "id": msg_id,
                        "error": {"code": -32601, "message": f"Method not found: {method}"},
                    }
                )
        except Exception as exc:
            _send_json(
                {
                    "jsonrpc": "2.0",
                    "id": msg_id,
                    "result": {
                        "content": [{"type": "text", "text": f"Error: {exc}"}],
                        "isError": True,
                    },
                }
            )
