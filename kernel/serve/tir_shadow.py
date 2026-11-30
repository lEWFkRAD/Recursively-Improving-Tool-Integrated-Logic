"""Ephemeral copy-on-write Shadow Workspace for Basalt Tier 1 TIR (`sandbox_patch`, `sandbox_test`, `sandbox_diff`).

Allows Inkling to apply edits to an isolated `/tmp/basalt-shadow-*` copy of a repo and run
allowlisted verifiers (`unittest`, `pytest`, `py_compile`, `beancount`) mid-thought until 100% green —
WITHOUT EVER mutating a single real file on disk!

Security guarantees:
  - Every source repo/file is validated through `TirPolicy` BEFORE copying; secret/PII files
    (`.env`, `.ssh`, `auth.json`, `config.yaml`, `client-ledger/clients`, etc.) are NEVER copied.
  - All writes happen strictly inside the ephemeral `0700` shadow root (symlink escapes blocked).
  - Verifiers run with `shell=False`, tight CPU/RAM/wall-clock limits, and redacted output.
  - Shadow workspaces are cleaned up automatically on session close or TTL expiry.
"""
from __future__ import annotations

import difflib
import json
import os
import re
import resource
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path
from typing import Any

from serve.tir_policy import PolicyDenied, TirPolicy, redact_secrets

MAX_SHADOW_FILES = 300
MAX_SHADOW_BYTES = 12 * 1024 * 1024
MAX_SINGLE_FILE_BYTES = 1 * 1024 * 1024
SHADOW_TTL_S = 900.0

SKIP_COPY_DIRS = frozenset({
    ".git", ".venv", "venv", "node_modules", "__pycache__", ".pytest_cache",
    ".mypy_cache", "dist", "build", "target", ".tox", ".eggs",
})

TARGET_TOKEN_RE = re.compile(r"^[A-Za-z0-9_./:-]{1,200}$")


def _test_preexec(cpu_s: int = 10, mem_mib: int = 1024):
    def _limits():
        try:
            resource.setrlimit(resource.RLIMIT_CPU, (cpu_s, cpu_s))
        except Exception:
            pass
        try:
            resource.setrlimit(resource.RLIMIT_AS, (mem_mib * 1024 * 1024, mem_mib * 1024 * 1024))
        except Exception:
            pass
    return _limits


class ShadowWorkspaceManager:
    """Manages ephemeral per-session shadow copies inside `TirWorker`."""

    def __init__(self, policy: TirPolicy):
        self.policy = policy
        self._lock = threading.Lock()
        # key: (session_id, resolved_repo_str) -> {"shadow_root": Path, "orig_root": Path, "originals": dict[str, str], "touched": float}
        self._entries: dict[tuple[str, str], dict[str, Any]] = {}

    def _evict_expired(self) -> None:
        now = time.monotonic()
        expired = [k for k, v in self._entries.items() if now - v["touched"] > SHADOW_TTL_S]
        for k in expired:
            ent = self._entries.pop(k, None)
            if ent:
                shutil.rmtree(ent["shadow_root"], ignore_errors=True)

    def cleanup_session(self, session_id: str) -> str:
        removed = 0
        with self._lock:
            keys = [k for k in self._entries if k[0] == session_id]
            for k in keys:
                ent = self._entries.pop(k, None)
                if ent:
                    shutil.rmtree(ent["shadow_root"], ignore_errors=True)
                    removed += 1
        return f"cleaned {removed} shadow workspace(s)"

    def _ensure_shadow(self, session_id: str, repo_raw: str | None, cwd: str | None) -> dict[str, Any]:
        orig_root = self.policy.check_path(repo_raw, cwd=cwd)
        if not orig_root.is_dir():
            orig_root = orig_root.parent
            orig_root = self.policy.check_path(orig_root, cwd=cwd)
        # Refuse copying the entire home directory directly — require a project subdir
        if orig_root in self.policy.allowed_roots:
            raise PolicyDenied("sandbox_patch requires a specific project subdirectory, not the workspace root")

        key = (session_id or "default", str(orig_root))
        with self._lock:
            self._evict_expired()
            if key in self._entries:
                self._entries[key]["touched"] = time.monotonic()
                return self._entries[key]

            shadow_root = Path(tempfile.mkdtemp(prefix="basalt-shadow-"))
            os.chmod(shadow_root, 0o700)
            copied_files = 0
            copied_bytes = 0
            originals: dict[str, str] = {}

            try:
                for dp, dnames, fnames in os.walk(orig_root, followlinks=False):
                    dpath = Path(dp)
                    kept = []
                    for d in sorted(dnames):
                        if d in SKIP_COPY_DIRS:
                            continue
                        sub = dpath / d
                        if sub.is_symlink():
                            continue
                        try:
                            self.policy.check_path(sub, cwd=orig_root)
                            kept.append(d)
                        except (PolicyDenied, FileNotFoundError, OSError):
                            continue
                    dnames[:] = kept

                    rel_dir = dpath.relative_to(orig_root)
                    (shadow_root / rel_dir).mkdir(parents=True, exist_ok=True)
                    for fn in sorted(fnames):
                        src = dpath / fn
                        if src.is_symlink():
                            continue
                        try:
                            resolved = self.policy.check_path(src, cwd=orig_root)
                            st = resolved.stat()
                        except (PolicyDenied, FileNotFoundError, OSError):
                            continue
                        if st.st_size > MAX_SINGLE_FILE_BYTES:
                            continue
                        if copied_files >= MAX_SHADOW_FILES or copied_bytes + st.st_size > MAX_SHADOW_BYTES:
                            continue
                        dst = shadow_root / rel_dir / fn
                        shutil.copy2(resolved, dst)
                        copied_files += 1
                        copied_bytes += st.st_size
            except Exception:
                shutil.rmtree(shadow_root, ignore_errors=True)
                raise

            entry = {
                "shadow_root": shadow_root,
                "orig_root": orig_root,
                "originals": originals,
                "copied_files": copied_files,
                "last_test_passed": None,
                "last_test_summary": "",
                "touched": time.monotonic(),
            }
            self._entries[key] = entry
            return entry

    def _resolve_shadow_file(self, entry: dict[str, Any], rel_or_abs: str) -> tuple[Path, str]:
        if not rel_or_abs or "\x00" in rel_or_abs:
            raise PolicyDenied("invalid file_path")
        raw_p = Path(rel_or_abs)
        orig_root: Path = entry["orig_root"]
        shadow_root: Path = entry["shadow_root"]

        if raw_p.is_absolute():
            try:
                rel = Path(os.path.realpath(str(raw_p))).relative_to(orig_root)
            except ValueError:
                raise PolicyDenied(f"file_path must be inside repo {orig_root}")
        else:
            rel = raw_p

        # Validate target path against TirPolicy denylist even for newly created shadow files
        root_matched = self.policy._matched_root(orig_root)
        if root_matched is None:
            raise PolicyDenied("repo outside allowed roots")
        full_rel_to_root = (orig_root / rel).relative_to(root_matched)
        reason = self.policy.is_denied_relative(full_rel_to_root, is_dir=False)
        if reason:
            raise PolicyDenied(f"cannot patch restricted file ({reason}): {rel}")

        target = Path(os.path.realpath(str(shadow_root / rel)))
        try:
            clean_rel = target.relative_to(shadow_root)
        except ValueError:
            raise PolicyDenied("path escapes shadow workspace")
        return target, str(clean_rel)

    def sandbox_patch(self, params: dict[str, Any]) -> str:
        sid = str(params.get("session_id") or "default")
        repo = params.get("repo") or params.get("path")
        file_path = str(params.get("file_path") or params.get("file") or "").strip()
        old_text = params.get("old_text")
        new_text = params.get("new_text")
        if not file_path:
            return "ERROR: sandbox_patch requires 'file_path'"
        if new_text is None:
            return "ERROR: sandbox_patch requires 'new_text'"

        entry = self._ensure_shadow(sid, repo, params.get("cwd"))
        target, rel_str = self._resolve_shadow_file(entry, file_path)

        if target.exists():
            before = target.read_text(encoding="utf-8", errors="replace")
        else:
            if old_text:
                return f"ERROR: file {rel_str!r} does not exist in shadow workspace"
            before = ""

        if rel_str not in entry["originals"]:
            entry["originals"][rel_str] = before

        if old_text is None or old_text == "":
            after = str(new_text)
        else:
            old_s = str(old_text)
            if old_s not in before:
                return f"ERROR: old_text not found verbatim in shadow file {rel_str!r}"
            count = before.count(old_s)
            after = before.replace(old_s, str(new_text), 1)
            if count > 1:
                note = f" (replaced 1st of {count} occurrences)"
            else:
                note = ""

        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(after, encoding="utf-8")
        # Invalidate any prior test pass whenever shadow code changes again
        entry["last_test_passed"] = None
        entry["last_test_summary"] = ""
        diff_lines = list(difflib.unified_diff(
            before.splitlines(keepends=True),
            after.splitlines(keepends=True),
            fromfile=f"a/{rel_str}",
            tofile=f"b/{rel_str}",
            n=2,
        ))
        diff_txt = "".join(diff_lines) or "(no diff — content unchanged)"
        return redact_secrets(f"SHADOW PATCH OK (real disk untouched) — {rel_str}:\n{diff_txt[:2800]}")

    @staticmethod
    def _minimal_hermes_patch(abs_path: str, orig_txt: str, cur_txt: str) -> dict[str, str]:
        """Collapse arbitrary multi-step edits into one minimal contiguous old_string -> new_string patch."""
        orig_lines = orig_txt.splitlines(keepends=True)
        cur_lines = cur_txt.splitlines(keepends=True)
        if not orig_lines:
            return {"tool": "write_file", "path": abs_path, "content": cur_txt}
        sm = difflib.SequenceMatcher(None, orig_lines, cur_lines)
        opcodes = [op for op in sm.get_opcodes() if op[0] != "equal"]
        if not opcodes:
            return {"tool": "patch", "path": abs_path, "old_string": "", "new_string": ""}
        i1 = max(0, opcodes[0][1] - 1)
        i2 = min(len(orig_lines), opcodes[-1][2] + 1)
        j1 = max(0, opcodes[0][3] - 1)
        j2 = min(len(cur_lines), opcodes[-1][4] + 1)
        old_s = "".join(orig_lines[i1:i2])
        new_s = "".join(cur_lines[j1:j2])
        # Guarantee unique match in original file; widen if duplicated
        if orig_txt.count(old_s) != 1:
            old_s = orig_txt
            new_s = cur_txt
        return {"tool": "patch", "path": abs_path, "old_string": old_s, "new_string": new_s}

    def sandbox_diff(self, params: dict[str, Any]) -> str:
        sid = str(params.get("session_id") or "default")
        repo = params.get("repo") or params.get("path")
        fmt = str(params.get("format") or "unified").strip().lower()
        entry = self._ensure_shadow(sid, repo, params.get("cwd"))
        shadow_root: Path = entry["shadow_root"]
        orig_root: Path = entry["orig_root"]
        diffs: list[str] = []
        commit_patches: list[dict[str, str]] = []
        for rel_str, orig_txt in sorted(entry["originals"].items()):
            cur_p = shadow_root / rel_str
            cur_txt = cur_p.read_text(encoding="utf-8", errors="replace") if cur_p.exists() else ""
            if cur_txt != orig_txt:
                diffs.extend(difflib.unified_diff(
                    orig_txt.splitlines(keepends=True),
                    cur_txt.splitlines(keepends=True),
                    fromfile=f"a/{rel_str}",
                    tofile=f"b/{rel_str}",
                    n=3,
                ))
                commit_patches.append(
                    self._minimal_hermes_patch(str(orig_root / rel_str), orig_txt, cur_txt)
                )
        if not diffs:
            return "(no shadow modifications yet)"
        verified = entry.get("last_test_passed") is True
        badge = (
            f"SHADOW DIFF [VERIFIED PASS: {entry.get('last_test_summary') or 'sandbox_test'}]"
            if verified
            else "SHADOW DIFF [UNVERIFIED — run sandbox_test before committing]"
        )
        if fmt == "hermes_patch":
            payload = json.dumps({"verified": verified, "patches": commit_patches}, indent=2, ensure_ascii=False)
            return redact_secrets(f"{badge}\n{payload}"[:3800])
        out = f"{badge}\n" + "".join(diffs)
        if verified and commit_patches:
            out += "\n--- READY-TO-COMMIT SINGLE-SHOT PATCHES ---\n" + json.dumps(commit_patches, indent=2, ensure_ascii=False)
        return redact_secrets(out[:3800])

    def sandbox_test(self, params: dict[str, Any]) -> str:
        sid = str(params.get("session_id") or "default")
        repo = params.get("repo") or params.get("path")
        runner = str(params.get("runner") or "unittest").strip().lower()
        target = str(params.get("target") or "").strip()
        timeout_s = max(1.0, min(10.0, float(params.get("timeout_s") or 6.0)))

        entry = self._ensure_shadow(sid, repo, params.get("cwd"))
        shadow_root: Path = entry["shadow_root"]

        if target and not TARGET_TOKEN_RE.match(target):
            raise PolicyDenied(f"invalid test target token: {target!r}")

        env = {
            "PATH": os.environ.get("PATH", "/usr/local/bin:/usr/bin:/bin"),
            "HOME": str(shadow_root),
            "PYTHONDONTWRITEBYTECODE": "1",
            "PYTHONPATH": str(shadow_root),
        }

        if runner == "unittest":
            argv = [sys.executable, "-m", "unittest", "-v"] + ([target] if target else ["discover", "-s", "."])
        elif runner == "pytest":
            argv = [sys.executable, "-m", "pytest", "-q"] + ([target] if target else [])
        elif runner == "py_compile":
            if not target:
                return "ERROR: runner='py_compile' requires 'target' file"
            f_path, _ = self._resolve_shadow_file(entry, target)
            argv = [sys.executable, "-m", "py_compile", str(f_path)]
        elif runner == "beancount":
            if not target:
                return "ERROR: runner='beancount' requires 'target' .beancount file"
            f_path, _ = self._resolve_shadow_file(entry, target)
            beancount_py = Path.home() / "client-ledger/.venv/bin/python"
            py_exe = str(beancount_py) if beancount_py.exists() else sys.executable
            check_code = (
                "import sys; from beancount import loader; "
                "entries, errs, _ = loader.load_file(sys.argv[1]); "
                "print(f'entries={len(entries)} errors={len(errs)}'); "
                "[print(f'line {(e.source or {}).get(\"lineno\",\"?\")}: {e.message}') for e in errs[:10]]; "
                "sys.exit(1 if errs else 0)"
            )
            argv = [py_exe, "-c", check_code, str(f_path)]
        else:
            return f"ERROR: unsupported sandbox_test runner={runner!r} (use unittest, pytest, py_compile, beancount)"

        try:
            proc = subprocess.run(
                argv,
                cwd=str(shadow_root),
                capture_output=True,
                text=True,
                timeout=timeout_s,
                env=env,
                preexec_fn=_test_preexec(cpu_s=int(timeout_s) + 2, mem_mib=1024),
                check=False,
            )
        except subprocess.TimeoutExpired:
            return f"ERROR: sandbox_test({runner}) timed out after {timeout_s:.1f}s"
        except FileNotFoundError as e:
            return f"ERROR: test runner binary not found: {e}"

        combined = ((proc.stdout or "") + "\n" + (proc.stderr or "")).strip()
        combined = redact_secrets(combined)
        if proc.returncode == 0:
            entry["last_test_passed"] = True
            entry["last_test_summary"] = f"{runner}" + (f" {target}" if target else "")
            return f"PASS (exit=0, shadow workspace):\n{combined[-2400:]}"
        entry["last_test_passed"] = False
        entry["last_test_summary"] = f"{runner} exit={proc.returncode}"
        return f"ERROR: FAIL (exit={proc.returncode}, shadow workspace):\n{combined[-2400:]}"
