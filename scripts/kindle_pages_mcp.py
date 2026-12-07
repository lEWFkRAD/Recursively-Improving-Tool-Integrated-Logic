#!/usr/bin/env python3
"""Zero-dependency MCP stdio bridge connecting Modesty to Jeff's Kindle Scribe Pages app (:8792)."""
from __future__ import annotations

import html as html_lib
import ipaddress
import json
import os
import re
import socket
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
from collections import Counter
from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import Any
from urllib.parse import urlparse

try:  # POSIX advisory locks; Windows falls back to msvcrt byte-range locks.
    import fcntl
except ImportError:  # pragma: no cover - exercised on Windows only
    fcntl = None  # type: ignore[assignment]
    import msvcrt

# Windows LK_LOCK retries ~10x over ~10s before raising OSError; POSIX flock
# blocks indefinitely. Poll so a contended journal never surfaces as a tool
# error, and fail loudly with a clear message once the wait is truly hopeless.
_LOCK_RETRY_SECS = 60.0
_LOCK_POLL_SECS = 0.05


def _lock_fd(fd: int, exclusive: bool) -> None:
    """Lock the journal lockfile. On Windows every lock is exclusive."""
    if fcntl is not None:
        fcntl.flock(fd, fcntl.LOCK_EX if exclusive else fcntl.LOCK_SH)
        return
    deadline = time.monotonic() + _LOCK_RETRY_SECS
    while True:
        try:
            os.lseek(fd, 0, os.SEEK_SET)
            msvcrt.locking(fd, msvcrt.LK_LOCK, 1)
            return
        except OSError:
            if time.monotonic() >= deadline:
                raise TimeoutError(
                    "journal lock busy for over "
                    f"{_LOCK_RETRY_SECS:.0f}s; another Modesty instance may be stuck"
                ) from None
            time.sleep(_LOCK_POLL_SECS)


def _unlock_fd(fd: int) -> None:
    """Release the journal lockfile. Never raises, so it is safe in finally."""
    if fcntl is not None:
        try:
            fcntl.flock(fd, fcntl.LOCK_UN)
        except OSError:
            pass
        return
    try:
        os.lseek(fd, 0, os.SEEK_SET)
        msvcrt.locking(fd, msvcrt.LK_UNLCK, 1)
    except OSError:
        pass


HOME = Path.home()
PORT = int(os.environ.get("DIARY_PORT") or "8792")
BASE_URL = f"http://127.0.0.1:{PORT}"
DATA_DIR = Path(os.environ.get("DIARY_DATA_DIR") or str(HOME / ".hermes" / "notebook" / "data"))
ENV_FILE = Path(os.environ.get("DIARY_ENV_FILE") or str(HOME / ".hermes" / "notebook-bridge-onyx.env"))
JOURNAL_DIR = Path(os.environ.get("MODESTY_JOURNAL_DIR") or str(HOME / "Notes" / "journal"))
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
    expected_revision: str | None = None,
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
    if expected_revision and expected_revision.strip():
        body["baseRevision"] = expected_revision.strip()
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


_JOURNAL_KINDS = frozenset({
    "checkin",
    "freeform",
    "cbt-reframe",
    "evening-winddown",
    "grounding",
    "weekly-review",
})
_WORKSHEET_TEMPLATES = frozenset({
    "daily-checkin",
    "cbt-reframe",
    "evening-winddown",
    "grounding-reset",
    "weekly-reflection",
})
_SESSION_ID_RE = re.compile(r"^[A-Za-z0-9._:-]{1,160}$")


def _journal_root() -> Path:
    env_dir = os.environ.get("MODESTY_JOURNAL_DIR", "").strip()
    root = Path(env_dir).expanduser() if env_dir else JOURNAL_DIR
    root.mkdir(parents=True, exist_ok=True)
    try:
        os.chmod(root, 0o700)
    except OSError:
        pass
    return root


def _ensure_private_file(path: Path) -> None:
    try:
        os.chmod(path, 0o600)
    except OSError:
        pass


def _clamp_score(val: Any, lo: float, hi: float, *, as_int: bool = True) -> int | float | None:
    if val is None or val == "":
        return None
    try:
        num = float(val)
    except (TypeError, ValueError) as exc:
        raise ValueError(f"Expected numeric score between {lo} and {hi}, got {val!r}") from exc
    if num < lo or num > hi:
        raise ValueError(f"Score {num} out of range [{lo}, {hi}]")
    return int(round(num)) if as_int else round(num, 1)


def _clean_tag_list(raw: Any, limit: int = 12) -> list[str]:
    if raw is None:
        return []
    if isinstance(raw, str):
        items = [p.strip() for p in re.split(r"[,;\n]+", raw)]
    elif isinstance(raw, list):
        items = [str(x).strip() for x in raw]
    else:
        return []
    out: list[str] = []
    seen: set[str] = set()
    for item in items:
        cleaned = re.sub(r"\s+", " ", item.lstrip("#")).strip()[:64]
        low = cleaned.lower()
        if cleaned and low not in seen:
            seen.add(low)
            out.append(cleaned)
        if len(out) >= limit:
            break
    return out


def _append_private_text(path: Path, text: str) -> bool:
    """Atomically create (0600) and append text under caller's flock. Returns True if file was empty."""
    fd = os.open(str(path), os.O_CREAT | os.O_APPEND | os.O_WRONLY, 0o600)
    try:
        was_empty = os.fstat(fd).st_size == 0
        with os.fdopen(fd, "a", encoding="utf-8") as f:
            fd = -1
            f.write(text)
            f.flush()
            os.fsync(f.fileno())
    finally:
        if fd >= 0:
            os.close(fd)
    _ensure_private_file(path)
    return was_empty


def _load_journal_entries() -> list[dict[str, Any]]:
    root = _journal_root()
    jsonl = root / "entries.jsonl"
    if not jsonl.exists():
        return []
    lock_path = root / ".journal.lock"
    lfd = os.open(str(lock_path), os.O_CREAT | os.O_RDWR, 0o600)
    try:
        _lock_fd(lfd, exclusive=False)
        raw_lines = jsonl.read_text(encoding="utf-8", errors="replace").splitlines()
    finally:
        _unlock_fd(lfd)
        os.close(lfd)
    entries: list[dict[str, Any]] = []
    for raw_line in raw_lines:
        line = raw_line.strip()
        if not line:
            continue
        try:
            obj = json.loads(line)
            if isinstance(obj, dict):
                entries.append(obj)
        except Exception:
            continue
    return entries


def _parse_entry_dt(entry: dict[str, Any]) -> datetime:
    ts = str(entry.get("timestamp") or entry.get("date") or "").strip()
    if ts:
        try:
            if ts.endswith("Z"):
                ts = ts[:-1] + "+00:00"
            dt = datetime.fromisoformat(ts)
            if dt.tzinfo is None:
                dt = dt.replace(tzinfo=timezone.utc)
            return dt.astimezone(timezone.utc)
        except ValueError:
            pass
    return datetime.fromtimestamp(0, tz=timezone.utc)


def _journal_log(args: dict[str, Any]) -> dict[str, Any]:
    entry_text = str(args.get("entry_text") or args.get("text") or "").strip()
    if not entry_text:
        raise ValueError("entry_text is required")
    kind = str(args.get("kind") or "checkin").strip().lower()
    if kind not in _JOURNAL_KINDS:
        raise ValueError(f"Unsupported journal kind {kind!r} (allowed: {sorted(_JOURNAL_KINDS)})")

    now_local = datetime.now().astimezone()
    date_str = str(args.get("date") or now_local.strftime("%Y-%m-%d")).strip()
    if not re.match(r"^\d{4}-\d{2}-\d{2}$", date_str):
        raise ValueError("date must be formatted as YYYY-MM-DD")

    record: dict[str, Any] = {
        "id": f"jrn_{now_local.strftime('%Y%m%d_%H%M%S')}_{uuid.uuid4().hex[:6]}",
        "date": date_str,
        "timestamp": now_local.isoformat(timespec="seconds"),
        "kind": kind,
        "mood": _clamp_score(args.get("mood"), 1, 5, as_int=True),
        "energy": _clamp_score(args.get("energy"), 1, 5, as_int=True),
        "anxiety": _clamp_score(args.get("anxiety"), 1, 5, as_int=True),
        "sleep_hours": _clamp_score(args.get("sleep_hours"), 0, 24, as_int=False),
        "themes": _clean_tag_list(args.get("themes")),
        "triggers": _clean_tag_list(args.get("triggers")),
        "wins": _clean_tag_list(args.get("wins")),
        "entry_text": entry_text[:12000],
        "ai_reflection": str(args.get("ai_reflection") or "").strip()[:6000],
        "next_step": str(args.get("next_step") or "").strip()[:1000],
        "source_session_id": str(args.get("source_session_id") or "").strip()[:160],
    }

    root = _journal_root()
    jsonl_path = root / "entries.jsonl"
    md_path = root / f"{date_str}.md"
    lock_path = root / ".journal.lock"
    metrics: list[str] = []
    if record["mood"] is not None:
        metrics.append(f"Mood: {record['mood']}/5")
    if record["energy"] is not None:
        metrics.append(f"Energy: {record['energy']}/5")
    if record["anxiety"] is not None:
        metrics.append(f"Anxiety: {record['anxiety']}/5")
    if record["sleep_hours"] is not None:
        metrics.append(f"Sleep: {record['sleep_hours']}h")

    body_lines: list[str] = [f"## {now_local.strftime('%H:%M')} · {kind}"]
    if metrics:
        body_lines.append(f"- **Check-in:** {' · '.join(metrics)}")
    if record["themes"]:
        body_lines.append(f"- **Themes:** {', '.join(record['themes'])}")
    if record["triggers"]:
        body_lines.append(f"- **Triggers:** {', '.join(record['triggers'])}")
    if record["wins"]:
        body_lines.append(f"- **Wins:** {', '.join(record['wins'])}")
    body_lines.append("")
    body_lines.append(record["entry_text"])
    if record["ai_reflection"]:
        body_lines.append("")
        body_lines.append(f"> **Reflection:** {record['ai_reflection']}")
    if record["next_step"]:
        body_lines.append("")
        body_lines.append(f"- **Small step:** {record['next_step']}")
    body_lines.append("\n---\n")
    entry_block = "\n".join(body_lines)

    lfd = os.open(str(lock_path), os.O_CREAT | os.O_RDWR, 0o600)
    try:
        _lock_fd(lfd, exclusive=True)
        _append_private_text(jsonl_path, json.dumps(record, ensure_ascii=False) + "\n")
        # Open Markdown with 0600 and check size under exclusive lock to prevent duplicate day headers
        mfd = os.open(str(md_path), os.O_CREAT | os.O_APPEND | os.O_WRONLY, 0o600)
        try:
            is_new_day = os.fstat(mfd).st_size == 0
            with os.fdopen(mfd, "a", encoding="utf-8") as mf:
                mfd = -1
                if is_new_day:
                    mf.write(f"# Journal — {date_str}\n\n")
                mf.write(entry_block)
                mf.flush()
                os.fsync(mf.fileno())
        finally:
            if mfd >= 0:
                os.close(mfd)
        _ensure_private_file(md_path)
    finally:
        _unlock_fd(lfd)
        os.close(lfd)

    return {
        "ok": True,
        "entry": record,
        "markdown_path": str(md_path),
        "private_no_rsi": True,
    }


def _journal_recent(args: dict[str, Any]) -> dict[str, Any]:
    days = max(1, min(365, int(args.get("days") or 14)))
    limit = max(1, min(100, int(args.get("limit") or 15)))
    theme_filter = str(args.get("theme") or "").strip().lower()
    kind_filter = str(args.get("kind") or "").strip().lower()
    query = str(args.get("query") or "").strip().lower()

    cutoff = datetime.now(timezone.utc) - timedelta(days=days)
    entries = _load_journal_entries()
    matched: list[dict[str, Any]] = []
    for entry in reversed(entries):
        if _parse_entry_dt(entry) < cutoff:
            continue
        if kind_filter and str(entry.get("kind") or "").lower() != kind_filter:
            continue
        if theme_filter:
            themes = [str(t).lower() for t in (entry.get("themes") or [])]
            if not any(theme_filter in t for t in themes):
                continue
        if query:
            haystack = " ".join([
                str(entry.get("entry_text") or ""),
                str(entry.get("ai_reflection") or ""),
                str(entry.get("next_step") or ""),
                " ".join(str(x) for x in (entry.get("themes") or [])),
                " ".join(str(x) for x in (entry.get("triggers") or [])),
                " ".join(str(x) for x in (entry.get("wins") or [])),
            ]).lower()
            if query not in haystack:
                continue
        matched.append(entry)
        if len(matched) >= limit:
            break
    return {
        "ok": True,
        "days": days,
        "count": len(matched),
        "entries": matched,
    }


def _compute_streak_days(dates: set[str]) -> int:
    if not dates:
        return 0
    today = datetime.now().astimezone().date()
    cur = today if today.isoformat() in dates else (today - timedelta(days=1))
    streak = 0
    while cur.isoformat() in dates:
        streak += 1
        cur -= timedelta(days=1)
    return streak


def _avg_and_delta(vals: list[float]) -> dict[str, Any]:
    if not vals:
        return {"avg": None, "count": 0, "trend": None}
    avg = round(sum(vals) / len(vals), 2)
    trend = None
    if len(vals) >= 4:
        mid = len(vals) // 2
        first_avg = sum(vals[:mid]) / mid
        second_avg = sum(vals[mid:]) / (len(vals) - mid)
        delta = round(second_avg - first_avg, 2)
        trend = "up" if delta >= 0.25 else ("down" if delta <= -0.25 else "steady")
    return {"avg": avg, "count": len(vals), "trend": trend}


def _journal_summary(args: dict[str, Any]) -> dict[str, Any]:
    days = max(1, min(365, int(args.get("days") or 14)))
    cutoff = datetime.now(timezone.utc) - timedelta(days=days)
    all_entries = _load_journal_entries()
    recent = [e for e in all_entries if _parse_entry_dt(e) >= cutoff]
    recent.sort(key=_parse_entry_dt)

    moods: list[float] = []
    energies: list[float] = []
    anxieties: list[float] = []
    sleeps: list[float] = []
    theme_counts: Counter[str] = Counter()
    trigger_counts: Counter[str] = Counter()
    wins: list[dict[str, str]] = []
    timeline: list[dict[str, Any]] = []
    all_dates = {str(e.get("date") or "") for e in all_entries if e.get("date")}

    for e in recent:
        if e.get("mood") is not None:
            moods.append(float(e["mood"]))
        if e.get("energy") is not None:
            energies.append(float(e["energy"]))
        if e.get("anxiety") is not None:
            anxieties.append(float(e["anxiety"]))
        if e.get("sleep_hours") is not None:
            sleeps.append(float(e["sleep_hours"]))
        for t in e.get("themes") or []:
            theme_counts[str(t).lower()] += 1
        for tr in e.get("triggers") or []:
            trigger_counts[str(tr).lower()] += 1
        for w in e.get("wins") or []:
            wins.append({"date": str(e.get("date") or ""), "win": str(w)})
        timeline.append({
            "date": str(e.get("date") or ""),
            "kind": str(e.get("kind") or ""),
            "mood": e.get("mood"),
            "energy": e.get("energy"),
            "anxiety": e.get("anxiety"),
            "sleep_hours": e.get("sleep_hours"),
        })

    return {
        "ok": True,
        "window_days": days,
        "entry_count": len(recent),
        "active_days": len({str(e.get("date") or "") for e in recent if e.get("date")}),
        "current_streak_days": _compute_streak_days(all_dates),
        "mood": _avg_and_delta(moods),
        "energy": _avg_and_delta(energies),
        "anxiety": _avg_and_delta(anxieties),
        "sleep_hours": _avg_and_delta(sleeps),
        "top_themes": [{"theme": k, "count": v} for k, v in theme_counts.most_common(8)],
        "top_triggers": [{"trigger": k, "count": v} for k, v in trigger_counts.most_common(8)],
        "recent_wins": wins[-8:],
        "timeline": timeline[-30:],
    }


def _esc(text: Any) -> str:
    return html_lib.escape(str(text or ""), quote=True)


def _lined_box(region: str, heading: str, hint: str = "", rows: int = 5) -> str:
    lines_html = "".join('<div class="rule-line"></div>' for _ in range(max(2, min(14, rows))))
    hint_html = f'<div class="hint">{_esc(hint)}</div>' if hint else ""
    return (
        f'<section class="box" data-live-region="{_esc(region)}">'
        f'<div class="box-head"><h2>{_esc(heading)}</h2>{hint_html}</div>'
        f'<div class="lines">{lines_html}</div>'
        "</section>"
    )


def _scale_row(region: str, label: str, lo_label: str, hi_label: str) -> str:
    dots = "".join(
        f'<span class="scale-dot" data-live-region="{_esc(region)}-{i}">{i}</span>'
        for i in range(1, 6)
    )
    return (
        f'<div class="scale-row" data-live-region="{_esc(region)}">'
        f'<div class="scale-label">{_esc(label)}</div>'
        f'<div class="scale-ends"><span>{_esc(lo_label)}</span><div class="scale-dots">{dots}</div><span>{_esc(hi_label)}</span></div>'
        "</div>"
    )


def _journal_base_css() -> str:
    return """
:root { --live-paper: #fbfaf4; --live-ink: #111; --live-line: #8f897c; --live-soft: #eee9dc; }
* { box-sizing: border-box; }
html, body { margin: 0; padding: 0; background: var(--live-paper); color: var(--live-ink); }
body { font-family: Georgia, "Times New Roman", serif; line-height: 1.42; padding: 28px 34px 40px; max-width: 960px; margin: 0 auto; }
header.top { border-bottom: 2px solid var(--live-ink); padding-bottom: 12px; margin-bottom: 18px; display: flex; justify-content: space-between; align-items: baseline; gap: 16px; }
header.top h1 { margin: 0; font-size: 26px; letter-spacing: 0.01em; font-weight: 700; }
.meta { font-family: system-ui, -apple-system, sans-serif; font-size: 13px; letter-spacing: 0.06em; text-transform: uppercase; opacity: 0.85; }
.kicker { font-family: system-ui, -apple-system, sans-serif; font-size: 12px; text-transform: uppercase; letter-spacing: 0.09em; margin-bottom: 4px; }
.callout { border: 1.5px solid var(--live-ink); background: var(--live-soft); padding: 12px 16px; margin: 0 0 18px; border-radius: 6px; font-size: 16px; }
.callout strong { font-family: system-ui, -apple-system, sans-serif; font-size: 12px; text-transform: uppercase; letter-spacing: 0.08em; display: block; margin-bottom: 4px; }
.scales { border: 1.5px solid var(--live-ink); border-radius: 6px; padding: 12px 16px; margin-bottom: 18px; }
.scale-row { display: flex; align-items: center; justify-content: space-between; gap: 12px; padding: 7px 0; border-bottom: 1px solid var(--live-line); }
.scale-row:last-child { border-bottom: none; }
.scale-label { font-family: system-ui, -apple-system, sans-serif; font-weight: 700; font-size: 14px; min-width: 112px; }
.scale-ends { display: flex; align-items: center; gap: 12px; font-size: 13px; flex: 1; justify-content: flex-end; }
.scale-dots { display: flex; gap: 10px; }
.scale-dot { display: inline-flex; align-items: center; justify-content: center; width: 32px; height: 32px; border: 2px solid var(--live-ink); border-radius: 50%; font-family: system-ui, sans-serif; font-weight: 700; font-size: 15px; }
.box { border: 1.5px solid var(--live-ink); border-radius: 6px; padding: 12px 16px 14px; margin-bottom: 16px; }
.box-head { display: flex; justify-content: space-between; align-items: baseline; gap: 10px; margin-bottom: 6px; }
.box h2 { margin: 0; font-size: 17px; font-weight: 700; }
.hint { font-size: 13px; font-style: italic; opacity: 0.85; }
.rule-line { height: 38px; border-bottom: 1px solid var(--live-line); }
.two-col { display: grid; grid-template-columns: 1fr 1fr; gap: 14px; }
.metrics-grid { display: grid; grid-template-columns: repeat(4, 1fr); gap: 10px; margin-bottom: 16px; }
.metric-card { border: 1.5px solid var(--live-ink); border-radius: 6px; padding: 10px 12px; text-align: center; }
.metric-val { font-size: 24px; font-weight: 700; line-height: 1.15; }
.metric-lbl { font-family: system-ui, sans-serif; font-size: 11px; text-transform: uppercase; letter-spacing: 0.07em; margin-top: 4px; }
.chip-row { display: flex; flex-wrap: wrap; gap: 8px; margin-top: 6px; }
.chip { border: 1.5px solid var(--live-ink); border-radius: 999px; padding: 3px 11px; font-family: system-ui, sans-serif; font-size: 13px; }
.chart-wrap { border: 1.5px solid var(--live-ink); border-radius: 6px; padding: 12px 16px; margin-bottom: 16px; }
.footer-note { margin-top: 12px; font-family: system-ui, sans-serif; font-size: 12px; opacity: 0.8; display: flex; justify-content: space-between; border-top: 1px solid var(--live-line); padding-top: 8px; }
"""


def _render_worksheet_html(
    template: str,
    *,
    title: str = "",
    date_label: str = "",
    custom_prompt: str = "",
    prior_context: str = "",
    reflection_note: str = "",
) -> tuple[str, str]:
    tpl = template.strip().lower()
    if tpl not in _WORKSHEET_TEMPLATES:
        raise ValueError(f"Unknown worksheet template {tpl!r} (allowed: {sorted(_WORKSHEET_TEMPLATES)})")

    now_local = datetime.now().astimezone()
    date_str = date_label.strip() or now_local.strftime("%A, %b %d, %Y")
    titles = {
        "daily-checkin": "Daily Check-In",
        "cbt-reframe": "CBT Thought Record",
        "evening-winddown": "Evening Wind-Down",
        "grounding-reset": "Grounding Reset",
        "weekly-reflection": "Weekly Reflection",
    }
    page_title = title.strip() or f"{titles[tpl]} — {date_str}"

    top_notes: list[str] = []
    if prior_context.strip():
        top_notes.append(
            f'<div class="callout" data-live-region="prior-context"><strong>Thread Continuity</strong>{_esc(prior_context.strip())}</div>'
        )
    if custom_prompt.strip():
        top_notes.append(
            f'<div class="callout" data-live-region="focus-prompt"><strong>Prompt to Sit With</strong>{_esc(custom_prompt.strip())}</div>'
        )
    if reflection_note.strip():
        top_notes.append(
            f'<div class="callout" data-live-region="ai-reflection"><strong>Modesty Reflection</strong>{_esc(reflection_note.strip())}</div>'
        )

    if tpl == "daily-checkin":
        body_html = (
            '<div class="scales" data-live-region="checkin-scales">'
            + _scale_row("mood-scale", "Mood", "heavy", "steady")
            + _scale_row("energy-scale", "Energy", "drained", "charged")
            + _scale_row("tension-scale", "Tension", "calm", "wired")
            + '<div class="scale-row" data-live-region="sleep-hours"><div class="scale-label">Sleep (hrs)</div>'
            + '<div class="scale-ends"><span>Write hours: _______________</span></div></div>'
            + "</div>"
            + _lined_box("whats-on-my-mind", "What is loudest or heaviest on my mind?", "No filter — handwriting is private", rows=6)
            + _lined_box("values-and-step", "One small, workable step that matters today", "Keep it kind and concrete", rows=4)
        )
    elif tpl == "cbt-reframe":
        body_html = (
            _lined_box("situation", "1. Situation", "What happened, briefly and factually?", rows=3)
            + _lined_box("automatic-thought", "2. Automatic Thought & Emotion (0–100%)", "What story is my mind telling right now?", rows=4)
            + '<div class="two-col">'
            + _lined_box("evidence-for", "3a. Facts Supporting It", "Observable facts only", rows=4)
            + _lined_box("evidence-against", "3b. Facts Against / Missing Context", "What would I tell a close friend?", rows=4)
            + "</div>"
            + _lined_box("balanced-reframe", "4. Balanced Perspective & Next Step", "More grounded, not forced positivity", rows=4)
        )
    elif tpl == "evening-winddown":
        body_html = (
            '<div class="scales" data-live-region="evening-scales">'
            + _scale_row("evening-mood", "Day Overall", "rough", "good")
            + _scale_row("evening-tension", "Mind Quietness", "racing", "settled")
            + "</div>"
            + '<div class="two-col">'
            + _lined_box("what-drained", "What drained me today?", "", rows=4)
            + _lined_box("what-helped", "What steadied or helped me?", "", rows=4)
            + "</div>"
            + _lined_box("park-for-tomorrow", "Thoughts to park until tomorrow", "Get them out of your head onto ink", rows=5)
            + _lined_box("small-win", "One small win or thing I'm glad I handled", "", rows=3)
        )
    elif tpl == "grounding-reset":
        breath_svg = (
            '<div class="chart-wrap" data-live-region="box-breathing">'
            '<div class="box-head"><h2>Box Breathing (4 · 4 · 4 · 4)</h2><div class="hint">Trace the square slowly with your stylus</div></div>'
            '<svg viewBox="0 0 640 160" width="100%" height="145" xmlns="http://www.w3.org/2000/svg">'
            '<rect x="190" y="28" width="260" height="104" fill="none" stroke="currentColor" stroke-width="2.5" rx="8"/>'
            '<text x="320" y="20" text-anchor="middle" font-size="14" font-family="sans-serif" fill="currentColor">INHALE · 4s  →</text>'
            '<text x="466" y="84" text-anchor="start" font-size="14" font-family="sans-serif" fill="currentColor">HOLD · 4s ↓</text>'
            '<text x="320" y="150" text-anchor="middle" font-size="14" font-family="sans-serif" fill="currentColor">←  EXHALE · 4s</text>'
            '<text x="174" y="84" text-anchor="end" font-size="14" font-family="sans-serif" fill="currentColor">↑ HOLD · 4s</text>'
            "</svg></div>"
        )
        body_html = (
            breath_svg
            + _lined_box("sensory-grounding", "Right Now: 3 Things I See · 2 I Feel · 1 I Hear", "Anchor in the room, not the spiral", rows=4)
            + '<div class="two-col">'
            + _lined_box("in-my-control", "In My Control (next hour)", "", rows=4)
            + _lined_box("not-in-control", "Not In My Control (can set down)", "", rows=4)
            + "</div>"
            + _lined_box("next-15-min", "One gentle thing for the next 15 minutes", "", rows=3)
        )
    else:  # weekly-reflection
        body_html = (
            _lined_box("week-heavy", "What felt heaviest this week?", "", rows=4)
            + _lined_box("week-aligned", "Where did I feel most like myself / aligned with my values?", "", rows=4)
            + _lined_box("week-patterns", "Patterns I noticed (sleep, stress, habits, people)", "", rows=4)
            + _lined_box("next-week-experiment", "One small experiment for next week", "", rows=4)
        )

    doc = (
        "<!doctype html>\n<html lang=\"en\">\n<head>\n"
        "<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n"
        f"<title>{_esc(page_title)}</title>\n<style>{_journal_base_css()}</style>\n</head>\n<body>\n"
        f'<header class="top"><div><div class="kicker">Private Journal · Personal Scope</div><h1>{_esc(titles[tpl])}</h1></div>'
        f'<div class="meta">{_esc(date_str)}</div></header>\n'
        + "".join(top_notes)
        + body_html
        + '<footer class="footer-note"><span>Write with stylus, then Send to reflect with Modesty</span><span>no_rsi_export · private</span></footer>\n'
        "</body>\n</html>"
    )
    return page_title, doc


def _render_sparkline_svg(timeline: list[dict[str, Any]]) -> str:
    pts = [p for p in timeline if p.get("mood") is not None or p.get("energy") is not None][-14:]
    if len(pts) < 2:
        return '<div class="hint">Log at least 2 check-ins with mood/energy scores to plot your trend line.</div>'
    w, h = 760, 150
    pad_l, pad_r, pad_t, pad_b = 42, 20, 16, 28
    span_x = w - pad_l - pad_r
    span_y = h - pad_t - pad_b

    def _xy(idx: int, val: float) -> tuple[float, float]:
        x = pad_l + (span_x * idx / max(1, len(pts) - 1))
        y = pad_t + span_y * (1.0 - (max(1.0, min(5.0, val)) - 1.0) / 4.0)
        return round(x, 1), round(y, 1)

    grid_lines = []
    for level in (1, 3, 5):
        _, gy = _xy(0, float(level))
        grid_lines.append(
            f'<line x1="{pad_l}" y1="{gy}" x2="{w - pad_r}" y2="{gy}" stroke="currentColor" stroke-opacity="0.25" stroke-dasharray="4 4"/>'
            f'<text x="{pad_l - 8}" y="{gy + 4}" text-anchor="end" font-size="11" font-family="sans-serif" fill="currentColor">{level}</text>'
        )

    mood_coords = [_xy(i, float(p["mood"])) for i, p in enumerate(pts) if p.get("mood") is not None]
    energy_coords = [_xy(i, float(p["energy"])) for i, p in enumerate(pts) if p.get("energy") is not None]

    parts: list[str] = [f'<svg viewBox="0 0 {w} {h}" width="100%" height="150" xmlns="http://www.w3.org/2000/svg">']
    parts.extend(grid_lines)
    if len(mood_coords) >= 2:
        poly = " ".join(f"{x},{y}" for x, y in mood_coords)
        parts.append(f'<polyline fill="none" stroke="currentColor" stroke-width="3" points="{poly}"/>')
    for x, y in mood_coords:
        parts.append(f'<circle cx="{x}" cy="{y}" r="4.5" fill="currentColor"/>')
    if len(energy_coords) >= 2:
        poly = " ".join(f"{x},{y}" for x, y in energy_coords)
        parts.append(f'<polyline fill="none" stroke="currentColor" stroke-width="2" stroke-dasharray="6 4" points="{poly}"/>')
    for x, y in energy_coords:
        parts.append(f'<rect x="{x - 3.5}" y="{y - 3.5}" width="7" height="7" fill="var(--live-paper)" stroke="currentColor" stroke-width="1.8"/>')

    # First & last date labels
    first_d = _esc(str(pts[0].get("date") or ""))
    last_d = _esc(str(pts[-1].get("date") or ""))
    parts.append(f'<text x="{pad_l}" y="{h - 6}" font-size="11" font-family="sans-serif" fill="currentColor">{first_d}</text>')
    parts.append(f'<text x="{w - pad_r}" y="{h - 6}" text-anchor="end" font-size="11" font-family="sans-serif" fill="currentColor">{last_d}</text>')
    parts.append("</svg>")
    return "".join(parts)


def _render_digest_html(
    summary: dict[str, Any],
    *,
    title: str = "",
    reflection_summary: str = "",
    questions: list[str] | None = None,
) -> tuple[str, str]:
    days = int(summary.get("window_days") or 7)
    now_local = datetime.now().astimezone()
    page_title = title.strip() or f"{days}-Day Reflection Digest — {now_local.strftime('%b %d, %Y')}"

    def _fmt_metric(obj: dict[str, Any], suffix: str = "") -> str:
        val = obj.get("avg")
        if val is None:
            return "—"
        arrow = {"up": " ↑", "down": " ↓", "steady": " →"}.get(obj.get("trend") or "", "")
        return f"{val}{suffix}{arrow}"

    metrics_html = (
        '<div class="metrics-grid" data-live-region="digest-metrics">'
        f'<div class="metric-card"><div class="metric-val">{summary.get("entry_count", 0)}</div><div class="metric-lbl">Entries ({days}d)</div></div>'
        f'<div class="metric-card"><div class="metric-val">{_fmt_metric(summary.get("mood") or {}, "/5")}</div><div class="metric-lbl">Avg Mood</div></div>'
        f'<div class="metric-card"><div class="metric-val">{_fmt_metric(summary.get("energy") or {}, "/5")}</div><div class="metric-lbl">Avg Energy</div></div>'
        f'<div class="metric-card"><div class="metric-val">{_fmt_metric(summary.get("sleep_hours") or {}, "h")}</div><div class="metric-lbl">Avg Sleep</div></div>'
        "</div>"
    )

    chart_html = (
        '<div class="chart-wrap" data-live-region="mood-energy-chart">'
        '<div class="box-head"><h2>Mood (solid) &amp; Energy (dashed)</h2>'
        f'<div class="hint">Streak: {summary.get("current_streak_days", 0)}d</div></div>'
        + _render_sparkline_svg(summary.get("timeline") or [])
        + "</div>"
    )

    themes = summary.get("top_themes") or []
    triggers = summary.get("top_triggers") or []
    wins = summary.get("recent_wins") or []
    chips_themes = "".join(
        f'<span class="chip">{_esc(t["theme"])} ({t["count"]})</span>' for t in themes
    ) or '<span class="hint">No themes tagged yet</span>'
    chips_triggers = "".join(
        f'<span class="chip">{_esc(t["trigger"])} ({t["count"]})</span>' for t in triggers
    ) or '<span class="hint">No triggers tagged yet</span>'
    wins_list = "".join(
        f'<li><strong>{_esc(w.get("date"))}:</strong> {_esc(w.get("win"))}</li>' for w in wins[-5:]
    )

    patterns_html = (
        '<div class="two-col">'
        f'<div class="box" data-live-region="recurring-themes"><h2>Recurring Themes</h2><div class="chip-row">{chips_themes}</div></div>'
        f'<div class="box" data-live-region="recurring-triggers"><h2>Recurring Triggers</h2><div class="chip-row">{chips_triggers}</div></div>'
        "</div>"
    )
    if wins_list:
        patterns_html += (
            f'<div class="box" data-live-region="recent-wins"><h2>Recent Wins Worth Keeping</h2><ul style="margin:6px 0 0 18px;padding:0;">{wins_list}</ul></div>'
        )

    narrative_html = ""
    if reflection_summary.strip():
        narrative_html = (
            f'<div class="callout" data-live-region="narrative-reflection"><strong>Grounded Synthesis</strong>{_esc(reflection_summary.strip())}</div>'
        )

    qs = [q.strip() for q in (questions or []) if str(q).strip()][:3]
    if not qs:
        qs = [
            "Looking at these patterns, what stands out or surprises you?",
            "What is one small adjustment that would make next week 10% steadier?",
        ]
    q_blocks = "".join(
        _lined_box(f"digest-question-{idx + 1}", f"Q{idx + 1}. {q}", rows=4)
        for idx, q in enumerate(qs)
    )

    doc = (
        "<!doctype html>\n<html lang=\"en\">\n<head>\n"
        "<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n"
        f"<title>{_esc(page_title)}</title>\n<style>{_journal_base_css()}</style>\n</head>\n<body>\n"
        f'<header class="top"><div><div class="kicker">Private Longitudinal Review · Personal Scope</div><h1>{_esc(page_title)}</h1></div>'
        f'<div class="meta">{days}-Day Window</div></header>\n'
        + metrics_html
        + chart_html
        + narrative_html
        + patterns_html
        + q_blocks
        + '<footer class="footer-note"><span>Handwrite your thoughts on this digest and Send to continue</span><span>no_rsi_export · private</span></footer>\n'
        "</body>\n</html>"
    )
    return page_title, doc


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
    {
        "name": "kindle_sessions_list",
        "description": "List recent Kindle Scribe notebook/Paper sessions from the bridge (:8792) so Modesty can review past handwritten diary entries.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "limit": {"type": "integer", "description": "Max sessions to return (default 15, max 50)"},
                "query": {"type": "string", "description": "Optional case-insensitive title filter"},
            },
        },
    },
    {
        "name": "kindle_session_read",
        "description": "Read a specific Kindle Scribe notebook session's messages and handwriting transcriptions from the bridge (:8792).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "session_id": {"type": "string", "description": "Kindle notebook session ID from kindle_sessions_list"},
                "max_messages": {"type": "integer", "description": "Max recent messages to include (default 24, max 100)"},
            },
            "required": ["session_id"],
        },
    },
    {
        "name": "kindle_journal_log",
        "description": "Privately log a structured mental-health journal entry to ~/Notes/journal/ (entries.jsonl + daily YYYY-MM-DD.md with 0600 permissions; personal scope, no RSI export).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "entry_text": {"type": "string", "description": "Core journal entry or transcribed handwritten reflection"},
                "kind": {
                    "type": "string",
                    "description": "Entry type: checkin, freeform, cbt-reframe, evening-winddown, grounding, or weekly-review",
                },
                "date": {"type": "string", "description": "Optional YYYY-MM-DD date (defaults to today)"},
                "mood": {"type": "integer", "description": "Optional mood score 1-5"},
                "energy": {"type": "integer", "description": "Optional energy score 1-5"},
                "anxiety": {"type": "integer", "description": "Optional tension/anxiety score 1-5"},
                "sleep_hours": {"type": "number", "description": "Optional sleep hours (0-24)"},
                "themes": {"type": "array", "items": {"type": "string"}, "description": "Short theme tags (e.g. work-stress, focus, connection)"},
                "triggers": {"type": "array", "items": {"type": "string"}, "description": "Observed stressors or triggers"},
                "wins": {"type": "array", "items": {"type": "string"}, "description": "Small wins, coping actions, or gratitude items"},
                "ai_reflection": {"type": "string", "description": "Brief grounded reflection shared with the user"},
                "next_step": {"type": "string", "description": "One small workable step chosen by the user"},
                "source_session_id": {"type": "string", "description": "Optional originating Kindle/Modesty session ID"},
            },
            "required": ["entry_text"],
        },
    },
    {
        "name": "kindle_journal_recent",
        "description": "Read recent private mental-health journal entries from ~/Notes/journal/, optionally filtered by days, kind, theme, or search query.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "days": {"type": "integer", "description": "Lookback window in days (default 14, max 365)"},
                "limit": {"type": "integer", "description": "Max entries to return (default 15, max 100)"},
                "kind": {"type": "string", "description": "Optional kind filter (checkin, cbt-reframe, etc.)"},
                "theme": {"type": "string", "description": "Optional theme tag substring filter"},
                "query": {"type": "string", "description": "Optional case-insensitive full-text filter"},
            },
        },
    },
    {
        "name": "kindle_journal_summary",
        "description": "Compute private longitudinal mental-health trends from ~/Notes/journal/ (mood/energy/anxiety/sleep averages & trends, streak, recurring themes, triggers, wins, and timeline).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "days": {"type": "integer", "description": "Lookback window in days (default 14, max 365)"},
            },
        },
    },
    {
        "name": "kindle_journal_worksheet",
        "description": "Render and publish a calm, stylus-friendly monochrome e-ink mental-health journaling worksheet to Jeff's Kindle Scribe Live Page with semantic DOM anchors for send-back reflection.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "template": {
                    "type": "string",
                    "description": "Worksheet template: daily-checkin, cbt-reframe, evening-winddown, grounding-reset, or weekly-reflection",
                },
                "title": {"type": "string", "description": "Optional custom page title"},
                "custom_prompt": {"type": "string", "description": "Optional tailored reflection prompt at the top of the worksheet"},
                "prior_context": {"type": "string", "description": "Optional short continuity note referencing recent journal themes"},
                "reflection_note": {"type": "string", "description": "Optional AI reflection box to display on the page"},
                "save_to_builder": {"type": "boolean", "description": "If true, also save this worksheet in Kindle Builder Pages"},
                "source": {"type": "string", "description": "Optional originating agent id (auto-injected by Modesty)"},
                "session_id": {"type": "string", "description": "Optional originating Modesty session id for send-back routing"},
                "session_title": {"type": "string", "description": "Optional originating session title"},
            },
            "required": ["template"],
        },
    },
    {
        "name": "kindle_journal_digest_publish",
        "description": "Generate and publish a monochrome e-ink longitudinal Reflection Digest (inline SVG mood/energy chart, recurring themes/triggers/wins, narrative synthesis, and lined Socratic questions) to Jeff's Kindle Scribe Live Page.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "days": {"type": "integer", "description": "Lookback window in days (default 7, max 90)"},
                "title": {"type": "string", "description": "Optional digest title"},
                "reflection_summary": {"type": "string", "description": "Grounded narrative synthesis of patterns over this window"},
                "questions": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "Up to 3 Socratic reflection questions with lined handwriting zones below each",
                },
                "source": {"type": "string", "description": "Optional originating agent id"},
                "session_id": {"type": "string", "description": "Optional originating Modesty session id"},
                "session_title": {"type": "string", "description": "Optional originating session title"},
            },
        },
    },
]


def _call_tool(name: str, args: dict[str, Any]) -> Any:
    if name == "kindle_page_status":
        return _request("/api/live-page").get("page", {})
    if name == "kindle_page_read":
        meta = _request("/api/live-page")
        html = ""
        try:
            src_resp = _request("/api/live-page/source")
            html = str(src_resp.get("html") or "")
        except Exception:
            if SOURCE_FILE.exists():
                html = SOURCE_FILE.read_text(encoding="utf-8")
        return {"page": meta.get("page", {}), "html": html}
    if name == "kindle_page_publish":
        return _publish_live_html(
            str(args.get("html", "")),
            source=str(args.get("source") or ""),
            session_id=str(args.get("session_id") or args.get("sessionId") or ""),
            session_title=str(args.get("session_title") or args.get("sessionTitle") or ""),
        )
    if name == "kindle_page_patch":
        find = str(args.get("find", ""))
        replace = str(args.get("replace", ""))
        count = max(1, int(args.get("count", 1) if args.get("count") is not None else 1))
        if not find:
            raise ValueError("find must be non-empty")
        expected_rev = ""
        html = ""
        try:
            src_resp = _request("/api/live-page/source")
            html = str(src_resp.get("html") or "")
            expected_rev = str(src_resp.get("revision") or "")
        except Exception:
            if SOURCE_FILE.exists():
                html = SOURCE_FILE.read_text(encoding="utf-8")
        if not html:
            raise FileNotFoundError("No editable live page source exists yet; use kindle_page_publish first.")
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
            expected_revision=expected_rev or None,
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
    if name == "kindle_sessions_list":
        limit = max(1, min(50, int(args.get("limit") or 15)))
        query = str(args.get("query") or "").strip().lower()
        res = _request("/api/sessions")
        sessions = res.get("sessions") or []
        if query:
            sessions = [
                s for s in sessions
                if query in str(s.get("title") or "").lower() or query in str(s.get("id") or "").lower()
            ]
        return {"ok": True, "count": len(sessions[:limit]), "sessions": sessions[:limit]}
    if name == "kindle_session_read":
        sid = str(args.get("session_id") or "").strip()
        if not _SESSION_ID_RE.match(sid):
            raise ValueError("Invalid session_id")
        max_messages = max(1, min(100, int(args.get("max_messages") or 24)))
        res = _request(f"/api/sessions/{urllib.parse.quote(sid, safe='')}")
        session = res.get("session") or {}
        msgs = list(session.get("messages") or [])[-max_messages:]
        compact = [
            {
                "role": m.get("role"),
                "text": m.get("text") or "",
                "transcription": m.get("transcription") or "",
                "intent": m.get("intent") or "",
                "tags": m.get("tags") or [],
                "time": m.get("time") or "",
            }
            for m in msgs
        ]
        return {
            "ok": True,
            "id": session.get("id"),
            "title": session.get("title"),
            "updatedAt": session.get("updatedAt"),
            "message_count": len(session.get("messages") or []),
            "messages": compact,
        }
    if name == "kindle_journal_log":
        return _journal_log(args)
    if name == "kindle_journal_recent":
        return _journal_recent(args)
    if name == "kindle_journal_summary":
        return _journal_summary(args)
    if name == "kindle_journal_worksheet":
        tpl = str(args.get("template") or "daily-checkin").strip().lower()
        page_title, doc_html = _render_worksheet_html(
            tpl,
            title=str(args.get("title") or ""),
            custom_prompt=str(args.get("custom_prompt") or ""),
            prior_context=str(args.get("prior_context") or ""),
            reflection_note=str(args.get("reflection_note") or ""),
        )
        out = _publish_live_html(
            doc_html,
            source=str(args.get("source") or ""),
            session_id=str(args.get("session_id") or args.get("sessionId") or ""),
            session_title=str(args.get("session_title") or args.get("sessionTitle") or page_title),
        )
        out["template"] = tpl
        if args.get("save_to_builder") is True:
            try:
                saved = _request(
                    "/api/builder/pages/save",
                    method="POST",
                    body={"title": page_title, "html": doc_html},
                )
                out["builder_saved"] = bool(saved.get("ok", True))
            except Exception as exc:
                out["builder_saved"] = False
                out["builder_save_error"] = str(exc)
        return out
    if name == "kindle_journal_digest_publish":
        days = max(1, min(90, int(args.get("days") or 7)))
        summary = _journal_summary({"days": days})
        questions = args.get("questions") if isinstance(args.get("questions"), list) else []
        page_title, doc_html = _render_digest_html(
            summary,
            title=str(args.get("title") or ""),
            reflection_summary=str(args.get("reflection_summary") or ""),
            questions=[str(q) for q in questions],
        )
        out = _publish_live_html(
            doc_html,
            source=str(args.get("source") or ""),
            session_id=str(args.get("session_id") or args.get("sessionId") or ""),
            session_title=str(args.get("session_title") or args.get("sessionTitle") or page_title),
        )
        out["summary"] = {
            "window_days": summary["window_days"],
            "entry_count": summary["entry_count"],
            "current_streak_days": summary["current_streak_days"],
            "mood": summary["mood"],
            "energy": summary["energy"],
        }
        return out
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
