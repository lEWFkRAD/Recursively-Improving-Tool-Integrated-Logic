#!/usr/bin/env python3
"""Zero-dependency MCP stdio bridge connecting Modesty to Jeff's Kindle Scribe Pages app (:8792)."""
from __future__ import annotations

import ipaddress
import json
import os
import socket
import sys
import tempfile
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any
from urllib.parse import urlparse

HOME = Path.home()
PORT = int(os.environ.get("DIARY_PORT") or "8792")
BASE_URL = f"http://127.0.0.1:{PORT}"
DATA_DIR = Path(os.environ.get("DIARY_DATA_DIR") or str(HOME / ".hermes" / "notebook" / "data"))
ENV_FILE = Path(os.environ.get("DIARY_ENV_FILE") or str(HOME / ".hermes" / "notebook-bridge-onyx.env"))
SOURCE_FILE = DATA_DIR / "live-page-source.html"
TOKEN_FILE = DATA_DIR / "live-page-write.token"
MAX_HTTP_BYTES = 4 * 1024 * 1024
_ALLOWED_ART_EXTS = frozenset({".png", ".jpg", ".jpeg", ".webp", ".gif"})
_DENIED_HOME_SUBDIRS = (".ssh", ".gnupg", ".aws", ".kube", ".netrc")
_CGNAT_NET = ipaddress.ip_network("100.64.0.0/10")
_NAT64_NET = ipaddress.ip_network("64:ff9b::/96")


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args: Any, **kwargs: Any) -> None:
        return None


def _validate_public_http_url(raw: str) -> str:
    cleaned = (raw or "").strip()
    parsed = urlparse(cleaned)
    if parsed.scheme.lower() not in {"http", "https"}:
        raise ValueError(f"Only http(s) URLs are allowed (got scheme {parsed.scheme!r})")
    host = (parsed.hostname or "").strip().lower().rstrip(".")
    if not host:
        raise ValueError("URL is missing a hostname")
    if host in {
        "localhost",
        "metadata.google.internal",
        "metadata.goog",
        "instance-data",
        "host.docker.internal",
        "ip6-localhost",
    } or host.endswith((".localhost", ".internal", ".local", ".cluster.local")):
        raise ValueError(f"Blocked internal/loopback hostname: {host}")

    def _check_ip(ip_obj: ipaddress.IPv4Address | ipaddress.IPv6Address) -> None:
        if isinstance(ip_obj, ipaddress.IPv6Address) and ip_obj.ipv4_mapped is not None:
            ip_obj = ip_obj.ipv4_mapped
        if (
            ip_obj.is_loopback
            or ip_obj.is_private
            or ip_obj.is_link_local
            or ip_obj.is_unspecified
            or ip_obj.is_multicast
            or ip_obj.is_reserved
            or (isinstance(ip_obj, ipaddress.IPv4Address) and ip_obj in _CGNAT_NET)
            or (isinstance(ip_obj, ipaddress.IPv6Address) and ip_obj in _NAT64_NET)
        ):
            raise ValueError(f"SSRF refused: address {ip_obj} is blocked")

    try:
        ip_lit = ipaddress.ip_address(host)
    except ValueError:
        ip_lit = None
    if ip_lit is not None:
        _check_ip(ip_lit)
        return cleaned

    port = parsed.port or (443 if parsed.scheme.lower() == "https" else 80)
    try:
        infos = socket.getaddrinfo(host, port, type=socket.SOCK_STREAM)
    except socket.gaierror as exc:
        raise ValueError(f"DNS resolution failed for {host!r}: {exc}") from exc
    if not infos:
        raise ValueError(f"DNS returned no addresses for {host!r}")
    for _fam, _ty, _pr, _cn, sockaddr in infos:
        _check_ip(ipaddress.ip_address(sockaddr[0].split("%", 1)[0]))
    return cleaned


def _validate_art_file_path(raw: str) -> str:
    if not raw or "\x00" in raw:
        raise ValueError("file_path is required")
    real = os.path.realpath(os.path.expanduser(raw))
    home_real = os.path.realpath(str(HOME))
    tmp_real = os.path.realpath(tempfile.gettempdir())
    if not (
        real.startswith(home_real + os.sep) or real.startswith(tmp_real + os.sep)
    ):
        raise ValueError("file_path must reside inside home or temp directory")
    for sub in _DENIED_HOME_SUBDIRS:
        denied = os.path.join(home_real, sub)
        if real == denied or real.startswith(denied + os.sep):
            raise ValueError(f"file_path cannot reference protected directory {sub!r}")
    p = Path(real)
    if not p.is_file():
        raise FileNotFoundError(f"Image file not found: {p}")
    if p.suffix.lower() not in _ALLOWED_ART_EXTS:
        raise ValueError(f"Unsupported image extension {p.suffix!r} (allowed: {sorted(_ALLOWED_ART_EXTS)})")
    return real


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
    if method == "PUT" or path == "/api/live-page/url":
        write_token = _read_write_token()
        if write_token:
            headers["x-diary-live-write"] = write_token
    payload = None
    if body is not None:
        payload = json.dumps(body).encode("utf-8")
        headers["content-type"] = "application/json; charset=utf-8"

    req = urllib.request.Request(BASE_URL + path, data=payload, headers=headers, method=method)
    try:
        with urllib.request.build_opener(_NoRedirect).open(req, timeout=20) as resp:
            raw = resp.read(MAX_HTTP_BYTES).decode("utf-8", errors="replace")
            return json.loads(raw) if raw.strip() else {"ok": True}
    except urllib.error.HTTPError as err:
        detail = err.read(65536).decode("utf-8", errors="replace")
        try:
            msg = json.loads(detail).get("error", detail)
        except Exception:
            msg = detail
        raise RuntimeError(f"Kindle Pages HTTP {err.code}: {msg}") from err


def _publish_live_html(
    html: str,
    *,
    source: str | None = None,
    session_id: str | None = None,
    session_title: str | None = None,
    preserve_origin: bool = False,
) -> dict[str, Any]:
    if not isinstance(html, str) or not html.strip():
        raise ValueError("html must be a non-empty string")
    DATA_DIR.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(
        mode="w",
        encoding="utf-8",
        prefix=".live-page-source.",
        suffix=".html.tmp",
        dir=str(DATA_DIR),
        delete=False,
    ) as tf:
        tf.write(html)
        tf.flush()
        os.fsync(tf.fileno())
        tmp = Path(tf.name)
    body: dict[str, Any] = {"html": html}
    src = (source or "").strip()
    sid = (session_id or "").strip()
    stitle = (session_title or "").strip()
    if src or sid:
        origin: dict[str, str] = {}
        if src:
            origin["source"] = src
        if sid:
            origin["sessionId"] = sid
        if stitle:
            origin["sessionTitle"] = stitle
        body["origin"] = origin
    elif preserve_origin:
        body["preserveOrigin"] = True
    try:
        result = _request("/api/live-page", method="PUT", body=body)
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
        "origin": page.get("origin"),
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
                "source": {"type": "string", "description": "Optional originating agent/host id (e.g. 'modesty', 'hermes')"},
                "session_id": {"type": "string", "description": "Optional originating chat session id for send-back routing"},
                "session_title": {"type": "string", "description": "Optional human-readable originating chat title"},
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
                "source": {"type": "string", "description": "Optional originating agent/host id (defaults to preserving existing origin)"},
                "session_id": {"type": "string", "description": "Optional originating chat session id (defaults to preserving existing origin)"},
                "session_title": {"type": "string", "description": "Optional human-readable originating chat title"},
            },
            "required": ["find", "replace"],
        },
    },
    {
        "name": "kindle_webpage_publish",
        "description": "Capture a live web page URL (http/https) and publish it to Jeff's Kindle Scribe Live Page so he can read, annotate with the stylus, and send markups back to this session. Supports 'snapshot' (full rendered page screenshot, default) or 'reader' (clean article typography).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "url": {"type": "string", "description": "Web page URL (http:// or https://)"},
                "title": {"type": "string", "description": "Optional custom title"},
                "mode": {"type": "string", "description": "'snapshot' (default full rendered web page) or 'reader' (clean text article)"},
                "source": {"type": "string", "description": "Optional originating agent/host id (e.g. 'modesty')"},
                "session_id": {"type": "string", "description": "Optional originating chat session id for send-back routing"},
                "session_title": {"type": "string", "description": "Optional human-readable originating chat title"},
            },
            "required": ["url"],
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
        return _publish_live_html(
            str(args.get("html", "")),
            source=str(args.get("source") or ""),
            session_id=str(args.get("session_id") or args.get("sessionId") or ""),
            session_title=str(args.get("session_title") or args.get("sessionTitle") or ""),
        )
    if name == "kindle_page_patch":
        if not SOURCE_FILE.exists():
            raise FileNotFoundError("No editable live-page-source.html exists yet; use kindle_page_publish first.")
        find = str(args.get("find", ""))
        replace = str(args.get("replace", ""))
        count = max(1, int(args.get("count", 1) if args.get("count") is not None else 1))
        if not find:
            raise ValueError("find must be non-empty")
        html = SOURCE_FILE.read_text(encoding="utf-8")
        occ = html.count(find)
        if occ < count:
            raise ValueError(f"find text occurs {occ} times, fewer than requested count {count}")
        if count == 1 and occ != 1:
            raise ValueError(f"find text occurs {occ} times; provide a more specific snippet")
        return _publish_live_html(
            html.replace(find, replace, count),
            source=str(args.get("source") or ""),
            session_id=str(args.get("session_id") or args.get("sessionId") or ""),
            session_title=str(args.get("session_title") or args.get("sessionTitle") or ""),
            preserve_origin=True,
        )
    if name == "kindle_webpage_publish":
        url = _validate_public_http_url(str(args.get("url", "")).strip())
        body: dict[str, Any] = {
            "url": url,
            "title": str(args.get("title") or ""),
            "mode": str(args.get("mode") or "snapshot"),
        }
        src = str(args.get("source") or "").strip()
        sid = str(args.get("session_id") or args.get("sessionId") or "").strip()
        stitle = str(args.get("session_title") or args.get("sessionTitle") or "").strip()
        if src or sid:
            origin: dict[str, str] = {}
            if src:
                origin["source"] = src
            if sid:
                origin["sessionId"] = sid
            if stitle:
                origin["sessionTitle"] = stitle
            body["origin"] = origin
        result = _request("/api/live-page/url", method="POST", body=body)
        page = result.get("page", {})
        return {
            "ok": True,
            "title": page.get("title"),
            "revision": page.get("revision"),
            "url": page.get("sourceUrl") or url,
            "mode": result.get("mode"),
            "origin": page.get("origin"),
            "message": "Published web page to Jeff's Kindle Scribe Live Page.",
        }
    if name == "kindle_builder_list":
        return _request("/api/builder/pages")
    if name == "kindle_art_publish":
        file_path = _validate_art_file_path(str(args.get("file_path", "")).strip())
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
