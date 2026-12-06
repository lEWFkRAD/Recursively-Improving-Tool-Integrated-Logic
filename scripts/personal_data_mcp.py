#!/usr/bin/env python3
"""personal-data MCP for Modesty: Jeff's messages, photos, and files.

Zero-dependency stdio MCP (same plumbing as team_wiki_mcp.py). Runs on
onyx as jeffrey-watts; reaches the Mac mini over key-auth SSH
(watts@100.67.167.64), where Jeff's iMessage database and Photos
library live. Everything is read-only.

All remote queries, searches, and file transfers pass structured JSON over
stdin to a fixed remote Python helper (no shell interpolation, strict
parameterized SQLite, and realpath confinement).
"""
from __future__ import annotations

import json
import os
import re
import subprocess
import sys
import uuid
from pathlib import Path
from typing import Any

MINI = os.environ.get("MODESTY_PERSONAL_MINI_SSH", "watts@100.67.167.64")
SSH_OPTS = ["-o", "BatchMode=yes", "-o", "ConnectTimeout=8"]
CHAT_DB = "/Users/watts/Library/Messages/chat.db"
PHOTOS_DB = "/Users/watts/Pictures/Photos Library.photoslibrary/database/Photos.sqlite"
PHOTOS_ORIGINALS = "/Users/watts/Pictures/Photos Library.photoslibrary/originals"
ALLOWED_MINI_FILE_ROOTS = [
    "/Users/watts/Documents",
    "/Users/watts/Desktop",
    "/Users/watts/Downloads",
]
INBOX = Path.home() / ".modesty" / "personal-inbox"
MAX_FETCH_BYTES = 60 * 1024 * 1024

TOOLS = [
    {
        "name": "imessage_recent",
        "description": (
            "Jeff's most recent iMessages/SMS from the Mac mini, newest first: "
            "when, who (or 'me'), and the text. Read-only."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {"limit": {"type": "integer", "description": "How many (default 20, max 50)"}},
            "additionalProperties": False,
        },
    },
    {
        "name": "imessage_search",
        "description": "Search Jeff's message history for a word or phrase. Read-only.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "query": {"type": "string"},
                "limit": {"type": "integer", "description": "Max results (default 20, max 50)"},
            },
            "required": ["query"],
            "additionalProperties": False,
        },
    },
    {
        "name": "imessage_chats",
        "description": "Jeff's conversations, most recently active first, with participant info.",
        "inputSchema": {
            "type": "object",
            "properties": {"limit": {"type": "integer", "description": "How many (default 20, max 50)"}},
            "additionalProperties": False,
        },
    },
    {
        "name": "photos_recent",
        "description": (
            "Jeff's most recent photos from the Photos library on the Mac mini: "
            "id, date, filename, dimensions. Use photo_fetch with an id to get the file."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {"limit": {"type": "integer", "description": "How many (default 20, max 50)"}},
            "additionalProperties": False,
        },
    },
    {
        "name": "photo_fetch",
        "description": (
            "Copy one photo (by the id from photos_recent) from the Mac mini to "
            "onyx and return its local path, ready to attach or inspect."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {"id": {"type": "integer", "description": "The asset id from photos_recent"}},
            "required": ["id"],
            "additionalProperties": False,
        },
    },
    {
        "name": "files_search",
        "description": (
            "Find Jeff's files by name across onyx and the Mac mini "
            "(Documents, Desktop, Downloads). Returns machine and path."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "Filename substring to look for"},
                "limit": {"type": "integer", "description": "Max results (default 30, max 60)"},
            },
            "required": ["query"],
            "additionalProperties": False,
        },
    },
    {
        "name": "file_fetch",
        "description": (
            "Copy a file found by files_search from the Mac mini to onyx and "
            "return its local path. (onyx paths are already local; use them directly.)"
        ),
        "inputSchema": {
            "type": "object",
            "properties": {"path": {"type": "string", "description": "The mini path from files_search"}},
            "required": ["path"],
            "additionalProperties": False,
        },
    },
]

_REMOTE_SQL_SCRIPT = (
    "import json, sqlite3, sys, urllib.parse\n"
    "req = json.load(sys.stdin)\n"
    "db = req['db']\n"
    "sql = req['sql']\n"
    "params = req.get('params') or []\n"
    "uri = 'file:' + urllib.parse.quote(db, safe='/') + '?mode=ro'\n"
    "conn = sqlite3.connect(uri, uri=True, timeout=10.0)\n"
    "conn.row_factory = sqlite3.Row\n"
    "try:\n"
    "    rows = [dict(r) for r in conn.execute(sql, params).fetchall()]\n"
    "finally:\n"
    "    conn.close()\n"
    "json.dump({'ok': True, 'rows': rows}, sys.stdout, ensure_ascii=False)\n"
)

_REMOTE_SEARCH_SCRIPT = (
    "import datetime, json, os, sys\n"
    "req = json.load(sys.stdin)\n"
    "q = str(req.get('query') or '').lower()\n"
    "limit = max(1, min(int(req.get('limit') or 60), 200))\n"
    "roots = req.get('roots') or []\n"
    "out = []\n"
    "for root in roots:\n"
    "    root_real = os.path.realpath(os.path.expanduser(root))\n"
    "    if not os.path.isdir(root_real):\n"
    "        continue\n"
    "    base_depth = root_real.rstrip(os.sep).count(os.sep)\n"
    "    for dirpath, dirnames, filenames in os.walk(root_real, followlinks=False):\n"
    "        depth = dirpath.rstrip(os.sep).count(os.sep) - base_depth\n"
    "        dirnames[:] = [d for d in dirnames if not d.startswith('.')]\n"
    "        if depth >= 4:\n"
    "            dirnames[:] = []\n"
    "        for fn in filenames:\n"
    "            if q in fn.lower():\n"
    "                full = os.path.join(dirpath, fn)\n"
    "                try:\n"
    "                    st = os.lstat(full)\n"
    "                    if not os.path.isfile(full) or os.path.islink(full):\n"
    "                        continue\n"
    "                    mod = datetime.datetime.fromtimestamp(st.st_mtime).strftime('%Y-%m-%d')\n"
    "                    out.append({'path': full, 'bytes': int(st.st_size), 'modified': mod})\n"
    "                    if len(out) >= limit:\n"
    "                        break\n"
    "                except OSError:\n"
    "                    continue\n"
    "        if len(out) >= limit:\n"
    "            break\n"
    "    if len(out) >= limit:\n"
    "        break\n"
    "json.dump({'ok': True, 'files': out}, sys.stdout, ensure_ascii=False)\n"
)

_REMOTE_FETCH_SCRIPT = (
    "import json, os, stat, sys\n"
    "req = json.load(sys.stdin)\n"
    "raw_path = str(req.get('path') or '')\n"
    "roots = [os.path.realpath(os.path.expanduser(r)) for r in (req.get('roots') or [])]\n"
    "max_bytes = int(req.get('max_bytes') or 0)\n"
    "if not raw_path or '\\x00' in raw_path:\n"
    "    sys.stderr.write('ERR:INVALID_PATH\\n'); sys.exit(2)\n"
    "real = os.path.realpath(raw_path)\n"
    "allowed = any(real == r or real.startswith(r + os.sep) for r in roots)\n"
    "if not allowed:\n"
    "    sys.stderr.write('ERR:OUTSIDE_ALLOWED_ROOTS\\n'); sys.exit(3)\n"
    "try:\n"
    "    fd = os.open(real, os.O_RDONLY)\n"
    "except FileNotFoundError:\n"
    "    sys.stderr.write('ERR:ABSENT\\n'); sys.exit(4)\n"
    "except OSError as e:\n"
    "    sys.stderr.write(f'ERR:OPEN:{e}\\n'); sys.exit(5)\n"
    "try:\n"
    "    st = os.fstat(fd)\n"
    "    if not stat.S_ISREG(st.st_mode):\n"
    "        sys.stderr.write('ERR:NOT_REGULAR_FILE\\n'); sys.exit(6)\n"
    "    if max_bytes > 0 and st.st_size > max_bytes:\n"
    "        sys.stderr.write(f'ERR:TOO_LARGE:{st.st_size}\\n'); sys.exit(7)\n"
    "    rem = max_bytes if max_bytes > 0 else st.st_size\n"
    "    with os.fdopen(fd, 'rb') as f:\n"
    "        fd = -1\n"
    "        while True:\n"
    "            chunk = f.read(65536)\n"
    "            if not chunk:\n"
    "                break\n"
    "            rem -= len(chunk)\n"
    "            if rem < 0:\n"
    "                sys.stderr.write('ERR:TOO_LARGE_STREAM\\n'); sys.exit(7)\n"
    "            sys.stdout.buffer.write(chunk)\n"
    "    sys.stdout.buffer.flush()\n"
    "finally:\n"
    "    if fd >= 0:\n"
    "        os.close(fd)\n"
)


def _send(obj: dict[str, Any]) -> None:
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()


def _run(cmd: list[str], *, input_bytes: bytes | None = None, timeout: int = 45) -> subprocess.CompletedProcess:
    return subprocess.run(cmd, input=input_bytes, capture_output=True, timeout=timeout)


def _ssh_python(script: str, payload: dict[str, Any], *, timeout: int = 45) -> subprocess.CompletedProcess:
    """Invoke python3 on the Mac mini with a fixed script and JSON on stdin (no shell interpolation)."""
    raw_in = json.dumps(payload, ensure_ascii=False).encode("utf-8")
    # Pass script as a single-quoted constant argument; user data goes ONLY via stdin JSON.
    return _run(
        ["ssh", *SSH_OPTS, MINI, "python3", "-I", "-c", script],
        input_bytes=raw_in,
        timeout=timeout,
    )


def _ssh_sql(db: str, sql: str, params: list[Any] | None = None) -> list[dict[str, Any]]:
    """Run a read-only parameterized sqlite query on the mini and return JSON rows."""
    r = _ssh_python(_REMOTE_SQL_SCRIPT, {"db": db, "sql": sql, "params": params or []})
    err = r.stderr.decode("utf-8", "replace").strip()
    out = r.stdout.decode("utf-8", "replace").strip()
    if "authorization denied" in err.lower() or "unable to open" in err.lower() or "operation not permitted" in err.lower():
        raise RuntimeError(
            "macOS privacy (TCC) is blocking SSH access to this database. "
            "One-time fix for Jeff on the Mac mini: System Settings > "
            "Privacy & Security > Full Disk Access > add "
            "/usr/libexec/sshd-keygen-wrapper (press Cmd+Shift+G to type "
            "the path), toggle it on, then ask again."
        )
    if r.returncode != 0 or not out:
        raise RuntimeError(f"mini sqlite failed: {err or f'exit {r.returncode}'}")
    data = json.loads(out)
    return list(data.get("rows") or [])


def _limit(args: dict[str, Any], default: int, cap: int) -> int:
    try:
        n = int(args.get("limit") or default)
    except Exception:
        n = default
    return max(1, min(n, cap))


def _escape_like(value: str) -> str:
    return value.replace("\\", "\\\\").replace("%", "\\%").replace("_", "\\_")


def _sanitize_local_filename(raw_name: str) -> str:
    base = os.path.basename(raw_name.replace("\\", "/")).strip()
    safe = re.sub(r"[^A-Za-z0-9._-]+", "_", base).strip("._")
    if not safe:
        safe = "file"
    if len(safe) > 120:
        stem, ext = os.path.splitext(safe)
        safe = stem[: 120 - len(ext[:16])] + ext[:16]
    return safe


WHEN = "datetime(m.date/1000000000 + 978307200, 'unixepoch', 'localtime')"


def _tool_imessage_recent(args: dict[str, Any]) -> dict[str, Any]:
    n = _limit(args, 20, 50)
    rows = _ssh_sql(
        CHAT_DB,
        f"SELECT {WHEN} AS when_sent, m.is_from_me AS from_me, "
        "COALESCE(h.id, c.chat_identifier, '') AS who, "
        "m.text AS text FROM message m "
        "LEFT JOIN handle h ON h.ROWID = m.handle_id "
        "LEFT JOIN chat_message_join cmj ON cmj.message_id = m.ROWID "
        "LEFT JOIN chat c ON c.ROWID = cmj.chat_id "
        "ORDER BY m.date DESC LIMIT ?",
        [n],
    )
    for row in rows:
        if row.get("text") is None:
            row["text"] = "(rich message or attachment; no plain text stored)"
    return {"ok": True, "messages": rows}


def _tool_imessage_search(args: dict[str, Any]) -> dict[str, Any]:
    query = str(args.get("query") or "").strip()
    if not query:
        return {"ok": False, "error": "query is required"}
    n = _limit(args, 20, 50)
    pattern = f"%{_escape_like(query)}%"
    rows = _ssh_sql(
        CHAT_DB,
        f"SELECT {WHEN} AS when_sent, m.is_from_me AS from_me, "
        "COALESCE(h.id, '') AS who, m.text AS text FROM message m "
        "LEFT JOIN handle h ON h.ROWID = m.handle_id "
        "WHERE m.text LIKE ? ESCAPE '\\' ORDER BY m.date DESC LIMIT ?",
        [pattern, n],
    )
    return {"ok": True, "messages": rows}


def _tool_imessage_chats(args: dict[str, Any]) -> dict[str, Any]:
    n = _limit(args, 20, 50)
    rows = _ssh_sql(
        CHAT_DB,
        "SELECT c.display_name AS name, c.chat_identifier AS identifier, "
        "datetime(MAX(m.date)/1000000000 + 978307200, 'unixepoch', 'localtime') AS last_active, "
        "COUNT(m.ROWID) AS message_count FROM chat c "
        "JOIN chat_message_join cmj ON cmj.chat_id = c.ROWID "
        "JOIN message m ON m.ROWID = cmj.message_id "
        "GROUP BY c.ROWID ORDER BY MAX(m.date) DESC LIMIT ?",
        [n],
    )
    return {"ok": True, "chats": rows}


def _tool_photos_recent(args: dict[str, Any]) -> dict[str, Any]:
    n = _limit(args, 20, 50)
    rows = _ssh_sql(
        PHOTOS_DB,
        "SELECT Z_PK AS id, "
        "datetime(ZDATECREATED + 978307200, 'unixepoch', 'localtime') AS taken, "
        "ZFILENAME AS filename, ZWIDTH AS width, ZHEIGHT AS height, "
        "ZKIND AS kind FROM ZASSET "
        "WHERE ZTRASHEDSTATE = 0 ORDER BY ZDATECREATED DESC LIMIT ?",
        [n],
    )
    return {"ok": True, "photos": rows}


def _fetch_from_mini(remote_path: str, allowed_roots: list[str]) -> dict[str, Any]:
    INBOX.mkdir(parents=True, exist_ok=True)
    try:
        os.chmod(INBOX, 0o700)
    except OSError:
        pass
    r = _ssh_python(
        _REMOTE_FETCH_SCRIPT,
        {"path": remote_path, "roots": allowed_roots, "max_bytes": MAX_FETCH_BYTES},
        timeout=120,
    )
    err = r.stderr.decode("utf-8", "replace").strip()
    if r.returncode != 0:
        if "ERR:ABSENT" in err:
            raise FileNotFoundError(remote_path)
        if "ERR:OUTSIDE_ALLOWED_ROOTS" in err:
            raise PermissionError("Refused: path is outside allowed Mac mini directories")
        if "ERR:TOO_LARGE" in err:
            raise RuntimeError(f"file too large to fetch (limit {MAX_FETCH_BYTES} bytes): {err}")
        raise RuntimeError(f"remote fetch failed: {err or f'exit {r.returncode}'}")
    data = r.stdout
    if len(data) > MAX_FETCH_BYTES:
        raise RuntimeError(f"file too large to fetch ({len(data)} bytes)")
    safe_name = _sanitize_local_filename(remote_path)
    dest = INBOX / f"{uuid.uuid4().hex[:8]}_{safe_name}"
    fd = os.open(dest, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    try:
        with os.fdopen(fd, "wb") as f:
            fd = -1
            f.write(data)
    finally:
        if fd >= 0:
            os.close(fd)
    return {"ok": True, "path": str(dest), "bytes": len(data)}


def _tool_photo_fetch(args: dict[str, Any]) -> dict[str, Any]:
    try:
        asset_id = int(args.get("id") or 0)
    except Exception:
        return {"ok": False, "error": "id must be an integer"}
    if asset_id <= 0:
        return {"ok": False, "error": "id is required"}
    rows = _ssh_sql(
        PHOTOS_DB,
        "SELECT ZFILENAME AS filename FROM ZASSET WHERE Z_PK = ?",
        [asset_id],
    )
    if not rows:
        return {"ok": False, "error": f"no photo with id {asset_id}"}
    filename = str(rows[0].get("filename") or "")
    if not filename or "/" in filename or "\\" in filename or ".." in filename or "\x00" in filename:
        return {"ok": False, "error": "invalid photo filename in catalog"}
    remote = f"{PHOTOS_ORIGINALS}/{filename[0]}/{filename}"
    try:
        out = _fetch_from_mini(remote, [PHOTOS_ORIGINALS])
    except FileNotFoundError:
        return {
            "ok": False,
            "error": (
                "That photo's original file is not on the Mac mini. The mini's "
                "Photos library is a metadata catalog (dates and names read "
                "fine); the image files themselves live in iCloud and on "
                "Jeff's phone. Send it from the phone app's photo library "
                "instead."
            ),
        }
    out["filename"] = filename
    return out


def _tool_files_search(args: dict[str, Any]) -> dict[str, Any]:
    query = str(args.get("query") or "").strip()
    if not query:
        return {"ok": False, "error": "query is required"}
    n = _limit(args, 30, 60)
    results: list[dict[str, Any]] = []
    # onyx local roots (pure Python walk — no shell/find pattern issues)
    q_low = query.lower()
    for sub in ("Documents", "Desktop", "Downloads"):
        root = Path.home() / sub
        if not root.is_dir():
            continue
        root_real = os.path.realpath(str(root))
        base_depth = root_real.rstrip(os.sep).count(os.sep)
        for dirpath, dirnames, filenames in os.walk(root_real, followlinks=False):
            depth = dirpath.rstrip(os.sep).count(os.sep) - base_depth
            dirnames[:] = [d for d in dirnames if not d.startswith(".")]
            if depth >= 4:
                dirnames[:] = []
            for fn in filenames:
                if q_low in fn.lower():
                    full = os.path.join(dirpath, fn)
                    try:
                        if os.path.islink(full) or not os.path.isfile(full):
                            continue
                        st = os.lstat(full)
                        import datetime as _dt
                        mod = _dt.datetime.fromtimestamp(st.st_mtime).strftime("%Y-%m-%d")
                        results.append(
                            {"machine": "onyx", "path": full, "bytes": int(st.st_size), "modified": mod}
                        )
                    except OSError:
                        continue
            if len(results) >= n * 2:
                break
    # mini roots via safe stdin-JSON remote python3
    r = _ssh_python(
        _REMOTE_SEARCH_SCRIPT,
        {"query": query, "limit": n, "roots": ALLOWED_MINI_FILE_ROOTS},
        timeout=40,
    )
    if r.returncode == 0 and r.stdout.strip():
        try:
            payload = json.loads(r.stdout.decode("utf-8", "replace"))
            for item in payload.get("files") or []:
                results.append(
                    {
                        "machine": "mac-mini",
                        "path": item.get("path", ""),
                        "bytes": int(item.get("bytes") or 0),
                        "modified": item.get("modified", ""),
                    }
                )
        except Exception:
            pass
    return {"ok": True, "files": results[:n], "total": len(results)}


def _tool_file_fetch(args: dict[str, Any]) -> dict[str, Any]:
    path = str(args.get("path") or "").strip()
    if not path or "\x00" in path:
        return {"ok": False, "error": "path is required"}
    norm = os.path.normpath(path)
    if not any(norm == root or norm.startswith(root + "/") for root in ALLOWED_MINI_FILE_ROOTS):
        return {
            "ok": False,
            "error": "file_fetch is confined to Mac mini Documents, Desktop, or Downloads paths",
        }
    return _fetch_from_mini(path, ALLOWED_MINI_FILE_ROOTS)


_DISPATCH = {
    "imessage_recent": _tool_imessage_recent,
    "imessage_search": _tool_imessage_search,
    "imessage_chats": _tool_imessage_chats,
    "photos_recent": _tool_photos_recent,
    "photo_fetch": _tool_photo_fetch,
    "files_search": _tool_files_search,
    "file_fetch": _tool_file_fetch,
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
                            "serverInfo": {"name": "modesty-personal-data", "version": "1.1.0"},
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
