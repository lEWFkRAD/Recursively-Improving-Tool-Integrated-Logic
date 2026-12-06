#!/usr/bin/env python3
"""Stdio MCP bridge connecting Modesty to Melange Living Replay & Basalt Parallel Explain."""
from __future__ import annotations

import base64
import dataclasses
import json
import os
import re
import sqlite3
import sys
import tomllib
import uuid
from pathlib import Path
from typing import Any
from urllib.parse import urlparse

HOME = Path.home()
MELANGE_SRC = os.environ.get("MELANGE_SRC_DIR", str(HOME / "melange" / "src"))
if MELANGE_SRC and MELANGE_SRC not in sys.path:
    sys.path.insert(0, MELANGE_SRC)

from living_replay.basalt_parallel_runner import (  # noqa: E402
    NO_EXPORT_SCOPES,
    export_counterfactual_gspo,
    run_parallel_explain,
)
from living_replay.crypto import LocalKeyProvider  # noqa: E402
from living_replay.redaction import redact_text  # noqa: E402
from living_replay.store import TimelineStore  # noqa: E402

MODESTY_DIR = Path(os.environ.get("MODESTY_DATA_DIR", str(HOME / ".modesty")))
SCOPES_TOML = Path(os.environ.get("MODESTY_SCOPES_TOML", str(MODESTY_DIR / "scopes.toml")))
MELANGE_STORE_ROOT = Path(
    os.environ.get("MELANGE_STORE_DIR", str(MODESTY_DIR / "melange"))
)
SESSIONS_DB_DEFAULT = Path(
    os.environ.get("MODESTY_SESSIONS_DB", str(MODESTY_DIR / "sessions.db"))
)
MASTER_KEY_PATH = Path(
    os.environ.get("MODESTY_MASTER_KEY_PATH", str(MODESTY_DIR / "master.key"))
)
VIEWER_URL = os.environ.get("MELANGE_VIEWER_URL", "http://127.0.0.1:8798").rstrip("/")
BASALT_BASE_URL = os.environ.get("BASALT_BASE_URL", "http://127.0.0.1:8010").rstrip("/")

_SAFE_ID_RE = re.compile(r"^[A-Za-z0-9._-]{1,128}$")
_HARD_ENCRYPTED_SCOPES = frozenset({"accounting", "personal"})
_HARD_NO_EXPORT_SCOPES = frozenset({"accounting", "personal"}) | frozenset(NO_EXPORT_SCOPES)
_PROTECTED_MODESTY_FILES = frozenset({
    "master.key",
    "vault.enc",
    "gateway_token",
    "apns_key.p8",
    "scopes.toml",
    "sessions.db",
    "audit.db",
    "rsi.db",
})

TOOLS: list[dict[str, Any]] = [
    {
        "name": "melange_ingest_session",
        "description": (
            "Ingest a Modesty session from sessions.db (or an explicit JSON trace) into a "
            "hash-chained Melange TimelineStore (~/.modesty/melange/<session_id>.db). "
            "Automatically enables AES-256-GCM at-rest encryption and no_rsi_export for any "
            "vaulted scope in ~/.modesty/scopes.toml (including accounting and personal)."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "session_id": {
                    "type": "string",
                    "description": "Modesty session ID (or trace identifier).",
                },
                "scope": {
                    "type": "string",
                    "description": "Compartment scope ('code', 'accounting', 'fleet', 'personal'). Default 'code'.",
                    "default": "code",
                },
                "trace_json": {
                    "description": "Optional JSON string or array of trace events to ingest instead of querying sessions.db.",
                },
                "sessions_db": {
                    "type": "string",
                    "description": "Optional override path to Modesty sessions.db.",
                },
                "store_path": {
                    "type": "string",
                    "description": "Optional override timeline directory path.",
                },
            },
            "required": ["session_id"],
            "additionalProperties": False,
        },
    },
    {
        "name": "melange_parallel_explain",
        "description": (
            "Fan out k concurrent counterfactual ghost forks across Basalt TIR (:8010) from a "
            "checkpoint in a Melange timeline, returning the winning verified diff, counterexamples, "
            "and viewer URL without mutating the repository on disk."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "repo": {
                    "type": "string",
                    "description": "Repository directory path to inspect & shadow-verify.",
                },
                "prompt": {
                    "type": "string",
                    "description": "Bug description or objective to solve and verify.",
                },
                "session_id": {
                    "type": "string",
                    "description": "Melange session ID (auto-generated if omitted).",
                },
                "store_path": {
                    "type": "string",
                    "description": "Optional explicit TimelineStore path (overrides session_id lookup).",
                },
                "parent_branch": {
                    "type": "string",
                    "description": "Parent branch to fork from (default 'main').",
                    "default": "main",
                },
                "checkpoint": {
                    "type": "integer",
                    "description": "Checkpoint event ID on parent_branch (defaults to latest event).",
                },
                "test_runner": {
                    "type": "string",
                    "description": "Deterministic verifier runner ('unittest', 'pytest', 'py_compile', 'beancount').",
                    "default": "unittest",
                },
                "test_target": {
                    "type": "string",
                    "description": "Optional test target module or file path.",
                    "default": "",
                },
                "k": {
                    "type": "integer",
                    "description": "Number of concurrent ghost slots (1..12, default 4).",
                    "default": 4,
                },
                "temperatures": {
                    "type": "array",
                    "items": {"type": "number"},
                    "description": "Optional per-slot sampling temperatures.",
                },
                "use_firecracker": {
                    "type": "boolean",
                    "description": "Record Firecracker isolation preference (default false).",
                    "default": False,
                },
                "scope": {
                    "type": "string",
                    "description": "Basalt compartment scope header (default 'code').",
                    "default": "code",
                },
                "model": {
                    "type": "string",
                    "description": "Basalt model name (default 'inkling2-mini').",
                    "default": "inkling2-mini",
                },
                "base_url": {
                    "type": "string",
                    "description": "Basalt base URL (default 'http://127.0.0.1:8010').",
                },
            },
            "required": ["repo", "prompt"],
            "additionalProperties": False,
        },
    },
    {
        "name": "melange_verify",
        "description": "Run TimelineStore.verify() on a Melange timeline and return exact hash-chain seal status.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "session_id": {
                    "type": "string",
                    "description": "Melange session ID under ~/.modesty/melange/<session_id>.db.",
                },
                "store_path": {
                    "type": "string",
                    "description": "Optional explicit TimelineStore path.",
                },
                "branch": {
                    "type": "string",
                    "description": "Optional single branch to verify (verifies all branches if omitted).",
                },
            },
            "additionalProperties": False,
        },
    },
    {
        "name": "melange_export_gspo",
        "description": (
            "Export verified-vs-failed counterfactual branch pairs from a Melange TimelineStore "
            "to R3 GSPO JSONL (automatically skips encrypted and no_rsi_export timelines)."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "session_id": {
                    "type": "string",
                    "description": "Melange session ID under ~/.modesty/melange/<session_id>.db.",
                },
                "store_path": {
                    "type": "string",
                    "description": "Optional explicit TimelineStore path.",
                },
                "out_jsonl": {
                    "type": "string",
                    "description": "Output JSONL file path.",
                },
                "skip_encrypted": {
                    "type": "boolean",
                    "description": "Always enforced true (encrypted timelines are never exported).",
                    "default": True,
                },
            },
            "required": ["out_jsonl"],
            "additionalProperties": False,
        },
    },
]


_ALLOWED_TEST_RUNNERS = frozenset({"unittest", "pytest", "py_compile", "beancount"})
_DENIED_REPO_SUBDIRS = (".ssh", ".gnupg", ".aws", ".kube", ".modesty")
_SENSITIVE_REPO_MARKERS = ("bearden-ledger",)


def _load_scope_config(scopes_path: Path = SCOPES_TOML) -> tuple[frozenset[str], frozenset[str], list[str], bool]:
    """Load ~/.modesty/scopes.toml -> (encrypted_scopes, no_rsi_export_scopes, private_roots, failed_closed).

    Fail-closed: always includes accounting & personal; if scopes.toml exists and fails to parse,
    sets failed_closed=True so ALL scopes are treated as encrypted and no_rsi_export.
    """
    encrypted = set(_HARD_ENCRYPTED_SCOPES)
    no_export = set(_HARD_NO_EXPORT_SCOPES)
    private_roots: list[str] = [os.path.realpath(str(HOME / m)) for m in _SENSITIVE_REPO_MARKERS]
    failed_closed = False
    if scopes_path.is_file():
        try:
            with scopes_path.open("rb") as f:
                data = tomllib.load(f)
            scopes = data.get("scopes", {})
            if not isinstance(scopes, dict):
                raise ValueError("scopes table is not a dict")
            for name, cfg in scopes.items():
                if not isinstance(cfg, dict):
                    continue
                sname = str(name).strip().lower()
                is_priv = False
                if cfg.get("no_rsi_export") is True:
                    no_export.add(sname)
                    encrypted.add(sname)
                    is_priv = True
                if cfg.get("encrypt_melange_timeline") is True:
                    encrypted.add(sname)
                    is_priv = True
                if is_priv or sname in _HARD_NO_EXPORT_SCOPES:
                    for wr in cfg.get("workspace_roots") or []:
                        if isinstance(wr, str) and wr.strip():
                            private_roots.append(os.path.realpath(os.path.expanduser(wr.strip())))
        except Exception:
            failed_closed = True
    return frozenset(encrypted), frozenset(no_export), private_roots, failed_closed


def _load_scope_flags(scopes_path: Path = SCOPES_TOML) -> tuple[frozenset[str], frozenset[str]]:
    encrypted, no_export, _roots, _failed = _load_scope_config(scopes_path)
    return encrypted, no_export


def _scope_requires_encryption(scope: str) -> bool:
    sname = (scope or "code").strip().lower()
    encrypted, no_export, _roots, failed_closed = _load_scope_config()
    return failed_closed or sname in encrypted or sname in no_export


def _scope_blocks_rsi_export(scope: str) -> bool:
    sname = (scope or "code").strip().lower()
    _encrypted, no_export, _roots, failed_closed = _load_scope_config()
    return failed_closed or sname in no_export


def _validate_and_classify_repo(raw_repo: str) -> tuple[str, bool]:
    """Resolve `repo`, deny credential dirs, and detect whether it lives in a private/vaulted root."""
    if not raw_repo or "\x00" in raw_repo:
        raise ValueError("repo is required")
    real = os.path.realpath(os.path.expanduser(raw_repo))
    home_real = os.path.realpath(str(HOME))
    for sub in _DENIED_REPO_SUBDIRS:
        denied = os.path.join(home_real, sub)
        if real == denied or real.startswith(denied + os.sep):
            raise ValueError(f"repo cannot target protected directory {sub!r}")
    if not os.path.isdir(real):
        raise FileNotFoundError(f"repo directory not found: {real}")
    _enc, _no_exp, private_roots, failed_closed = _load_scope_config()
    is_private = failed_closed or any(
        real == pr or real.startswith(pr + os.sep) for pr in private_roots
    )
    return real, is_private


def _confine_under_root(raw_path: str | Path, root_dir: Path, *, label: str, allow_protected: bool = False) -> Path:
    root = os.path.realpath(str(root_dir))
    expanded = os.path.expanduser(str(raw_path))
    real = os.path.realpath(expanded)
    if real == root or not real.startswith(root + os.sep):
        raise ValueError(f"{label} must reside under {root} (got {raw_path!r})")
    p = Path(real)
    if not allow_protected and p.name in _PROTECTED_MODESTY_FILES:
        raise ValueError(f"{label} cannot target protected file {p.name!r}")
    return p


def _confine_under_modesty(raw_path: str | Path, *, label: str, allow_protected: bool = False) -> Path:
    return _confine_under_root(raw_path, MODESTY_DIR, label=label, allow_protected=allow_protected)


def _validate_basalt_base_url(raw_url: str | None) -> str:
    if not raw_url or not str(raw_url).strip():
        return BASALT_BASE_URL
    cleaned = str(raw_url).strip().rstrip("/")
    if cleaned == BASALT_BASE_URL:
        return cleaned
    ref = urlparse(BASALT_BASE_URL)
    parsed = urlparse(cleaned)
    ref_port = ref.port or (443 if ref.scheme == "https" else 80)
    got_port = parsed.port or (443 if parsed.scheme == "https" else 80)
    host = (parsed.hostname or "").strip().lower()
    ref_host = (ref.hostname or "127.0.0.1").strip().lower()
    if (
        parsed.scheme != ref.scheme
        or host not in {ref_host, "127.0.0.1", "localhost"}
        or got_port != ref_port
    ):
        raise ValueError(
            f"base_url must match configured Basalt endpoint {BASALT_BASE_URL!r} (got {raw_url!r})"
        )
    return cleaned


def _redact_value(val: Any) -> Any:
    if isinstance(val, str):
        return redact_text(val)
    if isinstance(val, list):
        return [_redact_value(v) for v in val]
    if isinstance(val, dict):
        return {k: _redact_value(v) for k, v in val.items()}
    return val


def _close_store(store: TimelineStore) -> None:
    db = getattr(store, "db", None)
    if db is not None:
        try:
            db.close()
        except Exception:
            pass


def _resolve_store_path(args: dict[str, Any], *, allow_generate: bool = False) -> tuple[str, Path]:
    explicit = str(args.get("store_path") or "").strip()
    raw_sid = str(args.get("session_id") or "").strip()
    if explicit:
        p = _confine_under_root(explicit, MELANGE_STORE_ROOT, label="store_path")
        sid = raw_sid or p.name.removesuffix(".db")
        return sid, p
    if not raw_sid:
        if not allow_generate:
            raise ValueError("either session_id or store_path is required")
        raw_sid = f"explain-{uuid.uuid4().hex[:12]}"
    if not _SAFE_ID_RE.match(raw_sid) or ".." in raw_sid:
        raise ValueError(f"invalid session_id: {raw_sid!r}")
    p = _confine_under_root(MELANGE_STORE_ROOT / f"{raw_sid}.db", MELANGE_STORE_ROOT, label="store_path")
    return raw_sid, p


def _load_key_provider(*, required: bool) -> LocalKeyProvider | None:
    if os.environ.get("LIVING_REPLAY_KEY", "").strip():
        return LocalKeyProvider.from_env("LIVING_REPLAY_KEY")
    if MASTER_KEY_PATH.is_file():
        raw = MASTER_KEY_PATH.read_bytes()
        if len(raw) == 32:
            return LocalKeyProvider(raw)
        try:
            decoded = base64.b64decode(raw.decode("utf-8").strip())
            if len(decoded) == 32:
                return LocalKeyProvider(decoded)
        except Exception:
            pass
    if required:
        raise RuntimeError(
            "AES-256-GCM encryption key unavailable (set LIVING_REPLAY_KEY or provision ~/.modesty/master.key)"
        )
    return None


def _open_store(store_path: Path, *, encrypt: bool = False) -> TimelineStore:
    already_encrypted = (store_path / "key.json").exists()
    kp = _load_key_provider(required=True) if (encrypt or already_encrypted) else None
    return TimelineStore(store_path, key_provider=kp)


def _ingest_trace_items(
    store: TimelineStore,
    branch: str,
    items: list[dict[str, Any]],
) -> int:
    count = 0
    for item in items:
        if not isinstance(item, dict):
            continue
        if "kind" in item and isinstance(item.get("payload"), dict):
            kind = str(item["kind"])
            payload = _redact_value(item["payload"])
            store.append(branch, kind, payload)
            count += 1
            continue
        role = str(item.get("role") or "user").strip().lower()
        content = redact_text(str(item.get("content") or ""))
        if role == "tool":
            store.append(
                branch,
                "tool_call",
                {
                    "name": redact_text(str(item.get("name") or "tool")),
                    "input": redact_text(str(item.get("tool_call_id") or "")),
                    "output": content,
                },
            )
        elif role == "assistant":
            store.append(
                branch,
                "model_call",
                {
                    "prompt": "",
                    "tokens": content,
                    "reasoning": redact_text(str(item.get("reasoning_content") or "")),
                    "tool_calls": redact_text(str(item.get("tool_calls") or "")),
                    "replayed": True,
                },
            )
        else:
            store.append(
                branch,
                "context_note",
                {"role": role, "text": content, "pinned": role == "system"},
            )
        count += 1
    return count


def _load_modesty_session(session_id: str, sessions_db: Path) -> tuple[dict[str, Any], list[dict[str, Any]]]:
    if not sessions_db.exists():
        raise FileNotFoundError(f"Modesty sessions.db not found: {sessions_db}")
    con = sqlite3.connect(f"file:{sessions_db}?mode=ro", uri=True)
    con.row_factory = sqlite3.Row
    try:
        sess = con.execute(
            "SELECT id, title, created_at, updated_at FROM sessions WHERE id = ?",
            (session_id,),
        ).fetchone()
        if sess is None:
            raise KeyError(f"Modesty session not found: {session_id}")
        rows = con.execute(
            "SELECT id, role, content, tool_call_id, name, tool_calls, reasoning_content, created_at "
            "FROM messages WHERE session_id = ? ORDER BY id ASC",
            (session_id,),
        ).fetchall()
        return dict(sess), [dict(r) for r in rows]
    finally:
        con.close()


def _tool_ingest_session(args: dict[str, Any]) -> dict[str, Any]:
    session_id, store_path = _resolve_store_path(args, allow_generate=False)
    scope = str(args.get("scope") or "code").strip().lower()
    encrypt = _scope_requires_encryption(scope)
    no_rsi_export = _scope_blocks_rsi_export(scope)

    raw_trace = args.get("trace_json")
    session_meta: dict[str, Any] = {"session_id": session_id, "scope": scope, "no_rsi_export": no_rsi_export}
    if raw_trace is not None:
        parsed = json.loads(raw_trace) if isinstance(raw_trace, str) else raw_trace
        if isinstance(parsed, dict) and isinstance(parsed.get("events"), list):
            items = parsed["events"]
        elif isinstance(parsed, list):
            items = parsed
        else:
            raise ValueError("trace_json must be a JSON list of events or {'events': [...]}")
    else:
        raw_db = str(args.get("sessions_db") or "").strip()
        if raw_db:
            db_path = _confine_under_modesty(raw_db, label="sessions_db", allow_protected=True)
        else:
            db_path = _confine_under_modesty(SESSIONS_DB_DEFAULT, label="sessions_db", allow_protected=True)
        sess_row, items = _load_modesty_session(session_id, db_path)
        session_meta["title"] = redact_text(str(sess_row.get("title") or ""))
        session_meta["created_at"] = sess_row.get("created_at")

    store = _open_store(store_path, encrypt=encrypt)
    try:
        meta_id = store.append("main", "session_meta", session_meta)
        ingested = _ingest_trace_items(store, "main", items)
        verified = store.verify("main")
        total_events = len(store.events("main"))
        is_encrypted = store.crypto is not None
    finally:
        _close_store(store)
    return {
        "session_id": session_id,
        "store_path": str(store_path),
        "branch": "main",
        "meta_event_id": meta_id,
        "events_ingested": ingested,
        "total_events": total_events,
        "scope": scope,
        "encrypted": is_encrypted,
        "no_rsi_export": no_rsi_export,
        "verified": verified,
        "viewer_url": VIEWER_URL,
    }


def _tool_parallel_explain(args: dict[str, Any]) -> dict[str, Any]:
    raw_repo = str(args.get("repo") or "").strip()
    prompt = str(args.get("prompt") or "").strip()
    if not raw_repo:
        raise ValueError("repo is required")
    if not prompt:
        raise ValueError("prompt is required")
    repo, repo_is_private = _validate_and_classify_repo(raw_repo)

    test_runner = str(args.get("test_runner") or "unittest").strip().lower()
    if test_runner not in _ALLOWED_TEST_RUNNERS:
        raise ValueError(
            f"test_runner must be one of {sorted(_ALLOWED_TEST_RUNNERS)} (got {test_runner!r})"
        )

    session_id, store_path = _resolve_store_path(args, allow_generate=True)
    scope = str(args.get("scope") or "code").strip().lower()
    if repo_is_private and scope not in _HARD_NO_EXPORT_SCOPES:
        scope = "accounting"
    encrypt = repo_is_private or _scope_requires_encryption(scope)
    no_rsi_export = repo_is_private or _scope_blocks_rsi_export(scope)
    parent_branch = str(args.get("parent_branch") or "main").strip() or "main"
    base_url = _validate_basalt_base_url(args.get("base_url"))

    store = _open_store(store_path, encrypt=encrypt)
    try:
        existing = store.events(parent_branch)
        if args.get("checkpoint") is not None:
            checkpoint = int(args["checkpoint"])
        elif existing:
            checkpoint = int(existing[-1]["id"])
        else:
            checkpoint = store.append(
                parent_branch,
                "context_note",
                {
                    "text": redact_text(prompt),
                    "repo": repo,
                    "scope": scope,
                    "no_rsi_export": no_rsi_export,
                    "pinned": True,
                },
            )

        k = max(1, min(12, int(args.get("k") or 4)))
        raw_temps = args.get("temperatures")
        temps = tuple(float(t) for t in raw_temps) if isinstance(raw_temps, list) and raw_temps else (0.0, 0.35, 0.65, 0.85)
        result = run_parallel_explain(
            store,
            parent_branch,
            checkpoint,
            repo=repo,
            prompt=prompt,
            test_runner=test_runner,
            test_target=str(args.get("test_target") or ""),
            k=k,
            temperatures=temps,
            use_firecracker=bool(args.get("use_firecracker", False)),
            base_url=base_url,
            model=str(args.get("model") or "inkling2-mini"),
            scope=scope,
        )
        is_encrypted = store.crypto is not None
    finally:
        _close_store(store)

    winner = result["winner"]
    return {
        "session_id": session_id,
        "store_path": str(store_path),
        "parent_branch": parent_branch,
        "checkpoint": checkpoint,
        "scope": scope,
        "encrypted": is_encrypted,
        "unresolved": result["unresolved"],
        "verified_count": result["verified_count"],
        "winner_branch": result["winner_branch"],
        "winner_diff": result["winner_diff"],
        "winner": dataclasses.asdict(winner) if winner is not None else None,
        "candidates": [dataclasses.asdict(c) for c in result["candidates"]],
        "counterexamples": result["counterexamples"],
        "pins_inherited": result["pins_inherited"],
        "viewer_url": VIEWER_URL,
    }


def _tool_verify(args: dict[str, Any]) -> dict[str, Any]:
    session_id, store_path = _resolve_store_path(args, allow_generate=False)
    if not store_path.exists():
        raise FileNotFoundError(f"Melange timeline not found: {store_path}")
    store = _open_store(store_path, encrypt=False)
    try:
        req_branch = str(args.get("branch") or "").strip() or None
        if req_branch:
            branches = [req_branch]
        else:
            rows = store.db.execute("SELECT DISTINCT branch FROM events ORDER BY branch").fetchall()
            branches = [str(r[0]) for r in rows]

        status: dict[str, dict[str, Any]] = {}
        all_sealed = True
        for b in branches:
            sealed = bool(store.verify(b))
            ev_count = len(store.events(b))
            status[b] = {"sealed": sealed, "events": ev_count}
            if not sealed:
                all_sealed = False
        is_encrypted = store.crypto is not None
    finally:
        _close_store(store)

    return {
        "session_id": session_id,
        "store_path": str(store_path),
        "encrypted": is_encrypted,
        "all_sealed": all_sealed,
        "branches": status,
    }


def _tool_export_gspo(args: dict[str, Any]) -> dict[str, Any]:
    session_id, store_path = _resolve_store_path(args, allow_generate=False)
    raw_out = str(args.get("out_jsonl") or "").strip()
    if not raw_out:
        raise ValueError("out_jsonl is required")
    out_path = _confine_under_modesty(raw_out, label="out_jsonl")
    if args.get("skip_encrypted") is False:
        raise ValueError("skip_encrypted=False is forbidden to prevent PII leakage")
    if not store_path.exists():
        raise FileNotFoundError(f"Melange timeline not found: {store_path}")
    store = _open_store(store_path, encrypt=False)
    try:
        summary = export_counterfactual_gspo(store, out_path, skip_encrypted=True)
    finally:
        _close_store(store)
    return {"session_id": session_id, "store_path": str(store_path), **summary}


def _call_tool(name: str, args: dict[str, Any]) -> dict[str, Any]:
    if name == "melange_ingest_session":
        return _tool_ingest_session(args)
    if name == "melange_parallel_explain":
        return _tool_parallel_explain(args)
    if name == "melange_verify":
        return _tool_verify(args)
    if name == "melange_export_gspo":
        return _tool_export_gspo(args)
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
                            "serverInfo": {"name": "modesty-melange", "version": "1.0.0"},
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
