#!/usr/bin/env python3
"""Persistent Multi-Tab Chromium 134 + Native CDP Browser MCP Server for Modesty.

Runs a long-lived Chromium 134 daemon (via Modesty's bundled Electron binary — zero
extra downloads!) with persistent cookies/storage, multi-tab state, interactive
@e1..@e120 DOM refs, trusted CDP mouse/keyboard input, full-page & annotated
screenshots, console/network diagnostics, and strict dual-layer SSRF protection.

Exposes stdio JSON-RPC 2.0 MCP tools:
  - browser_open        : Navigate active or new tab, return Markdown + interactive @eN refs
  - browser_snapshot    : Inspect live tab state, scroll position, @eN refs & Markdown (no reload)
  - browser_click       : Trusted CDP click on @eN ref or CSS selector (optional url)
  - browser_type        : Trusted CDP typing into @eN ref or CSS selector, optional submit
  - browser_press       : Send keyboard keys / shortcuts (Enter, Tab, Escape, PageDown, etc.)
  - browser_select      : Choose dropdown option by value or visible label
  - browser_scroll      : Scroll page or container (up/down/top/bottom) and refresh @eN refs
  - browser_wait        : Wait dynamically for a selector or text to appear
  - browser_navigate    : History back, forward, or reload
  - browser_tabs        : List, open, switch, or close tabs
  - browser_screenshot  : Capture PNG (viewport, full-page, or @eN annotated overlay)
  - browser_extract     : Extract clean Markdown + raw text for a selector or @eN ref
  - browser_eval        : Evaluate JS in the active tab via CDP Runtime.evaluate
  - browser_cookies     : List cookie metadata (values redacted) or clear cookies/storage
  - browser_console     : Inspect browser console logs & failed network requests
"""
from __future__ import annotations

import atexit
from collections import deque
import ipaddress
import json
import os
import select
import shutil
import signal
import socket
import stat
import subprocess
import sys
import threading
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
PROFILE_DIR = Path(
    os.environ.get("MODESTY_BROWSER_PROFILE_DIR", str(Path.home() / ".modesty" / "browser-profile"))
)
DAEMON_PREFIX = "__MODESTY_BROWSER_RESP__:"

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
            "Navigate the persistent Chromium browser (active tab or a new tab) to an http(s) URL, "
            "preserve cookies/sessions, wait for JS rendering, and return clean Markdown, scroll info, "
            "open tabs, and numbered interactive element refs (@e1, @e2, ...) for clicking/typing. "
            "Blocks private/link-local/metadata IPs and loopback unless allow_localhost=true."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "url": {"type": "string", "description": "http(s) URL to open."},
                "tab_id": {"type": "string", "description": "Optional existing tab ID (e.g. 't1')."},
                "new_tab": {"type": "boolean", "description": "Open in a fresh tab (default false).", "default": False},
                "wait_ms": {"type": "integer", "description": "Milliseconds to wait after load (default 1000).", "default": 1000},
                "allow_localhost": {"type": "boolean", "description": "Allow localhost/127.0.0.1 for local dev servers.", "default": False},
            },
            "required": ["url"],
            "additionalProperties": False,
        },
    },
    {
        "name": "browser_snapshot",
        "description": (
            "Inspect the CURRENT live browser tab without reloading: returns URL, title, scroll progress, "
            "open tabs, numbered interactive DOM refs (@e1..@eN), Markdown page content, and console/network error counts."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "tab_id": {"type": "string", "description": "Optional tab ID (defaults to active tab)."},
                "selector": {"type": "string", "description": "CSS selector or @eN ref to extract Markdown from (default 'body').", "default": "body"},
                "include_markdown": {"type": "boolean", "description": "Include rendered Markdown text (default true).", "default": True},
                "max_elements": {"type": "integer", "description": "Maximum interactive @eN elements to list (default 100).", "default": 100},
            },
            "additionalProperties": False,
        },
    },
    {
        "name": "browser_click",
        "description": (
            "Perform a real Chromium CDP trusted mouse click on an interactive @eN ref (from browser_open/browser_snapshot) "
            "or CSS selector on the active tab (or navigate to optional url first), then return updated state & @eN refs."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "selector": {"type": "string", "description": "Interactive ref (e.g. '@e5') or CSS selector to click."},
                "tab_id": {"type": "string", "description": "Optional tab ID (defaults to active tab)."},
                "url": {"type": "string", "description": "Optional http(s) URL to open before clicking."},
                "double_click": {"type": "boolean", "description": "Perform a double-click (default false).", "default": False},
                "wait_ms": {"type": "integer", "default": 800},
                "allow_localhost": {"type": "boolean", "default": False},
            },
            "required": ["selector"],
            "additionalProperties": False,
        },
    },
    {
        "name": "browser_type",
        "description": (
            "Focus an input/textarea/contenteditable by @eN ref or CSS selector on the active tab, "
            "optionally clear it, type text via real Chromium CDP Input.insertText, optionally press Enter to submit, "
            "and return updated page state & @eN refs. Confirm with the user before submitting logins, forms, or purchases."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "selector": {"type": "string", "description": "Interactive ref (e.g. '@e2') or CSS selector."},
                "text": {"type": "string", "description": "Text to type into the field."},
                "tab_id": {"type": "string", "description": "Optional tab ID (defaults to active tab)."},
                "url": {"type": "string", "description": "Optional http(s) URL to open before typing."},
                "clear": {"type": "boolean", "description": "Clear existing value before typing (default true).", "default": True},
                "submit": {"type": "boolean", "description": "Press Enter after typing (default false).", "default": False},
                "wait_ms": {"type": "integer", "default": 800},
                "allow_localhost": {"type": "boolean", "default": False},
            },
            "required": ["selector", "text"],
            "additionalProperties": False,
        },
    },
    {
        "name": "browser_press",
        "description": (
            "Send a keyboard key or shortcut (e.g. 'Enter', 'Tab', 'Escape', 'ArrowDown', 'PageDown', 'Backspace', 'Space') "
            "via real Chromium CDP to the active tab."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "key": {"type": "string", "description": "Key name (Enter, Tab, Escape, ArrowDown, PageDown, etc.)."},
                "modifiers": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "Optional modifier keys: ['ctrl', 'shift', 'alt', 'meta'].",
                },
                "tab_id": {"type": "string"},
                "wait_ms": {"type": "integer", "default": 400},
            },
            "required": ["key"],
            "additionalProperties": False,
        },
    },
    {
        "name": "browser_select",
        "description": "Select an option by value or visible label inside a <select> dropdown (@eN ref or CSS selector).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "selector": {"type": "string", "description": "Interactive ref (e.g. '@e7') or CSS selector of <select>."},
                "value": {"type": "string", "description": "Option value or visible label text."},
                "tab_id": {"type": "string"},
                "wait_ms": {"type": "integer", "default": 400},
            },
            "required": ["selector", "value"],
            "additionalProperties": False,
        },
    },
    {
        "name": "browser_scroll",
        "description": "Scroll the active tab or a scrollable element ('down', 'up', 'top', 'bottom') and refresh @eN refs.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "direction": {"type": "string", "enum": ["down", "up", "top", "bottom"], "default": "down"},
                "amount": {"type": "integer", "description": "Scroll delta in pixels (default 650).", "default": 650},
                "selector": {"type": "string", "description": "Optional @eN ref or CSS selector of a scrollable container."},
                "tab_id": {"type": "string"},
                "wait_ms": {"type": "integer", "default": 300},
            },
            "additionalProperties": False,
        },
    },
    {
        "name": "browser_wait",
        "description": "Wait dynamically on the active tab until a CSS selector / @eN ref or text snippet appears.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "selector": {"type": "string", "description": "CSS selector or @eN ref to wait for."},
                "text": {"type": "string", "description": "Case-insensitive text snippet to wait for on the page."},
                "timeout_ms": {"type": "integer", "default": 10000},
                "tab_id": {"type": "string"},
            },
            "additionalProperties": False,
        },
    },
    {
        "name": "browser_navigate",
        "description": "Navigate browser history ('back', 'forward', or 'reload') on the active tab.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["back", "forward", "reload"], "default": "reload"},
                "tab_id": {"type": "string"},
                "wait_ms": {"type": "integer", "default": 800},
            },
            "required": ["action"],
            "additionalProperties": False,
        },
    },
    {
        "name": "browser_tabs",
        "description": "Manage browser tabs: list open tabs, open a new tab (optionally with a URL), switch active tab, or close a tab.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["list", "new", "switch", "close"], "default": "list"},
                "tab_id": {"type": "string", "description": "Target tab ID for switch/close."},
                "url": {"type": "string", "description": "Optional http(s) URL when action='new'."},
                "allow_localhost": {"type": "boolean", "default": False},
                "wait_ms": {"type": "integer", "default": 900},
            },
            "required": ["action"],
            "additionalProperties": False,
        },
    },
    {
        "name": "browser_screenshot",
        "description": (
            "Capture a live PNG screenshot of the active tab (or an optional URL) via Chromium CDP and save it "
            "to ~/.modesty/scratch/browser_<ts>.png. Supports full_page=true and annotate_refs=true "
            "(draws @e1..@eN bounding-box labels directly onto the screenshot for visual inspection)."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "tab_id": {"type": "string", "description": "Optional tab ID (defaults to active tab)."},
                "url": {"type": "string", "description": "Optional http(s) URL to navigate to before capturing."},
                "full_page": {"type": "boolean", "description": "Capture the full scrollable page height (default false).", "default": False},
                "annotate_refs": {"type": "boolean", "description": "Overlay @eN visual bounding-box tags on interactive elements.", "default": False},
                "width": {"type": "integer", "default": 1280},
                "height": {"type": "integer", "default": 800},
                "wait_ms": {"type": "integer", "default": 600},
                "allow_localhost": {"type": "boolean", "default": False},
            },
            "additionalProperties": False,
        },
    },
    {
        "name": "browser_extract",
        "description": (
            "Extract clean Markdown and raw text for a CSS selector or @eN ref from the active tab "
            "(or open an optional URL first)."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "selector": {"type": "string", "description": "CSS selector or @eN ref (default 'body').", "default": "body"},
                "tab_id": {"type": "string"},
                "url": {"type": "string", "description": "Optional http(s) URL to open before extracting."},
                "wait_ms": {"type": "integer", "default": 900},
                "allow_localhost": {"type": "boolean", "default": False},
            },
            "additionalProperties": False,
        },
    },
    {
        "name": "browser_eval",
        "description": "Evaluate a JavaScript expression inside the active tab via CDP Runtime.evaluate and return its JSON value.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "expression": {"type": "string", "description": "JavaScript expression to evaluate in page context."},
                "tab_id": {"type": "string"},
            },
            "required": ["expression"],
            "additionalProperties": False,
        },
    },
    {
        "name": "browser_cookies",
        "description": "Inspect cookie metadata (values redacted for security) or clear cookies & site storage for the persistent browser profile.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["list", "clear"], "default": "list"},
                "domain": {"type": "string", "description": "Optional domain filter (e.g. 'github.com')."},
            },
            "required": ["action"],
            "additionalProperties": False,
        },
    },
    {
        "name": "browser_console",
        "description": "Read captured browser console messages (log/warn/error) and failed HTTP network requests (>=400) from the active tab.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "tab_id": {"type": "string"},
                "clear": {"type": "boolean", "description": "Clear buffers after reading (default false).", "default": False},
            },
            "additionalProperties": False,
        },
    },
]


# ── Strict Python-Side SSRF Validation (DNS + IP) ───────────────────────────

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

    try:
        ip_literal = ipaddress.ip_address(hostname)
    except ValueError:
        ip_literal = None

    if ip_literal is not None:
        _check_ip_allowed(ip_literal, allow_localhost=allow_localhost)
        return cleaned

    port = parsed.port or (443 if parsed.scheme.lower() == "https" else 80)
    try:
        infos = socket.getaddrinfo(hostname, port, type=socket.SOCK_STREAM)
    except socket.gaierror as exc:
        raise ValueError(f"DNS resolution failed for '{hostname}': {exc}") from exc

    if not infos:
        raise ValueError(f"DNS resolution returned no addresses for '{hostname}'.")

    for _family, _type, _proto, _canon, sockaddr in infos:
        ip_str = sockaddr[0].split("%", 1)[0]
        ip_obj = ipaddress.ip_address(ip_str)
        _check_ip_allowed(ip_obj, allow_localhost=allow_localhost)

    return cleaned


# ── Persistent Chromium Daemon Manager ──────────────────────────────────────

def _needs_no_sandbox(electron_bin: Path) -> bool:
    if sys.platform != "linux":
        return False
    # Resolve real path of chrome-sandbox next to the electron binary
    try:
        sb = electron_bin.resolve().parent / "chrome-sandbox"
        if not sb.exists():
            sb = electron_bin.parent.parent / "electron" / "dist" / "chrome-sandbox"
        if sb.exists():
            st = sb.stat()
            if st.st_uid == 0 and (st.st_mode & stat.S_ISUID):
                return False
    except OSError:
        pass
    try:
        if Path("/proc/sys/kernel/unprivileged_userns_clone").read_text().strip() == "0":
            return True
    except OSError:
        pass
    try:
        if Path("/proc/sys/kernel/apparmor_restrict_unprivileged_userns").read_text().strip() == "1":
            return True
    except OSError:
        pass
    return False


class BrowserDaemon:
    def __init__(self) -> None:
        self._proc: subprocess.Popen[str] | None = None
        self._req_seq = 0
        self._stderr_lines: deque[str] = deque(maxlen=80)
        self._stderr_thread: threading.Thread | None = None

    def _drain_stderr(self, stream: Any) -> None:
        try:
            for line in stream:
                self._stderr_lines.append(line.rstrip("\r\n"))
        except Exception:
            pass

    def _build_cmd(self) -> tuple[list[str], dict[str, str]]:
        if not ELECTRON_BIN.exists():
            raise RuntimeError(f"Electron binary not found at {ELECTRON_BIN}")
        if not BROWSER_DRIVER.exists():
            raise RuntimeError(f"browser_driver.js not found at {BROWSER_DRIVER}")

        env = os.environ.copy()
        env.pop("ELECTRON_RUN_AS_NODE", None)
        env["MODESTY_BROWSER_PROFILE_DIR"] = str(PROFILE_DIR)
        PROFILE_DIR.mkdir(parents=True, exist_ok=True)
        try:
            os.chmod(PROFILE_DIR, 0o700)
        except OSError:
            pass

        cmd = [str(ELECTRON_BIN)]
        if _needs_no_sandbox(ELECTRON_BIN):
            cmd.append("--no-sandbox")
        cmd.extend([str(BROWSER_DRIVER), "--daemon"])
        if not env.get("DISPLAY") and not env.get("WAYLAND_DISPLAY"):
            xvfb = shutil.which("xvfb-run")
            if xvfb:
                cmd = [xvfb, "-a", "--server-args=-screen 0 1440x900x24", *cmd]
        return cmd, env

    def _read_resp(self, expected_id: int, timeout_s: float) -> dict[str, Any]:
        assert self._proc is not None and self._proc.stdout is not None
        fd = self._proc.stdout.fileno()
        deadline = time.monotonic() + timeout_s
        buf = ""
        while time.monotonic() < deadline:
            if self._proc.poll() is not None:
                err_tail = "\n".join(self._stderr_lines)[-800:]
                raise RuntimeError(
                    f"Chromium browser daemon exited unexpectedly (code={self._proc.returncode}): {err_tail.strip()}"
                )
            rem = max(0.05, deadline - time.monotonic())
            rlist, _, _ = select.select([fd], [], [], min(0.5, rem))
            if not rlist:
                continue
            chunk = os.read(fd, 65536).decode("utf-8", errors="replace")
            if not chunk:
                continue
            buf += chunk
            while "\n" in buf:
                line, buf = buf.split("\n", 1)
                idx = line.find(DAEMON_PREFIX)
                if idx == -1:
                    continue
                payload = json.loads(line[idx + len(DAEMON_PREFIX) :])
                if payload.get("id") == expected_id:
                    return payload
        raise TimeoutError(f"Browser daemon timed out after {timeout_s:.1f}s")

    def ensure_started(self) -> None:
        if self._proc is not None and self._proc.poll() is None:
            return
        self.stop()
        self._stderr_lines.clear()
        cmd, env = self._build_cmd()
        self._proc = subprocess.Popen(
            cmd,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            env=env,
            start_new_session=True,
        )
        if self._proc.stderr is not None:
            self._stderr_thread = threading.Thread(
                target=self._drain_stderr,
                args=(self._proc.stderr,),
                daemon=True,
                name="browser-daemon-stderr",
            )
            self._stderr_thread.start()
        ready = self._read_resp(0, timeout_s=20.0)
        if not ready.get("ok"):
            self.stop()
            raise RuntimeError(f"Browser daemon failed to initialize: {ready}")

    def request(self, payload: dict[str, Any], timeout_s: float = 35.0) -> dict[str, Any]:
        self.ensure_started()
        assert self._proc is not None and self._proc.stdin is not None
        self._req_seq += 1
        req_id = self._req_seq
        msg = {"id": req_id, **payload}
        try:
            self._proc.stdin.write(json.dumps(msg, ensure_ascii=False) + "\n")
            self._proc.stdin.flush()
            res = self._read_resp(req_id, timeout_s=timeout_s)
        except TimeoutError:
            # Daemon may still be processing the timed-out command; restart cleanly so IDs stay in sync
            self.stop()
            raise
        except Exception:
            # If the daemon crashed mid-call, tear down cleanly so next call auto-recovers
            if self._proc is None or self._proc.poll() is not None:
                self.stop()
            raise
        if not res.get("ok"):
            raise RuntimeError(str(res.get("error") or "Browser action failed"))
        return res

    def stop(self) -> None:
        proc = self._proc
        self._proc = None
        if proc is None:
            return
        try:
            if proc.poll() is None and proc.stdin is not None:
                proc.stdin.write(json.dumps({"id": -1, "action": "shutdown"}) + "\n")
                proc.stdin.flush()
                proc.wait(timeout=2.0)
        except Exception:
            pass
        try:
            if proc.poll() is None:
                os.killpg(proc.pid, signal.SIGTERM)
                proc.wait(timeout=2.0)
        except Exception:
            try:
                if proc.poll() is None:
                    os.killpg(proc.pid, signal.SIGKILL)
            except Exception:
                pass


DAEMON = BrowserDaemon()
atexit.register(DAEMON.stop)


def _handle_term_signal(_signum: int, _frame: Any) -> None:
    DAEMON.stop()
    raise SystemExit(0)


signal.signal(signal.SIGTERM, _handle_term_signal)
signal.signal(signal.SIGINT, _handle_term_signal)


# ── Markdown & Compact Element Formatting ───────────────────────────────────

def _html_to_markdown(html: str, base_url: str, fallback_text: str) -> str:
    cleaned = ""
    if html:
        try:
            res = web_extract.extract_bytes(
                html.encode("utf-8", errors="replace"),
                content_type="text/html; charset=utf-8",
                url=base_url,
                max_chars=16000,
            )
            cleaned = str(res.get("content_markdown") or "")
        except Exception:
            cleaned = ""
    if not cleaned and html:
        try:
            conv = html2text.HTML2Text()
            conv.ignore_links = False
            conv.ignore_images = True
            conv.body_width = 0
            cleaned = conv.handle(html).strip()
        except Exception:
            cleaned = ""
    if not cleaned:
        cleaned = fallback_text or ""
    if len(cleaned) > 16000:
        cleaned = cleaned[:16000] + "\n\n...[truncated]..."
    return cleaned


def _format_elements(elements: list[dict[str, Any]]) -> list[str]:
    lines: list[str] = []
    for el in elements or []:
        ref = el.get("ref", "")
        tag = el.get("tag", "")
        label = el.get("label", "")
        parts = [f"{ref} [{tag}]"]
        if label:
            parts.append(f'"{label}"')
        if el.get("value"):
            parts.append(f'val="{el["value"]}"')
        if "checked" in el:
            parts.append(f'checked={el["checked"]}')
        if el.get("href"):
            parts.append(f'-> {el["href"]}')
        if el.get("options"):
            opts = [o.get("label") or o.get("value") for o in el["options"][:8]]
            parts.append(f"options={opts}")
        if el.get("disabled"):
            parts.append("(disabled)")
        if not el.get("in_viewport", True):
            parts.append("(offscreen)")
        lines.append(" ".join(parts))
    return lines


def _format_page_response(res: dict[str, Any], *, include_markdown: bool = True) -> dict[str, Any]:
    url = res.get("url", "")
    out: dict[str, Any] = {
        "tab_id": res.get("tab_id"),
        "title": res.get("title", ""),
        "url": url,
        "scroll": res.get("scroll"),
        "tabs": res.get("tabs", []),
        "interactive_elements": _format_elements(res.get("elements", [])),
    }
    if res.get("captcha_detected"):
        out["captcha_warning"] = (
            "Anti-bot / CAPTCHA verification detected on this page. "
            "Stop and report the block to the user — do not attempt to bypass it."
        )
    if include_markdown:
        out["markdown"] = _html_to_markdown(
            str(res.get("html") or ""), url, str(res.get("text") or "")
        )
    if res.get("links_top_15"):
        out["links_top_15"] = res["links_top_15"]
    if "console_error_count" in res:
        out["console_error_count"] = res["console_error_count"]
    if "network_error_count" in res:
        out["network_error_count"] = res["network_error_count"]
    return out


# ── Tool Dispatch ───────────────────────────────────────────────────────────

def _call_tool(name: str, args: dict[str, Any]) -> dict[str, Any]:
    allow_localhost = bool(args.get("allow_localhost", False))
    wait_ms = int(args.get("wait_ms", 900))
    tab_id = args.get("tab_id")

    validated_url: str | None = None
    if args.get("url"):
        validated_url = validate_url(str(args["url"]), allow_localhost=allow_localhost)

    if name == "browser_open":
        if not validated_url:
            raise ValueError("browser_open requires 'url'")
        res = DAEMON.request(
            {
                "action": "open",
                "url": validated_url,
                "tab_id": tab_id,
                "new_tab": bool(args.get("new_tab", False)),
                "wait_ms": wait_ms,
                "allow_localhost": allow_localhost,
            }
        )
        return _format_page_response(res, include_markdown=True)

    if name == "browser_snapshot":
        res = DAEMON.request(
            {
                "action": "snapshot",
                "tab_id": tab_id,
                "selector": str(args.get("selector", "body")),
                "max_elements": int(args.get("max_elements", 100)),
            }
        )
        return _format_page_response(res, include_markdown=bool(args.get("include_markdown", True)))

    if name == "browser_click":
        selector = str(args.get("selector", "")).strip()
        if not selector:
            raise ValueError("browser_click requires 'selector' (e.g. '@e5' or CSS selector)")
        res = DAEMON.request(
            {
                "action": "click",
                "selector": selector,
                "tab_id": tab_id,
                "url": validated_url,
                "double_click": bool(args.get("double_click", False)),
                "wait_ms": wait_ms,
                "allow_localhost": allow_localhost,
            }
        )
        out = _format_page_response(res, include_markdown=True)
        out["clicked"] = res.get("clicked", selector)
        out["clicked_text"] = res.get("clicked_text", "")
        return out

    if name == "browser_type":
        selector = str(args.get("selector", "")).strip()
        if not selector:
            raise ValueError("browser_type requires 'selector'")
        res = DAEMON.request(
            {
                "action": "type",
                "selector": selector,
                "text": str(args.get("text", "")),
                "tab_id": tab_id,
                "url": validated_url,
                "clear": bool(args.get("clear", True)),
                "submit": bool(args.get("submit", False)),
                "wait_ms": wait_ms,
                "allow_localhost": allow_localhost,
            }
        )
        out = _format_page_response(res, include_markdown=True)
        out["typed_into"] = selector
        out["submitted"] = bool(args.get("submit", False))
        return out

    if name == "browser_press":
        key = str(args.get("key", "")).strip()
        if not key:
            raise ValueError("browser_press requires 'key'")
        res = DAEMON.request(
            {
                "action": "press",
                "key": key,
                "modifiers": args.get("modifiers") or [],
                "tab_id": tab_id,
                "wait_ms": wait_ms,
            }
        )
        out = _format_page_response(res, include_markdown=False)
        out["pressed"] = key
        return out

    if name == "browser_select":
        selector = str(args.get("selector", "")).strip()
        if not selector:
            raise ValueError("browser_select requires 'selector'")
        res = DAEMON.request(
            {
                "action": "select",
                "selector": selector,
                "value": str(args.get("value", "")),
                "tab_id": tab_id,
                "wait_ms": wait_ms,
            }
        )
        out = _format_page_response(res, include_markdown=False)
        out["selected"] = res.get("selected")
        return out

    if name == "browser_scroll":
        res = DAEMON.request(
            {
                "action": "scroll",
                "direction": str(args.get("direction", "down")),
                "amount": int(args.get("amount", 650)),
                "ref_or_selector": args.get("selector") or "",
                "tab_id": tab_id,
                "wait_ms": wait_ms,
            }
        )
        return _format_page_response(res, include_markdown=False)

    if name == "browser_wait":
        if not args.get("selector") and not args.get("text"):
            raise ValueError("browser_wait requires 'selector' and/or 'text'")
        timeout_ms = int(args.get("timeout_ms", 10000))
        res = DAEMON.request(
            {
                "action": "wait",
                "selector": args.get("selector"),
                "text": args.get("text"),
                "timeout_ms": timeout_ms,
                "tab_id": tab_id,
            },
            timeout_s=max(30.0, timeout_ms / 1000.0 + 10.0),
        )
        out = _format_page_response(res, include_markdown=False)
        out["matched"] = bool(res.get("matched"))
        return out

    if name == "browser_navigate":
        res = DAEMON.request(
            {
                "action": "navigate",
                "nav_action": str(args.get("action", "reload")),
                "tab_id": tab_id,
                "wait_ms": wait_ms,
            }
        )
        return _format_page_response(res, include_markdown=True)

    if name == "browser_tabs":
        sub = str(args.get("action", "list"))
        res = DAEMON.request(
            {
                "action": "tabs",
                "sub_action": sub,
                "tab_id": tab_id,
                "url": validated_url,
                "allow_localhost": allow_localhost,
                "wait_ms": wait_ms,
            }
        )
        if sub in {"new", "switch"} and "url" in res:
            return _format_page_response(res, include_markdown=True)
        return {
            "active_tab": res.get("active_tab"),
            "closed_tab": res.get("closed_tab"),
            "tabs": res.get("tabs", []),
        }

    if name == "browser_screenshot":
        SCRATCH_DIR.mkdir(parents=True, exist_ok=True)
        ts = time.strftime("%Y%m%d_%H%M%S") + f"_{int((time.time() % 1) * 1_000_000):06d}"
        out_path = SCRATCH_DIR / f"browser_{ts}.png"
        annotate = bool(args.get("annotate_refs", False))
        res = DAEMON.request(
            {
                "action": "screenshot",
                "tab_id": tab_id,
                "url": validated_url,
                "full_page": bool(args.get("full_page", False)),
                "annotate_refs": annotate,
                "width": int(args.get("width", 1280)),
                "height": int(args.get("height", 800)),
                "wait_ms": wait_ms,
                "allow_localhost": allow_localhost,
                "output_path": str(out_path),
            }
        )
        out: dict[str, Any] = {
            "tab_id": res.get("tab_id"),
            "path": res.get("path", str(out_path)),
            "title": res.get("title", ""),
            "url": res.get("url", validated_url or ""),
            "full_page": bool(res.get("full_page")),
            "annotated": annotate,
            "tabs": res.get("tabs", []),
        }
        if annotate and res.get("elements"):
            out["interactive_elements"] = _format_elements(res["elements"])
        return out

    if name == "browser_extract":
        selector = str(args.get("selector", "body"))
        res = DAEMON.request(
            {
                "action": "extract",
                "selector": selector,
                "tab_id": tab_id,
                "url": validated_url,
                "wait_ms": wait_ms,
                "allow_localhost": allow_localhost,
            }
        )
        url = res.get("url", validated_url or "")
        return {
            "tab_id": res.get("tab_id"),
            "found": bool(res.get("found", True)),
            "selector": selector,
            "title": res.get("title", ""),
            "url": url,
            "markdown": _html_to_markdown(str(res.get("html") or ""), url, str(res.get("text") or "")),
            "text": str(res.get("text") or "")[:12000],
        }

    if name == "browser_eval":
        res = DAEMON.request(
            {
                "action": "eval",
                "expression": str(args.get("expression", "")),
                "tab_id": tab_id,
            }
        )
        return {
            "tab_id": res.get("tab_id"),
            "url": res.get("url", ""),
            "result": res.get("result"),
        }

    if name == "browser_cookies":
        res = DAEMON.request(
            {
                "action": "cookies",
                "sub_action": str(args.get("action", "list")),
                "domain": args.get("domain"),
            }
        )
        res.pop("id", None)
        return res

    if name == "browser_console":
        res = DAEMON.request(
            {
                "action": "console",
                "tab_id": tab_id,
                "clear": bool(args.get("clear", False)),
            }
        )
        res.pop("id", None)
        return res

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
                            "serverInfo": {"name": "modesty-browser", "version": "2.0.0"},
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
