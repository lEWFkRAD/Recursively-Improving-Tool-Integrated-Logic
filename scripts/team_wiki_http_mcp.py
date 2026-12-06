#!/usr/bin/env python3
"""Zero-dependency Streamable HTTP MCP server for the Bearden firm team wiki.

Replaces SSH-as-Administrator for staff workstations. Runs on SHATNER (default
port 8095, firewalled to Tailscale) and authenticates every request with a
per-user Bearer token whose SHA-256 hash is stored in `tokens.json`.

Security boundaries enforced in code:
- Reads (`wiki_list`, `wiki_read`): allowed anywhere under TEAM_WIKI_ROOT.
- Writes (`wiki_write`, `wiki_append`): strictly confined to
  `TEAM_WIKI_ROOT/<authenticated_user>/*.md`. One desk can never modify
  another desk's folder.
- Audit log (`wiki_log`): appends an attributed entry to `TEAM_WIKI_ROOT/log.md`.
- Secret & PII scrubbing: redacts private keys, SSNs, and API tokens before write.
- Path traversal & symlink escapes are rejected via resolved path containment.

CLI helpers:
  python team_wiki_http_mcp.py --issue-token susan --tokens-file tokens.json
  python team_wiki_http_mcp.py --host 0.0.0.0 --port 8095 --root C:\\...\\team-wiki --tokens-file tokens.json
"""
from __future__ import annotations

import argparse
import hashlib
import hmac
import http.server
import json
import os
import re
import secrets
import socketserver
import threading
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

PROTOCOL_VERSION = "2024-11-05"
MAX_BODY_BYTES = 512 * 1024
READ_CAP_BYTES = 150_000
MAX_WRITE_BYTES = 200_000

_SAFE_USER_RE = re.compile(r"^[a-z0-9][a-z0-9_-]{0,31}$")
_SAFE_SEG_RE = re.compile(r"^[A-Za-z0-9._-]+$")
_WIN_RESERVED = frozenset(
    {"con", "prn", "aux", "nul"}
    | {f"com{i}" for i in range(1, 10)}
    | {f"lpt{i}" for i in range(1, 10)}
)
_SCRUB_PATTERNS = (
    (
        re.compile(r"-----BEGIN [A-Z0-9 ]+ PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]+ PRIVATE KEY-----"),
        "[REDACTED_PRIVATE_KEY]",
    ),
    (re.compile(r"\b\d{3}-\d{2}-\d{4}\b"), "[REDACTED_SSN]"),
    (
        re.compile(r"\b(?:sk-[A-Za-z0-9_-]{20,}|ghp_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|AIza[0-9A-Za-z_-]{35})\b"),
        "[REDACTED_SECRET]",
    ),
)

TOOLS: list[dict[str, Any]] = [
    {
        "name": "wiki_list",
        "description": "List files and folders under the firm team wiki (relative to team-wiki root).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "dir": {"type": "string", "description": "Relative directory path (empty for root)."},
            },
            "additionalProperties": False,
        },
    },
    {
        "name": "wiki_read",
        "description": "Read a markdown/text file from the firm team wiki.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Relative path under team-wiki/."},
            },
            "required": ["path"],
            "additionalProperties": False,
        },
    },
    {
        "name": "wiki_write",
        "description": "Create or overwrite a markdown file inside YOUR own folder (<user>/*.md). Never include client PII.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Relative path under your own folder (e.g. 'susan/notes.md' or 'notes.md')."},
                "content": {"type": "string", "description": "Markdown content to write."},
            },
            "required": ["path", "content"],
            "additionalProperties": False,
        },
    },
    {
        "name": "wiki_append",
        "description": "Append markdown text to a file inside YOUR own folder (<user>/*.md). Never include client PII.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Relative path under your own folder."},
                "content": {"type": "string", "description": "Markdown content to append."},
            },
            "required": ["path", "content"],
            "additionalProperties": False,
        },
    },
    {
        "name": "wiki_log",
        "description": "Append an attributed entry to the shared firm team-wiki/log.md audit trail. Never include client PII.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "entry": {"type": "string", "description": "Short operational update to append."},
            },
            "required": ["entry"],
            "additionalProperties": False,
        },
    },
]


def scrub_wiki_text(text: str) -> str:
    out = text
    for pat, repl in _SCRUB_PATTERNS:
        out = pat.sub(repl, out)
    return out


def hash_token(raw_token: str) -> str:
    return hashlib.sha256(raw_token.encode("utf-8")).hexdigest()


def issue_token(tokens_file: Path, user: str, role: str = "staff") -> str:
    user = user.strip().lower()
    if not _SAFE_USER_RE.fullmatch(user):
        raise ValueError(f"invalid username: {user!r}")
    if role not in ("staff", "admin"):
        raise ValueError("role must be 'staff' or 'admin'")
    raw_token = f"tw_{user}_{secrets.token_urlsafe(32)}"
    digest = hash_token(raw_token)
    tokens_file.parent.mkdir(parents=True, exist_ok=True)
    data: dict[str, Any] = {}
    if tokens_file.is_file():
        data = json.loads(tokens_file.read_text(encoding="utf-8"))
    # Replace any previous entry for the same user so rotation is clean.
    data = {k: v for k, v in data.items() if v.get("user") != user}
    data[digest] = {
        "user": user,
        "role": role,
        "issued_at": datetime.now(timezone.utc).isoformat(),
    }
    tmp = tokens_file.with_suffix(".tmp")
    tmp.write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")
    os.replace(tmp, tokens_file)
    try:
        os.chmod(tokens_file, 0o600)
    except OSError:
        pass
    return raw_token


class WikiService:
    def __init__(self, root: Path, tokens_file: Path):
        self.root = root.resolve()
        self.root.mkdir(parents=True, exist_ok=True)
        self.tokens_file = tokens_file
        self._lock = threading.Lock()
        self._tokens_mtime: float = -1.0
        self._tokens: dict[str, dict[str, Any]] = {}

    def _reload_tokens(self) -> dict[str, dict[str, Any]]:
        try:
            st = self.tokens_file.stat()
        except FileNotFoundError:
            return {}
        if st.st_mtime != self._tokens_mtime:
            try:
                self._tokens = json.loads(self.tokens_file.read_text(encoding="utf-8"))
                self._tokens_mtime = st.st_mtime
            except Exception:
                return {}
        return self._tokens

    def authenticate(self, auth_header: str) -> dict[str, Any] | None:
        if not auth_header or not auth_header.startswith("Bearer "):
            return None
        raw = auth_header[7:].strip()
        if not raw:
            return None
        digest = hash_token(raw)
        tokens = self._reload_tokens()
        matched: dict[str, Any] | None = None
        for stored_digest, info in tokens.items():
            if hmac.compare_digest(stored_digest, digest):
                matched = info
        return matched

    def _resolve_rel(self, rel: str, must_exist: bool = False) -> Path:
        clean = (rel or "").strip().replace("\\", "/").lstrip("/")
        parts = [p for p in clean.split("/") if p]
        for seg in parts:
            if seg in (".", "..") or not _SAFE_SEG_RE.fullmatch(seg):
                raise ValueError(f"unsafe path segment: {seg!r}")
            stem = seg.split(".", 1)[0].lower()
            if stem in _WIN_RESERVED:
                raise ValueError(f"reserved filename: {seg!r}")
        target = self.root.joinpath(*parts)
        resolved = target.resolve(strict=must_exist)
        if resolved != self.root and self.root not in resolved.parents:
            raise ValueError("path escapes wiki root")
        return resolved

    def _resolve_user_write_path(self, user: str, rel: str) -> Path:
        clean = (rel or "").strip().replace("\\", "/").lstrip("/")
        if not clean:
            raise ValueError("path is required")
        # Allow either "<user>/foo.md" or shorthand "foo.md" (auto-prefixed with user folder)
        if "/" not in clean:
            clean = f"{user}/{clean}"
        first = clean.split("/", 1)[0]
        if first != user:
            raise PermissionError(f"writes are restricted to '{user}/' (got '{first}/')")
        if not clean.lower().endswith(".md"):
            raise ValueError("only .md markdown files may be written")
        user_root = (self.root / user).resolve()
        target = self._resolve_rel(clean, must_exist=False)
        if user_root not in target.parents:
            raise PermissionError(f"write target escapes '{user}/'")
        return target

    def call_tool(self, principal: dict[str, Any], name: str, args: dict[str, Any]) -> str:
        user = str(principal["user"])
        if name == "wiki_list":
            rel = str(args.get("dir", "") or "")
            target = self._resolve_rel(rel, must_exist=True)
            if not target.is_dir():
                raise ValueError("target is not a directory")
            rows = []
            for child in sorted(target.iterdir(), key=lambda p: (not p.is_dir(), p.name.lower())):
                if child.name.startswith("."):
                    continue
                suffix = "/" if child.is_dir() else ""
                rows.append(f"{child.name}{suffix}")
            return "\n".join(rows) if rows else "(empty directory)"

        if name == "wiki_read":
            rel = str(args.get("path", "") or "")
            target = self._resolve_rel(rel, must_exist=True)
            if not target.is_file():
                raise ValueError("target is not a file")
            raw = target.read_bytes()
            truncated = len(raw) > READ_CAP_BYTES
            text = raw[:READ_CAP_BYTES].decode("utf-8", "replace")
            if truncated:
                text += "\n...[truncated at 150 KB]"
            return text

        if name == "wiki_write":
            rel = str(args.get("path", "") or "")
            content = str(args.get("content", ""))
            if len(content.encode("utf-8")) > MAX_WRITE_BYTES:
                raise ValueError("content exceeds 200 KB write cap")
            target = self._resolve_user_write_path(user, rel)
            clean = scrub_wiki_text(content)
            with self._lock:
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_text(clean, encoding="utf-8")
            rel_out = target.relative_to(self.root).as_posix()
            return f"Wrote {len(clean)} chars to {rel_out}."

        if name == "wiki_append":
            rel = str(args.get("path", "") or "")
            content = str(args.get("content", ""))
            if len(content.encode("utf-8")) > MAX_WRITE_BYTES:
                raise ValueError("content exceeds 200 KB write cap")
            target = self._resolve_user_write_path(user, rel)
            clean = scrub_wiki_text(content)
            with self._lock:
                target.parent.mkdir(parents=True, exist_ok=True)
                prefix = "\n" if target.exists() and target.stat().st_size > 0 else ""
                with target.open("a", encoding="utf-8") as fh:
                    fh.write(prefix + clean)
            rel_out = target.relative_to(self.root).as_posix()
            return f"Appended {len(clean)} chars to {rel_out}."

        if name == "wiki_log":
            entry = scrub_wiki_text(str(args.get("entry", "")).strip())
            if not entry:
                raise ValueError("entry is required")
            entry = " ".join(entry.splitlines()).strip()[:1000]
            ts = datetime.now(timezone.utc).strftime("%Y-%m-%d %H:%M UTC")
            line = f"- [{ts}] ({user}) {entry}\n"
            log_path = self.root / "log.md"
            with self._lock:
                with log_path.open("a", encoding="utf-8") as fh:
                    fh.write(line)
            return f"Logged entry to log.md as {user}."

        raise ValueError(f"unknown tool: {name}")

    def handle_rpc(self, principal: dict[str, Any], msg: dict[str, Any]) -> dict[str, Any] | None:
        method = msg.get("method", "")
        req_id = msg.get("id")
        if method == "notifications/initialized":
            return None
        if method == "initialize":
            return {
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "bearden-team-wiki-http", "version": "1.0.0"},
                },
            }
        if method == "tools/list":
            return {"jsonrpc": "2.0", "id": req_id, "result": {"tools": TOOLS}}
        if method == "tools/call":
            params = msg.get("params") or {}
            tool_name = str(params.get("name", ""))
            tool_args = params.get("arguments") or {}
            if not isinstance(tool_args, dict):
                tool_args = {}
            try:
                out = self.call_tool(principal, tool_name, tool_args)
                return {
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {"content": [{"type": "text", "text": out}], "isError": False},
                }
            except Exception as exc:
                return {
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {"content": [{"type": "text", "text": f"ERROR: {exc}"}], "isError": True},
                }
        return {
            "jsonrpc": "2.0",
            "id": req_id,
            "error": {"code": -32601, "message": f"Method not found: {method}"},
        }


def make_handler(service: WikiService):
    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, *args: Any) -> None:
            pass

        def _send_json(self, status: int, payload: Any) -> None:
            body = json.dumps(payload).encode("utf-8")
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self) -> None:
            path = self.path.split("?", 1)[0]
            if path == "/health":
                self._send_json(200, {"ok": True, "service": "bearden-team-wiki-http", "protocol": PROTOCOL_VERSION})
                return
            self._send_json(404, {"error": "not found"})

        def do_POST(self) -> None:
            path = self.path.split("?", 1)[0]
            if path != "/mcp":
                self._send_json(404, {"error": "not found"})
                return
            principal = service.authenticate(self.headers.get("Authorization", ""))
            if principal is None:
                self._send_json(401, {"error": "unauthorized"})
                return
            try:
                length = int(self.headers.get("Content-Length", "0"))
            except ValueError:
                self._send_json(400, {"error": "invalid content-length"})
                return
            if length <= 0 or length > MAX_BODY_BYTES:
                self._send_json(413, {"error": "payload too large or empty"})
                return
            raw = self.rfile.read(length)
            try:
                msg = json.loads(raw.decode("utf-8"))
            except Exception:
                self._send_json(400, {"error": "invalid json"})
                return
            resp = service.handle_rpc(principal, msg)
            if resp is None:
                self.send_response(202)
                self.send_header("Content-Length", "0")
                self.end_headers()
                return
            self._send_json(200, resp)

    return Handler


class ThreadedHttpServer(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True


def main() -> int:
    ap = argparse.ArgumentParser(description="Bearden Firm HTTP Team-Wiki MCP Server")
    ap.add_argument("--host", default=os.environ.get("TEAM_WIKI_HOST", "127.0.0.1"))
    ap.add_argument("--port", type=int, default=int(os.environ.get("TEAM_WIKI_PORT", "8095")))
    ap.add_argument("--root", default=os.environ.get("TEAM_WIKI_ROOT", ""))
    ap.add_argument("--tokens-file", default=os.environ.get("TEAM_WIKI_TOKENS_FILE", "tokens.json"))
    ap.add_argument("--issue-token", metavar="USER", help="Generate and store a hashed bearer token for USER")
    ap.add_argument("--role", default="staff", choices=["staff", "admin"])
    args = ap.parse_args()

    tokens_path = Path(args.tokens_file)
    if args.issue_token:
        tok = issue_token(tokens_path, args.issue_token, args.role)
        print(tok)
        return 0

    if not args.root:
        raise SystemExit("--root (or TEAM_WIKI_ROOT) is required")
    service = WikiService(Path(args.root), tokens_path)
    srv = ThreadedHttpServer((args.host, args.port), make_handler(service))
    print(f"[team-wiki-http] Serving {service.root} on http://{args.host}:{args.port}/mcp", flush=True)
    srv.serve_forever()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
