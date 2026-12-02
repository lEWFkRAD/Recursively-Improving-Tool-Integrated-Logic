#!/usr/bin/env python3
"""Zero-download headless Electron Browser MCP server for Modesty.

Exposes stdio JSON-RPC 2.0 MCP tools:
  - browser_open(url, wait_ms=1200, allow_localhost=false)
  - browser_extract(url, selector="body", wait_ms=1200, allow_localhost=false)
  - browser_click(url, selector, wait_ms=1200, allow_localhost=false)
  - browser_type(url, selector, text, submit=false, wait_ms=1200, allow_localhost=false)
  - browser_screenshot(url, width=1280, height=800, wait_ms=1200, allow_localhost=false)

Enforces strict SSRF protection before launching Electron and inside the driver.
"""
from __future__ import annotations

import ipaddress
import json
import os
import shutil
import signal
import socket
import subprocess
import sys
import time
from pathlib import Path
from typing import Any
from urllib.parse import urlparse

SCRIPTS_DIR = Path(__file__).resolve().parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

import html2text  # noqa: E402
import web_extract  # noqa: E402

ELECTRON_BIN = Path(
    os.environ.get(
        "MODESTY_ELECTRON_BIN",
        str(Path.home() / "modesty" / "desktop" / "node_modules" / ".bin" / "electron"),
    )
)
BROWSER_DRIVER = SCRIPTS_DIR / "browser_driver.js"
SCRATCH_DIR = Path(
    os.environ.get("MODESTY_SCRATCH_DIR", str(Path.home() / ".modesty" / "scratch"))
)
RESULT_PREFIX = "__MODESTY_BROWSER_RESULT__:"

_CGNAT_NET = ipaddress.ip_network("100.64.0.0/10")
_NAT64_NET = ipaddress.ip_network("64:ff9b::/96")
_CLOUD_METADATA_HOSTS = {
    "metadata.google.internal",
    "metadata.goog",
    "instance-data",
    "169.254.169.254",
    "fd00:ec2::254",
}

TOOLS: list[dict[str, Any]] = [
    {
        "name": "browser_open",
        "description": (
            "Open a URL in a sandboxed headless Electron BrowserWindow, wait for JS rendering, "
            "and return clean Markdown text plus top 15 links. Blocks private/link-local/metadata "
            "IPs and loopback unless allow_localhost=true."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "url": {"type": "string", "description": "http(s) URL to open."},
                "wait_ms": {
                    "type": "integer",
                    "description": "Milliseconds to wait after load for client-side JS (default 1200).",
                    "default": 1200,
                },
                "allow_localhost": {
                    "type": "boolean",
                    "description": "Explicitly allow 127.0.0.1/::1/localhost for local dev servers (default false).",
                    "default": False,
                },
            },
            "required": ["url"],
            "additionalProperties": False,
        },
    },
    {
        "name": "browser_extract",
        "description": (
            "Render a URL in headless Electron and extract rendered DOM text and Markdown "
            "for a CSS selector (default 'body')."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "url": {"type": "string", "description": "http(s) URL to open."},
                "selector": {
                    "type": "string",
                    "description": "CSS selector to extract (default 'body').",
                    "default": "body",
                },
                "wait_ms": {"type": "integer", "default": 1200},
                "allow_localhost": {"type": "boolean", "default": False},
            },
            "required": ["url"],
            "additionalProperties": False,
        },
    },
    {
        "name": "browser_click",
        "description": (
            "Open a URL in headless Electron, click the element matching a CSS selector, "
            "wait for updates/navigation, and return the updated title, URL, and Markdown text."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "url": {"type": "string", "description": "http(s) URL to open."},
                "selector": {"type": "string", "description": "CSS selector to click."},
                "wait_ms": {"type": "integer", "default": 1200},
                "allow_localhost": {"type": "boolean", "default": False},
            },
            "required": ["url", "selector"],
            "additionalProperties": False,
        },
    },
    {
        "name": "browser_type",
        "description": (
            "Open a URL in headless Electron, fill an input/textarea matching a CSS selector, "
            "optionally submit the form, and return the updated page title, URL, and Markdown text."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "url": {"type": "string", "description": "http(s) URL to open."},
                "selector": {"type": "string", "description": "CSS selector of input/textarea."},
                "text": {"type": "string", "description": "Text value to type into the field."},
                "submit": {
                    "type": "boolean",
                    "description": "Whether to submit the enclosing form or send Enter (default false).",
                    "default": False,
                },
                "wait_ms": {"type": "integer", "default": 1200},
                "allow_localhost": {"type": "boolean", "default": False},
            },
            "required": ["url", "selector", "text"],
            "additionalProperties": False,
        },
    },
    {
        "name": "browser_screenshot",
        "description": (
            "Render a URL in headless Electron at the specified viewport dimensions and save a "
            "PNG screenshot to ~/.modesty/scratch/browser_<ts>.png."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "url": {"type": "string", "description": "http(s) URL to capture."},
                "width": {"type": "integer", "default": 1280},
                "height": {"type": "integer", "default": 800},
                "wait_ms": {"type": "integer", "default": 1200},
                "allow_localhost": {"type": "boolean", "default": False},
            },
            "required": ["url"],
            "additionalProperties": False,
        },
    },
]


def _check_ip_allowed(
    ip_obj: ipaddress.IPv4Address | ipaddress.IPv6Address,
    *,
    allow_localhost: bool,
) -> None:
    if isinstance(ip_obj, ipaddress.IPv6Address) and ip_obj.ipv4_mapped is not None:
        ip_obj = ip_obj.ipv4_mapped

    if isinstance(ip_obj, ipaddress.IPv6Address) and ip_obj in _NAT64_NET:
        raise ValueError(f"SSRF refused: NAT64 IPv6 address {ip_obj} is blocked.")

    if ip_obj.is_loopback:
        if allow_localhost:
            return
        raise ValueError(
            f"SSRF refused: loopback address {ip_obj} is blocked (pass allow_localhost=true to permit)."
        )

    if ip_obj.is_link_local:
        raise ValueError(f"SSRF refused: link-local/metadata address {ip_obj} is blocked.")

    if ip_obj.is_unspecified:
        raise ValueError(f"SSRF refused: unspecified address {ip_obj} is blocked.")

    if ip_obj.is_multicast or ip_obj.is_reserved:
        raise ValueError(f"SSRF refused: reserved/multicast address {ip_obj} is blocked.")

    if isinstance(ip_obj, ipaddress.IPv4Address) and ip_obj in _CGNAT_NET:
        raise ValueError(f"SSRF refused: CGNAT address {ip_obj} is blocked.")

    if ip_obj.is_private:
        raise ValueError(f"SSRF refused: private network address {ip_obj} is blocked.")


def validate_url(url: str, *, allow_localhost: bool = False) -> str:
    """Strictly validate a URL against SSRF rules. Raises ValueError if refused."""
    if not isinstance(url, str) or not url.strip():
        raise ValueError("URL must be a non-empty string.")
    cleaned = url.strip()
    parsed = urlparse(cleaned)

    if parsed.scheme.lower() not in {"http", "https"}:
        raise ValueError(f"SSRF refused: scheme '{parsed.scheme}' is not allowed (only http/https).")

    hostname = (parsed.hostname or "").strip().lower()
    if not hostname:
        raise ValueError("SSRF refused: URL is missing a hostname.")

    if hostname in _CLOUD_METADATA_HOSTS:
        raise ValueError(f"SSRF refused: cloud metadata hostname '{hostname}' is blocked.")

    if hostname == "localhost" or hostname.endswith(".localhost"):
        if not allow_localhost:
            raise ValueError(
                f"SSRF refused: localhost hostname '{hostname}' is blocked "
                "(pass allow_localhost=true to permit)."
            )
        return cleaned

    # Direct IP literal check (handles IPv4 and IPv6 without DNS)
    try:
        ip_literal = ipaddress.ip_address(hostname)
    except ValueError:
        ip_literal = None

    if ip_literal is not None:
        _check_ip_allowed(ip_literal, allow_localhost=allow_localhost)
        return cleaned

    # DNS resolution check: every resolved address must pass
    port = parsed.port or (443 if parsed.scheme.lower() == "https" else 80)
    try:
        infos = socket.getaddrinfo(hostname, port, type=socket.SOCK_STREAM)
    except socket.gaierror as exc:
        raise ValueError(f"DNS resolution failed for '{hostname}': {exc}") from exc

    if not infos:
        raise ValueError(f"DNS resolution returned no addresses for '{hostname}'.")

    for _family, _type, _proto, _canon, sockaddr in infos:
        ip_str = sockaddr[0]
        ip_obj = ipaddress.ip_address(ip_str)
        _check_ip_allowed(ip_obj, allow_localhost=allow_localhost)

    return cleaned


def _html_fragment_to_markdown(html_str: str, base_url: str, max_chars: int = 16000) -> str:
    if not html_str:
        return ""
    conv = html2text.HTML2Text()
    conv.body_width = 0
    conv.ignore_images = True
    conv.ignore_links = False
    conv.ignore_tables = False
    conv.protect_links = False
    conv.unicode_snob = True
    md = conv.handle(html_str).strip()
    if len(md) > max_chars:
        md = md[:max_chars].rstrip()
    return md


def _terminate_process_group(proc: subprocess.Popen[str]) -> None:
    if proc.poll() is not None:
        return
    try:
        pgid = os.getpgid(proc.pid)
    except ProcessLookupError:
        return
    try:
        os.killpg(pgid, signal.SIGTERM)
    except ProcessLookupError:
        return
    try:
        proc.wait(timeout=2.0)
        return
    except subprocess.TimeoutExpired:
        pass
    try:
        os.killpg(pgid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    try:
        proc.wait(timeout=3.0)
    except subprocess.TimeoutExpired:
        pass


def _run_electron(spec: dict[str, Any], timeout_s: int = 35) -> dict[str, Any]:
    if not ELECTRON_BIN.exists():
        raise RuntimeError(f"Electron binary not found at {ELECTRON_BIN}")
    if not BROWSER_DRIVER.exists():
        raise RuntimeError(f"Browser driver script not found at {BROWSER_DRIVER}")

    env = os.environ.copy()
    env.pop("MODESTY_BROWSER_CMD_JSON", None)
    env["ELECTRON_ENABLE_LOGGING"] = "0"

    electron_cmd = [
        str(ELECTRON_BIN),
        "--no-sandbox",
        "--disable-gpu",
        str(BROWSER_DRIVER),
    ]
    xvfb = shutil.which("xvfb-run")
    if xvfb:
        cmd = [xvfb, "-a", "--server-args=-screen 0 1920x1080x24", *electron_cmd]
    else:
        cmd = electron_cmd

    task_json = json.dumps(spec, ensure_ascii=False) + "\n"
    proc = subprocess.Popen(
        cmd,
        env=env,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        start_new_session=True,
    )
    try:
        stdout, stderr = proc.communicate(input=task_json, timeout=timeout_s)
    except subprocess.TimeoutExpired as exc:
        _terminate_process_group(proc)
        try:
            proc.communicate(timeout=1.0)
        except Exception:
            pass
        raise RuntimeError(f"Headless browser timed out after {timeout_s}s") from exc
    finally:
        _terminate_process_group(proc)

    result_payload: dict[str, Any] | None = None
    for line in (stdout or "").splitlines():
        if line.startswith(RESULT_PREFIX):
            raw_json = line[len(RESULT_PREFIX) :].strip()
            result_payload = json.loads(raw_json)
            break

    if result_payload is None:
        stderr_tail = (stderr or "").strip()[-600:]
        raise RuntimeError(
            f"Headless browser exited (code {proc.returncode}) without result payload. "
            f"stderr={stderr_tail}"
        )

    if not result_payload.get("ok"):
        raise RuntimeError(str(result_payload.get("error") or "Unknown browser driver error"))

    return result_payload


def _render_markdown(payload: dict[str, Any], *, full_page: bool = True) -> str:
    html_str = str(payload.get("html") or "")
    url = str(payload.get("url") or "")
    if html_str:
        if full_page:
            extracted = web_extract.extract_bytes(
                html_str.encode("utf-8", errors="replace"),
                content_type="text/html; charset=utf-8",
                url=url,
                max_chars=16000,
            )
            md = str(extracted.get("content_markdown") or "").strip()
            if md:
                return md
        else:
            md = _html_fragment_to_markdown(html_str, url, max_chars=16000)
            if md:
                return md
    return str(payload.get("text") or "")[:16000]


def _call_tool(name: str, args: dict[str, Any]) -> dict[str, Any]:
    url = str(args.get("url") or "")
    allow_localhost = bool(args.get("allow_localhost", False))
    wait_ms = int(args.get("wait_ms", 1200))

    validated_url = validate_url(url, allow_localhost=allow_localhost)

    if name == "browser_open":
        res = _run_electron(
            {
                "action": "open",
                "url": validated_url,
                "wait_ms": wait_ms,
                "allow_localhost": allow_localhost,
            }
        )
        return {
            "title": res.get("title", ""),
            "url": res.get("url", validated_url),
            "text_markdown": _render_markdown(res, full_page=True),
            "links_top_15": res.get("links_top_15", [])[:15],
        }

    if name == "browser_extract":
        selector = str(args.get("selector") or "body")
        res = _run_electron(
            {
                "action": "extract",
                "url": validated_url,
                "selector": selector,
                "wait_ms": wait_ms,
                "allow_localhost": allow_localhost,
            }
        )
        return {
            "title": res.get("title", ""),
            "url": res.get("url", validated_url),
            "selector": selector,
            "text_markdown": _render_markdown(res, full_page=(selector.strip() == "body")),
            "text": str(res.get("text") or "")[:16000],
        }

    if name == "browser_click":
        selector = str(args.get("selector") or "")
        if not selector.strip():
            raise ValueError("selector must be a non-empty CSS selector.")
        res = _run_electron(
            {
                "action": "click",
                "url": validated_url,
                "selector": selector,
                "wait_ms": wait_ms,
                "allow_localhost": allow_localhost,
            }
        )
        return {
            "title": res.get("title", ""),
            "url": res.get("url", validated_url),
            "clicked": selector,
            "text_markdown": _render_markdown(res, full_page=True),
        }

    if name == "browser_type":
        selector = str(args.get("selector") or "")
        if not selector.strip():
            raise ValueError("selector must be a non-empty CSS selector.")
        text = str(args.get("text", ""))
        submit = bool(args.get("submit", False))
        res = _run_electron(
            {
                "action": "type",
                "url": validated_url,
                "selector": selector,
                "text": text,
                "submit": submit,
                "wait_ms": wait_ms,
                "allow_localhost": allow_localhost,
            }
        )
        return {
            "title": res.get("title", ""),
            "url": res.get("url", validated_url),
            "typed_selector": selector,
            "submitted": submit,
            "text_markdown": _render_markdown(res, full_page=True),
        }

    if name == "browser_screenshot":
        width = int(args.get("width", 1280))
        height = int(args.get("height", 800))
        SCRATCH_DIR.mkdir(parents=True, exist_ok=True)
        ts = time.strftime("%Y%m%d_%H%M%S") + f"_{int((time.time() % 1) * 1_000_000):06d}"
        out_path = SCRATCH_DIR / f"browser_{ts}.png"
        res = _run_electron(
            {
                "action": "screenshot",
                "url": validated_url,
                "width": width,
                "height": height,
                "wait_ms": wait_ms,
                "allow_localhost": allow_localhost,
                "output_path": str(out_path),
            }
        )
        return {
            "path": res.get("path", str(out_path)),
            "title": res.get("title", ""),
            "url": res.get("url", validated_url),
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
                            "serverInfo": {"name": "modesty-browser", "version": "1.0.0"},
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
                                {
                                    "type": "text",
                                    "text": json.dumps(out, indent=2, ensure_ascii=False),
                                }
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
