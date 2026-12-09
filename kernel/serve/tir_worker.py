"""Isolated out-of-process Tier 1 TIR worker daemon and Unix-socket client for Basalt.

Runs outside the GPU inference server process, listening on a `0600` Unix domain socket,
and enforces `TirPolicy` on every filesystem, recall, and system probe request.

All operations are strictly read-only, output-capped, timeout-bounded, and secret-redacted.
"""
from __future__ import annotations

import argparse
import ast
import fnmatch
import json
import os
import re
import shutil
import socket
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request
from pathlib import Path
from typing import Any

from serve.tir_policy import (
    GIT_REV_RE,
    PolicyDenied,
    TirPolicy,
    UNIT_NAME_RE,
    redact_secrets,
)
from serve.tir_shadow import ShadowWorkspaceManager

MAX_RPC_LINE_BYTES = 131072
DEFAULT_CALL_TIMEOUT_S = 2.5


def _clip(text: str, limit: int) -> str:
    text = redact_secrets(text or "")
    if len(text) <= limit:
        return text
    return text[:limit] + f"\n... [truncated at {limit} chars]"


def _is_binary_bytes(sample: bytes) -> bool:
    if not sample:
        return False
    if b"\x00" in sample:
        return True
    text_chars = bytearray({7, 8, 9, 10, 12, 13, 27} | set(range(0x20, 0x100)))
    non_text = sample.translate(None, text_chars)
    return len(non_text) / len(sample) > 0.30


class TirWorker:
    """In-worker handler implementing strictly read-only Tier 1 syscalls."""

    def __init__(
        self,
        policy: TirPolicy | None = None,
        *,
        hermes_dir: Path | None = None,
        sidecar_url: str | None = None,
        hindsight_url: str | None = None,
        hindsight_bank: str = "hermes",
    ):
        self.policy = policy or TirPolicy()
        self.hermes_dir = Path(os.path.realpath(str(hermes_dir or (Path.home() / ".hermes"))))
        self.sidecar_url = (sidecar_url or "").rstrip("/")
        self.hindsight_url = (hindsight_url or "").rstrip("/")
        self.hindsight_bank = (hindsight_bank or "hermes").strip() or "hermes"
        self.shadows = ShadowWorkspaceManager(self.policy)

    def dispatch(self, method: str, params: dict[str, Any] | None) -> str:
        p = params if isinstance(params, dict) else {}
        if method == "ping":
            return "pong"
        if method == "fs_inspect":
            out = self.fs_inspect(p)
        elif method == "kb_recall":
            out = self.kb_recall(p)
        elif method == "sys_probe":
            out = self.sys_probe(p)
        elif method == "ws_read":
            out = self.ws_read(p)
        elif method == "ws_stat":
            out = self.ws_stat(p)
        elif method == "ws_sqlite":
            out = self.ws_sqlite(p)
        elif method == "sandbox_patch":
            out = self.shadows.sandbox_patch(p)
        elif method == "sandbox_test":
            out = self.shadows.sandbox_test(p)
        elif method == "sandbox_diff":
            out = self.shadows.sandbox_diff(p)
        elif method == "sandbox_shell":
            out = self.shadows.sandbox_shell(p)
        elif method == "shadow_cleanup":
            out = self.shadows.cleanup_session(str(p.get("session_id") or ""))
        else:
            raise ValueError(f"unknown TIR worker method: {method!r}")
        pf = p.get("pipe_filter")
        if not out.startswith("ERROR:"):
            if isinstance(pf, dict):
                out = self._apply_pipe_filter(out, pf, method=method, params=p)
            elif isinstance(pf, list):
                for idx, stage in enumerate(pf):
                    if isinstance(stage, dict):
                        out = self._apply_pipe_filter(
                            out,
                            stage,
                            method=method if idx == 0 else "",
                            params=p if idx == 0 else None,
                        )
        return out

    @staticmethod
    def _strip_fs_formatting(text: str, method: str, params: dict[str, Any]) -> str:
        """Strip synthetic fs_inspect headers and line-number prefixes before stage-2 pipe filters."""
        if method != "fs_inspect":
            return text
        op = str(params.get("op") or "ls").strip().lower()
        lines = text.splitlines()
        if not lines:
            return text
        if op == "read_lines":
            if lines[0].endswith(":") and "(lines " in lines[0]:
                lines = lines[1:]
            cleaned = [re.sub(r"^\d+:\s?", "", ln, count=1) for ln in lines]
            return "\n".join(cleaned)
        if op in ("ls", "find"):
            if lines[0].endswith(":") and (lines[0].startswith("ls ") or lines[0].startswith("find ")):
                lines = lines[1:]
            if lines == ["(empty)"] or lines == ["(no matches)"]:
                return ""
            return "\n".join(lines)
        return text

    @staticmethod
    def _apply_pipe_filter(
        text: str,
        pf: dict[str, Any],
        *,
        method: str = "",
        params: dict[str, Any] | None = None,
    ) -> str:
        """Pure-Python stage-2 pipe post-filter (head/tail/wc/sort/uniq/grep) — zero shell execution."""
        op = str(pf.get("op") or "").lower()
        clean_text = TirWorker._strip_fs_formatting(text, method, params or {})
        body_lines = clean_text.splitlines()
        if op == "head":
            n = max(1, min(200, int(pf.get("n") or 40)))
            return "\n".join(body_lines[:n])
        if op == "tail":
            n = max(1, min(200, int(pf.get("n") or 40)))
            return "\n".join(body_lines[-n:])
        if op == "wc":
            flags = pf.get("flags") or ["-l", "-w", "-c"]
            parts = []
            if "-l" in flags:
                parts.append(f"lines={len(body_lines)}")
            if "-w" in flags:
                parts.append(f"words={len(clean_text.split())}")
            if "-c" in flags or "-m" in flags:
                parts.append(f"chars={len(clean_text)}")
            return " ".join(parts) or f"lines={len(body_lines)}"
        if op == "sort":
            if pf.get("numeric"):
                def _num_key(s: str) -> tuple[float, str]:
                    m = re.match(r"^\s*([+-]?(?:\d+(?:\.\d*)?|\.\d+))", s)
                    val = float(m.group(1)) if m else 0.0
                    return (val, s.lower() if pf.get("ignore_case") else s)
                key_fn: Any = _num_key
            else:
                key_fn = (lambda s: s.lower()) if pf.get("ignore_case") else None
            res = sorted(body_lines, key=key_fn, reverse=bool(pf.get("reverse")))
            if pf.get("unique"):
                seen, dedup = set(), []
                for ln in res:
                    k = ln.lower() if pf.get("ignore_case") else ln
                    if k not in seen:
                        seen.add(k)
                        dedup.append(ln)
                res = dedup
            return "\n".join(res)
        if op == "uniq":
            out: list[str] = []
            prev_k = None
            cnt = 0
            count_mode = bool(pf.get("count"))
            ic = bool(pf.get("ignore_case"))
            for ln in body_lines:
                k = ln.lower() if ic else ln
                if prev_k is None:
                    prev_k, prev_ln, cnt = k, ln, 1
                elif k == prev_k:
                    cnt += 1
                else:
                    out.append(f"{cnt:>5d} {prev_ln}" if count_mode else prev_ln)
                    prev_k, prev_ln, cnt = k, ln, 1
            if prev_k is not None:
                out.append(f"{cnt:>5d} {prev_ln}" if count_mode else prev_ln)
            return "\n".join(out)
        if op == "grep":
            pat = str(pf.get("pattern") or "")
            flags = re.IGNORECASE if pf.get("ignore_case") else 0
            inv = bool(pf.get("invert"))
            try:
                rx = re.compile(pat, flags)
            except re.error:
                rx = re.compile(re.escape(pat), flags)
            matched = [ln for ln in body_lines if bool(rx.search(ln)) != inv]
            return "\n".join(matched) if matched else f"(0 matches for pipe grep {pat!r})"
        return text

    # ── 1. fs_inspect ──────────────────────────────────────────────────────────

    def fs_inspect(self, params: dict[str, Any]) -> str:
        op = str(params.get("op") or "ls").strip().lower()
        cwd = params.get("cwd")
        raw_path = params.get("path")
        limit = min(int(params.get("max_chars") or self.policy.max_output_chars), self.policy.max_output_chars)

        if op == "ls":
            target = self.policy.check_path(raw_path, cwd=cwd)
            if not target.is_dir():
                return self._stat_one(target)
            show_hidden = bool(params.get("show_hidden", False))
            entries = []
            try:
                children = sorted(target.iterdir(), key=lambda x: (not x.is_dir(), x.name.lower()))
            except PermissionError as e:
                return f"ERROR: permission denied: {e}"
            shown = 0
            skipped_denied = 0
            for child in children:
                if not show_hidden and child.name.startswith("."):
                    continue
                try:
                    resolved = self.policy.check_path(child, cwd=target)
                except (PolicyDenied, FileNotFoundError, OSError):
                    skipped_denied += 1
                    continue
                if shown >= self.policy.max_list_entries:
                    entries.append(f"... ({len(children) - shown - skipped_denied} more entries)")
                    break
                try:
                    st = child.lstat()
                    tag = "/" if resolved.is_dir() else ("@" if child.is_symlink() else "")
                    size = f"{st.st_size:>9d}B" if not resolved.is_dir() else "      <dir>"
                    entries.append(f"{size}  {child.name}{tag}")
                except OSError:
                    entries.append(f"        ?  {child.name}")
                shown += 1
            header = f"ls {target} ({shown} shown" + (f", {skipped_denied} restricted" if skipped_denied else "") + "):\n"
            return _clip(header + ("\n".join(entries) if entries else "(empty)"), limit)

        if op == "stat":
            target = self.policy.check_path(raw_path, cwd=cwd)
            return _clip(self._stat_one(target), limit)

        if op == "read_lines":
            target = self.policy.check_path(raw_path, cwd=cwd)
            if target.is_dir():
                return f"ERROR: {target} is a directory (use op='ls')"
            st = target.stat()
            if st.st_size > 20 * 1024 * 1024:
                return f"ERROR: file too large ({st.st_size} bytes); use op='rg' to search first"
            with open(target, "rb") as f:
                sample = f.read(4096)
                if _is_binary_bytes(sample):
                    return f"ERROR: {target} appears to be a binary file ({st.st_size} bytes)"
            with open(target, "r", encoding="utf-8", errors="replace") as f:
                all_lines = f.readlines()
            total = len(all_lines)
            tail_lines = params.get("tail_lines")
            if tail_lines is not None:
                cnt = max(1, min(self.policy.max_read_lines, int(tail_lines)))
                start = max(1, total - cnt + 1)
                end = total
            else:
                start = max(1, int(params.get("start_line") or params.get("start") or 1))
                req_end = int(params.get("end_line") or params.get("end") or (start + self.policy.max_read_lines - 1))
                end = min(total, max(start, min(req_end, start + self.policy.max_read_lines - 1)))
            if total == 0:
                return f"{target} (0 lines, empty)"
            if start > total:
                return f"{target} has only {total} lines (requested start_line={start})"
            body = "".join(f"{ln}: {all_lines[ln - 1]}" for ln in range(start, end + 1))
            header = f"{target} (lines {start}-{end} of {total}):\n"
            return _clip(header + body, limit)

        if op == "find":
            target = self.policy.check_path(raw_path, cwd=cwd)
            if not target.is_dir():
                return f"{target}"
            glob_pat = str(params.get("glob") or "*").strip()
            file_type = str(params.get("file_type") or "").strip().lower()
            raw_depth = params.get("max_depth")
            max_depth = max(0, min(12, int(raw_depth) if raw_depth is not None else 4))
            base_depth = len(target.parts)
            hits: list[str] = []
            for dirpath, dirnames, filenames in os.walk(target, followlinks=False):
                dp = Path(dirpath)
                depth = len(dp.parts) - base_depth
                # Prune restricted dirs and heavy vendor/build dirs in-place
                kept_dirs = []
                for d in sorted(dirnames):
                    if d in (".git", "node_modules", "__pycache__", ".venv", "venv", ".pytest_cache"):
                        continue
                    try:
                        self.policy.check_path(dp / d, cwd=target)
                    except (PolicyDenied, FileNotFoundError, OSError):
                        continue
                    if file_type == "d" and fnmatch.fnmatch(d.lower(), glob_pat.lower()):
                        hits.append(str((dp / d).relative_to(target)) + "/")
                        if len(hits) >= self.policy.max_list_entries:
                            hits.append(f"... [capped at {self.policy.max_list_entries} matches]")
                            return _clip(f"find {target} ({glob_pat}):\n" + "\n".join(hits), limit)
                    if depth < max_depth:
                        kept_dirs.append(d)
                dirnames[:] = kept_dirs
                if file_type == "d":
                    continue
                for fn in sorted(filenames):
                    if not fnmatch.fnmatch(fn.lower(), glob_pat.lower()):
                        continue
                    fp = dp / fn
                    try:
                        self.policy.check_path(fp, cwd=target)
                    except (PolicyDenied, FileNotFoundError, OSError):
                        continue
                    hits.append(str(fp.relative_to(target)))
                    if len(hits) >= self.policy.max_list_entries:
                        hits.append(f"... [capped at {self.policy.max_list_entries} matches]")
                        return _clip(f"find {target} ({glob_pat}):\n" + "\n".join(hits), limit)
            return _clip(f"find {target} ({glob_pat}, {len(hits)} hits):\n" + ("\n".join(hits) or "(no matches)"), limit)

        if op == "rg":
            target = self.policy.check_path(raw_path, cwd=cwd)
            pattern = str(params.get("pattern") or "").strip()
            if not pattern:
                return "ERROR: op='rg' requires a non-empty 'pattern'"
            ignore_case = bool(params.get("ignore_case", False))
            fixed = bool(params.get("fixed_strings", False))
            user_glob = params.get("glob")
            return _clip(self._run_rg(target, pattern, ignore_case=ignore_case, fixed=fixed, user_glob=user_glob), limit)

        if op == "outline":
            target = self.policy.check_path(raw_path, cwd=cwd)
            if target.is_dir():
                return f"ERROR: {target} is a directory (use op='ls' or op='find')"
            return _clip(self._outline_file(target), limit)

        return f"ERROR: unsupported fs_inspect op={op!r} (use ls, read_lines, rg, find, stat, outline)"

    def _outline_file(self, target: Path) -> str:
        """Compact structural outline (AST classes/defs with line ranges, JSON schema, or headings/symbols)."""
        st = target.stat()
        if st.st_size > 2 * 1024 * 1024:
            return f"ERROR: file too large for outline ({st.st_size} bytes)"
        with open(target, "rb") as f:
            raw = f.read()
        if _is_binary_bytes(raw[:4096]):
            return f"ERROR: {target} is binary ({st.st_size} bytes)"
        text = raw.decode("utf-8", errors="replace")
        lines = text.splitlines()
        suf = target.suffix.lower()

        if suf == ".py":
            try:
                tree = ast.parse(text, filename=str(target))
            except SyntaxError as e:
                return f"{target} ({len(lines)} lines) — SyntaxError at L{e.lineno}: {e.msg}"
            out = [f"outline {target} ({len(lines)} lines, Python AST):"]
            doc = ast.get_docstring(tree)
            if doc:
                out.append(f"  doc: {doc.splitlines()[0][:100]}")
            for node in tree.body:
                if isinstance(node, ast.ClassDef):
                    bases = ", ".join(ast.unparse(b) for b in node.bases) if node.bases else ""
                    out.append(f"  L{node.lineno}-L{getattr(node, 'end_lineno', node.lineno)} class {node.name}({bases})")
                    for sub in node.body:
                        if isinstance(sub, (ast.FunctionDef, ast.AsyncFunctionDef)):
                            prefix = "async def" if isinstance(sub, ast.AsyncFunctionDef) else "def"
                            args = ", ".join(a.arg for a in sub.args.args[:6])
                            if len(sub.args.args) > 6:
                                args += ", ..."
                            out.append(f"    L{sub.lineno}-L{getattr(sub, 'end_lineno', sub.lineno)} {prefix} {sub.name}({args})")
                elif isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                    prefix = "async def" if isinstance(node, ast.AsyncFunctionDef) else "def"
                    args = ", ".join(a.arg for a in node.args.args[:6])
                    if len(node.args.args) > 6:
                        args += ", ..."
                    out.append(f"  L{node.lineno}-L{getattr(node, 'end_lineno', node.lineno)} {prefix} {node.name}({args})")
                elif isinstance(node, ast.Assign):
                    for t in node.targets:
                        if isinstance(t, ast.Name) and t.id.isupper():
                            out.append(f"  L{node.lineno} const {t.id}")
            return "\n".join(out[:120])

        if suf == ".json":
            try:
                obj = json.loads(text)
            except Exception as e:
                return f"{target} ({len(lines)} lines) — invalid JSON: {e}"
            if isinstance(obj, dict):
                items = [f"  {k}: {type(v).__name__}" + (f"[{len(v)}]" if isinstance(v, (list, dict, str)) else "")
                         for k, v in list(obj.items())[:60]]
                return f"outline {target} (JSON object, {len(obj)} keys):\n" + "\n".join(items)
            if isinstance(obj, list):
                sample = type(obj[0]).__name__ if obj else "empty"
                return f"outline {target} (JSON array, len={len(obj)}, first={sample})"
            return f"outline {target} (JSON {type(obj).__name__})"

        # Generic regex symbol / heading outline for Markdown, C/C++/CUDA, Rust, JS/TS, Go, Bash
        rx = re.compile(
            r"^(?:#{1,4}\s+.+|(?:export\s+)?(?:async\s+)?(?:function|class|interface|type)\s+\w+|"
            r"(?:pub\s+)?(?:async\s+)?(?:fn|struct|enum|impl|trait)\s+\w+|"
            r"(?:__global__|__device__|static|inline|void|int|bool|auto|struct|class)\s+[\w:<>*&\s]+\([^)]*\)\s*(?:const)?\s*\{?)$"
        )
        hits = []
        for idx, ln in enumerate(lines, 1):
            s = ln.strip()
            if s and rx.match(s):
                hits.append(f"  L{idx}: {s[:110]}")
                if len(hits) >= 100:
                    break
        return f"outline {target} ({len(lines)} lines, {len(hits)} symbols/headings):\n" + ("\n".join(hits) or "  (no top-level symbols matched)")

    def _stat_one(self, target: Path) -> str:
        st = target.stat()
        kind = "dir" if target.is_dir() else "file"
        extra = ""
        if kind == "file" and st.st_size <= 2 * 1024 * 1024:
            try:
                with open(target, "rb") as f:
                    data = f.read()
                if not _is_binary_bytes(data[:4096]):
                    extra = f", lines={data.count(b'\n') + (1 if data and not data.endswith(b'\n') else 0)}"
            except OSError:
                pass
        return f"{target}: type={kind}, size={st.st_size}B{extra}"

    def _run_rg(self, target: Path, pattern: str, *, ignore_case: bool, fixed: bool, user_glob: str | None) -> str:
        rg_bin = shutil.which("rg")
        if rg_bin:
            argv = [
                rg_bin,
                "--no-heading",
                "--line-number",
                "--color", "never",
                "--max-count", "6",
                "--max-filesize", "2M",
                "--max-columns", "240",
            ]
            if ignore_case:
                argv.append("-i")
            if fixed:
                argv.append("-F")
            if user_glob and isinstance(user_glob, str) and "\x00" not in user_glob:
                argv.extend(["--glob", user_glob])
            argv.extend(self.policy.rg_exclude_globs())
            argv.extend(["--", pattern, str(target)])
            try:
                proc = subprocess.run(
                    argv,
                    capture_output=True,
                    text=True,
                    timeout=DEFAULT_CALL_TIMEOUT_S,
                    check=False,
                )
            except subprocess.TimeoutExpired:
                return f"ERROR: rg timed out after {DEFAULT_CALL_TIMEOUT_S}s"
            raw_lines = [ln for ln in (proc.stdout or "").splitlines() if ln.strip()]
            safe_lines: list[str] = []
            for ln in raw_lines:
                if target.is_file():
                    safe_lines.append(f"{target.name}:{ln}")
                else:
                    fpath = ln.split(":", 1)[0]
                    try:
                        self.policy.check_path(fpath, cwd=target)
                    except (PolicyDenied, FileNotFoundError, OSError):
                        continue
                    try:
                        rel = str(Path(fpath).relative_to(target))
                        safe_lines.append(rel + ln[len(fpath):])
                    except ValueError:
                        safe_lines.append(ln)
                if len(safe_lines) >= self.policy.max_search_matches:
                    safe_lines.append(f"... [capped at {self.policy.max_search_matches} matches]")
                    break
            if not safe_lines:
                if proc.returncode == 2 and proc.stderr:
                    return f"ERROR: rg: {proc.stderr.strip()[:300]}"
                return f"rg {pattern!r} in {target}: (0 matches)"
            return f"rg {pattern!r} in {target} ({len(safe_lines)} matches):\n" + "\n".join(safe_lines)

        # Pure-Python fallback when ripgrep is not installed
        flags = re.IGNORECASE if ignore_case else 0
        rx = re.compile(re.escape(pattern) if fixed else pattern, flags)
        hits: list[str] = []
        files = [target] if target.is_file() else []
        if target.is_dir():
            for dp, dnames, fnames in os.walk(target, followlinks=False):
                dpath = Path(dp)
                dnames[:] = [d for d in dnames if d not in (".git", "node_modules", "__pycache__", ".venv")]
                for fn in fnames:
                    if user_glob and not fnmatch.fnmatch(fn, user_glob):
                        continue
                    fp = dpath / fn
                    try:
                        self.policy.check_path(fp, cwd=target)
                        files.append(fp)
                    except (PolicyDenied, FileNotFoundError, OSError):
                        continue
        for fp in files:
            try:
                if fp.stat().st_size > 2 * 1024 * 1024:
                    continue
                with open(fp, "rb") as fb:
                    if _is_binary_bytes(fb.read(1024)):
                        continue
                with open(fp, "r", encoding="utf-8", errors="replace") as ft:
                    per_file = 0
                    for idx, line in enumerate(ft, 1):
                        if rx.search(line):
                            rel = str(fp.relative_to(target)) if target.is_dir() else fp.name
                            hits.append(f"{rel}:{idx}:{line.rstrip()[:220]}")
                            per_file += 1
                            if per_file >= 6 or len(hits) >= self.policy.max_search_matches:
                                break
            except OSError:
                continue
            if len(hits) >= self.policy.max_search_matches:
                break
        return f"rg {pattern!r} in {target} ({len(hits)} matches):\n" + ("\n".join(hits) or "(0 matches)")

    def ws_read(self, params: dict[str, Any]) -> str:
        """Read-only file contents for Tier 1 workspace-aware `python_calc`."""
        target = self.policy.check_path(params.get("path"), cwd=params.get("cwd"))
        if target.is_dir():
            raise PolicyDenied(f"{target} is a directory")
        max_bytes = min(int(params.get("max_bytes") or self.policy.max_file_bytes), self.policy.max_file_bytes)
        with open(target, "rb") as f:
            raw = f.read(max_bytes + 1)
        if _is_binary_bytes(raw[:4096]):
            raise PolicyDenied(f"{target} is binary")
        truncated = len(raw) > max_bytes
        text = redact_secrets(raw[:max_bytes].decode("utf-8", errors="replace"))
        if truncated:
            text += f"\n... [truncated at {max_bytes} bytes]"
        return text

    def ws_stat(self, params: dict[str, Any]) -> str:
        """Read-only stat check for Tier 1 sandbox Path shim."""
        try:
            target = self.policy.check_path(params.get("path"), cwd=params.get("cwd"))
            st = target.stat()
            return json.dumps({
                "exists": True,
                "is_file": target.is_file(),
                "is_dir": target.is_dir(),
                "size": st.st_size,
            })
        except FileNotFoundError:
            return json.dumps({"exists": False, "is_file": False, "is_dir": False, "size": 0})

    def ws_sqlite(self, params: dict[str, Any]) -> str:
        """Strictly read-only SQLite query against a policy-approved database file."""
        target = self.policy.check_path(params.get("path"), cwd=params.get("cwd"))
        if target.is_dir():
            raise PolicyDenied(f"{target} is a directory")
        sql = str(params.get("sql") or "").strip()
        if not sql:
            raise ValueError("ws_sqlite requires a non-empty SQL query")
        # Strip trailing semicolon only; forbid multi-statement queries
        sql_clean = sql.rstrip(";").strip()
        if ";" in sql_clean:
            raise PolicyDenied("multi-statement SQL is not allowed in read-only sandbox")
        head = re.sub(r"\s+", " ", sql_clean).upper()
        allowed_prefixes = ("SELECT ", "WITH ", "EXPLAIN ", "PRAGMA TABLE_INFO", "PRAGMA TABLE_LIST", "PRAGMA INDEX_LIST")
        if not head.startswith(allowed_prefixes):
            raise PolicyDenied("ws_sqlite only allows SELECT / WITH / EXPLAIN / read-only PRAGMA queries")
        for forbidden in ("INSERT ", "UPDATE ", "DELETE ", "DROP ", "ALTER ", "CREATE ", "REPLACE ", "ATTACH ", "DETACH ", "VACUUM"):
            if re.search(rf"\b{forbidden.strip()}\b", head):
                raise PolicyDenied(f"mutating SQL keyword {forbidden.strip()!r} is not allowed")
        qparams = params.get("params") or []
        max_rows = max(1, min(200, int(params.get("max_rows") or 100)))
        con = sqlite3.connect(f"file:{target}?mode=ro", uri=True, timeout=1.5)
        try:
            con.execute("PRAGMA query_only = ON")
            cur = con.cursor()
            cur.execute(sql_clean, tuple(qparams))
            cols = [d[0] for d in (cur.description or [])]
            rows = cur.fetchmany(max_rows + 1)
            truncated = len(rows) > max_rows
            rows = rows[:max_rows]
            # Redact string cells so secrets inside any readable DB cannot leak
            safe_rows = [
                [redact_secrets(v) if isinstance(v, str) else v for v in r]
                for r in rows
            ]
            return json.dumps({
                "columns": cols,
                "rows": safe_rows,
                "truncated": truncated,
            }, ensure_ascii=False, default=str)
        finally:
            con.close()

    # ── 2. kb_recall ───────────────────────────────────────────────────────────

    def kb_recall(self, params: dict[str, Any]) -> str:
        source = str(params.get("source") or "all").strip().lower()
        query = str(params.get("query") or "").strip()
        name = str(params.get("name") or "").strip()
        bank = str(params.get("bank") or self.hindsight_bank).strip() or self.hindsight_bank
        max_results = max(1, min(12, int(params.get("limit") or 6)))
        limit = min(int(params.get("max_chars") or self.policy.max_output_chars), self.policy.max_output_chars)

        sections: list[str] = []
        if source in ("skills", "all"):
            sections.append(self._recall_skills(query=query, name=name, limit=max_results))
        if source in ("memories", "all"):
            sections.append(self._recall_memories(query=query, limit=max_results))
        if source in ("hindsight",):
            hs = self._recall_hindsight(query=query, bank=bank, limit=max_results)
            if hs:
                sections.append(hs)
            else:
                sections.append(self._recall_sessions(query=query, limit=max_results))
        elif source == "all" and query and self.hindsight_url:
            hs = self._recall_hindsight(query=query, bank=bank, limit=min(4, max_results))
            if hs:
                sections.append(hs)
        if source in ("sessions", "all"):
            sections.append(self._recall_sessions(query=query, limit=max_results))
        if not sections:
            return f"ERROR: unsupported kb_recall source={source!r} (use skills, memories, sessions, hindsight, all)"
        return _clip("\n\n".join(s for s in sections if s), limit)

    def _recall_hindsight(self, *, query: str, bank: str, limit: int) -> str:
        """Query local Hindsight read-only recall API (strictly read-only, short timeout)."""
        if not self.hindsight_url or not query:
            return ""
        safe_bank = re.sub(r"[^A-Za-z0-9_.-]", "", bank) or "hermes"
        url = f"{self.hindsight_url}/v1/default/banks/{safe_bank}/memories/recall"
        try:
            body = json.dumps({"query": query, "max_tokens": 900}).encode("utf-8")
            req = urllib.request.Request(
                url,
                data=body,
                headers={"Content-Type": "application/json"},
                method="POST",
            )
            with urllib.request.urlopen(req, timeout=0.65) as resp:
                data = json.loads(resp.read().decode("utf-8", errors="replace"))
        except Exception:
            return ""
        results = data.get("results") or []
        if not results:
            return f"[hindsight:{safe_bank}] no matches for {query!r}"
        lines = []
        for item in results[:limit]:
            if not isinstance(item, dict):
                continue
            kind = str(item.get("type") or "fact")
            txt = redact_secrets(str(item.get("text") or "").replace("\n", " ").strip())
            if txt:
                lines.append(f"- [{kind}] {txt[:320]}")
        if not lines:
            return f"[hindsight:{safe_bank}] no matches for {query!r}"
        return f"[hindsight:{safe_bank}] top matches for {query!r}:\n" + "\n".join(lines)

    def _recall_skills(self, *, query: str, name: str, limit: int) -> str:
        skills_dir = self.hermes_dir / "skills"
        if not skills_dir.is_dir():
            return "[skills] directory not found"
        skill_files = sorted(skills_dir.rglob("SKILL.md"))
        if not query and not name:
            names = [str(f.parent.relative_to(skills_dir)) for f in skill_files[:60]]
            return f"[skills] ({len(skill_files)} total):\n" + "\n".join(f"- {n}" for n in names)

        if name:
            needle = name.lower().strip()
            for sf in skill_files:
                rel = str(sf.parent.relative_to(skills_dir))
                if rel.lower() == needle or sf.parent.name.lower() == needle:
                    text = sf.read_text(encoding="utf-8", errors="replace")
                    return f"[skill:{rel}]\n{text[:3200]}"
            # Fallback to substring match
            matches = [sf for sf in skill_files if needle in str(sf.parent.relative_to(skills_dir)).lower()]
            if matches:
                sf = matches[0]
                rel = str(sf.parent.relative_to(skills_dir))
                return f"[skill:{rel}]\n{sf.read_text(encoding='utf-8', errors='replace')[:3200]}"
            return f"[skills] no skill named {name!r}"

        terms = [t for t in re.findall(r"[A-Za-z0-9_.-]{2,}", query.lower())]
        scored: list[tuple[int, str, str]] = []
        for sf in skill_files:
            rel = str(sf.parent.relative_to(skills_dir))
            try:
                txt = sf.read_text(encoding="utf-8", errors="replace")
            except OSError:
                continue
            low = (rel + "\n" + txt).lower()
            score = sum(low.count(t) + (5 if t in rel.lower() else 0) for t in terms)
            if score > 0:
                snippet = self._best_snippet(txt, terms, max_len=280)
                scored.append((score, rel, snippet))
        scored.sort(key=lambda x: x[0], reverse=True)
        if not scored:
            return f"[skills] no matches for {query!r}"
        lines = [f"- {rel}: {snip}" for _, rel, snip in scored[:limit]]
        return f"[skills] top matches for {query!r}:\n" + "\n".join(lines)

    def _recall_memories(self, *, query: str, limit: int) -> str:
        mem_dir = self.hermes_dir / "memories"
        if not mem_dir.is_dir():
            return "[memories] directory not found"
        files = sorted(p for p in mem_dir.rglob("*") if p.is_file() and p.suffix.lower() in (".md", ".txt", ".json", ".yaml", ".yml"))
        if not query:
            lines = []
            for fp in files[:25]:
                rel = str(fp.relative_to(mem_dir))
                try:
                    head = fp.read_text(encoding="utf-8", errors="replace")[:160].replace("\n", " ")
                except OSError:
                    head = ""
                lines.append(f"- {rel}: {head}")
            return f"[memories] ({len(files)} files):\n" + ("\n".join(lines) or "(empty)")

        terms = [t for t in re.findall(r"[A-Za-z0-9_.-]{2,}", query.lower())]
        scored: list[tuple[int, str, str]] = []
        for fp in files:
            rel = str(fp.relative_to(mem_dir))
            try:
                txt = fp.read_text(encoding="utf-8", errors="replace")
            except OSError:
                continue
            low = (rel + "\n" + txt).lower()
            score = sum(low.count(t) + (4 if t in rel.lower() else 0) for t in terms)
            if score > 0:
                scored.append((score, rel, self._best_snippet(txt, terms, max_len=300)))
        scored.sort(key=lambda x: x[0], reverse=True)
        if not scored:
            return f"[memories] no matches for {query!r}"
        return f"[memories] top matches for {query!r}:\n" + "\n".join(
            f"- {rel}: {snip}" for _, rel, snip in scored[:limit]
        )

    def _recall_sessions(self, *, query: str, limit: int) -> str:
        db_path = self.hermes_dir / "state.db"
        if not db_path.is_file():
            return "[sessions] state.db not found"
        try:
            con = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True, timeout=1.0)
        except sqlite3.Error as e:
            return f"[sessions] unavailable: {e}"
        try:
            cur = con.cursor()
            if not query:
                cur.execute(
                    "SELECT id, COALESCE(title, display_name, ''), model, message_count, tool_call_count "
                    "FROM sessions ORDER BY COALESCE(last_activity_at, started_at) DESC LIMIT ?",
                    (limit,),
                )
                rows = cur.fetchall()
                return "[sessions] recent:\n" + "\n".join(
                    f"- {sid[:12]} | {title[:70]} | model={model} msgs={mc} tools={tc}"
                    for sid, title, model, mc, tc in rows
                )
            terms = [t for t in re.findall(r"[A-Za-z0-9_.-]{2,}", query.lower())][:5]
            if not terms:
                return "[sessions] query too short"
            rows = []
            fts_available = False
            # Fast FTS5 path when messages_fts exists: strict AND first, then bm25-ranked OR fallback.
            # Never fall back to an unbounded LIKE full-table scan when FTS5 exists (state.db is GB-scale).
            try:
                fts_q = " AND ".join(f'"{t}"' for t in terms)
                cur.execute(
                    "SELECT m.session_id, COALESCE(s.title, s.display_name, ''), m.role, m.content "
                    "FROM messages_fts f "
                    "JOIN messages m ON m.id = f.rowid "
                    "JOIN sessions s ON s.id = m.session_id "
                    "WHERE messages_fts MATCH ? AND m.role IN ('user', 'assistant') "
                    "ORDER BY m.timestamp DESC LIMIT ?",
                    (fts_q, limit * 3),
                )
                rows = cur.fetchall()
                fts_available = True
                if not rows and len(terms) > 1:
                    fts_or = " OR ".join(f'"{t}"' for t in terms)
                    cur.execute(
                        "SELECT m.session_id, COALESCE(s.title, s.display_name, ''), m.role, m.content "
                        "FROM messages_fts f "
                        "JOIN messages m ON m.id = f.rowid "
                        "JOIN sessions s ON s.id = m.session_id "
                        "WHERE messages_fts MATCH ? AND m.role IN ('user', 'assistant') "
                        "ORDER BY bm25(messages_fts) LIMIT ?",
                        (fts_or, limit * 3),
                    )
                    rows = cur.fetchall()
            except sqlite3.Error:
                rows = []
            if not rows and not fts_available:
                like_clause = " AND ".join("LOWER(COALESCE(m.content, '')) LIKE ?" for _ in terms)
                args = [f"%{t}%" for t in terms] + [limit * 3]
                cur.execute(
                    f"SELECT m.session_id, COALESCE(s.title, s.display_name, ''), m.role, m.content "
                    f"FROM (SELECT id, session_id, role, content, timestamp FROM messages "
                    f"      WHERE role IN ('user', 'assistant') ORDER BY timestamp DESC LIMIT 5000) m "
                    f"JOIN sessions s ON s.id = m.session_id "
                    f"WHERE {like_clause} "
                    f"ORDER BY m.timestamp DESC LIMIT ?",
                    args,
                )
                rows = cur.fetchall()
            if not rows:
                return f"[sessions] no matches for {query!r}"
            # Optional fast sidecar rerank if configured
            candidates = [
                (sid, title, role, self._best_snippet(content or "", terms, max_len=240))
                for sid, title, role, content in rows
            ]
            if self.sidecar_url and len(candidates) > limit:
                candidates = self._maybe_rerank(query, candidates, limit)
            else:
                candidates = candidates[:limit]
            return f"[sessions] matches for {query!r}:\n" + "\n".join(
                f"- [{sid[:10]} {role}] ({title[:45]}): {snip}"
                for sid, title, role, snip in candidates
            )
        except sqlite3.Error as e:
            return f"[sessions] query error: {e}"
        finally:
            con.close()

    def _maybe_rerank(self, query: str, candidates: list[tuple[str, str, str, str]], limit: int):
        try:
            body = json.dumps({"query": query, "documents": [c[3] for c in candidates], "top_n": limit}).encode()
            req = urllib.request.Request(
                f"{self.sidecar_url}/v1/rerank",
                data=body,
                headers={"Content-Type": "application/json"},
                method="POST",
            )
            with urllib.request.urlopen(req, timeout=0.18) as resp:
                data = json.loads(resp.read().decode("utf-8", errors="replace"))
            results = data.get("results") or []
            ordered = [candidates[r["index"]] for r in results if isinstance(r.get("index"), int) and 0 <= r["index"] < len(candidates)]
            return ordered[:limit] if ordered else candidates[:limit]
        except Exception:
            return candidates[:limit]

    @staticmethod
    def _best_snippet(text: str, terms: list[str], *, max_len: int = 260) -> str:
        low = text.lower()
        pos = -1
        for t in terms:
            p = low.find(t)
            if p >= 0 and (pos < 0 or p < pos):
                pos = p
        if pos < 0:
            return text[:max_len].replace("\n", " ").strip()
        start = max(0, pos - 60)
        snip = text[start:start + max_len].replace("\n", " ").strip()
        return ("..." if start > 0 else "") + snip

    # ── 3. sys_probe ───────────────────────────────────────────────────────────

    def sys_probe(self, params: dict[str, Any]) -> str:
        probe = str(params.get("probe") or "").strip().lower()
        target = params.get("target")
        cwd = params.get("cwd")
        limit = min(int(params.get("max_chars") or self.policy.max_output_chars), self.policy.max_output_chars)

        if probe == "git_status":
            repo = self.policy.check_path(target, cwd=cwd)
            return _clip(self._run_argv(["git", "-C", str(repo), "status", "-sb"]), limit)

        if probe == "git_branch":
            repo = self.policy.check_path(target, cwd=cwd)
            argv = ["git", "-C", str(repo), "branch", "--show-current"] if params.get("show_current") \
                else ["git", "-C", str(repo), "branch", "-vv"]
            return _clip(self._run_argv(argv), limit)

        if probe == "git_show":
            repo = self.policy.check_path(target, cwd=cwd)
            rev = str(params.get("rev") or "HEAD").strip()
            if not GIT_REV_RE.match(rev):
                raise PolicyDenied(f"invalid git revision: {rev!r}")
            argv = ["git", "-C", str(repo), "show", "--no-ext-diff"]
            if params.get("stat_only", False):
                argv.append("--stat")
            argv.append(rev)
            return _clip(self._run_argv(argv), limit)

        if probe == "git_log":
            repo = self.policy.check_path(target, cwd=cwd)
            n = max(1, min(30, int(params.get("lines") or 15)))
            return _clip(self._run_argv(["git", "-C", str(repo), "log", f"-n{n}", "--oneline", "--decorate"]), limit)

        if probe == "git_diff":
            repo = self.policy.check_path(target, cwd=cwd)
            argv = ["git", "-C", str(repo), "diff", "--no-ext-diff"]
            if params.get("stat_only", True):
                argv.append("--stat")
            return _clip(self._run_argv(argv), limit)

        if probe.startswith("systemctl_status:") or probe.startswith("systemctl_status "):
            sep = ":" if probe.startswith("systemctl_status:") else " "
            inline_unit = probe.split(sep, 1)[1].strip()
            if inline_unit and not str(target or "").strip():
                target = inline_unit
            probe = "systemctl_status"

        if probe == "systemctl_status":
            unit = str(target or "").strip()
            argv = ["systemctl"]
            if params.get("user"):
                argv.append("--user")
            if not unit:
                argv.extend(["list-units", "--type=service", "--state=running", "--no-pager"])
                return _clip(self._run_argv(argv), limit)
            if not UNIT_NAME_RE.match(unit):
                raise PolicyDenied(f"invalid systemd unit name: {unit!r}")
            argv.extend(["status", "--no-pager", "-n", "12", unit])
            return _clip(self._run_argv(argv), limit)

        if probe == "journalctl_tail":
            unit = str(target or "").strip()
            if not UNIT_NAME_RE.match(unit):
                raise PolicyDenied(f"invalid systemd unit name: {unit!r}")
            n = max(1, min(80, int(params.get("lines") or 35)))
            argv = ["journalctl"]
            if params.get("user"):
                argv.append("--user")
            argv.extend(["-u", unit, "-n", str(n), "--no-pager"])
            return _clip(self._run_argv(argv), limit)

        if probe == "nvidia_smi":
            argv = [
                "nvidia-smi",
                "--query-gpu=index,name,utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw",
                "--format=csv,noheader",
            ]
            return _clip(self._run_argv(argv), limit)

        if probe == "ps":
            return _clip(self._run_argv(["ps", "-eo", "pid,ppid,pcpu,pmem,etime,comm", "--sort=-pcpu"])[:3000], limit)

        if probe == "df":
            return _clip(self._run_argv(["df", "-h", "-x", "tmpfs", "-x", "devtmpfs"]), limit)

        if probe == "free":
            return _clip(self._run_argv(["free", "-h"]), limit)

        if probe == "ss_listen":
            return _clip(self._run_argv(["ss", "-tlnp"]), limit)

        return (
            f"ERROR: unsupported sys_probe probe={probe!r} "
            "(use git_status, git_log, git_diff, systemctl_status, journalctl_tail, nvidia_smi, ps, df, free, ss_listen)"
        )

    @staticmethod
    def _run_argv(argv: list[str], timeout_s: float = DEFAULT_CALL_TIMEOUT_S) -> str:
        try:
            proc = subprocess.run(
                argv,
                capture_output=True,
                text=True,
                timeout=timeout_s,
                check=False,
                env={"PATH": os.environ.get("PATH", "/usr/local/bin:/usr/bin:/bin"), "HOME": os.environ.get("HOME", "")},
            )
        except FileNotFoundError:
            return f"ERROR: binary not found: {argv[0]}"
        except subprocess.TimeoutExpired:
            return f"ERROR: {argv[0]} timed out after {timeout_s}s"
        out = (proc.stdout or "").strip()
        err = (proc.stderr or "").strip()
        if out and err:
            return f"{out}\n[stderr] {err[:400]}"
        return out or err or f"(no output, exit={proc.returncode})"


class TirUnixServer:
    """Threaded Unix-domain-socket JSON-RPC server hosting `TirWorker`."""

    def __init__(self, socket_path: str | Path, worker: TirWorker):
        self.socket_path = Path(socket_path)
        self.worker = worker
        self._sock: socket.socket | None = None
        self._stop = threading.Event()
        self._thread: threading.Thread | None = None

    def start(self) -> None:
        self.socket_path.parent.mkdir(parents=True, exist_ok=True)
        if self.socket_path.exists():
            self.socket_path.unlink()
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        old_umask = os.umask(0o177)
        try:
            s.bind(str(self.socket_path))
            os.chmod(self.socket_path, 0o600)
        finally:
            os.umask(old_umask)
        s.listen(32)
        s.settimeout(0.5)
        self._sock = s
        self._thread = threading.Thread(target=self._accept_loop, name="tir-worker-accept", daemon=True)
        self._thread.start()

    def _accept_loop(self) -> None:
        assert self._sock is not None
        while not self._stop.is_set():
            try:
                conn, _ = self._sock.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            threading.Thread(target=self._handle_conn, args=(conn,), daemon=True).start()

    def _handle_conn(self, conn: socket.socket) -> None:
        with conn:
            conn.settimeout(5.0)
            rfile = conn.makefile("rb")
            wfile = conn.makefile("wb")
            try:
                while not self._stop.is_set():
                    line = rfile.readline(MAX_RPC_LINE_BYTES + 1)
                    if not line:
                        break
                    if len(line) > MAX_RPC_LINE_BYTES:
                        resp = {"ok": False, "error": "request too large"}
                    else:
                        t0 = time.perf_counter()
                        try:
                            req = json.loads(line.decode("utf-8"))
                            method = str(req.get("method") or "")
                            params = req.get("params") or {}
                            out = self.worker.dispatch(method, params)
                            resp = {"ok": True, "output": out, "ms": round((time.perf_counter() - t0) * 1000.0, 2)}
                        except PolicyDenied as e:
                            resp = {"ok": False, "error": f"POLICY_DENIED: {e}", "ms": round((time.perf_counter() - t0) * 1000.0, 2)}
                        except Exception as e:
                            resp = {"ok": False, "error": f"{type(e).__name__}: {e}", "ms": round((time.perf_counter() - t0) * 1000.0, 2)}
                    wfile.write((json.dumps(resp, ensure_ascii=False) + "\n").encode("utf-8"))
                    wfile.flush()
            except OSError:
                pass
            finally:
                try:
                    rfile.close()
                    wfile.close()
                except OSError:
                    pass

    def stop(self) -> None:
        self._stop.set()
        if self._sock is not None:
            try:
                self._sock.close()
            except OSError:
                pass
            self._sock = None
        try:
            if self.socket_path.exists():
                self.socket_path.unlink()
        except OSError:
            pass


class TirWorkerClient:
    """Thread-safe Unix-socket client used by Basalt to talk to an isolated `TirWorker` process."""

    def __init__(
        self,
        socket_path: str | Path | None = None,
        *,
        auto_spawn: bool = False,
        allowed_roots: tuple[str, ...] | None = None,
        hermes_dir: str | Path | None = None,
        sidecar_url: str | None = None,
        hindsight_url: str | None = None,
        hindsight_bank: str = "hermes",
    ):
        self._proc: subprocess.Popen | None = None
        self._lock = threading.Lock()
        self._owns_socket = False
        self._auto_spawn = auto_spawn
        self._allowed_roots = allowed_roots
        self._hermes_dir = str(hermes_dir) if hermes_dir else None
        self._sidecar_url = sidecar_url
        self._hindsight_url = hindsight_url
        self._hindsight_bank = hindsight_bank
        if socket_path:
            self.socket_path = Path(socket_path)
        else:
            tmp_dir = Path(tempfile.mkdtemp(prefix="basalt-tir-"))
            os.chmod(tmp_dir, 0o700)
            self.socket_path = tmp_dir / "worker.sock"
            self._owns_socket = True

    def _socket_alive(self) -> bool:
        if not self.socket_path.exists():
            return False
        if self._proc is not None and self._proc.poll() is not None:
            return False
        if self._proc is not None:
            return True
        try:
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as probe:
                probe.settimeout(0.25)
                probe.connect(str(self.socket_path))
            return True
        except OSError:
            return False

    def ensure_ready(self) -> None:
        if self._socket_alive():
            return
        if not self._auto_spawn:
            raise RuntimeError(f"TIR worker socket not found or unresponsive: {self.socket_path}")
        with self._lock:
            if self._socket_alive():
                return
            if self._proc is not None:
                try:
                    self._proc.terminate()
                except Exception:
                    pass
                self._proc = None
            if self.socket_path.exists():
                try:
                    self.socket_path.unlink()
                except OSError:
                    pass
            basalt_root = str(Path(__file__).resolve().parent.parent)
            cmd = [sys.executable, "-m", "serve.tir_worker", "--socket", str(self.socket_path)]
            if self._allowed_roots:
                for r in self._allowed_roots:
                    cmd.extend(["--root", str(r)])
            if self._hermes_dir:
                cmd.extend(["--hermes-dir", self._hermes_dir])
            if self._sidecar_url:
                cmd.extend(["--sidecar-url", self._sidecar_url])
            if self._hindsight_url:
                cmd.extend(["--hindsight-url", self._hindsight_url])
            if self._hindsight_bank:
                cmd.extend(["--hindsight-bank", self._hindsight_bank])
            env = dict(os.environ)
            env["PYTHONPATH"] = basalt_root + (os.pathsep + env["PYTHONPATH"] if env.get("PYTHONPATH") else "")
            self._proc = subprocess.Popen(
                cmd,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.PIPE,
                env=env,
                start_new_session=True,
            )
            deadline = time.monotonic() + 3.0
            while time.monotonic() < deadline:
                if self.socket_path.exists():
                    return
                if self._proc.poll() is not None:
                    err = (self._proc.stderr.read() if self._proc.stderr else b"").decode("utf-8", errors="replace")
                    raise RuntimeError(f"TIR worker failed to start: {err.strip()[:300]}")
                time.sleep(0.02)
            raise RuntimeError(f"TIR worker did not bind {self.socket_path} within 3s")

    def call(self, method: str, params: dict[str, Any] | None = None, *, timeout_s: float = 3.0) -> tuple[str, float]:
        t0 = time.perf_counter()
        self.ensure_ready()
        payload = (json.dumps({"method": method, "params": params or {}}, ensure_ascii=False) + "\n").encode("utf-8")
        try:
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
                s.settimeout(timeout_s)
                s.connect(str(self.socket_path))
                s.sendall(payload)
                rfile = s.makefile("rb")
                line = rfile.readline(256 * 1024)
            elapsed = (time.perf_counter() - t0) * 1000.0
            if not line:
                return "ERROR: TIR worker closed connection", elapsed
            resp = json.loads(line.decode("utf-8", errors="replace"))
            if resp.get("ok"):
                return str(resp.get("output") or ""), float(resp.get("ms") or elapsed)
            return f"ERROR: {resp.get('error') or 'worker error'}", float(resp.get("ms") or elapsed)
        except Exception as e:
            return f"ERROR: TIR worker unavailable ({type(e).__name__}: {e})", (time.perf_counter() - t0) * 1000.0

    def close(self) -> None:
        with self._lock:
            if self._proc is not None:
                try:
                    self._proc.terminate()
                    self._proc.wait(timeout=1.5)
                except Exception:
                    try:
                        self._proc.kill()
                    except Exception:
                        pass
                self._proc = None
            if self._owns_socket:
                try:
                    if self.socket_path.exists():
                        self.socket_path.unlink()
                    if self.socket_path.parent.exists():
                        self.socket_path.parent.rmdir()
                except OSError:
                    pass


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Isolated Basalt Tier 1 TIR worker daemon")
    ap.add_argument("--socket", required=True, help="Unix socket path (created chmod 0600)")
    ap.add_argument("--root", action="append", dest="roots", help="Allowed workspace root (repeatable)")
    ap.add_argument("--hermes-dir", default=None, help="Path to ~/.hermes directory for kb_recall")
    ap.add_argument("--sidecar-url", default=None, help="Optional local reranker URL (e.g. http://127.0.0.1:8120)")
    ap.add_argument("--hindsight-url", default=None, help="Optional local Hindsight API URL (e.g. http://127.0.0.1:9177)")
    ap.add_argument("--hindsight-bank", default="hermes", help="Default Hindsight memory bank ID (default: hermes)")
    args = ap.parse_args(argv)

    policy = TirPolicy.from_roots(args.roots) if args.roots else TirPolicy()
    worker = TirWorker(
        policy,
        hermes_dir=Path(args.hermes_dir) if args.hermes_dir else None,
        sidecar_url=args.sidecar_url,
        hindsight_url=args.hindsight_url,
        hindsight_bank=args.hindsight_bank,
    )
    srv = TirUnixServer(args.socket, worker)
    srv.start()
    try:
        while True:
            time.sleep(1.0)
    except KeyboardInterrupt:
        pass
    finally:
        srv.stop()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
