#!/usr/bin/env python3
"""Zero-dependency MCP stdio bridge connecting Modesty to the fleet team wiki on SHATNER.

Wiki rules enforced in code:
- Reads: anywhere under team-wiki/.
- Writes/appends: ONLY under team-wiki/modesty/ (markdown files).
- Log: only through wiki_log, which appends an attributed entry to team-wiki/log.md.
- NO CLIENT PII in anything written here (also stated in the tool descriptions).

Transport: SCP/SSH to Administrator@shatner (key auth already configured for
jeffrey-watts), falling back to the tailnet IP. Canonical wiki root:
C:\\Users\\Administrator\\AppData\\Local\\hermes\\wiki\\team-wiki on SHATNER.
"""
from __future__ import annotations

import base64
import os
import json
import re
import subprocess
import sys
import tempfile
from datetime import datetime
from pathlib import Path
from typing import Any

# Optional fallback (e.g. a raw tailnet IP) via env so no private address lives in the repo.
HOSTS = ["Administrator@shatner"] + [h for h in [os.environ.get("TEAM_WIKI_HOST_FALLBACK")] if h]
WIN_ROOT = "C:/Users/Administrator/AppData/Local/hermes/wiki/team-wiki"
WIN_ROOT_PS = "C:\\Users\\Administrator\\AppData\\Local\\hermes\\wiki\\team-wiki"
SSH_OPTS = ["-o", "BatchMode=yes", "-o", "ConnectTimeout=10"]
READ_CAP = 150_000
_SAFE_SEGMENT_RE = re.compile(r"^[A-Za-z0-9._-]+$")

_MISSING_FILE_MARKERS = (
    "no such file or directory",
    "cannot find the file",
    "cannot find the path",
    "does not exist",
)
_TRANSPORT_ERROR_MARKERS = (
    "connection refused",
    "connection timed out",
    "connection closed",
    "connection reset",
    "could not resolve",
    "permission denied",
    "host key",
    "broken pipe",
    "network is unreachable",
    "no route to host",
    "lost connection",
    "kex_exchange_identification",
    "operation timed out",
)


class RemoteFileNotFoundError(FileNotFoundError):
    """Raised when the remote SSH/SCP server explicitly reports a file does not exist."""

TOOLS: list[dict[str, Any]] = [
    {
        "name": "wiki_list",
        "description": (
            "List a directory of the fleet team wiki on SHATNER (paths relative to "
            "team-wiki/, e.g. '' for the root, 'kip', 'modesty'). Read ASSIGNMENTS.md "
            "and your own modesty/continuity.md before starting wiki work."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "dir": {"type": "string", "description": "Directory relative to team-wiki/ (default root)"}
            },
            "additionalProperties": False,
        },
    },
    {
        "name": "wiki_read",
        "description": (
            "Read a file from the fleet team wiki (path relative to team-wiki/, e.g. "
            "'ASSIGNMENTS.md', 'kip/continuity.md', 'modesty/README.md'). Reading is "
            "allowed anywhere in team-wiki/."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "File path relative to team-wiki/"}
            },
            "required": ["path"],
            "additionalProperties": False,
        },
    },
    {
        "name": "wiki_write",
        "description": (
            "Write (create or overwrite) a markdown file in YOUR home folder only: "
            "team-wiki/modesty/. Writes anywhere else are refused in code. Never "
            "include client PII — project names and process facts only."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Path under modesty/, e.g. 'modesty/continuity.md'"},
                "content": {"type": "string", "description": "Full markdown content"},
            },
            "required": ["path", "content"],
            "additionalProperties": False,
        },
    },
    {
        "name": "wiki_append",
        "description": (
            "Append text to a markdown file in team-wiki/modesty/ (created if missing). "
            "Use for dated continuity entries: '## [YYYY-MM-DD] subject'. Never include client PII."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Path under modesty/, e.g. 'modesty/continuity.md'"},
                "text": {"type": "string", "description": "Text to append"},
            },
            "required": ["path", "text"],
            "additionalProperties": False,
        },
    },
    {
        "name": "wiki_log",
        "description": (
            "Append a session entry to the shared team-wiki/log.md audit trail, "
            "formatted and attributed to 'modesty'. Use for notable actions the fleet "
            "should know about. Never include client PII."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "subject": {"type": "string", "description": "Short subject line"},
                "body": {"type": "string", "description": "One fact per line; lines become bullets"},
            },
            "required": ["subject", "body"],
            "additionalProperties": False,
        },
    },
]


def _send(obj: dict[str, Any]) -> None:
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()


def _run(cmd: list[str], timeout: int = 40) -> subprocess.CompletedProcess:
    return subprocess.run(cmd, capture_output=True, timeout=timeout)


def _is_remote_missing_error(stderr: str) -> bool:
    low = (stderr or "").lower()
    if any(m in low for m in _TRANSPORT_ERROR_MARKERS):
        return False
    return any(m in low for m in _MISSING_FILE_MARKERS)


def _scp_down(rel: str) -> bytes:
    last = "no host tried"
    for host in HOSTS:
        with tempfile.NamedTemporaryFile(delete=False) as tf:
            tmp = tf.name
        try:
            try:
                r = _run(["scp", *SSH_OPTS, f"{host}:{WIN_ROOT}/{rel}", tmp])
            except subprocess.TimeoutExpired:
                last = f"scp download timed out on {host}"
                continue
            if r.returncode == 0:
                return Path(tmp).read_bytes()
            err = r.stderr.decode("utf-8", "replace").strip()
            if _is_remote_missing_error(err):
                raise RemoteFileNotFoundError(f"remote wiki file not found: {rel}: {err}")
            last = err or f"scp exited with status {r.returncode}"
        finally:
            Path(tmp).unlink(missing_ok=True)
    raise RuntimeError(f"scp download failed for {rel}: {last}")


def _scp_up(rel: str, data: bytes) -> None:
    last = "no host tried"
    for host in HOSTS:
        with tempfile.NamedTemporaryFile(delete=False) as tf:
            tf.write(data)
            tmp = tf.name
        try:
            try:
                r = _run(["scp", *SSH_OPTS, tmp, f"{host}:{WIN_ROOT}/{rel}"])
            except subprocess.TimeoutExpired:
                last = f"scp upload timed out on {host}"
                continue
            if r.returncode == 0:
                return
            last = r.stderr.decode("utf-8", "replace").strip() or f"scp exited with status {r.returncode}"
        finally:
            Path(tmp).unlink(missing_ok=True)
    raise RuntimeError(f"scp upload failed for {rel}: {last}")


def _ps(script: str) -> str:
    enc = base64.b64encode(script.encode("utf-16-le")).decode()
    last = "no host tried"
    for host in HOSTS:
        try:
            r = _run(["ssh", *SSH_OPTS, host, "powershell", "-NoProfile", "-EncodedCommand", enc])
        except subprocess.TimeoutExpired:
            last = f"ssh timed out on {host}"
            continue
        if r.returncode == 0:
            return r.stdout.decode("utf-8", "replace")
        last = r.stderr.decode("utf-8", "replace").strip() or f"ssh exited with status {r.returncode}"
    raise RuntimeError(f"remote PowerShell failed: {last}")


def _clean_rel(path: str, write: bool = False) -> str:
    raw = "" if path is None else str(path)
    if "\r" in raw or "\n" in raw or "\x00" in raw:
        raise ValueError("control characters are not allowed in wiki path")
    p = raw.strip().replace("\\", "/")
    if p.startswith("/") or re.match(r"^[A-Za-z]:", p):
        raise ValueError("path must be relative to team-wiki/")
    parts: list[str] = []
    for seg in p.split("/"):
        if seg in ("", "."):
            continue
        if seg == ".." or ".." in seg:
            raise ValueError("path traversal is not allowed")
        if not _SAFE_SEGMENT_RE.fullmatch(seg):
            raise ValueError(f"invalid path segment: {seg!r}")
        parts.append(seg)
    rel = "/".join(parts)
    if write:
        if not rel.startswith("modesty/"):
            raise ValueError("writes are jailed to team-wiki/modesty/ — your home folder")
        if not rel.endswith(".md"):
            raise ValueError("wiki files are markdown (.md)")
    return rel


def _tool_list(args: dict[str, Any]) -> dict[str, Any]:
    rel = _clean_rel(str(args.get("dir", "")))
    win = WIN_ROOT_PS + ("\\" + rel.replace("/", "\\") if rel else "")
    win_escaped = win.replace("'", "''")
    script = (
        f"$items = Get-ChildItem -LiteralPath '{win_escaped}' -Force\n"
        "foreach ($i in $items) { if ($i.PSIsContainer) { \"$($i.Name)/\" } "
        "else { \"$($i.Name)`t$($i.Length)\" } }"
    )
    out = _ps(script)
    entries = [line for line in out.splitlines() if line.strip()]
    return {"ok": True, "dir": rel or ".", "entries": entries}


def _tool_read(args: dict[str, Any]) -> dict[str, Any]:
    rel = _clean_rel(str(args.get("path", "")))
    if not rel:
        raise ValueError("path is required")
    data = _scp_down(rel)
    truncated = len(data) > READ_CAP
    text = data[:READ_CAP].decode("utf-8", "replace")
    return {"ok": True, "path": rel, "bytes": len(data), "truncated": truncated, "content": text}


def _tool_write(args: dict[str, Any]) -> dict[str, Any]:
    rel = _clean_rel(str(args.get("path", "")), write=True)
    content = str(args.get("content", ""))
    _scp_up(rel, content.encode("utf-8"))
    return {"ok": True, "path": rel, "bytes": len(content.encode("utf-8"))}


def _tool_append(args: dict[str, Any]) -> dict[str, Any]:
    rel = _clean_rel(str(args.get("path", "")), write=True)
    text = str(args.get("text", ""))
    try:
        old = _scp_down(rel).decode("utf-8", "replace")
    except RemoteFileNotFoundError:
        old = ""
    if old and not old.endswith("\n"):
        old += "\n"
    new = old + text
    if not new.endswith("\n"):
        new += "\n"
    _scp_up(rel, new.encode("utf-8"))
    return {"ok": True, "path": rel, "bytes": len(new.encode("utf-8"))}


def _tool_log(args: dict[str, Any]) -> dict[str, Any]:
    subject = str(args.get("subject", "")).strip()
    body = str(args.get("body", "")).strip()
    if not subject:
        raise ValueError("subject is required")
    day = datetime.now().strftime("%Y-%m-%d")
    lines = []
    for raw in body.splitlines():
        line = raw.strip().lstrip("-").strip()
        if line:
            lines.append(f"- {line}")
    entry = f"\n## {day} — {subject} (modesty)\n" + "\n".join(lines) + "\nAttributed to 'modesty'.\n"
    old = _scp_down("log.md").decode("utf-8", "replace")
    if not old.endswith("\n"):
        old += "\n"
    _scp_up("log.md", (old + entry).encode("utf-8"))
    return {"ok": True, "logged": subject, "date": day}


_DISPATCH = {
    "wiki_list": _tool_list,
    "wiki_read": _tool_read,
    "wiki_write": _tool_write,
    "wiki_append": _tool_append,
    "wiki_log": _tool_log,
}


def _call_tool(name: str, args: dict[str, Any]) -> dict[str, Any]:
    fn = _DISPATCH.get(name)
    if fn is None:
        return {"ok": False, "error": f"unknown tool: {name}"}
    try:
        return fn(args or {})
    except Exception as exc:
        return {"ok": False, "error": str(exc)}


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
                            "serverInfo": {"name": "modesty-team-wiki", "version": "1.0.0"},
                        },
                    }
                )
            elif method == "tools/list":
                _send({"jsonrpc": "2.0", "id": msg_id, "result": {"tools": TOOLS}})
            elif method == "tools/call":
                out = _call_tool(str(params.get("name", "")), params.get("arguments") or {})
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
