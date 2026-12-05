#!/usr/bin/env python3
"""personal-data MCP for Modesty: Jeff's messages, photos, and files.

Zero-dependency stdio MCP (same plumbing as team_wiki_mcp.py). Runs on
onyx as jeffrey-watts; reaches the Mac mini over key-auth SSH
(watts@100.67.167.64), where Jeff's iMessage database and Photos
library live. Everything is read-only.

Lanes:
- Photos: Photos.sqlite reads fine over SSH today.
- Messages: chat.db exists and syncs, but macOS TCC denies SSH readers
  until Jeff grants Full Disk Access once (the tools return that exact
  instruction instead of a bare error).
- Files: filename search across onyx and the mini, with fetch of mini
  files into an onyx inbox Modesty can attach from.
"""
import json
import subprocess
import sys
from pathlib import Path
from typing import Any

MINI = "watts@100.67.167.64"
SSH_OPTS = ["-o", "BatchMode=yes", "-o", "ConnectTimeout=8"]
CHAT_DB = "/Users/watts/Library/Messages/chat.db"
PHOTOS_DB = "/Users/watts/Pictures/Photos Library.photoslibrary/database/Photos.sqlite"
PHOTOS_ORIGINALS = "/Users/watts/Pictures/Photos Library.photoslibrary/originals"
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
            "(Documents, Desktop, Downloads, home). Returns machine and path."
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


def _send(obj: dict[str, Any]) -> None:
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()


def _run(cmd: list[str], timeout: int = 45) -> subprocess.CompletedProcess:
    return subprocess.run(cmd, capture_output=True, timeout=timeout)


def _ssh_sql(db: str, sql: str) -> list[dict[str, Any]]:
    """Run a read-only sqlite query on the mini and return JSON rows.

    Note: ssh to the mini reports exit code 0 even when the remote
    command fails, so the remote shell echoes a sentinel with the real
    code and stderr is treated as authoritative.
    """
    remote = f"sqlite3 -readonly -json '{db}' \"{sql}\"; echo __SQLRC__$?"
    r = _run(["ssh", *SSH_OPTS, MINI, remote])
    err = r.stderr.decode("utf-8", "replace").strip()
    out = r.stdout.decode("utf-8", "replace").strip()
    rc: int | None = None
    if "__SQLRC__" in out:
        out, _, tail = out.rpartition("__SQLRC__")
        out = out.strip()
        try:
            rc = int(tail.strip())
        except Exception:
            rc = None
    if "authorization denied" in err or "unable to open" in err:
        raise RuntimeError(
            "macOS privacy (TCC) is blocking SSH access to this database. "
            "One-time fix for Jeff on the Mac mini: System Settings > "
            "Privacy & Security > Full Disk Access > add "
            "/usr/libexec/sshd-keygen-wrapper (press Cmd+Shift+G to type "
            "the path), toggle it on, then ask again."
        )
    if rc not in (0, None) or err:
        raise RuntimeError(f"mini sqlite failed: {err or f'exit {rc}'}")
    if not out:
        return []
    return json.loads(out)


def _limit(args: dict[str, Any], default: int, cap: int) -> int:
    try:
        n = int(args.get("limit") or default)
    except Exception:
        n = default
    return max(1, min(n, cap))


def _esc(value: str) -> str:
    return value.replace("'", "''")


WHEN = "datetime(m.date/1000000000 + 978307200, 'unixepoch', 'localtime')"


def _tool_imessage_recent(args: dict[str, Any]) -> dict[str, Any]:
    n = _limit(args, 20, 50)
    rows = _ssh_sql(
        CHAT_DB,
        f"SELECT {WHEN} AS when_sent, m.is_from_me AS from_me, "
        f"COALESCE(h.id, c.chat_identifier, '') AS who, "
        f"m.text AS text FROM message m "
        f"LEFT JOIN handle h ON h.ROWID = m.handle_id "
        f"LEFT JOIN chat_message_join cmj ON cmj.message_id = m.ROWID "
        f"LEFT JOIN chat c ON c.ROWID = cmj.chat_id "
        f"ORDER BY m.date DESC LIMIT {n}",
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
    like = _esc(query.replace("%", "").replace("_", ""))
    rows = _ssh_sql(
        CHAT_DB,
        f"SELECT {WHEN} AS when_sent, m.is_from_me AS from_me, "
        f"COALESCE(h.id, '') AS who, m.text AS text FROM message m "
        f"LEFT JOIN handle h ON h.ROWID = m.handle_id "
        f"WHERE m.text LIKE '%{like}%' ORDER BY m.date DESC LIMIT {n}",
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
        f"GROUP BY c.ROWID ORDER BY MAX(m.date) DESC LIMIT {n}",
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
        f"WHERE ZTRASHEDSTATE = 0 ORDER BY ZDATECREATED DESC LIMIT {n}",
    )
    return {"ok": True, "photos": rows}


def _fetch_from_mini(remote_path: str) -> dict[str, Any]:
    INBOX.mkdir(parents=True, exist_ok=True)
    name = remote_path.rsplit("/", 1)[-1] or "file"
    dest = INBOX / name
    r = _run(["scp", *SSH_OPTS, f"{MINI}:{remote_path}", str(dest)], timeout=120)
    if r.returncode != 0:
        raise RuntimeError(f"scp failed: {r.stderr.decode('utf-8', 'replace').strip()}")
    size = dest.stat().st_size
    if size > MAX_FETCH_BYTES:
        dest.unlink(missing_ok=True)
        raise RuntimeError(f"file too large to fetch ({size} bytes)")
    return {"ok": True, "path": str(dest), "bytes": size}


def _tool_photo_fetch(args: dict[str, Any]) -> dict[str, Any]:
    asset_id = int(args.get("id") or 0)
    if not asset_id:
        return {"ok": False, "error": "id is required"}
    rows = _ssh_sql(
        PHOTOS_DB,
        f"SELECT ZFILENAME AS filename FROM ZASSET WHERE Z_PK = {asset_id}",
    )
    if not rows:
        return {"ok": False, "error": f"no photo with id {asset_id}"}
    filename = rows[0]["filename"]
    remote = f"{PHOTOS_ORIGINALS}/{filename[0]}/{filename}"
    probe = _run(["ssh", *SSH_OPTS, MINI, f"test -f '{remote}' && echo PRESENT || echo ABSENT"])
    if b"PRESENT" not in probe.stdout:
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
    out = _fetch_from_mini(remote)
    out["filename"] = filename
    return out


def _tool_files_search(args: dict[str, Any]) -> dict[str, Any]:
    query = str(args.get("query") or "").strip()
    if not query:
        return {"ok": False, "error": "query is required"}
    n = _limit(args, 30, 60)
    results: list[dict[str, Any]] = []
    # onyx local roots
    home = str(Path.home())
    local = _run(
        ["find", home + "/Documents", home + "/Desktop", home + "/Downloads",
         "-maxdepth", "4", "-iname", f"*{query}*", "-type", "f",
         "-printf", "%p\t%s\t%TY-%Tm-%Td\n"],
        timeout=30,
    )
    for line in local.stdout.decode("utf-8", "replace").splitlines():
        parts = line.split("\t")
        if len(parts) == 3:
            results.append({"machine": "onyx", "path": parts[0],
                            "bytes": int(parts[1] or 0), "modified": parts[2]})
    # mini roots via ssh
    remote = (
        "find ~/Documents ~/Desktop ~/Downloads -maxdepth 4 -iname "
        + "'*" + _esc(query) + "*' -type f -exec stat -f '%N|%z|%Sm' "
        + "-t '%Y-%m-%d' {} \\; 2>/dev/null"
    )
    r = _run(["ssh", *SSH_OPTS, MINI, remote], timeout=40)
    for line in r.stdout.decode("utf-8", "replace").splitlines():
        parts = line.split("|")
        if len(parts) == 3:
            results.append({"machine": "mac-mini", "path": parts[0],
                            "bytes": int(parts[1] or 0), "modified": parts[2]})
    return {"ok": True, "files": results[:n], "total": len(results)}


def _tool_file_fetch(args: dict[str, Any]) -> dict[str, Any]:
    path = str(args.get("path") or "").strip()
    if not path.startswith("/Users/watts/"):
        return {"ok": False, "error": "file_fetch is for Mac mini paths from files_search"}
    return _fetch_from_mini(path)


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
                            "serverInfo": {"name": "modesty-personal-data", "version": "1.0.0"},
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
