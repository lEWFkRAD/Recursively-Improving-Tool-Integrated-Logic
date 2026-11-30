#!/usr/bin/env python3
"""Zero-dependency MCP stdio bridge connecting Modesty to Jeff's Kindle Scribe Pages app (:8792)."""
from __future__ import annotations

import json
import os
import sys
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

PORT = int(os.environ.get("DIARY_PORT") or "8792")
BASE_URL = f"http://127.0.0.1:{PORT}"
DATA_DIR = Path(os.environ.get("DIARY_DATA_DIR") or "/home/jeffrey-watts/.hermes/notebook/data")
ENV_FILE = Path(os.environ.get("DIARY_ENV_FILE") or "/home/jeffrey-watts/.hermes/notebook-bridge-onyx.env")
SOURCE_FILE = DATA_DIR / "live-page-source.html"
TOKEN_FILE = DATA_DIR / "live-page-write.token"


def _read_remote_key() -> str:
    env_val = os.environ.get("DIARY_REMOTE_KEY", "").strip()
    if env_val:
        return env_val
    if ENV_FILE.exists():
        for raw_line in ENV_FILE.read_text(encoding="utf-8", errors="ignore").splitlines():
            line = raw_line.strip()
            if not line or line.startswith("#") or "=" not in line:
                continue
            k, v = line.split("=", 1)
            if k.strip() == "DIARY_REMOTE_KEY":
                return v.strip().strip("'\"")
    return ""


def _read_write_token() -> str:
    env_val = os.environ.get("DIARY_LIVE_WRITE_TOKEN", "").strip()
    if env_val:
        return env_val
    if TOKEN_FILE.exists():
        return TOKEN_FILE.read_text(encoding="utf-8", errors="ignore").strip()
    return ""


def _request(path: str, *, method: str = "GET", body: dict[str, Any] | None = None) -> dict[str, Any]:
    headers: dict[str, str] = {"accept": "application/json"}
    remote_key = _read_remote_key()
    if remote_key:
        headers["x-diary-remote-key"] = remote_key
    if method == "PUT":
        write_token = _read_write_token()
        if write_token:
            headers["x-diary-live-write"] = write_token
    payload = None
    if body is not None:
        payload = json.dumps(body).encode("utf-8")
        headers["content-type"] = "application/json; charset=utf-8"

    req = urllib.request.Request(BASE_URL + path, data=payload, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=20) as resp:
            raw = resp.read().decode("utf-8", errors="replace")
            return json.loads(raw) if raw.strip() else {"ok": True}
    except urllib.error.HTTPError as err:
        detail = err.read().decode("utf-8", errors="replace")
        try:
            msg = json.loads(detail).get("error", detail)
        except Exception:
            msg = detail
        raise RuntimeError(f"Kindle Pages HTTP {err.code}: {msg}") from err


def _publish_live_html(html: str) -> dict[str, Any]:
    if not isinstance(html, str) or not html.strip():
        raise ValueError("html must be a non-empty string")
    DATA_DIR.mkdir(parents=True, exist_ok=True)
    tmp = SOURCE_FILE.with_suffix(".html.tmp")
    tmp.write_text(html, encoding="utf-8")
    try:
        result = _request("/api/live-page", method="PUT", body={"html": html})
        os.replace(tmp, SOURCE_FILE)
    finally:
        if tmp.exists():
            tmp.unlink(missing_ok=True)
    page = result.get("page", {})
    return {
        "ok": True,
        "title": page.get("title"),
        "revision": page.get("revision"),
        "updated_at": page.get("updatedAt"),
        "message": "Published to Jeff's Kindle Scribe Live Page.",
    }


TOOLS = [
    {
        "name": "kindle_page_status",
        "description": "Get the current Kindle Scribe Live Page title, revision, and update timestamp.",
        "inputSchema": {"type": "object", "properties": {}},
    },
    {
        "name": "kindle_page_read",
        "description": "Read the current Kindle Scribe Live Page metadata and editable HTML source before patching or evolving it.",
        "inputSchema": {"type": "object", "properties": {}},
    },
    {
        "name": "kindle_page_publish",
        "description": "Publish a complete self-contained monochrome e-ink HTML/CSS document to Jeff's Kindle Scribe Live Page. Scripts, forms, iframes, and external URLs are stripped by the bridge; use crisp inline SVG + CSS.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "html": {"type": "string", "description": "Complete self-contained HTML document"},
            },
            "required": ["html"],
        },
    },
    {
        "name": "kindle_page_patch",
        "description": "Surgically patch the current Kindle Scribe Live Page HTML by replacing exact text and republishing.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "find": {"type": "string", "description": "Exact existing HTML snippet to find"},
                "replace": {"type": "string", "description": "Replacement HTML snippet"},
                "count": {"type": "integer", "description": "Number of occurrences to replace (default 1)"},
            },
            "required": ["find", "replace"],
        },
    },
    {
        "name": "kindle_builder_list",
        "description": "List saved pages in Jeff's Kindle Scribe Builder Pages library.",
        "inputSchema": {"type": "object", "properties": {}},
    },
    {
        "name": "kindle_art_publish",
        "description": "Publish a local image file to Jeff's Kindle Scribe Art Studio canvas.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "file_path": {"type": "string", "description": "Absolute path to local image file"},
                "title": {"type": "string", "description": "Optional artwork title"},
                "prompt": {"type": "string", "description": "Optional generation prompt"},
            },
            "required": ["file_path"],
        },
    },
]


def _call_tool(name: str, args: dict[str, Any]) -> Any:
    if name == "kindle_page_status":
        return _request("/api/live-page").get("page", {})
    if name == "kindle_page_read":
        meta = _request("/api/live-page")
        html = SOURCE_FILE.read_text(encoding="utf-8") if SOURCE_FILE.exists() else ""
        return {"page": meta.get("page", {}), "html": html}
    if name == "kindle_page_publish":
        return _publish_live_html(str(args.get("html", "")))
    if name == "kindle_page_patch":
        if not SOURCE_FILE.exists():
            raise FileNotFoundError("No editable live-page-source.html exists yet; use kindle_page_publish first.")
        find = str(args.get("find", ""))
        replace = str(args.get("replace", ""))
        count = int(args.get("count", 1))
        if not find:
            raise ValueError("find must be non-empty")
        html = SOURCE_FILE.read_text(encoding="utf-8")
        occ = html.count(find)
        if occ < count:
            raise ValueError(f"find text occurs {occ} times, fewer than requested count {count}")
        if count == 1 and occ != 1:
            raise ValueError(f"find text occurs {occ} times; provide a more specific snippet")
        return _publish_live_html(html.replace(find, replace, count))
    if name == "kindle_builder_list":
        return _request("/api/builder/pages")
    if name == "kindle_art_publish":
        file_path = str(args.get("file_path", "")).strip()
        if not file_path:
            raise ValueError("file_path is required")
        result = _request(
            "/api/art/current",
            method="PUT",
            body={
                "filePath": file_path,
                "title": str(args.get("title", "")),
                "prompt": str(args.get("prompt", "")),
            },
        )
        return {"ok": True, "artwork": result.get("artwork", {})}
    raise ValueError(f"Unknown tool: {name}")


def _send(obj: dict[str, Any]) -> None:
    sys.stdout.write(json.dumps(obj) + "\n")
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
                _send({
                    "jsonrpc": "2.0",
                    "id": msg_id,
                    "result": {
                        "protocolVersion": "2024-11-05",
                        "capabilities": {"tools": {}},
                        "serverInfo": {"name": "kindle-pages", "version": "1.0.0"},
                    },
                })
            elif method == "tools/list":
                _send({"jsonrpc": "2.0", "id": msg_id, "result": {"tools": TOOLS}})
            elif method == "tools/call":
                tool_name = str(params.get("name", ""))
                tool_args = params.get("arguments") or {}
                out = _call_tool(tool_name, tool_args)
                _send({
                    "jsonrpc": "2.0",
                    "id": msg_id,
                    "result": {
                        "content": [{"type": "text", "text": json.dumps(out, indent=2)}],
                    },
                })
            else:
                _send({
                    "jsonrpc": "2.0",
                    "id": msg_id,
                    "error": {"code": -32601, "message": f"Method not found: {method}"},
                })
        except Exception as exc:
            _send({
                "jsonrpc": "2.0",
                "id": msg_id,
                "error": {"code": -32000, "message": str(exc)},
            })


if __name__ == "__main__":
    main()
