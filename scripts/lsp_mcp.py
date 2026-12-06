#!/usr/bin/env python3
"""LSP Semantic Intelligence MCP Bridge for Modesty.

Exposes stdio JSON-RPC 2.0 MCP tools:
  - lsp_diagnostics(path)
  - lsp_definition(path, line, character)   (1-based line & character)
  - lsp_references(path, line, character)   (1-based line & character)

Uses real LSP servers via Content-Length framing when installed:
  - Rust (.rs): ~/.cargo/bin/rust-analyzer (with cargo/rustc JSON fallback)
  - Python (.py): basedpyright-langserver / pyright-langserver (with py_compile + ruff fallback)
  - JS/TS (.js/.mjs/.cjs/.ts/.tsx/.jsx): typescript-language-server (with node --check fallback)
"""
from __future__ import annotations

import ast
import atexit
from collections import OrderedDict
import json
import os
import py_compile
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path
from typing import Any
from urllib.parse import unquote, urlparse

TOOLS: list[dict[str, Any]] = [
    {
        "name": "lsp_diagnostics",
        "description": (
            "Collect compiler/LSP diagnostics (errors, warnings, hints) for a source file "
            "(.rs, .py, .js, .ts). Uses rust-analyzer / pyright / typescript-language-server "
            "when installed, with honest rustc/cargo, py_compile+ruff, or node --check fallbacks."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Absolute or relative path to the source file.",
                },
            },
            "required": ["path"],
            "additionalProperties": False,
        },
    },
    {
        "name": "lsp_definition",
        "description": (
            "Jump to the definition(s) of the symbol at 1-based (line, character) in a source file. "
            "Converts 1-based coordinates to 0-based LSP positions cleanly."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Path to the source file."},
                "line": {"type": "integer", "description": "1-based line number.", "minimum": 1},
                "character": {
                    "type": "integer",
                    "description": "1-based column/character offset.",
                    "minimum": 1,
                },
            },
            "required": ["path", "line", "character"],
            "additionalProperties": False,
        },
    },
    {
        "name": "lsp_references",
        "description": (
            "Find references to the symbol at 1-based (line, character) in a source file. "
            "Converts 1-based coordinates to 0-based LSP positions cleanly."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Path to the source file."},
                "line": {"type": "integer", "description": "1-based line number.", "minimum": 1},
                "character": {
                    "type": "integer",
                    "description": "1-based column/character offset.",
                    "minimum": 1,
                },
            },
            "required": ["path", "line", "character"],
            "additionalProperties": False,
        },
    },
]

_LSP_SEVERITY_MAP = {
    1: "error",
    2: "warning",
    3: "info",
    4: "hint",
}

_RUST_ANALYZER_DEFAULT = str(Path.home() / ".cargo" / "bin" / "rust-analyzer")
_SERVER_PROBE_CACHE: dict[str, list[str] | None] = {}
_ACTIVE_CLIENTS: "OrderedDict[tuple[str, str], LspClient]" = OrderedDict()
_MAX_ACTIVE_CLIENTS = 6
_CLIENTS_LOCK = threading.Lock()
_STOP_REQUESTED = False

_DENIED_HOME_SUBDIRS = (
    ".ssh",
    ".gnupg",
    ".aws",
    ".kube",
    ".modesty",
    ".netrc",
    "bearden-ledger",
)


def _resolve_confined_path(path_str: str) -> Path:
    """Resolve path via realpath and confine under allowed workspace roots, blocking sensitive dirs."""
    raw = (path_str or "").strip()
    if not raw or "\x00" in raw:
        raise ValueError("path is required")
    real_str = os.path.realpath(os.path.expanduser(raw))
    home_real = os.path.realpath(str(Path.home()))
    for sub in _DENIED_HOME_SUBDIRS:
        denied = os.path.join(home_real, sub)
        if real_str == denied or real_str.startswith(denied + os.sep):
            raise ValueError(f"path {raw!r} is inside a restricted directory ({sub})")

    allowed_roots: list[str] = []
    ws_env = os.environ.get("MODESTY_WORKSPACE", "").strip()
    if ws_env:
        for part in ws_env.split(os.pathsep):
            part = part.strip()
            if part:
                allowed_roots.append(os.path.realpath(os.path.expanduser(part)))
    cwd_real = os.path.realpath(os.getcwd())
    if cwd_real != home_real and cwd_real not in allowed_roots:
        allowed_roots.append(cwd_real)
    if not allowed_roots:
        allowed_roots.append(home_real)
    if not any(real_str == r or real_str.startswith(r + os.sep) for r in allowed_roots):
        raise ValueError(f"path {raw!r} is outside allowed workspace boundaries")
    p = Path(real_str)
    if not p.exists() or not p.is_file():
        raise FileNotFoundError(f"File not found: {p}")
    return p


def _path_to_uri(path: Path) -> str:
    return path.resolve().as_uri()


def _uri_to_path(uri: str) -> str:
    parsed = urlparse(uri)
    if parsed.scheme == "file":
        return unquote(parsed.path)
    return uri


def _detect_language(path: Path) -> str:
    ext = path.suffix.lower()
    if ext == ".rs":
        return "rust"
    if ext in {".py", ".pyi"}:
        return "python"
    if ext in {".ts", ".tsx"}:
        return "typescript"
    if ext in {".js", ".jsx", ".mjs", ".cjs"}:
        return "javascript"
    return "unknown"


def _find_project_root(path: Path, language: str) -> Path:
    parent = path.resolve().parent
    markers_by_lang = {
        "rust": ("Cargo.toml",),
        "python": ("pyproject.toml", "setup.py", "pyrightconfig.json", ".git"),
        "typescript": ("tsconfig.json", "package.json", ".git"),
        "javascript": ("package.json", "jsconfig.json", ".git"),
    }
    markers = markers_by_lang.get(language, (".git",))
    for cur in [parent, *parent.parents]:
        for marker in markers:
            if (cur / marker).exists():
                return cur
    return parent


def _probe_binary_works(cmd: list[str], version_flag: str = "--version") -> bool:
    try:
        proc = subprocess.run(
            [cmd[0], version_flag],
            capture_output=True,
            text=True,
            timeout=3,
            check=False,
        )
        return proc.returncode == 0
    except Exception:
        return False


def _find_lsp_command(language: str) -> list[str] | None:
    if language in _SERVER_PROBE_CACHE:
        return _SERVER_PROBE_CACHE[language]

    found: list[str] | None = None
    if language == "rust":
        candidates = []
        if os.path.exists(_RUST_ANALYZER_DEFAULT):
            candidates.append(_RUST_ANALYZER_DEFAULT)
        which_ra = shutil.which("rust-analyzer")
        if which_ra and which_ra not in candidates:
            candidates.append(which_ra)
        for cand in candidates:
            if _probe_binary_works([cand], "--version"):
                found = [cand]
                break
    elif language == "python":
        for name in ("basedpyright-langserver", "pyright-langserver"):
            exe = shutil.which(name)
            if exe and _probe_binary_works([exe], "--version"):
                found = [exe, "--stdio"]
                break
    elif language in {"javascript", "typescript"}:
        exe = shutil.which("typescript-language-server")
        if exe and _probe_binary_works([exe], "--version"):
            found = [exe, "--stdio"]

    _SERVER_PROBE_CACHE[language] = found
    return found


class LspClient:
    """Minimal, thread-safe stdio LSP client using standard Content-Length framing."""

    def __init__(self, cmd: list[str], root_dir: Path, language: str) -> None:
        self.cmd = cmd
        self.root_dir = root_dir.resolve()
        self.language = language
        self._proc = subprocess.Popen(
            cmd,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            cwd=str(self.root_dir),
            start_new_session=True,
        )
        self._write_lock = threading.Lock()
        self._state_lock = threading.Lock()
        self._diag_cond = threading.Condition(self._state_lock)
        self._next_id = 1
        self._pending: dict[int, tuple[threading.Event, dict[str, Any]]] = {}
        self._diagnostics: dict[str, tuple[float, list[dict[str, Any]]]] = {}
        self._doc_versions: dict[str, int] = {}
        self._closed = False

        self._reader = threading.Thread(target=self._read_loop, daemon=True)
        self._reader.start()
        try:
            self._initialize()
        except Exception:
            self.close()
            raise

    def is_alive(self) -> bool:
        return (not self._closed) and (self._proc.poll() is None)

    def _send_raw(self, payload: dict[str, Any]) -> None:
        if not self.is_alive() or self._proc.stdin is None:
            raise RuntimeError("LSP server process is not running.")
        body = json.dumps(payload, ensure_ascii=False).encode("utf-8")
        header = f"Content-Length: {len(body)}\r\n\r\n".encode("ascii")
        with self._write_lock:
            self._proc.stdin.write(header + body)
            self._proc.stdin.flush()

    def _read_loop(self) -> None:
        stdout = self._proc.stdout
        if stdout is None:
            return
        try:
            while not self._closed:
                content_length: int | None = None
                while True:
                    line = stdout.readline()
                    if not line:
                        return
                    stripped = line.strip()
                    if not stripped:
                        break
                    lower = stripped.lower()
                    if lower.startswith(b"content-length:"):
                        try:
                            content_length = int(stripped.split(b":", 1)[1].strip())
                        except ValueError:
                            content_length = None
                if content_length is None or content_length <= 0:
                    continue
                body = stdout.read(content_length)
                if not body or len(body) < content_length:
                    return
                try:
                    msg = json.loads(body.decode("utf-8", errors="replace"))
                except Exception:
                    continue
                self._handle_message(msg)
        finally:
            with self._state_lock:
                self._closed = True
                for ev, box in self._pending.values():
                    box["error"] = {"code": -32000, "message": "LSP server exited"}
                    ev.set()
                self._diag_cond.notify_all()

    def _handle_message(self, msg: dict[str, Any]) -> None:
        msg_id = msg.get("id")
        method = msg.get("method")

        # Server-initiated request -> reply with null result so server never blocks
        if msg_id is not None and method is not None:
            try:
                self._send_raw({"jsonrpc": "2.0", "id": msg_id, "result": None})
            except Exception:
                pass
            return

        # Response to one of our requests
        if msg_id is not None:
            if isinstance(msg_id, int) and not isinstance(msg_id, bool):
                req_key = msg_id
            elif isinstance(msg_id, str) and msg_id.isdigit():
                req_key = int(msg_id)
            else:
                return
            with self._state_lock:
                entry = self._pending.pop(req_key, None)
            if entry is not None:
                ev, box = entry
                box.update(msg)
                ev.set()
            return

        # Server notification
        if method == "textDocument/publishDiagnostics":
            params = msg.get("params") or {}
            uri = str(params.get("uri") or "")
            diags = params.get("diagnostics") or []
            if uri:
                with self._diag_cond:
                    self._diagnostics[uri] = (time.monotonic(), list(diags))
                    self._diag_cond.notify_all()

    def request(self, method: str, params: dict[str, Any], timeout: float = 5.0) -> Any:
        with self._state_lock:
            req_id = self._next_id
            self._next_id += 1
            ev = threading.Event()
            box: dict[str, Any] = {}
            self._pending[req_id] = (ev, box)

        try:
            self._send_raw({"jsonrpc": "2.0", "id": req_id, "method": method, "params": params})
        except Exception:
            with self._state_lock:
                self._pending.pop(req_id, None)
            raise
        if not ev.wait(timeout):
            with self._state_lock:
                self._pending.pop(req_id, None)
            raise TimeoutError(f"LSP request '{method}' timed out after {timeout}s")

        if "error" in box:
            err = box["error"]
            raise RuntimeError(f"LSP error on '{method}': {err}")
        return box.get("result")

    def notify(self, method: str, params: dict[str, Any]) -> None:
        self._send_raw({"jsonrpc": "2.0", "method": method, "params": params})

    def _initialize(self) -> None:
        root_uri = _path_to_uri(self.root_dir)
        self.request(
            "initialize",
            {
                "processId": os.getpid(),
                "rootUri": root_uri,
                "rootPath": str(self.root_dir),
                "capabilities": {
                    "textDocument": {
                        "publishDiagnostics": {"relatedInformation": True},
                        "definition": {"linkSupport": True},
                        "references": {},
                        "synchronization": {"didSave": True},
                    }
                },
                "workspaceFolders": [{"uri": root_uri, "name": self.root_dir.name}],
            },
            timeout=6.0,
        )
        self.notify("initialized", {})

    def sync_document(self, path: Path) -> str:
        uri = _path_to_uri(path)
        text = path.read_text(encoding="utf-8", errors="replace")
        with self._state_lock:
            prev_ver = self._doc_versions.get(uri)
            if prev_ver is None:
                self._doc_versions[uri] = 1
                opened = False
                version = 1
            else:
                version = prev_ver + 1
                self._doc_versions[uri] = version
                opened = True

        if not opened:
            self.notify(
                "textDocument/didOpen",
                {
                    "textDocument": {
                        "uri": uri,
                        "languageId": self.language,
                        "version": version,
                        "text": text,
                    }
                },
            )
        else:
            self.notify(
                "textDocument/didChange",
                {
                    "textDocument": {"uri": uri, "version": version},
                    "contentChanges": [{"text": text}],
                },
            )
        return uri

    def collect_diagnostics(self, path: Path, max_wait: float = 4.0) -> list[dict[str, Any]]:
        since = time.monotonic()
        uri = self.sync_document(path)
        deadline = since + max_wait

        with self._diag_cond:
            while time.monotonic() < deadline and not self._closed:
                entry = self._diagnostics.get(uri)
                if entry is not None and entry[0] >= since:
                    # Wait briefly for a potential follow-up diagnostic burst (e.g., rust-analyzer)
                    remaining = min(0.35, max(0.0, deadline - time.monotonic()))
                    if remaining > 0:
                        self._diag_cond.wait(timeout=remaining)
                    break
                self._diag_cond.wait(timeout=max(0.05, deadline - time.monotonic()))
            raw_diags = list(self._diagnostics.get(uri, (0.0, []))[1])

        out: list[dict[str, Any]] = []
        for d in raw_diags:
            rng = d.get("range") or {}
            start = rng.get("start") or {}
            end = rng.get("end") or {}
            out.append(
                {
                    "severity": _LSP_SEVERITY_MAP.get(int(d.get("severity", 1)), "error"),
                    "line": int(start.get("line", 0)) + 1,
                    "character": int(start.get("character", 0)) + 1,
                    "end_line": int(end.get("line", 0)) + 1,
                    "end_character": int(end.get("character", 0)) + 1,
                    "code": str(d.get("code", "")),
                    "source": str(d.get("source") or self.cmd[0]),
                    "message": str(d.get("message") or ""),
                }
            )
        return out

    def close(self) -> None:
        self._closed = True
        for pipe in (self._proc.stdin, self._proc.stdout):
            if pipe is not None:
                try:
                    pipe.close()
                except Exception:
                    pass
        try:
            if self._proc.poll() is None:
                try:
                    os.killpg(self._proc.pid, signal.SIGTERM)
                except OSError:
                    self._proc.terminate()
                try:
                    self._proc.wait(timeout=1.5)
                except subprocess.TimeoutExpired:
                    try:
                        os.killpg(self._proc.pid, signal.SIGKILL)
                    except OSError:
                        self._proc.kill()
                    try:
                        self._proc.wait(timeout=2.0)
                    except subprocess.TimeoutExpired:
                        pass
        except Exception:
            pass


def _shutdown_all_clients() -> None:
    with _CLIENTS_LOCK:
        for client in _ACTIVE_CLIENTS.values():
            client.close()
        _ACTIVE_CLIENTS.clear()


def _handle_termination_signal(signum: int, _frame: Any) -> None:
    # Lock-free flag only; main()'s finally block calls _shutdown_all_clients() cleanly.
    global _STOP_REQUESTED
    _STOP_REQUESTED = True
    raise SystemExit(128 + signum)


atexit.register(_shutdown_all_clients)


def _get_or_spawn_client(language: str, root_dir: Path) -> LspClient | None:
    cmd = _find_lsp_command(language)
    if not cmd:
        return None
    key = (language, str(root_dir.resolve()))
    with _CLIENTS_LOCK:
        existing = _ACTIVE_CLIENTS.get(key)
        if existing is not None:
            if existing.is_alive():
                _ACTIVE_CLIENTS.move_to_end(key)
                return existing
            existing.close()
            _ACTIVE_CLIENTS.pop(key, None)
        while len(_ACTIVE_CLIENTS) >= _MAX_ACTIVE_CLIENTS:
            _old_key, old_client = _ACTIVE_CLIENTS.popitem(last=False)
            old_client.close()
        try:
            client = LspClient(cmd, root_dir, language)
            _ACTIVE_CLIENTS[key] = client
            return client
        except Exception:
            return None


def _normalize_lsp_locations(result: Any) -> list[dict[str, Any]]:
    if not result:
        return []
    items = result if isinstance(result, list) else [result]
    locations: list[dict[str, Any]] = []
    for item in items:
        if not isinstance(item, dict):
            continue
        if "targetUri" in item:
            uri = str(item.get("targetUri") or "")
            rng = item.get("targetSelectionRange") or item.get("targetRange") or {}
        else:
            uri = str(item.get("uri") or "")
            rng = item.get("range") or {}
        start = rng.get("start") or {}
        end = rng.get("end") or {}
        locations.append(
            {
                "path": _uri_to_path(uri),
                "line": int(start.get("line", 0)) + 1,
                "character": int(start.get("character", 0)) + 1,
                "end_line": int(end.get("line", 0)) + 1,
                "end_character": int(end.get("character", 0)) + 1,
            }
        )
    return locations


# ---------------------------------------------------------------------------
# Fast deterministic fallbacks when a language server is not installed
# ---------------------------------------------------------------------------


def _parse_rustc_json_lines(
    stdout: str,
    target_path: Path | None = None,
    cargo_root: Path | None = None,
) -> list[dict[str, Any]]:
    diagnostics: list[dict[str, Any]] = []
    resolved_target = target_path.resolve() if target_path else None
    search_roots: list[Path] = []
    if cargo_root is not None:
        cr = cargo_root.resolve()
        search_roots.append(cr)
        for parent in cr.parents:
            if (parent / "Cargo.toml").exists():
                search_roots.append(parent)
    for line in stdout.splitlines():
        line = line.strip()
        if not line or not line.startswith("{"):
            continue
        try:
            obj = json.loads(line)
        except Exception:
            continue
        msg = obj.get("message") if obj.get("reason") == "compiler-message" else obj
        if not isinstance(msg, dict):
            continue
        level = str(msg.get("level") or "")
        if level not in {"error", "warning", "note", "help"}:
            continue
        if level in {"note", "help"} and not msg.get("spans"):
            continue
        spans = msg.get("spans") or []
        text_msg = str(msg.get("message") or "")
        if not spans and (
            text_msg.startswith("aborting due to ")
            or text_msg.startswith("For more information about this error")
            or text_msg.endswith("warning emitted")
            or text_msg.endswith("warnings emitted")
        ):
            continue
        primary = next((s for s in spans if s.get("is_primary")), spans[0] if spans else {})
        file_name = str(primary.get("file_name") or "")
        if resolved_target and file_name:
            try:
                span_path = Path(file_name)
                if span_path.is_absolute():
                    if span_path.resolve() != resolved_target:
                        continue
                elif search_roots:
                    matched = False
                    for root in search_roots:
                        cand = (root / span_path).resolve()
                        if cand == resolved_target:
                            matched = True
                            break
                    if not matched:
                        continue
                elif span_path.name != resolved_target.name:
                    continue
            except Exception:
                continue
        code_obj = msg.get("code") or {}
        diagnostics.append(
            {
                "severity": level,
                "line": int(primary.get("line_start") or 1),
                "character": int(primary.get("column_start") or 1),
                "end_line": int(primary.get("line_end") or primary.get("line_start") or 1),
                "end_character": int(primary.get("column_end") or primary.get("column_start") or 1),
                "code": str(code_obj.get("code") or ""),
                "source": "rustc",
                "message": str(msg.get("message") or ""),
            }
        )
    return diagnostics


def _rust_fallback_diagnostics(path: Path) -> tuple[str, list[dict[str, Any]], str]:
    cargo_root = _find_project_root(path, "rust")
    has_cargo = (cargo_root / "Cargo.toml").exists()
    cargo_bin = shutil.which("cargo") or str(Path.home() / ".cargo" / "bin" / "cargo")
    rustc_bin = shutil.which("rustc") or str(Path.home() / ".cargo" / "bin" / "rustc")

    if has_cargo and os.path.exists(cargo_bin):
        proc = subprocess.run(
            [cargo_bin, "check", "--offline", "--message-format=json"],
            cwd=str(cargo_root),
            capture_output=True,
            text=True,
            timeout=30,
            check=False,
        )
        diags = _parse_rustc_json_lines(proc.stdout, target_path=path, cargo_root=cargo_root)
        return (
            "cargo-check-fallback",
            diags,
            "Used `cargo check --offline --message-format=json` fallback.",
        )

    if os.path.exists(rustc_bin):
        src = path.read_text(encoding="utf-8", errors="replace")
        has_main = bool(re.search(r"\bfn\s+main\s*\(", src))
        crate_type = "bin" if has_main else "lib"
        with tempfile.TemporaryDirectory(prefix="modesty_rustc_") as td:
            out_meta = str(Path(td) / "check.rmeta")
            proc = subprocess.run(
                [
                    rustc_bin,
                    "--edition=2021",
                    f"--crate-type={crate_type}",
                    "--emit=metadata",
                    "--error-format=json",
                    "-o",
                    out_meta,
                    str(path),
                ],
                capture_output=True,
                text=True,
                timeout=15,
                check=False,
            )
            # rustc prints JSON diagnostics to stderr
            diags = _parse_rustc_json_lines(proc.stderr + "\n" + proc.stdout, target_path=None)
            return (
                "rustc-metadata-fallback",
                diags,
                "Standalone .rs file (or rust-analyzer unavailable); used `rustc --emit=metadata --error-format=json`.",
            )

    return ("unavailable", [], "Neither rust-analyzer nor rustc is available on PATH.")


def _python_fallback_diagnostics(path: Path) -> tuple[str, list[dict[str, Any]], str]:
    diagnostics: list[dict[str, Any]] = []
    sources: list[str] = ["py_compile"]

    try:
        with tempfile.TemporaryDirectory(prefix="modesty_pyc_") as td:
            py_compile.compile(str(path), cfile=str(Path(td) / "check.pyc"), doraise=True)
    except py_compile.PyCompileError as exc:
        inner = exc.exc_value
        lineno = int(getattr(inner, "lineno", None) or 1)
        offset = int(getattr(inner, "offset", None) or 1)
        end_lineno = int(getattr(inner, "end_lineno", None) or lineno)
        end_offset = int(getattr(inner, "end_offset", None) or offset)
        msg = str(getattr(inner, "msg", None) or exc.msg or str(exc))
        diagnostics.append(
            {
                "severity": "error",
                "line": max(1, lineno),
                "character": max(1, offset),
                "end_line": max(1, end_lineno),
                "end_character": max(1, end_offset),
                "code": type(inner).__name__ if inner else "SyntaxError",
                "source": "py_compile",
                "message": msg,
            }
        )

    ruff_bin = shutil.which("ruff")
    if ruff_bin:
        sources.append("ruff")
        proc = subprocess.run(
            [ruff_bin, "check", "--output-format", "json", "--no-fix", str(path)],
            capture_output=True,
            text=True,
            timeout=10,
            check=False,
        )
        if proc.stdout.strip().startswith("["):
            try:
                ruff_items = json.loads(proc.stdout)
                for item in ruff_items:
                    loc = item.get("location") or {}
                    end_loc = item.get("end_location") or loc
                    code = str(item.get("code") or "")
                    sev = "error" if code.startswith(("E9", "F82", "F83")) or code in {"", "invalid-syntax"} else "warning"
                    # Avoid duplicating the exact same SyntaxError already reported by py_compile
                    if code in {"", "invalid-syntax"} and any(d["source"] == "py_compile" for d in diagnostics):
                        continue
                    diagnostics.append(
                        {
                            "severity": sev,
                            "line": int(loc.get("row") or 1),
                            "character": int(loc.get("column") or 1),
                            "end_line": int(end_loc.get("row") or loc.get("row") or 1),
                            "end_character": int(end_loc.get("column") or loc.get("column") or 1),
                            "code": code,
                            "source": "ruff",
                            "message": str(item.get("message") or ""),
                        }
                    )
            except Exception:
                pass

    backend = "+".join(sources) + "-fallback"
    note = (
        "basedpyright-langserver/pyright-langserver not found on PATH; "
        f"used {' + '.join(sources)} fallback."
    )
    return backend, diagnostics, note


def _js_fallback_diagnostics(path: Path) -> tuple[str, list[dict[str, Any]], str]:
    node_bin = shutil.which("node")
    if not node_bin:
        return ("unavailable", [], "Neither typescript-language-server nor node is available on PATH.")

    if path.suffix.lower() in {".ts", ".tsx"}:
        return (
            "unavailable",
            [],
            "typescript-language-server not found on PATH; cannot type-check TypeScript via node --check.",
        )

    proc = subprocess.run(
        [node_bin, "--check", str(path)],
        capture_output=True,
        text=True,
        timeout=10,
        check=False,
    )
    diagnostics: list[dict[str, Any]] = []
    if proc.returncode != 0:
        err_text = (proc.stderr or proc.stdout or "").strip()
        line_no = 1
        m = re.search(r":(\d+)\s*$", err_text.splitlines()[0] if err_text else "")
        if m:
            line_no = int(m.group(1))
        msg_lines = [ln for ln in err_text.splitlines() if "Error:" in ln]
        message = msg_lines[-1].strip() if msg_lines else err_text[-300:]
        diagnostics.append(
            {
                "severity": "error",
                "line": line_no,
                "character": 1,
                "end_line": line_no,
                "end_character": 1,
                "code": "SyntaxError",
                "source": "node --check",
                "message": message,
            }
        )
    return (
        "node-check-fallback",
        diagnostics,
        "typescript-language-server not found on PATH; used `node --check` fallback.",
    )


def _symbol_at_position(path: Path, line_1: int, char_1: int) -> str | None:
    lines = path.read_text(encoding="utf-8", errors="replace").splitlines()
    if line_1 < 1 or line_1 > len(lines):
        return None
    ln = lines[line_1 - 1]
    idx = max(0, min(char_1 - 1, len(ln) - 1)) if ln else 0
    if not ln:
        return None
    if not (ln[idx].isalnum() or ln[idx] == "_"):
        if idx > 0 and (ln[idx - 1].isalnum() or ln[idx - 1] == "_"):
            idx -= 1
        else:
            return None
    start = idx
    while start > 0 and (ln[start - 1].isalnum() or ln[start - 1] == "_"):
        start -= 1
    end = idx + 1
    while end < len(ln) and (ln[end].isalnum() or ln[end] == "_"):
        end += 1
    sym = ln[start:end]
    return sym if sym else None


def _fallback_definitions(path: Path, symbol: str, language: str) -> list[dict[str, Any]]:
    locations: list[dict[str, Any]] = []
    if language == "python":
        try:
            tree = ast.parse(path.read_text(encoding="utf-8", errors="replace"), filename=str(path))
            for node in ast.walk(tree):
                if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
                    if node.name == symbol:
                        locations.append(
                            {
                                "path": str(path.resolve()),
                                "line": int(node.lineno),
                                "character": int(node.col_offset) + 1,
                                "end_line": int(getattr(node, "end_lineno", node.lineno) or node.lineno),
                                "end_character": int(getattr(node, "end_col_offset", node.col_offset) or node.col_offset) + 1,
                            }
                        )
        except SyntaxError:
            pass
    else:
        pat_map = {
            "rust": rf"\b(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?(?:fn|struct|enum|trait|type|const|static|mod)\s+{re.escape(symbol)}\b",
            "javascript": rf"\b(?:function|class|const|let|var)\s+{re.escape(symbol)}\b",
            "typescript": rf"\b(?:function|class|interface|type|enum|const|let|var)\s+{re.escape(symbol)}\b",
        }
        pat = re.compile(pat_map.get(language, rf"\b{re.escape(symbol)}\b"))
        for idx, ln in enumerate(path.read_text(encoding="utf-8", errors="replace").splitlines(), start=1):
            m = pat.search(ln)
            if m:
                col = ln.find(symbol, m.start()) + 1
                locations.append(
                    {
                        "path": str(path.resolve()),
                        "line": idx,
                        "character": col,
                        "end_line": idx,
                        "end_character": col + len(symbol),
                    }
                )
    return locations


def _fallback_references(path: Path, symbol: str) -> list[dict[str, Any]]:
    pat = re.compile(rf"\b{re.escape(symbol)}\b")
    locations: list[dict[str, Any]] = []
    resolved = str(path.resolve())
    for idx, ln in enumerate(path.read_text(encoding="utf-8", errors="replace").splitlines(), start=1):
        for m in pat.finditer(ln):
            locations.append(
                {
                    "path": resolved,
                    "line": idx,
                    "character": m.start() + 1,
                    "end_line": idx,
                    "end_character": m.end() + 1,
                }
            )
    return locations


# ---------------------------------------------------------------------------
# Tool dispatcher
# ---------------------------------------------------------------------------


def _can_use_lsp(language: str, root_dir: Path) -> bool:
    # For Rust, only use rust-analyzer if inside a Cargo project; standalone .rs falls back to rustc/local scan
    return language in {"python", "javascript", "typescript"} or (
        language == "rust" and (root_dir / "Cargo.toml").exists()
    )


def _tool_diagnostics(path_str: str) -> dict[str, Any]:
    path = _resolve_confined_path(path_str)
    language = _detect_language(path)
    root_dir = _find_project_root(path, language)

    if _can_use_lsp(language, root_dir):
        client = _get_or_spawn_client(language, root_dir)
        if client is not None:
            try:
                diags = client.collect_diagnostics(path, max_wait=4.0)
                # On cold start, rust-analyzer often returns empty before flycheck finishes;
                # fall through to deterministic `cargo check --offline` when empty.
                if diags or language != "rust":
                    return {
                        "path": str(path),
                        "language": language,
                        "backend": Path(client.cmd[0]).name,
                        "diagnostic_count": len(diags),
                        "diagnostics": diags,
                    }
            except Exception:
                pass

    if language == "rust":
        backend, diags, note = _rust_fallback_diagnostics(path)
    elif language == "python":
        backend, diags, note = _python_fallback_diagnostics(path)
    elif language in {"javascript", "typescript"}:
        backend, diags, note = _js_fallback_diagnostics(path)
    else:
        backend, diags, note = ("unsupported", [], f"Unsupported file extension: {path.suffix}")

    return {
        "path": str(path),
        "language": language,
        "backend": backend,
        "note": note,
        "diagnostic_count": len(diags),
        "diagnostics": diags,
    }


def _tool_definition(path_str: str, line: int, character: int) -> dict[str, Any]:
    path = _resolve_confined_path(path_str)
    line_1 = max(1, int(line))
    char_1 = max(1, int(character))
    language = _detect_language(path)
    root_dir = _find_project_root(path, language)

    if _can_use_lsp(language, root_dir):
        client = _get_or_spawn_client(language, root_dir)
        if client is not None:
            try:
                uri = client.sync_document(path)
                raw = client.request(
                    "textDocument/definition",
                    {
                        "textDocument": {"uri": uri},
                        "position": {"line": line_1 - 1, "character": char_1 - 1},
                    },
                    timeout=4.0,
                )
                locs = _normalize_lsp_locations(raw)
                return {
                    "path": str(path),
                    "language": language,
                    "backend": Path(client.cmd[0]).name,
                    "query": {"line": line_1, "character": char_1},
                    "definitions": locs,
                }
            except Exception:
                pass

    sym = _symbol_at_position(path, line_1, char_1)
    locs = _fallback_definitions(path, sym, language) if sym else []
    return {
        "path": str(path),
        "language": language,
        "backend": "fallback-local-ast" if language == "python" else "fallback-local-scan",
        "note": f"No LSP server available for '{language}'; returned local same-file definition scan.",
        "symbol": sym or "",
        "query": {"line": line_1, "character": char_1},
        "definitions": locs,
    }


def _tool_references(path_str: str, line: int, character: int) -> dict[str, Any]:
    path = _resolve_confined_path(path_str)
    line_1 = max(1, int(line))
    char_1 = max(1, int(character))
    language = _detect_language(path)
    root_dir = _find_project_root(path, language)

    if _can_use_lsp(language, root_dir):
        client = _get_or_spawn_client(language, root_dir)
        if client is not None:
            try:
                uri = client.sync_document(path)
                raw = client.request(
                    "textDocument/references",
                    {
                        "textDocument": {"uri": uri},
                        "position": {"line": line_1 - 1, "character": char_1 - 1},
                        "context": {"includeDeclaration": True},
                    },
                    timeout=4.0,
                )
                locs = _normalize_lsp_locations(raw)
                return {
                    "path": str(path),
                    "language": language,
                    "backend": Path(client.cmd[0]).name,
                    "query": {"line": line_1, "character": char_1},
                    "reference_count": len(locs),
                    "references": locs,
                }
            except Exception:
                pass

    sym = _symbol_at_position(path, line_1, char_1)
    locs = _fallback_references(path, sym) if sym else []
    return {
        "path": str(path),
        "language": language,
        "backend": "fallback-local-scan",
        "note": f"No LSP server available for '{language}'; returned local same-file symbol references.",
        "symbol": sym or "",
        "query": {"line": line_1, "character": char_1},
        "reference_count": len(locs),
        "references": locs,
    }


def _call_tool(name: str, args: dict[str, Any]) -> dict[str, Any]:
    if name == "lsp_diagnostics":
        return _tool_diagnostics(str(args.get("path") or ""))
    if name == "lsp_definition":
        return _tool_definition(
            str(args.get("path") or ""),
            int(args.get("line", 1)),
            int(args.get("character", 1)),
        )
    if name == "lsp_references":
        return _tool_references(
            str(args.get("path") or ""),
            int(args.get("line", 1)),
            int(args.get("character", 1)),
        )
    raise ValueError(f"Unknown tool: {name}")


def _send(obj: dict[str, Any]) -> None:
    sys.stdout.write(json.dumps(obj, ensure_ascii=False) + "\n")
    sys.stdout.flush()


def main() -> None:
    signal.signal(signal.SIGTERM, _handle_termination_signal)
    signal.signal(signal.SIGINT, _handle_termination_signal)
    try:
        for raw in sys.stdin:
            if _STOP_REQUESTED:
                break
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
                                "serverInfo": {"name": "modesty-lsp", "version": "1.0.0"},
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
    finally:
        _shutdown_all_clients()


if __name__ == "__main__":
    main()
